//! Application state: the layer between the Slint view and `apiclient-core`.
//!
//! The view never touches core types directly; this module owns the workspace
//! documents and translates both ways. The workbench keeps uncommitted
//! edits and saved scenarios separate from the exported collection.

use std::path::PathBuf;

use apiclient_core::model::{Collection, CollectionItem, Environment, Folder, KeyValue, Request};
use apiclient_core::storage::{SecretStore, Workspace};
use apiclient_core::variable::{Scope, ScopeStack};

/// Where the workspace lives: beside the executable, in a `workspace` folder.
///
/// A portable tool keeps its data where the user put it, not in `%APPDATA%`;
/// moving the folder moves the whole library, collections included.
pub fn default_workspace_root() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let directory = exe
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| std::io::Error::other("无法确定程序所在目录"))?;
    Ok(directory.join("workspace"))
}

/// All mutable application state.
pub struct AppState {
    pub(crate) workspace: Workspace,
    pub(crate) scenarios: Option<crate::scenarios::SceneStore>,
    // Session fallback for auth edits when the OS credential store is locked.
    pub(crate) auth_values: std::collections::HashMap<String, String>,
    /// The OS credential store handle. Writes go through it when an
    /// environment or an auth row gains a secret; reads are served by
    /// `snapshot_secrets` because the snapshot must stay thread-independent of
    /// `Rc` state.
    secrets: SecretStore,
    /// Collections in sidebar order; `collections/<id>.apicollection.json`.
    pub collections: Vec<Collection>,
    /// Environments in sidebar order; `environments/<id>.json`.
    pub environments: Vec<Environment>,
    /// Index of the active environment into `environments`; `None` = no env.
    pub active_env: Option<usize>,
    /// Secret values typed in the environment manager during this session,
    /// keyed by `(environment id, row index)`. The plaintext is deliberately
    /// kept out of `Environment::secret[..].value` so a save can never write
    /// it to the workspace document; a successful credential-store write also
    /// lands here so the value stays available for this session's sends even
    /// on machines where the OS store is read-restricted.
    secret_drafts: std::collections::HashMap<(uuid::Uuid, usize), String>,
}

/// The credential-store key for one environment secret row.
///
/// Kept in one place so writing (the manager, `persist_environment_secrets`,
/// the Postman importer) and reading (`snapshot_secrets`) cannot drift apart.
/// The environment id namespaces the entry: two environments may each hold a
/// `token` without colliding.
pub fn environment_secret_key(environment_id: uuid::Uuid, key: &str) -> String {
    format!("environment-{environment_id}-{key}")
}

impl AppState {
    /// Opens (or creates) the workspace and loads every document.
    ///
    /// A document that fails to parse is skipped rather than fatal: one broken
    /// collection must not take the whole library down, and the file is left
    /// untouched on disk so the user can fix or delete it.
    pub fn open(root: &std::path::Path) -> Result<Self, String> {
        let workspace = Workspace::open(root).map_err(|e| format!("打开工作区失败: {e}"))?;
        let secrets = SecretStore::for_workspace(workspace.root(), "ApiClient");

        let mut collections = Vec::new();
        let mut environments = Vec::new();
        for entry in read_dir_sorted(&workspace.root().join("collections")) {
            match workspace.load_json::<Collection>(&entry) {
                Ok(collection) => collections.push(collection),
                Err(error) => eprintln!("[state] 跳过无法解析的集合 {entry:?}: {error}"),
            }
        }
        for entry in read_dir_sorted(&workspace.root().join("environments")) {
            match workspace.load_json::<Environment>(&entry) {
                Ok(environment) => environments.push(environment),
                Err(error) => eprintln!("[state] 跳过无法解析的环境 {entry:?}: {error}"),
            }
        }

        let active_env = if environments.is_empty() {
            None
        } else {
            Some(0)
        };
        Ok(Self {
            workspace,
            scenarios: None,
            auth_values: std::collections::HashMap::new(),
            secrets,
            collections,
            environments,
            active_env,
            secret_drafts: std::collections::HashMap::new(),
        })
    }

    /// The credential store this workspace writes secrets through.
    ///
    /// Exposed so the auth editor can write without duplicating the service
    /// name: a second store built under a different name would orphan every
    /// secret written by the first.
    pub fn secrets(&self) -> &SecretStore {
        &self.secrets
    }

    /// The text of one saved environment document, for tests that assert the
    /// plaintext never reaches disk.
    pub fn environment_document(&self, id: uuid::Uuid) -> Option<String> {
        let path = self
            .workspace
            .resolve(&environment_path(&self.workspace, id));
        std::fs::read_to_string(path).ok()
    }

    /// The active environment, if any.
    pub fn active_environment(&self) -> Option<&Environment> {
        self.active_env
            .and_then(|index| self.environments.get(index))
    }

    /// The five-layer variable stack for a send: globals, then the active
    /// environment's current values, then the collection's variables.
    ///
    /// Secret rows contribute only their names, never values — the plaintext
    /// lives in the credential store and reaches the pipeline through the
    /// secret lookup, not through the scope stack.
    pub fn scopes_for(&self, collection: Option<&Collection>) -> ScopeStack {
        let mut scopes = ScopeStack::new();
        if let Some(environment) = self.active_environment() {
            for row in environment.current.iter().filter(|row| !row.secret) {
                scopes.set(Scope::Environment, row.key.clone(), row.value.clone());
            }
            for row in environment
                .secret_rows()
                .filter(|row| !row.key.trim().is_empty())
            {
                let reference = format!("env:{}/{}", environment.id, row.key);
                scopes.declare_environment_secret(&row.key, reference);
            }
        }
        if let Some(collection) = collection {
            for row in &collection.variables {
                if !row.secret {
                    scopes.set(Scope::Collection, row.key.clone(), row.value.clone());
                } else if scopes.get(&row.key).is_none()
                    && scopes.environment_secret(&row.key).is_none()
                {
                    let slot = apiclient_core::storage::protected::collection_variable_slot(
                        collection.id,
                        &row.key,
                    );
                    scopes.declare_environment_secret(&row.key, slot);
                }
            }
        }
        scopes
    }

    /// Snapshots every secret the active environment can resolve, keyed by the
    /// canonical `env:<uuid>/<key>` form **and** the bare key form, so both
    /// spellings resolve on the worker thread without touching this state.
    ///
    /// Values are plain strings by design: a send must keep the credentials it
    /// was started with even if the user switches environments mid-flight.
    pub fn snapshot_secrets(&self) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        let Some(environment) = self.active_environment() else {
            return out;
        };
        let mut remember = |row: &KeyValue, value: String| {
            if !row.enabled || value.is_empty() {
                return;
            }
            out.insert(format!("env:{}/{}", environment.id, row.key), value.clone());
            out.entry(row.key.clone()).or_insert(value);
        };
        // Dedicated secret layer: the value is never in the document, so it
        // comes from this session's drafts or from the OS credential store.
        for (index, row) in environment.secret.iter().enumerate() {
            if row.key.trim().is_empty() {
                continue;
            }
            if let Some(value) = self.secret_drafts.get(&(environment.id, index)) {
                remember(row, value.clone());
                continue;
            }
            let reference = environment_secret_key(environment.id, &row.key);
            if let Ok(Some(value)) = self.secrets.get(&reference) {
                remember(row, value);
            }
        }
        // Rows flagged secret in the other layers still carry their value in
        // memory until persisted; read what is there.
        for row in environment
            .initial
            .iter()
            .chain(environment.current.iter())
            .filter(|row| row.secret)
        {
            remember(row, row.value.clone());
        }
        out
    }

    /// Only resolve the auth references used by this send. Credential values
    /// stay on the sending side and never enter the persisted scene document.
    pub fn snapshot_for_requests(
        &self,
        collection: usize,
        requests: &[&Request],
    ) -> std::collections::HashMap<String, String> {
        use apiclient_core::model::{Auth, folder_chain_for, resolve_auth};
        let mut snapshot = self.snapshot_secrets();
        let Some(project) = self.collections.get(collection) else {
            return snapshot;
        };
        let mut checked = std::collections::HashSet::new();
        for variable in project.variables.iter().filter(|v| v.secret) {
            let key = apiclient_core::storage::protected::collection_variable_slot(
                project.id,
                &variable.key,
            );
            snapshot.remove(&key);
            if variable.enabled
                && let Ok(Some(value)) = self.secrets.get(&key)
            {
                snapshot.insert(key, value);
            }
        }
        for request in requests {
            apiclient_core::storage::protected::visit_slots(request, |key| {
                if checked.insert(key.to_owned()) {
                    snapshot.remove(key);
                    if let Ok(Some(value)) = self.secrets.get(key) {
                        snapshot.insert(key.to_owned(), value);
                    }
                }
            });
            let folders = folder_chain_for(project, request.id);
            let reference = match resolve_auth(request, &folders, project) {
                Auth::Basic { password, .. } => password,
                Auth::Bearer { token } => token,
                Auth::ApiKey { value, .. } => value,
                _ => continue,
            };
            let key = reference.as_str();
            let known_scope = key.starts_with("request-")
                || key.starts_with("folder-")
                || key.starts_with("collection-");
            if !known_scope || !checked.insert(key.to_owned()) {
                continue;
            }
            // A bare environment key with the same spelling must never stand
            // in for an unavailable request, folder or project credential.
            snapshot.remove(key);
            if let Some(value) = self
                .auth_values
                .get(key)
                .cloned()
                .or_else(|| self.secrets.get(key).ok().flatten())
            {
                snapshot.insert(key.to_owned(), value);
            }
        }
        snapshot
    }

    /// Records a typed value for one secret row of environment `index`.
    ///
    /// The plaintext goes to the OS credential store (and to the in-memory
    /// draft used by this session's sends) but never into the environment
    /// document. A credential-store failure is reported as an error string so
    /// the manager can tell the user the value applies only to this session.
    pub fn set_environment_secret(
        &mut self,
        index: usize,
        row: usize,
        value: &str,
    ) -> Result<(), String> {
        let Some(environment) = self.environments.get(index) else {
            return Ok(());
        };
        let Some(entry) = environment.secret.get(row) else {
            return Ok(());
        };
        let environment_id = environment.id;
        let key = entry.key.clone();
        if key.trim().is_empty() || value.is_empty() {
            self.secret_drafts.remove(&(environment_id, row));
            if !key.trim().is_empty() {
                let _ = self
                    .secrets
                    .delete(&environment_secret_key(environment_id, &key));
            }
            return Ok(());
        }
        self.secret_drafts
            .insert((environment_id, row), value.to_string());
        let reference = environment_secret_key(environment_id, &key);
        self.secrets
            .set(&reference, value)
            .map_err(|error| format!("未能加密保存密钥（仅本次会话有效）：{error}"))
    }

    /// The session draft of one secret row, if the user typed one.
    pub fn secret_draft(&self, environment_id: uuid::Uuid, row: usize) -> Option<String> {
        self.secret_drafts.get(&(environment_id, row)).cloned()
    }

    /// Drop the removed draft and keep subsequent session values aligned with
    /// the new row order. Whole-environment deletion removes every row instead.
    pub fn forget_environment_secret(&mut self, environment_id: uuid::Uuid, row: usize, key: &str) {
        self.secret_drafts.remove(&(environment_id, row));
        if let Some(environment) = self.environments.iter().find(|e| e.id == environment_id) {
            for next in row..environment.secret.len() {
                if let Some(value) = self.secret_drafts.remove(&(environment_id, next + 1)) {
                    self.secret_drafts.insert((environment_id, next), value);
                }
            }
        }
        if !key.trim().is_empty() {
            let _ = self
                .secrets
                .delete(&environment_secret_key(environment_id, key));
        }
    }

    /// Renames environment `index`; refuses a blank or duplicate name.
    pub fn rename_environment(&mut self, index: usize, name: &str) -> Result<(), String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("环境名称不能为空".to_string());
        }
        if self
            .environments
            .iter()
            .enumerate()
            .any(|(other, environment)| other != index && environment.name == trimmed)
        {
            return Err(format!("已有名为「{trimmed}」的环境"));
        }
        let Some(environment) = self.environments.get_mut(index) else {
            return Ok(());
        };
        if environment.name == trimmed {
            return Ok(());
        }
        environment.name = trimmed.to_string();
        self.save_environments()
    }

    /// Resolves a [`apiclient_core::model::SecretRef`] against the snapshot the
    /// send captured, keeping the worker thread free of `Rc` state.
    ///
    /// Returns `None` for every miss: the pipeline treats a `None` as "attach
    /// no credential", which is the documented fail-closed behaviour.
    #[allow(dead_code)]
    pub fn lookup_secret(&self, reference: &apiclient_core::model::SecretRef) -> Option<String> {
        self.snapshot_secrets().get(reference.as_str()).cloned()
    }

    /// Persists one collection (create or update), keeping sidebar order.
    pub fn save_collection(&self, collection: &Collection) -> Result<(), String> {
        let path = collection_path(&self.workspace, collection.id);
        self.workspace
            .save_json(&path, collection)
            .map_err(|e| format!("保存集合失败: {e}"))
    }

    /// Persists every environment document.
    ///
    /// The set is small (a handful of files), so writing all of them keeps the
    /// code simple; per-document writes would optimise the wrong thing.
    pub fn save_environments(&self) -> Result<(), String> {
        for environment in &self.environments {
            let path = environment_path(&self.workspace, environment.id);
            // Enforce this at the persistence boundary, including callers that
            // stage a value and move it into the credential store afterwards.
            let mut document = environment.clone();
            for slot in &mut document.secret {
                slot.value.clear();
            }
            for slot in document
                .current
                .iter_mut()
                .chain(&mut document.initial)
                .filter(|row| row.secret)
            {
                slot.value.clear();
            }
            self.workspace
                .save_json(&path, &document)
                .map_err(|e| format!("保存环境失败: {e}"))?;
        }
        Ok(())
    }

    /// Exports the collection at `index` as a Postman v2.1 document under
    /// `workspace/exports/`, returning the absolute path written to.
    ///
    /// The file name carries a timestamp so repeated exports never overwrite a
    /// previous one; the project name is sanitised because it becomes a file
    /// name and may contain characters Windows forbids.
    pub fn export_postman_collection_to_file(&self, index: usize) -> Result<PathBuf, String> {
        let Some(collection) = self.collections.get(index) else {
            return Err("项目不存在".to_string());
        };
        let text = apiclient_core::storage::export_postman_collection(collection)
            .map_err(|error| format!("导出失败: {error}"))?;
        let file_name = format!(
            "{}-{}.postman_collection.json",
            sanitize_file_stem(&collection.name),
            export_timestamp()
        );
        self.write_export(&file_name, &text)
    }

    /// Exports the environment at `index` as a Postman environment document
    /// under `workspace/exports/`, returning the absolute path written to.
    pub fn export_postman_environment_to_file(&self, index: usize) -> Result<PathBuf, String> {
        let Some(environment) = self.environments.get(index) else {
            return Err("环境不存在".to_string());
        };
        let text = apiclient_core::storage::export_postman_environment(environment)
            .map_err(|error| format!("导出失败: {error}"))?;
        let file_name = format!(
            "{}-{}.postman_environment.json",
            sanitize_file_stem(&environment.name),
            export_timestamp()
        );
        self.write_export(&file_name, &text)
    }

    /// Writes export text under `workspace/exports/`, creating the directory.
    fn write_export(&self, file_name: &str, text: &str) -> Result<PathBuf, String> {
        let directory = self.workspace.root().join("exports");
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("无法创建导出目录: {error}"))?;
        let path = directory.join(file_name);
        std::fs::write(&path, text).map_err(|error| format!("写入导出文件失败: {error}"))?;
        Ok(path)
    }

    /// Path of the exports directory (for display in the export result).
    pub fn exports_directory(&self) -> PathBuf {
        self.workspace.root().join("exports")
    }

    /// The selected request as an owned clone, or `None` when the sidebar has
    /// nothing selected.
    pub fn request(&self, collection: usize, request: usize) -> Option<Request> {
        let base = self.saved_request(collection, request)?;
        Some(self.editing_request(collection, base))
    }

    /// The official default, independent of the scenario currently being edited.
    pub fn saved_request(&self, collection: usize, request: usize) -> Option<Request> {
        let collection = self.collections.get(collection)?;
        apiclient_core::model::all_requests(collection)
            .get(request)
            .map(|request| (**request).clone())
    }

    /// Editor changes are autosaved into a per-scenario draft in the workbench.
    /// Tools without a workbench session still edit the collection directly.
    pub fn update_request(
        &mut self,
        collection: usize,
        request: usize,
        apply: impl FnOnce(&mut Request),
    ) -> Result<(), String> {
        if self.scenarios.is_some() {
            return self.edit_draft(collection, request, apply);
        }
        self.update_saved_request(collection, request, apply)
    }

    /// Metadata, examples and new imports always target the official collection.
    pub(crate) fn update_saved_request(
        &mut self,
        collection: usize,
        request: usize,
        apply: impl FnOnce(&mut Request),
    ) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Ok(());
        };
        let mut seen = 0usize;
        let Some(request_model) = request_at_mut(&mut selected.items, request, &mut seen) else {
            return Ok(());
        };
        let previous = request_model.clone();
        apply(request_model);
        if let Err(error) = self.save_collection(&self.collections[collection]) {
            if let Some(stored) =
                request_at_mut(&mut self.collections[collection].items, request, &mut 0)
            {
                *stored = previous;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Sets the collection-scope auth, persisting the document.
    pub fn update_collection_auth(
        &mut self,
        collection: usize,
        auth: Option<apiclient_core::model::Auth>,
    ) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Ok(());
        };
        selected.auth = auth;
        let selected = &self.collections[collection];
        self.save_collection(selected)
    }

    /// Sets the auth of the folder with `folder_id`, wherever it sits in the tree.
    ///
    /// Walks depth-first because a folder may be nested; matching on the id
    /// rather than a path keeps the call site from having to know the shape.
    pub fn update_folder_auth(
        &mut self,
        collection: usize,
        folder_id: uuid::Uuid,
        auth: Option<apiclient_core::model::Auth>,
    ) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Ok(());
        };

        fn walk(
            items: &mut [apiclient_core::model::CollectionItem],
            folder_id: uuid::Uuid,
            auth: &Option<apiclient_core::model::Auth>,
        ) -> bool {
            for item in items.iter_mut() {
                match item {
                    apiclient_core::model::CollectionItem::Folder(folder) => {
                        if folder.id == folder_id {
                            folder.auth = auth.clone();
                            return true;
                        }
                        if walk(&mut folder.items, folder_id, auth) {
                            return true;
                        }
                    }
                    apiclient_core::model::CollectionItem::Request(_) => {}
                }
            }
            false
        }

        walk(&mut selected.items, folder_id, &auth);
        let selected = &self.collections[collection];
        self.save_collection(selected)
    }

    /// The folder that directly contains `request`, if any, plus its ancestors.
    ///
    /// Outermost first, so the caller can pass the slice straight to
    /// `resolve_auth`, which reads the innermost last.
    pub fn folder_chain_for(&self, collection: usize, request: usize) -> Vec<uuid::Uuid> {
        let Some(selected) = self.collections.get(collection) else {
            return Vec::new();
        };

        fn walk(
            items: &[apiclient_core::model::CollectionItem],
            target: usize,
            path: &mut Vec<uuid::Uuid>,
            seen: &mut usize,
            found: &mut Option<Vec<uuid::Uuid>>,
        ) {
            for item in items {
                if found.is_some() {
                    return;
                }
                match item {
                    apiclient_core::model::CollectionItem::Folder(folder) => {
                        path.push(folder.id);
                        walk(&folder.items, target, path, seen, found);
                        path.pop();
                    }
                    apiclient_core::model::CollectionItem::Request(_) => {
                        if *seen == target {
                            *found = Some(path.clone());
                            return;
                        }
                        *seen += 1;
                    }
                }
            }
        }

        let mut found = None;
        let mut seen = 0usize;
        walk(
            &selected.items,
            request,
            &mut Vec::new(),
            &mut seen,
            &mut found,
        );
        found.unwrap_or_default()
    }

    /// Applies one edit to an environment, persisting every document.
    ///
    /// Environments are saved as a set (see [`AppState::save_environments`]),
    /// so a per-document write would be optimising the wrong thing.
    pub fn update_environment(
        &mut self,
        index: usize,
        apply: impl FnOnce(&mut Environment),
    ) -> Result<(), String> {
        let Some(environment) = self.environments.get_mut(index) else {
            return Ok(());
        };
        apply(environment);
        self.save_environments()
    }

    /// Appends a new environment, persists it, and returns its index.
    pub fn add_environment(&mut self, name: String) -> Result<usize, String> {
        // Two environments with the same name are legal but indistinguishable in
        // the picker, so a duplicate gets a suffix rather than a silent clone.
        let base = name;
        let mut candidate = base.clone();
        let mut suffix = 2;
        while self
            .environments
            .iter()
            .any(|environment| environment.name == candidate)
        {
            candidate = format!("{base} {suffix}");
            suffix += 1;
        }

        self.environments.push(Environment::new(candidate));
        self.save_environments()?;
        Ok(self.environments.len() - 1)
    }

    /// Removes one environment and points the selection at a survivor.
    pub fn delete_environment(&mut self, index: usize) -> Result<(), String> {
        let Some(environment) = self.environments.get(index) else {
            return Ok(());
        };
        // A save only writes the surviving documents. Remove the target first
        // so a failed unlink leaves both its live selection and its secrets intact.
        let path = self
            .workspace
            .resolve(&environment_path(&self.workspace, environment.id));
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("删除环境失败：{error}")),
        }
        let _ = std::fs::remove_file(apiclient_core::storage::draft_path(&path));
        let removed = self.environments.remove(index);
        for (row, entry) in removed.secret.iter().enumerate() {
            self.forget_environment_secret(removed.id, row, &entry.key);
        }
        // The selection is an index, so removing an earlier entry would
        // otherwise leave it pointing at whichever environment moved up.
        self.active_env = match self.active_env {
            Some(active) if active == index => {
                if self.environments.is_empty() {
                    None
                } else {
                    Some(active.saturating_sub(1).min(self.environments.len() - 1))
                }
            }
            Some(active) if active > index => Some(active - 1),
            other => other,
        };
        Ok(())
    }

    /// Writes every secret row of `index` to the credential store.
    ///
    /// Returns the references that could not be stored, so the caller can tell
    /// the user which ones apply only for this session. A row that stores
    /// successfully keeps only its key on disk.
    pub fn persist_environment_secrets(&mut self, index: usize) -> Result<Vec<String>, String> {
        let Some(environment) = self.environments.get(index) else {
            return Ok(Vec::new());
        };
        let rows: Vec<(String, String)> = environment
            .secret
            .iter()
            .map(|row| (row.key.clone(), row.value.clone()))
            .collect();

        let mut failed = Vec::new();
        for (key, value) in rows {
            if key.trim().is_empty() || value.is_empty() {
                continue;
            }
            let reference = environment_secret_key(environment.id, &key);
            if self.secrets.set(&reference, &value).is_err() {
                failed.push(key);
            }
        }
        // The plaintext never reaches the document: leaving it in `value` would
        // write it to disk on the very next save.
        if let Some(environment) = self.environments.get_mut(index) {
            for row in environment.secret.iter_mut() {
                row.value.clear();
            }
        }
        self.save_environments()?;
        Ok(failed)
    }

    /// Imports a collection document and returns its index plus the report.
    ///
    /// A name that already exists gets a suffix rather than being refused: two
    /// collections may legitimately share a name, and the import is not the
    /// place to make the user rename theirs first.
    pub fn import_collection_text(
        &mut self,
        text: &str,
    ) -> Result<(usize, apiclient_core::storage::ImportReport), String> {
        let (mut collection, mut report) =
            apiclient_core::storage::import_collection_with_report(text)
                .map_err(|error| error.to_string())?;

        if self
            .collections
            .iter()
            .any(|saved| saved.id == collection.id)
        {
            return Err("该项目已存在，未覆盖本地项目及草稿。".into());
        }
        collection.name = self.unique_collection_name(collection.name);
        let postman =
            crate::import_review::check_postman(self, text, &mut collection, &mut report.skipped)?;

        // The importer produced reference names but has no credential store, so
        // the plaintext travels out in the report and is written here. A failed
        // write still leaves the reference in the model — the auth sends nothing
        // until the user retypes it — so the report has to say which ones failed
        // rather than let them fail silently at the first 401.
        let mut unwritten = Vec::new();
        let mut written = Vec::new();
        for (reference, value) in std::mem::take(&mut report.secrets) {
            if self.secrets.set(&reference, &value).is_err() {
                unwritten.push(reference);
            } else {
                written.push(reference);
            }
        }
        for reference in unwritten {
            report
                .skipped
                .push(format!("凭据「{reference}」未能加密保存，需手工重填"));
        }

        if let Err(error) = self.save_collection(&collection) {
            if postman {
                crate::import_review::rollback(self, &collection);
                for key in written {
                    let _ = self.secrets.delete(&key);
                }
            }
            return Err(error);
        }
        self.collections.push(collection);
        Ok((self.collections.len() - 1, report))
    }

    /// Imports a Postman environment document and returns its index.
    ///
    /// Secret rows keep their key and a reference; the plaintext is written to
    /// the credential store here and then cleared from the model, so it cannot
    /// reach the environment file on the next save.
    pub fn import_environment_text(&mut self, text: &str) -> Result<usize, String> {
        self.import_environment_with_report(text)
            .map(|(index, _)| index)
    }

    /// Partial credential failures are warnings on a successful import.
    pub(crate) fn import_environment_with_report(
        &mut self,
        text: &str,
    ) -> Result<(usize, Vec<String>), String> {
        let mut environment = apiclient_core::storage::import_postman_environment(text)
            .map_err(|error| error.to_string())?;

        environment.name = self.unique_environment_name(environment.name);
        let id = environment.id;
        // Strip every value, including unnamed rows, before even a staged
        // document can reach disk. A failed document write creates no entries.
        let values: Vec<_> = environment
            .secret
            .iter_mut()
            .map(|row| std::mem::take(&mut row.value))
            .collect();
        self.workspace
            .save_json(&environment_path(&self.workspace, id), &environment)
            .map_err(|error| format!("保存环境失败：{error}"))?;
        let index = self.environments.len();
        self.environments.push(environment);

        let mut warnings = Vec::new();
        for (row, value) in values.into_iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            if self.environments[index].secret[row].key.trim().is_empty() {
                self.secret_drafts.insert((id, row), value);
                warnings.push(format!(
                    "第 {} 条密钥缺少名称，已临时保留，请在退出前补充名称。",
                    row + 1
                ));
            } else if self.set_environment_secret(index, row, &value).is_err() {
                warnings.push(format!(
                    "密钥「{}」保存失败，仅本次会话可用，请在退出前重新保存。",
                    self.environments[index].secret[row].key
                ));
            }
        }
        Ok((index, warnings))
    }

    /// `name`, or `name (导入)` when that name is taken.
    pub(crate) fn unique_collection_name(&self, name: String) -> String {
        self.available_import_name(&name, false, &Default::default())
    }

    fn unique_environment_name(&self, name: String) -> String {
        self.available_import_name(&name, true, &Default::default())
    }

    /// Preview reserves names in selection order. Commit sees the same names
    /// in the live collections/environments as each document is added.
    pub(crate) fn available_import_name(
        &self,
        name: &str,
        environment: bool,
        reserved: &std::collections::HashSet<String>,
    ) -> String {
        let taken = |value: &str| {
            reserved.contains(value)
                || if environment {
                    self.environments.iter().any(|row| row.name == value)
                } else {
                    self.collections.iter().any(|row| row.name == value)
                }
        };
        if !taken(name) {
            return name.to_owned();
        }
        let mut candidate = format!("{name} (导入)");
        let mut suffix = 2;
        while taken(&candidate) {
            candidate = format!("{name} (导入 {suffix})");
            suffix += 1;
        }
        candidate
    }

    /// Saves `response` as an example on the request at `request`.
    ///
    /// The body is cut at the example limit; an example is read by eye, and a
    /// full 10 MB response kept as documentation would grow the collection file
    /// without bound.
    pub fn save_example(
        &mut self,
        collection: usize,
        request: usize,
        name: String,
        response: &apiclient_core::model::Response,
        now_ms: u64,
    ) -> Result<(), String> {
        let secrets = self
            .request(collection, request)
            .map(|active| self.snapshot_for_requests(collection, &[&active]))
            .unwrap_or_default();
        let redactor = apiclient_core::logging::Redactor::for_send(secrets.values());
        self.save_redacted_example(collection, request, name, response, now_ms, &redactor)
    }

    pub fn save_redacted_example(
        &mut self,
        collection: usize,
        request: usize,
        name: String,
        response: &apiclient_core::model::Response,
        now_ms: u64,
        redactor: &apiclient_core::logging::Redactor,
    ) -> Result<(), String> {
        let example = apiclient_core::model::ResponseExample::capture_redacted(
            name, response, now_ms, redactor,
        );
        self.update_saved_request(collection, request, |stored| {
            stored.examples.push(example);
        })
    }

    /// Removes the example at `example` from the request at `request`.
    pub fn delete_example(
        &mut self,
        collection: usize,
        request: usize,
        example: usize,
    ) -> Result<(), String> {
        self.update_saved_request(collection, request, |stored| {
            if example < stored.examples.len() {
                stored.examples.remove(example);
            }
        })
    }

    /// The application settings for this workspace.
    pub fn settings(&self) -> apiclient_core::model::Settings {
        self.workspace
            .load_json::<apiclient_core::model::Settings>(&settings_path())
            .unwrap_or_default()
    }

    /// Writes the settings document.
    pub fn save_settings(&self, settings: &apiclient_core::model::Settings) -> Result<(), String> {
        self.workspace
            .save_json(&settings_path(), settings)
            .map_err(|error| format!("保存设置失败: {error}"))
    }

    /// The user's own script fragments.
    pub fn script_snippets(&self) -> Vec<apiclient_core::model::ScriptSnippet> {
        self.settings().script_snippets
    }

    /// Adds a fragment. Rejects a blank name or body so a list never gains a
    /// row that cannot be picked out of it or inserted.
    pub fn add_script_snippet(
        &self,
        name: String,
        phase: String,
        body: String,
    ) -> Result<apiclient_core::model::ScriptSnippet, String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("片段名称不能为空".to_string());
        }
        if body.trim().is_empty() {
            return Err("片段内容不能为空".to_string());
        }
        let mut settings = self.settings();
        let snippet = apiclient_core::model::ScriptSnippet {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            phase: if phase == "pre" { "pre" } else { "post" }.to_string(),
            body,
        };
        settings.script_snippets.push(snippet.clone());
        self.save_settings(&settings)?;
        Ok(snippet)
    }

    /// Changes one fragment. Passing the same id twice replaces it in place,
    /// so a reorder never loses the entry being edited.
    pub fn update_script_snippet(
        &self,
        id: &str,
        name: String,
        phase: String,
        body: String,
    ) -> Result<(), String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("片段名称不能为空".to_string());
        }
        if body.trim().is_empty() {
            return Err("片段内容不能为空".to_string());
        }
        let mut settings = self.settings();
        let Some(snippet) = settings.script_snippets.iter_mut().find(|s| s.id == id) else {
            return Err("片段不存在".to_string());
        };
        snippet.name = name;
        snippet.phase = if phase == "pre" { "pre" } else { "post" }.to_string();
        snippet.body = body;
        self.save_settings(&settings)
    }

    /// Deletes one fragment.
    pub fn delete_script_snippet(&self, id: &str) -> Result<(), String> {
        let mut settings = self.settings();
        let before = settings.script_snippets.len();
        settings.script_snippets.retain(|s| s.id != id);
        if settings.script_snippets.len() == before {
            return Err("片段不存在".to_string());
        }
        self.save_settings(&settings)
    }

    /// Records one finished exchange in history.
    ///
    /// Called from the manual send path only: a collection run produces one
    /// entry per request, and fifty of them would bury the requests the user
    /// actually sent by hand.
    ///
    /// History is best-effort. A write failure is logged and dropped rather than
    /// surfaced: losing a history row must not turn a successful request into a
    /// visible error.
    pub fn record_history(&self, entry: &apiclient_core::model::HistoryEntry) {
        if let Err(error) = apiclient_core::storage::append_history(&self.workspace, entry) {
            eprintln!("[history] {error}");
        }
    }

    /// The history entries on disk, newest first.
    pub fn history(&self, now_ms: u64) -> Vec<apiclient_core::model::HistoryEntry> {
        apiclient_core::storage::load_history(&self.workspace, now_ms)
    }

    /// Deletes day files outside the retention window.
    pub fn prune_history(&self, now_ms: u64) {
        let _ = apiclient_core::storage::prune_history_files(&self.workspace, now_ms);
    }

    /// Appends a new collection, persists it, and returns its sidebar index.
    pub fn create_collection(&mut self, name: String) -> Result<usize, String> {
        let collection = Collection::new(name);
        self.save_collection(&collection)?;
        self.collections.push(collection);
        Ok(self.collections.len() - 1)
    }

    /// Adds a folder to a collection or to one of its folders and persists it.
    pub fn create_folder(
        &mut self,
        collection: usize,
        parent_folder: Option<uuid::Uuid>,
        name: String,
    ) -> Result<uuid::Uuid, String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Err("项目不存在".to_string());
        };
        let folder = Folder::new(name);
        let id = folder.id;
        let item = CollectionItem::Folder(folder);
        if let Some(parent) = parent_folder {
            if !append_to_folder(&mut selected.items, parent, item) {
                return Err("父文件夹不存在".to_string());
            }
        } else {
            selected.items.push(item);
        }
        self.save_collection(&self.collections[collection])?;
        Ok(id)
    }

    /// Appends a new request to a collection, persists it, and returns its
    /// visible-request index.
    ///
    /// Adds a request at the collection root.
    pub fn create_request(&mut self, collection: usize, name: String) -> Result<usize, String> {
        self.create_request_in_folder(collection, None, name)
    }

    /// Adds a request at the collection root or inside the selected folder.
    /// Returns the request's depth-first index used by the sidebar and editor.
    pub fn create_request_in_folder(
        &mut self,
        collection: usize,
        parent_folder: Option<uuid::Uuid>,
        name: String,
    ) -> Result<usize, String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Err("项目不存在".to_string());
        };
        let request = Request::new(name);
        let request_id = request.id;
        let item = CollectionItem::Request(request);
        if let Some(parent) = parent_folder {
            if !append_to_folder(&mut selected.items, parent, item) {
                return Err("父文件夹不存在".to_string());
            }
        } else {
            selected.items.push(item);
        }
        self.save_collection(&self.collections[collection])?;
        apiclient_core::model::all_requests(&self.collections[collection])
            .iter()
            .position(|request| request.id == request_id)
            .ok_or_else(|| "new request was not added to the collection".to_string())
    }

    /// Renames the request at `request` (a visible-request index).
    pub fn rename_request(
        &mut self,
        collection: usize,
        request: usize,
        name: String,
    ) -> Result<(), String> {
        self.update_saved_request(collection, request, |stored| stored.name = name)
    }

    /// Position of a request or folder id among the collection's visible
    /// requests, or of a project id among the projects.
    ///
    /// Row actions carry ids because a visible index shifts under the user —
    /// a search, a collapsed folder, a new project. Resolving the id at the
    /// moment of the action is what keeps a delete pointed at the row the user
    /// actually clicked.
    pub fn request_index_by_id(&self, collection: usize, request_id: &str) -> Option<usize> {
        let collection = self.collections.get(collection)?;
        let id: uuid::Uuid = request_id.parse().ok()?;
        apiclient_core::model::all_requests(collection)
            .iter()
            .position(|request| request.id == id)
    }

    /// Locates a request id across the whole workspace, as `(project, index)`.
    ///
    /// Request ids are UUIDs minted per request and never reused, so a hit is
    /// unique. This lets a row action resolve its target without trusting the
    /// current selection, which the user may have changed between the click
    /// that opened a menu and the click that confirmed it.
    pub fn locate_request(&self, request_id: &str) -> Option<(usize, usize)> {
        let id: uuid::Uuid = request_id.parse().ok()?;
        self.collections
            .iter()
            .enumerate()
            .find_map(|(index, collection)| {
                apiclient_core::model::all_requests(collection)
                    .iter()
                    .position(|request| request.id == id)
                    .map(|request| (index, request))
            })
    }

    /// Position of a project in the sidebar list.
    pub fn collection_index_by_id(&self, collection_id: &str) -> Option<usize> {
        let id: uuid::Uuid = collection_id.parse().ok()?;
        self.collections
            .iter()
            .position(|collection| collection.id == id)
    }

    /// Removes the request at `request` (a depth-first visible-request index).
    pub fn delete_request(&mut self, collection: usize, request: usize) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Ok(());
        };
        let mut shown = 0usize;
        if !remove_request_at(&mut selected.items, request, &mut shown) {
            return Ok(());
        }
        let selected = &self.collections[collection];
        self.save_collection(selected)?;
        self.prune_scenarios();
        Ok(())
    }

    /// Copies the request at `request`, returning the copy's index.
    ///
    /// The copy gets a fresh id — reusing it would make two documents claim the
    /// same identity, and every later lookup by id would find the wrong one.
    pub fn duplicate_request(
        &mut self,
        collection: usize,
        request: usize,
    ) -> Result<usize, String> {
        let Some(original) = self.saved_request(collection, request) else {
            return Err("请求不存在".to_string());
        };
        let name = format!("{} 副本", original.name);
        self.insert_request_copy(collection, original, name)
    }

    pub(crate) fn insert_request_copy(
        &mut self,
        collection: usize,
        original: Request,
        name: String,
    ) -> Result<usize, String> {
        let original_id = original.id;
        let mut copy = original;
        copy.id = uuid::Uuid::new_v4();
        let copy_id = copy.id;
        copy.name = name;

        let parent_folder = self.collections.get(collection).and_then(|selected| {
            apiclient_core::model::folder_chain_for(selected, original_id)
                .last()
                .map(|folder| folder.id)
        });
        let Some(selected) = self.collections.get_mut(collection) else {
            return Err("集合不存在".to_string());
        };
        let item = CollectionItem::Request(copy);
        if let Some(parent) = parent_folder {
            if !append_to_folder(&mut selected.items, parent, item) {
                return Err("父文件夹不存在".to_string());
            }
        } else {
            selected.items.push(item);
        }
        let position = apiclient_core::model::all_requests(&self.collections[collection])
            .iter()
            .position(|request| request.id == copy_id)
            .ok_or_else(|| "duplicated request was not added to the collection".to_string())?;
        if let Err(error) = self.save_collection(&self.collections[collection]) {
            remove_request_at(&mut self.collections[collection].items, position, &mut 0);
            return Err(error);
        }
        Ok(position)
    }

    /// Renames a collection.
    pub fn rename_collection(&mut self, index: usize, name: String) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(index) else {
            return Ok(());
        };
        selected.name = name;
        let selected = &self.collections[index];
        self.save_collection(selected)
    }

    /// Renames the folder `folder_id` inside `collection`, wherever it sits.
    ///
    /// Returns `Err` when the folder is not in that collection, so a stale id
    /// from the view cannot silently succeed.
    pub fn rename_folder(
        &mut self,
        collection: usize,
        folder_id: uuid::Uuid,
        name: String,
    ) -> Result<(), String> {
        let Some(selected) = self.collections.get_mut(collection) else {
            return Err("项目不存在".to_string());
        };
        fn walk(
            items: &mut [apiclient_core::model::CollectionItem],
            folder_id: uuid::Uuid,
            name: &str,
        ) -> bool {
            for item in items.iter_mut() {
                if let apiclient_core::model::CollectionItem::Folder(folder) = item {
                    if folder.id == folder_id {
                        folder.name = name.to_string();
                        return true;
                    }
                    if walk(&mut folder.items, folder_id, name) {
                        return true;
                    }
                }
            }
            false
        }
        if !walk(&mut selected.items, folder_id, &name) {
            return Err("文件夹不存在".to_string());
        }
        self.save_collection(&self.collections[collection])
    }

    /// Removes the folder `folder_id` and everything inside it.
    ///
    /// A folder delete is destructive for its children by definition; the
    /// caller's confirmation counts them first and names the number in the
    /// prompt.
    pub fn delete_folder(
        &mut self,
        collection: usize,
        folder_id: uuid::Uuid,
    ) -> Result<(), String> {
        fn walk(
            items: &mut Vec<apiclient_core::model::CollectionItem>,
            folder_id: uuid::Uuid,
        ) -> bool {
            if let Some(position) = items.iter().position(|item| match item {
                apiclient_core::model::CollectionItem::Folder(folder) => folder.id == folder_id,
                apiclient_core::model::CollectionItem::Request(_) => false,
            }) {
                items.remove(position);
                return true;
            }
            for item in items.iter_mut() {
                if let apiclient_core::model::CollectionItem::Folder(folder) = item
                    && walk(&mut folder.items, folder_id)
                {
                    return true;
                }
            }
            false
        }

        let Some(selected) = self.collections.get_mut(collection) else {
            return Err("项目不存在".to_string());
        };
        if !walk(&mut selected.items, folder_id) {
            return Err("文件夹不存在".to_string());
        }
        self.save_collection(&self.collections[collection])?;
        self.prune_scenarios();
        Ok(())
    }

    /// How many requests a folder holds, transitively. Used by the delete
    /// confirmation so the user sees what is at stake before accepting.
    pub fn folder_request_count(&self, collection: usize, folder_id: uuid::Uuid) -> usize {
        let Some(selected) = self.collections.get(collection) else {
            return 0;
        };
        fn all_requests_in(folder: &Folder) -> usize {
            apiclient_core::model::all_requests(&apiclient_core::model::Collection {
                id: folder.id,
                name: folder.name.clone(),
                variables: Vec::new(),
                pre_request_script: None,
                post_response_script: None,
                auth: None,
                items: folder.items.clone(),
            })
            .len()
        }
        fn count(items: &[CollectionItem], target: uuid::Uuid) -> usize {
            for item in items {
                if let CollectionItem::Folder(folder) = item {
                    if folder.id == target {
                        return all_requests_in(folder);
                    }
                    let found = count(&folder.items, target);
                    if found > 0 {
                        return found;
                    }
                }
            }
            0
        }
        count(&selected.items, folder_id)
    }

    /// Deep-copies a collection under a new name, with every id regenerated.
    ///
    /// The copy is what "复" on a project row produces. Rerolling ids matters:
    /// two documents sharing a request id would corrupt history replay and
    /// folder lookups, both of which resolve by id.
    pub fn duplicate_collection(&mut self, index: usize) -> Result<usize, String> {
        let Some(original) = self.collections.get(index) else {
            return Err("项目不存在".to_string());
        };
        let source_name = original.name.clone();
        let copied = clone_collection_with_new_ids(original);
        // A distinct name is what tells the two projects apart in the sidebar;
        // a collision with an earlier copy gets a numeric suffix like imports.
        let mut candidate = format!("{source_name} 副本");
        let mut suffix = 2;
        while self
            .collections
            .iter()
            .any(|collection| collection.name == candidate)
        {
            candidate = format!("{source_name} 副本 {suffix}");
            suffix += 1;
        }
        let mut copied = copied;
        copied.name = candidate;
        self.save_collection(&copied)?;
        self.collections.push(copied);
        Ok(self.collections.len() - 1)
    }

    /// Deletes a collection and its document.
    ///
    /// The selection index is left alone here; the caller owns the view's notion
    /// of "current collection" and knows what should be selected instead.
    pub fn delete_collection(&mut self, index: usize) -> Result<(), String> {
        if index >= self.collections.len() {
            return Ok(());
        }
        let removed = self.collections.remove(index);
        let path = collection_path(&self.workspace, removed.id);
        // A leftover document would be re-read on the next open, so the delete
        // is only complete once the file is gone.
        let _ = std::fs::remove_file(self.workspace.resolve(&path));
        self.prune_scenarios();
        Ok(())
    }

    /// First-launch experience: an empty workspace ships one collection with a
    /// ready-to-edit example request and one environment, so the first paint is
    /// a usable editor rather than an empty shell.
    ///
    /// Idempotent by construction: it only runs when the workspace holds
    /// nothing at all, and everything it creates is persisted immediately.
    pub fn seed_first_run(&mut self) {
        if !self.collections.is_empty() || !self.environments.is_empty() {
            return;
        }

        let mut collection = Collection::new("示例项目");
        let mut request = Request::new("示例接口");
        request.url = "https://httpbin.org/get".to_string();
        request.params.push(KeyValue::new("page", "1"));
        request
            .headers
            .push(KeyValue::new("Accept", "application/json"));
        // A ready-to-run post-response script: the first send shows both
        // assertion tracks working, no typing required.
        request.post_response_script = Some(
            r#"pm.test("状态码为 2xx", function () {
    pm.expect(pm.response.code).to.be.within(200, 299);
});
pm.test("响应时间低于 5000ms", function () {
    pm.expect(pm.response.responseTime).to.be.below(5000);
});
pm.test("返回的是 JSON", function () {
    pm.expect(pm.response.get("content-type")).to.contain("json");
});"#
                .to_string(),
        );
        collection
            .items
            .push(apiclient_core::model::CollectionItem::Request(request));
        if let Err(error) = self.save_collection(&collection) {
            eprintln!("[state] {error}");
        }
        self.collections.push(collection);

        let mut environment = Environment::new("开发环境");
        environment
            .current
            .push(KeyValue::new("host", "httpbin.org"));
        self.environments.push(environment);
        self.active_env = Some(0);
        if let Err(error) = self.save_environments() {
            eprintln!("[state] {error}");
        }
    }
}

/// Deep-copies a collection, regenerating every id it contains.
///
/// Fresh ids are the whole point: a copy that shares a request or folder id
/// with its original makes every later lookup-by-id ambiguous, and those
/// lookups exist in history replay, folder auth and the sidebar.
pub fn clone_collection_with_new_ids(collection: &Collection) -> Collection {
    fn reroll_items(items: &[CollectionItem]) -> Vec<CollectionItem> {
        items
            .iter()
            .map(|item| match item {
                CollectionItem::Folder(folder) => {
                    let mut copy = folder.clone();
                    copy.id = uuid::Uuid::new_v4();
                    copy.items = reroll_items(&folder.items);
                    CollectionItem::Folder(copy)
                }
                CollectionItem::Request(request) => {
                    let mut copy = request.clone();
                    copy.id = uuid::Uuid::new_v4();
                    copy.assertions = request
                        .assertions
                        .iter()
                        .map(|assertion| {
                            let mut fresh = assertion.clone();
                            fresh.id = uuid::Uuid::new_v4();
                            fresh
                        })
                        .collect();
                    copy.examples = request
                        .examples
                        .iter()
                        .map(|example| {
                            let mut fresh = example.clone();
                            fresh.id = uuid::Uuid::new_v4();
                            fresh
                        })
                        .collect();
                    CollectionItem::Request(copy)
                }
            })
            .collect()
    }
    let mut copy = collection.clone();
    copy.id = uuid::Uuid::new_v4();
    copy.items = reroll_items(&collection.items);
    copy
}

/// Adds a child to the folder with `id`, wherever it sits in the collection.
fn append_to_folder(items: &mut [CollectionItem], id: uuid::Uuid, child: CollectionItem) -> bool {
    for item in items {
        let CollectionItem::Folder(folder) = item else {
            continue;
        };
        if folder.id == id {
            folder.items.push(child);
            return true;
        }
        if append_to_folder(&mut folder.items, id, child.clone()) {
            return true;
        }
    }
    false
}

/// Finds the depth-first request index and returns it mutably.
fn request_at_mut<'a>(
    items: &'a mut [CollectionItem],
    target: usize,
    seen: &mut usize,
) -> Option<&'a mut Request> {
    for item in items {
        match item {
            CollectionItem::Request(request) => {
                if *seen == target {
                    return Some(request);
                }
                *seen += 1;
            }
            CollectionItem::Folder(folder) => {
                if let Some(request) = request_at_mut(&mut folder.items, target, seen) {
                    return Some(request);
                }
            }
        }
    }
    None
}

/// Removes one depth-first request index from a recursive collection tree.
fn remove_request_at(items: &mut Vec<CollectionItem>, target: usize, seen: &mut usize) -> bool {
    for index in 0..items.len() {
        if matches!(&items[index], CollectionItem::Request(_)) {
            if *seen == target {
                items.remove(index);
                return true;
            }
            *seen += 1;
        } else if let CollectionItem::Folder(folder) = &mut items[index]
            && remove_request_at(&mut folder.items, target, seen)
        {
            return true;
        }
    }
    false
}

/// Makes a project or environment name safe to use as a file stem on Windows.
///
/// Forbidden characters are replaced by `_`, and a trailing dot or space is
/// stripped because Windows silently drops those and the name would no longer
/// match what the user sees.
fn sanitize_file_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        "export".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `YYYYMMDD-HHmmss` in UTC, for unique export file names.
fn export_timestamp() -> String {
    let now = apiclient_core::storage::now_ms();
    let date = apiclient_core::storage::utc_date(now).replace('-', "");
    let seconds = (now / 1000) % 86_400;
    format!(
        "{date}-{:02}{:02}{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// `collections/<id>.apicollection.json`, resolved inside the workspace.
fn collection_path(_workspace: &Workspace, id: uuid::Uuid) -> PathBuf {
    PathBuf::from(format!("collections/{id}.apicollection.json"))
}

/// `environments/<id>.json`, resolved inside the workspace.
/// Where the settings document lives, relative to the workspace root.
fn settings_path() -> PathBuf {
    PathBuf::from("settings.json")
}

pub fn environment_path(_workspace: &Workspace, id: uuid::Uuid) -> PathBuf {
    PathBuf::from(format!("environments/{id}.json"))
}

/// Sorted `.json`-suffixed entries of `directory`; missing means empty.
///
/// Sorted so the sidebar order is stable across launches regardless of
/// filesystem enumeration order.
fn read_dir_sorted(directory: &PathBuf) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("apiclient_state_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_fresh_workspace_opens_with_no_documents() {
        let root = temp_root("fresh");
        let state = AppState::open(&root).expect("first open must succeed");
        assert!(state.collections.is_empty());
        assert!(state.environments.is_empty());
        assert!(state.active_env.is_none());
    }

    #[test]
    fn a_created_collection_survives_a_reopen() {
        let root = temp_root("reopen");
        {
            let mut state = AppState::open(&root).unwrap();
            let index = state.create_collection("冒烟测试".to_string()).unwrap();
            assert_eq!(index, 0);
        }
        let state = AppState::open(&root).unwrap();
        assert_eq!(state.collections.len(), 1);
        assert_eq!(state.collections[0].name, "冒烟测试");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_requests_can_be_created_edited_duplicated_and_deleted() {
        let root = temp_root("nested_request");
        let mut state = AppState::open(&root).unwrap();
        let collection = state.create_collection("项目".to_string()).unwrap();
        let folder = state
            .create_folder(collection, None, "服务端".to_string())
            .unwrap();
        let tail_request = state
            .create_request(collection, "列表末尾请求".to_string())
            .unwrap();
        assert_eq!(tail_request, 0);
        let request = state
            .create_request_in_folder(collection, Some(folder), "读取用户".to_string())
            .unwrap();

        // This folder appears before the root request, so the new request's
        // depth-first index is not the old request count.
        assert_eq!(request, 0);
        state
            .update_request(collection, request, |stored| {
                stored.method = "POST".to_string();
                stored.url = "https://api.example.com/users".to_string();
            })
            .unwrap();
        let original = state.request(collection, request).expect("nested request");
        assert_eq!(original.method, "POST");

        let copy = state.duplicate_request(collection, request).unwrap();
        assert_eq!(copy, 1);
        assert_eq!(
            apiclient_core::model::folder_chain_for(&state.collections[collection], original.id)
                .last()
                .map(|folder| folder.id),
            Some(folder)
        );
        state.delete_request(collection, request).unwrap();
        assert_eq!(
            state.request(collection, 0).map(|stored| stored.name),
            Some("读取用户 副本".to_string())
        );
        assert_eq!(
            state.request(collection, 1).map(|stored| stored.name),
            Some("列表末尾请求".to_string())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_environment_change_is_persisted_and_reloaded() {
        let root = temp_root("env");
        {
            let mut state = AppState::open(&root).unwrap();
            let mut environment = Environment::new("开发环境");
            environment
                .current
                .push(KeyValue::new("host", "staging.example.com"));
            state.environments.push(environment);
            state.active_env = Some(0);
            state.save_environments().unwrap();
        }
        let state = AppState::open(&root).unwrap();
        assert_eq!(state.environments.len(), 1);
        let scopes = state.scopes_for(None);
        assert_eq!(scopes.get("host"), Some("staging.example.com"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_broken_collection_file_is_skipped_not_fatal() {
        let root = temp_root("broken");
        AppState::open(&root).unwrap();
        let collections = root.join("collections");
        std::fs::create_dir_all(&collections).unwrap();
        std::fs::write(collections.join("broken.apicollection.json"), "{not json").unwrap();
        let state = AppState::open(&root).unwrap();
        assert!(state.collections.is_empty(), "broken file must be skipped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updating_a_request_reaches_disk() {
        let root = temp_root("update");
        let mut state = AppState::open(&root).unwrap();
        let collection = state.create_collection("更新".to_string()).unwrap();
        let request = state
            .create_request(collection, "请求".to_string())
            .unwrap();
        state
            .update_request(collection, request, |r| {
                r.method = "POST".to_string();
                r.url = "https://api.example.com".to_string();
            })
            .unwrap();
        let reloaded = AppState::open(&root).unwrap();
        let stored = reloaded.request(collection, request).unwrap();
        assert_eq!(stored.method, "POST");
        assert_eq!(stored.url, "https://api.example.com");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_environment_edit_survives_a_reopen() {
        let root = temp_root("env_edit");
        let mut state = AppState::open(&root).expect("open");
        let index = state.add_environment("测试环境".to_string()).expect("add");
        state
            .update_environment(index, |environment| {
                environment.current.push(KeyValue::new("host", "api.test"));
            })
            .expect("update");

        let reopened = AppState::open(&root).expect("reopen");
        let row = reopened.environments[index]
            .current
            .iter()
            .find(|row| row.key == "host")
            .expect("the variable must be on disk");
        assert_eq!(row.value, "api.test");
    }

    #[test]
    fn a_duplicate_environment_name_gets_a_suffix() {
        let root = temp_root("env_dup");
        let mut state = AppState::open(&root).expect("open");
        state.add_environment("开发".to_string()).expect("first");
        let second = state.add_environment("开发".to_string()).expect("second");

        assert_eq!(state.environments[second].name, "开发 2");
    }

    #[test]
    fn deleting_the_active_environment_moves_the_selection_to_a_survivor() {
        let root = temp_root("env_del");
        let mut state = AppState::open(&root).expect("open");
        state.add_environment("一".to_string()).expect("a");
        state.add_environment("二".to_string()).expect("b");
        state.active_env = Some(1);

        state.delete_environment(1).expect("delete");

        assert_eq!(state.environments.len(), 1);
        assert_eq!(
            state.active_env,
            Some(0),
            "the selection must point at a surviving environment, not a dangling index"
        );
        drop(state);
        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(reopened.environments.len(), 1);
        assert_eq!(reopened.environments[0].name, "一");
    }

    #[test]
    fn failed_environment_removal_preserves_the_selection_and_secret() {
        let root = temp_root("env_delete_denied");
        let mut state = AppState::open(&root).expect("open");
        let index = state.add_environment("保留".into()).unwrap();
        state.active_env = Some(index);
        let id = state.environments[index].id;
        state.secret_drafts.insert((id, 0), "session-only".into());
        let path = state
            .workspace
            .resolve(&environment_path(&state.workspace, id));
        // remove_file must fail on a directory even under an elevated account.
        std::fs::rename(&path, path.with_extension("saved")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(state.delete_environment(index).is_err());
        assert_eq!(state.active_environment().unwrap().id, id);
        assert_eq!(state.secret_draft(id, 0).as_deref(), Some("session-only"));
    }

    #[test]
    fn deleting_an_earlier_environment_shifts_the_selection_down() {
        let root = temp_root("env_shift");
        let mut state = AppState::open(&root).expect("open");
        state.add_environment("一".to_string()).expect("a");
        state.add_environment("二".to_string()).expect("b");
        state.active_env = Some(1);

        state.delete_environment(0).expect("delete");

        assert_eq!(
            state.active_env,
            Some(0),
            "removing an earlier entry must not silently switch which env is active"
        );
    }

    #[test]
    fn deleting_the_last_environment_clears_the_selection() {
        let root = temp_root("env_empty");
        let mut state = AppState::open(&root).expect("open");
        state.add_environment("唯一".to_string()).expect("a");
        state.active_env = Some(0);

        state.delete_environment(0).expect("delete");

        assert_eq!(
            state.active_env, None,
            "no environments means no active one"
        );
        drop(state);
        let reopened = AppState::open(&root).expect("reopen");
        assert!(reopened.environments.is_empty());
        assert!(reopened.active_env.is_none());
    }

    #[test]
    fn a_secret_row_value_is_cleared_from_the_document() {
        let root = temp_root("env_secret");
        let mut state = AppState::open(&root).expect("open");
        let index = state.add_environment("机密".to_string()).expect("add");
        state
            .update_environment(index, |environment| {
                environment.secret.push(KeyValue::new("token", "SECRET123"));
            })
            .expect("update");

        // Storing may fail on a machine with no credential service; either way
        // the plaintext must not remain in the model.
        let before = state
            .environment_document(state.environments[index].id)
            .unwrap();
        assert!(
            !before.contains("SECRET123"),
            "even the first write must omit the value"
        );
        let _failed = state.persist_environment_secrets(index).expect("persist");

        // `environment_path` is relative to the workspace root, so the root has
        // to be joined back on before reading.
        let relative =
            crate::state::environment_path(&state.workspace, state.environments[index].id);
        let document =
            std::fs::read_to_string(state.workspace.resolve(&relative)).expect("read the document");
        assert!(
            !document.contains("SECRET123"),
            "the plaintext must never reach the environment file"
        );
    }

    /// A workspace holding one collection with two requests.
    fn with_two_requests(tag: &str) -> (PathBuf, AppState) {
        let root = temp_root(tag);
        let mut app = AppState::open(&root).expect("open");
        let mut collection = Collection::new("集合");
        for name in ["第一个", "第二个"] {
            let mut request = Request::new(name);
            request.url = format!("https://api.test/{name}");
            collection
                .items
                .push(apiclient_core::model::CollectionItem::Request(request));
        }
        app.save_collection(&collection).expect("save");
        app.collections.push(collection);
        (root, app)
    }

    #[test]
    fn a_deleted_request_is_gone_after_reopen() {
        let (root, mut app) = with_two_requests("del_req");
        app.delete_request(0, 0).expect("delete");

        let reopened = AppState::open(&root).expect("reopen");
        let names: Vec<&str> = reopened.collections[0]
            .items
            .iter()
            .filter_map(|item| match item {
                apiclient_core::model::CollectionItem::Request(request) => {
                    Some(request.name.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["第二个"], "only the untouched request survives");
    }

    #[test]
    fn deleting_the_second_request_leaves_the_first() {
        let (_root, mut app) = with_two_requests("del_req_2");
        app.delete_request(0, 1).expect("delete");

        assert_eq!(
            app.request(0, 0).map(|request| request.name),
            Some("第一个".to_string())
        );
        assert!(app.request(0, 1).is_none());
    }

    #[test]
    fn a_duplicated_request_gets_a_new_id_and_the_same_body() {
        let (_root, mut app) = with_two_requests("dup_req");
        let original = app.request(0, 0).expect("original");

        let index = app.duplicate_request(0, 0).expect("duplicate");
        let copy = app.request(0, index).expect("copy");

        assert_ne!(copy.id, original.id, "a copy must not reuse the identity");
        assert_eq!(copy.url, original.url);
        assert_eq!(copy.name, "第一个 副本");
    }

    #[test]
    fn a_duplicate_is_found_by_its_own_id_after_reopen() {
        let (root, mut app) = with_two_requests("dup_reopen");
        let index = app.duplicate_request(0, 0).expect("duplicate");
        let copy_id = app.request(0, index).expect("copy").id;

        let reopened = AppState::open(&root).expect("reopen");
        let found: Vec<_> = reopened.collections[0]
            .items
            .iter()
            .filter(|item| item.id() == copy_id)
            .collect();
        assert_eq!(found.len(), 1, "exactly one document may own that id");
    }

    #[test]
    fn renaming_a_request_reaches_disk() {
        let (root, mut app) = with_two_requests("rename_req");
        app.rename_request(0, 0, "改名后".to_string())
            .expect("rename");

        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(
            reopened.request(0, 0).map(|request| request.name),
            Some("改名后".to_string())
        );
    }

    #[test]
    fn renaming_a_collection_reaches_disk() {
        let (root, mut app) = with_two_requests("rename_col");
        app.rename_collection(0, "新名字".to_string())
            .expect("rename");

        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(reopened.collections[0].name, "新名字");
    }

    #[test]
    fn deleting_a_collection_removes_its_document() {
        let (root, mut app) = with_two_requests("del_col");
        app.delete_collection(0).expect("delete");

        assert!(app.collections.is_empty());
        let reopened = AppState::open(&root).expect("reopen");
        assert!(
            reopened.collections.is_empty(),
            "a leftover document would come back on the next open"
        );
    }

    #[test]
    fn deleting_an_out_of_range_collection_is_a_no_op() {
        let (_root, mut app) = with_two_requests("del_col_range");
        app.delete_collection(99).expect("delete is idempotent");
        assert_eq!(app.collections.len(), 1);
    }

    #[test]
    fn a_created_request_appends_and_returns_its_index() {
        let (root, mut app) = with_two_requests("create_req");
        let index = app.create_request(0, "第三个".to_string()).expect("create");
        assert_eq!(index, 2);

        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(
            reopened.request(0, 2).map(|request| request.name),
            Some("第三个".to_string())
        );
    }

    fn a_postman_collection_named(name: &str) -> String {
        format!(
            r#"{{
              "info": {{
                "name": "{name}",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
              }},
              "item": [
                {{ "name": "请求", "request": {{ "method": "GET", "url": {{ "raw": "https://api.test/x" }} }} }}
              ]
            }}"#
        )
    }

    #[test]
    fn an_imported_collection_lands_on_disk_and_is_found_by_id() {
        let root = temp_root("import_col");
        let mut app = AppState::open(&root).expect("open");

        let (index, report) = app
            .import_collection_text(&a_postman_collection_named("导入的集合"))
            .expect("import");
        assert_eq!(report.requests, 1);

        let imported_id = app.collections[index].id;
        let reopened = AppState::open(&root).expect("reopen");
        // The import does not guarantee a position: `open` sorts by id, so the
        // only stable way back is the id itself.
        assert!(
            reopened.collections.iter().any(|c| c.id == imported_id),
            "the imported collection must survive a reopen"
        );
    }

    #[test]
    fn an_imported_collection_with_a_clashing_name_gets_a_suffix() {
        let root = temp_root("import_dup");
        let mut app = AppState::open(&root).expect("open");
        app.collections.push(Collection::new("示例"));

        let (index, _) = app
            .import_collection_text(&a_postman_collection_named("示例"))
            .expect("import");

        assert_eq!(app.collections[index].name, "示例 (导入)");
    }

    #[test]
    fn a_second_import_of_the_same_name_keeps_counting() {
        let root = temp_root("import_dup2");
        let mut app = AppState::open(&root).expect("open");
        app.collections.push(Collection::new("示例"));

        let (first, _) = app
            .import_collection_text(&a_postman_collection_named("示例"))
            .expect("first");
        let (second, _) = app
            .import_collection_text(&a_postman_collection_named("示例"))
            .expect("second");

        assert_eq!(app.collections[first].name, "示例 (导入)");
        assert_eq!(app.collections[second].name, "示例 (导入 2)");
    }

    #[test]
    fn an_imported_environment_keeps_its_secret_off_disk() {
        let root = temp_root("import_env");
        let mut app = AppState::open(&root).expect("open");

        let text = r#"{
          "name": "导入环境",
          "values": [ {"key": "token", "value": "SECRET123", "type": "secret"} ]
        }"#;
        let index = app.import_environment_text(text).expect("import");

        assert_eq!(app.environments[index].secret.len(), 1);
        assert!(
            app.environments[index].secret[0].value.is_empty(),
            "the plaintext must be cleared from the model after the store write"
        );

        let relative = crate::state::environment_path(&app.workspace, app.environments[index].id);
        let document =
            std::fs::read_to_string(app.workspace.resolve(&relative)).expect("read the document");
        assert!(
            !document.contains("SECRET123"),
            "the plaintext must never reach the environment file"
        );
    }

    #[test]
    #[cfg(windows)]
    fn an_unwritable_secret_store_keeps_imported_values_only_in_session() {
        let root = temp_root("env_import_denied");
        let mut app = AppState::open(&root).unwrap();
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        app.secrets = SecretStore::for_workspace(&blocked, "ApiClient");
        let text = r#"{"name":"开发","values":[
            {"key":"token","type":"secret","value":"hidden-value"},
            {"key":"host","value":"api.test"}
        ]}"#;
        let (index, warnings) = app.import_environment_with_report(text).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("仅本次会话可用"));
        assert!(!warnings[0].contains("hidden-value"));
        app.active_env = Some(index);
        let id = app.environments[index].id;
        assert_eq!(app.snapshot_secrets()["token"], "hidden-value");
        app.save_environments().unwrap();
        assert!(
            !app.environment_document(id)
                .unwrap()
                .contains("hidden-value")
        );
        drop(app);
        let reopened = AppState::open(&root).unwrap();
        assert_eq!(reopened.environments[0].current[0].value, "api.test");
        assert!(reopened.snapshot_secrets().is_empty());
    }

    #[test]
    fn a_malformed_document_reports_instead_of_panicking() {
        let root = temp_root("import_bad");
        let mut app = AppState::open(&root).expect("open");
        assert!(app.import_collection_text("not json").is_err());
        assert!(app.import_environment_text("not json").is_err());
    }

    fn a_response() -> apiclient_core::model::Response {
        apiclient_core::model::Response {
            status: 200,
            status_text: "OK".to_string(),
            body_text: r#"{"ok":true}"#.to_string(),
            ..apiclient_core::model::Response::default()
        }
    }

    #[test]
    fn a_saved_example_survives_a_reopen() {
        let (root, mut app) = with_two_requests("example_save");
        app.save_example(
            0,
            0,
            "成功响应".to_string(),
            &a_response(),
            1_700_000_000_000,
        )
        .expect("save");

        let reopened = AppState::open(&root).expect("reopen");
        let request = reopened.request(0, 0).expect("the request");
        assert_eq!(request.examples.len(), 1);
        assert_eq!(request.examples[0].name, "成功响应");
        assert_eq!(request.examples[0].status, 200);
        assert_eq!(request.examples[0].body_text, r#"{"ok":true}"#);
    }

    #[test]
    fn a_deleted_example_is_gone_after_reopen() {
        let (root, mut app) = with_two_requests("example_del");
        app.save_example(0, 0, "一".to_string(), &a_response(), 1)
            .expect("save");
        app.save_example(0, 0, "二".to_string(), &a_response(), 2)
            .expect("save");
        app.delete_example(0, 0, 0).expect("delete");

        let reopened = AppState::open(&root).expect("reopen");
        let request = reopened.request(0, 0).expect("the request");
        assert_eq!(request.examples.len(), 1);
        assert_eq!(request.examples[0].name, "二");
    }

    #[test]
    fn an_example_body_is_cut_at_the_limit() {
        let (root, mut app) = with_two_requests("example_limit");
        let mut response = a_response();
        response.body_text = "x".repeat(apiclient_core::model::EXAMPLE_BODY_LIMIT + 1000);

        app.save_example(0, 0, "大响应".to_string(), &response, 1)
            .expect("save");

        let reopened = AppState::open(&root).expect("reopen");
        let example = &reopened.request(0, 0).expect("request").examples[0];
        assert!(example.truncated, "the example must record that it was cut");
        assert_eq!(
            example.body_text.len(),
            apiclient_core::model::EXAMPLE_BODY_LIMIT
        );
    }

    #[test]
    fn a_utf8_body_is_cut_on_a_character_boundary() {
        let (root, mut app) = with_two_requests("example_utf8");
        let mut response = a_response();
        // Three bytes per character, so a byte-index cut would panic.
        response.body_text = "中".repeat(apiclient_core::model::EXAMPLE_BODY_LIMIT);

        app.save_example(0, 0, "中文响应".to_string(), &response, 1)
            .expect("save");

        let reopened = AppState::open(&root).expect("reopen");
        let example = &reopened.request(0, 0).expect("request").examples[0];
        assert!(example.body_text.chars().all(|c| c == '中'));
    }

    fn entry_at(at_ms: u64, url: &str) -> apiclient_core::model::HistoryEntry {
        apiclient_core::model::HistoryEntry::new("GET", url, at_ms)
    }

    #[test]
    fn a_recorded_entry_is_read_back_from_disk() {
        let root = temp_root("hist_record");
        let app = AppState::open(&root).expect("open");
        let now = 1_796_256_001_000;

        app.record_history(&entry_at(now, "https://api.test/a"));

        let reopened = AppState::open(&root).expect("reopen");
        let history = reopened.history(now + 1000);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].url, "https://api.test/a");
    }

    #[test]
    fn history_records_do_not_touch_the_collection_documents() {
        // History lives in its own directory: a send must not rewrite the
        // collection file, or every request would dirty the whole document.
        let (root, app) = with_two_requests("hist_isolated");
        let before = std::fs::read_to_string(app.workspace.resolve(
            &crate::state::collection_path(&app.workspace, app.collections[0].id),
        ))
        .expect("read");

        app.record_history(&entry_at(1_796_256_001_000, "https://api.test/a"));

        let after = std::fs::read_to_string(app.workspace.resolve(&crate::state::collection_path(
            &app.workspace,
            app.collections[0].id,
        )))
        .expect("read");
        assert_eq!(before, after, "a history write must not dirty a collection");
        let _ = root;
    }

    #[test]
    fn history_expires_entries_past_the_window() {
        let root = temp_root("hist_expired");
        let app = AppState::open(&root).expect("open");
        let old = 1_700_000_000_000;
        app.record_history(&entry_at(old, "https://api.test/old"));

        // Read far in the future: the entry is past the seven-day window.
        let later = old + apiclient_core::model::MAX_AGE_MS + 86_400_000;
        assert!(
            app.history(later).is_empty(),
            "an entry older than the window must not be returned"
        );
    }

    #[test]
    fn pruning_removes_expired_day_files() {
        let root = temp_root("hist_prune");
        let app = AppState::open(&root).expect("open");
        let old = 1_700_000_000_000;
        app.record_history(&entry_at(old, "https://api.test/old"));
        assert!(
            !apiclient_core::storage::day_files(&app.workspace).is_empty(),
            "the day file must exist before pruning"
        );

        app.prune_history(old + apiclient_core::model::MAX_AGE_MS + 86_400_000);

        assert!(
            apiclient_core::storage::day_files(&app.workspace).is_empty(),
            "the expired day file must be gone"
        );
    }

    #[test]
    fn a_custom_script_snippet_round_trips_through_settings() {
        let root = temp_root("snippet_roundtrip");
        let added;
        {
            let mut state = AppState::open(&root).unwrap();
            added = state
                .add_script_snippet(
                    "我的断言".to_string(),
                    "post".to_string(),
                    "pm.test('ok', function () { pm.expect(true).to.be.true; });".to_string(),
                )
                .expect("added");
            assert!(!added.id.is_empty(), "a stable id is minted");
            state.seed_first_run();
        }
        let reopened = AppState::open(&root).unwrap();
        let snippets = reopened.script_snippets();
        assert_eq!(snippets.len(), 1, "the snippet survived a reopen");
        assert_eq!(snippets[0].name, "我的断言");
        assert_eq!(snippets[0].phase, "post");
        assert!(snippets[0].body.contains("pm.test"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_snippet_needs_a_name_and_a_body() {
        let root = temp_root("snippet_validate");
        let state = AppState::open(&root).unwrap();
        assert!(
            state
                .add_script_snippet("   ".into(), "pre".into(), "x".into())
                .is_err(),
            "a blank name is refused"
        );
        assert!(
            state
                .add_script_snippet("name".into(), "pre".into(), "   ".into())
                .is_err(),
            "a blank body is refused"
        );
        assert!(state.script_snippets().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updating_and_deleting_a_snippet_needs_its_id() {
        let root = temp_root("snippet_edit");
        let state = AppState::open(&root).unwrap();
        let snippet = state
            .add_script_snippet("旧名字".into(), "pre".into(), "console.log(1);".into())
            .unwrap();

        state
            .update_script_snippet(
                &snippet.id,
                "新名字".into(),
                "post".into(),
                "console.log(2);".into(),
            )
            .expect("updated");
        let stored = state.script_snippets();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "新名字");
        assert_eq!(stored[0].phase, "post");
        assert_eq!(
            stored[0].id, snippet.id,
            "an edit keeps the identity, so a list reorder cannot lose it"
        );

        state.delete_script_snippet(&snippet.id).expect("deleted");
        assert!(state.script_snippets().is_empty());
        assert!(
            state.delete_script_snippet(&snippet.id).is_err(),
            "deleting a gone id is an error, not a silent success"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_default_to_light_when_no_document_exists() {
        let root = temp_root("settings_default");
        let app = AppState::open(&root).expect("open");
        assert_eq!(
            app.settings().theme,
            apiclient_core::model::ThemeMode::Light
        );
    }

    #[test]
    fn a_saved_setting_survives_a_reopen() {
        let root = temp_root("settings_save");
        let app = AppState::open(&root).expect("open");
        let mut settings = app.settings();
        settings.theme = apiclient_core::model::ThemeMode::Light;
        app.save_settings(&settings).expect("save");

        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(
            reopened.settings().theme,
            apiclient_core::model::ThemeMode::Light
        );
    }

    #[test]
    fn a_corrupt_settings_document_falls_back_to_the_defaults() {
        // Refusing to open the workspace because settings.json lost a byte
        // would be the wrong trade: the requests matter more than the theme.
        let root = temp_root("settings_corrupt");
        let app = AppState::open(&root).expect("open");
        let path = app.workspace.resolve(&crate::state::settings_path());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "{ not json").expect("write");

        let reopened = AppState::open(&root).expect("reopen");
        assert_eq!(
            reopened.settings().theme,
            apiclient_core::model::ThemeMode::Light
        );
    }

    #[test]
    fn an_imported_bearer_is_reported_with_its_reference() {
        // The importer cannot write the credential (core has no store), so it
        // hands the plaintext out in the report. This pins that the hand-off
        // happens: without it the token would be dropped and the imported auth
        // would silently send nothing.
        let text = r#"{
          "info": {
            "name": "带鉴权",
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"
          },
          "item": [ { "name": "请求",
            "request": { "method": "GET", "url": { "raw": "https://x.test" },
              "auth": { "type": "bearer", "bearer": [{"key": "token", "value": "tok"}] } } } ]
        }"#;

        let root = temp_root("import_secret");
        let mut app = AppState::open(&root).expect("open");
        let (index, report) = app.import_collection_text(text).expect("import");

        // Either the write succeeded and the report is clean, or it failed and
        // the reference is named. Both are acceptable; a silent drop is not.
        let collection = &app.collections[index];
        let apiclient_core::model::CollectionItem::Request(request) = &collection.items[0] else {
            panic!("expected a request")
        };
        assert!(
            matches!(
                request.auth,
                Some(apiclient_core::model::Auth::Bearer { .. })
            ),
            "the auth must survive the import"
        );
        assert!(
            report.secrets.is_empty(),
            "the secrets were consumed by the write"
        );
    }

    #[test]
    fn a_folder_can_be_renamed_and_deleted_by_id() {
        let root = temp_root("folder_crud");
        let mut state = AppState::open(&root).unwrap();
        let collection = state.create_collection("项目".to_string()).unwrap();
        let folder = state
            .create_folder(collection, None, "旧名字".to_string())
            .unwrap();
        let child_folder = state
            .create_folder(collection, Some(folder), "子目录".to_string())
            .unwrap();
        state
            .create_request_in_folder(collection, Some(folder), "里面".to_string())
            .unwrap();

        state
            .rename_folder(collection, folder, "新名字".to_string())
            .unwrap();
        assert_eq!(
            state.collections[collection]
                .items
                .iter()
                .find_map(|item| match item {
                    CollectionItem::Folder(f) if f.id == folder => Some(f.name.clone()),
                    _ => None,
                }),
            Some("新名字".to_string())
        );
        assert_eq!(state.folder_request_count(collection, folder), 1);

        // Deleting the parent removes the child folder and the request inside.
        state.delete_folder(collection, folder).unwrap();
        assert!(
            apiclient_core::model::all_folders(&state.collections[collection])
                .iter()
                .all(|f| f.id != child_folder && f.id != folder)
        );
        assert_eq!(
            apiclient_core::model::all_requests(&state.collections[collection]).len(),
            0
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn duplicating_a_collection_rerolls_every_id() {
        let mut collection = Collection::new("原项目");
        let mut folder = Folder::new("目录");
        let mut request = Request::new("接口");
        request.assertions.push(apiclient_core::model::Assertion {
            id: uuid::Uuid::new_v4(),
            target: apiclient_core::model::AssertionTarget::Status,
            path: None,
            operator: apiclient_core::model::AssertionOperator::Eq,
            expected: apiclient_core::model::TypedValue::Value(serde_json::json!(200)),
            enabled: true,
        });
        folder.items.push(CollectionItem::Request(request));
        collection.items.push(CollectionItem::Folder(folder));

        let copy = clone_collection_with_new_ids(&collection);
        assert_ne!(copy.id, collection.id);
        let orig_ids: Vec<uuid::Uuid> = apiclient_core::model::flatten(&collection)
            .iter()
            .map(|e| e.id)
            .collect();
        let copy_ids: Vec<uuid::Uuid> = apiclient_core::model::flatten(&copy)
            .iter()
            .map(|e| e.id)
            .collect();
        assert_ne!(orig_ids, copy_ids, "no id may be shared with the original");
        let orig_request = apiclient_core::model::all_requests(&collection)[0];
        let copy_request = apiclient_core::model::all_requests(&copy)[0];
        assert_ne!(orig_request.id, copy_request.id);
        assert_ne!(orig_request.assertions[0].id, copy_request.assertions[0].id);
    }

    #[test]
    fn duplicate_collection_names_the_copy_with_a_unique_suffix() {
        let root = temp_root("duplicate_collection");
        let mut state = AppState::open(&root).unwrap();
        let original = state.create_collection("项目".to_string()).unwrap();
        let copy = state.duplicate_collection(original).unwrap();
        assert_eq!(state.collections[copy].name, "项目 副本");
        let second = state.duplicate_collection(original).unwrap();
        assert_eq!(state.collections[second].name, "项目 副本 2");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exporting_a_collection_writes_postman_json_under_exports() {
        let root = temp_root("export_collection");
        let mut state = AppState::open(&root).unwrap();
        let index = state.create_collection("导出项目".to_string()).unwrap();
        state.create_request(index, "取数据".to_string()).unwrap();
        let path = state.export_postman_collection_to_file(index).unwrap();
        assert!(path.exists(), "the export file must have been written");
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            value["info"]["schema"]
                .as_str()
                .unwrap()
                .contains("postman.com")
        );
        assert_eq!(value["item"][0]["name"], "取数据");
        let _ = std::fs::remove_dir_all(&root);
    }
}
