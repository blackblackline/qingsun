//! Per-endpoint scenarios and autosaved drafts. Only explicit saves update a
//! collection. Each sidecar is keyed by both UUIDs so tree reordering, copying
//! and deleting requests cannot redirect a draft or a response.

mod patch;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use apiclient_core::model::{Request, all_requests};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::state::AppState;
use patch::{Edit, apply, diff, field_text, keys, object, overrides, replace_object};

const DEFAULT: &str = "基础请求";
// Older workspaces could use today's base label as a user-defined scene name.
// Disambiguate it in the UI without rewriting the user's saved scene or UUID.
const LEGACY_BASE: &str = "默认请求";
fn test_scene_label(name: &str) -> &str {
    if name == DEFAULT {
        "基础请求（测试场景）"
    } else {
        name
    }
}

const SENSITIVE: &str = "含敏感值，仅在本次会话保留。请改用环境变量或鉴权凭据再保存。";
const ADDRESS: &str = "场景沿用接口的方法和地址，请先保存基础请求或另存为新接口。";

#[derive(Clone, Default, Debug)]
pub struct SceneInfo {
    pub names: Vec<String>,
    pub active: usize,
    pub key: String,
    pub dirty: bool,
    pub drafts: Vec<bool>,
    pub changes: Vec<Change>,
    pub affected: Vec<String>,
    pub conflicts: Vec<String>,
    pub warning: String,
}

impl SceneInfo {
    pub fn label(&self, index: usize) -> &str {
        match self.names.get(index) {
            Some(name) if index > 0 => test_scene_label(name),
            _ => DEFAULT,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Change {
    pub field: String,
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug)]
pub struct SceneField {
    pub key: String,
    pub base: String,
    pub saved: String,
    pub value: String,
    pub source: String,
    pub modified: bool,
    pub inherited: bool,
}

type Key = (Uuid, Uuid);
pub(crate) type SceneStore = HashMap<Key, Book>;

#[derive(Clone, Serialize, Deserialize)]
struct Scene {
    id: Uuid,
    name: String,
    saved: Vec<Edit>,
    draft: Vec<Edit>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Book {
    active: usize,
    draft: Vec<Edit>,
    scenes: Vec<Scene>,
    #[serde(skip)]
    warning: String,
    #[serde(skip)]
    locked: bool,
}

fn path((collection, request): Key) -> PathBuf {
    PathBuf::from(format!("scenarios/{collection}/{request}.json"))
}

fn scene_index(index: usize) -> Result<usize, String> {
    index
        .checked_sub(1)
        .ok_or_else(|| "基础请求不能作为测试场景管理".to_owned())
}

fn name_text(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("请输入有效名称".into());
    }
    Ok(name.to_owned())
}

fn changes(a: &Request, b: &Request) -> Vec<Edit> {
    let split = diff(a, b, true);
    if a.body != b.body
        && !split
            .iter()
            .any(|edit| matches!(edit, Edit::Set(..) | Edit::Remove(_) | Edit::Body(_)))
    {
        // A formatting-only change still matters when saving a raw request.
        return diff(a, b, false);
    }
    split
}

fn check_sensitive(patch: &[Edit]) -> Result<(), String> {
    if patch.iter().any(Edit::sensitive) {
        return Err(SENSITIVE.into());
    }
    Ok(())
}

/// Drafts can contain half-written JSON. A formal run must not accidentally
/// pick it up. Template expressions may only become JSON after interpolation.
fn check_for_save(request: &Request) -> Result<(), String> {
    if request.url.trim().is_empty() {
        return Err("请先填写请求地址".into());
    }
    if crate::body::mode_of(request) == crate::body::MODE_JSON
        && let Some(body) = &request.body
        && !body.raw.contains("{{")
        && let Err(error) = serde_json::from_str::<Value>(&body.raw)
    {
        return Err(format!(
            "请先修正 JSON 格式，第 {} 行第 {} 列",
            error.line(),
            error.column()
        ));
    }
    Ok(())
}

impl Book {
    fn validate(&self) -> bool {
        let mut ids = HashSet::new();
        let mut names = HashSet::from([LEGACY_BASE]);
        self.active <= self.scenes.len()
            && self.scenes.iter().all(|s| {
                ids.insert(s.id)
                    && !s.name.trim().is_empty()
                    && names.insert(s.name.as_str())
                    && !s
                        .saved
                        .iter()
                        .chain(&s.draft)
                        .any(|e| matches!(e, Edit::Method(_) | Edit::Url(_)))
            })
    }

    fn check_name(&self, name: &str, skip: Option<usize>) -> Result<String, String> {
        let name = name_text(name)?;
        if name == DEFAULT
            || name == LEGACY_BASE
            || self
                .scenes
                .iter()
                .enumerate()
                .any(|(i, s)| Some(i) != skip && s.name == name)
        {
            return Err("场景名称已存在，请换一个名称".into());
        }
        Ok(name)
    }

    fn selected(&self) -> Option<&Scene> {
        self.active.checked_sub(1).and_then(|i| self.scenes.get(i))
    }

    fn official(&self, base: Request) -> Request {
        match self.selected() {
            Some(scene) => apply(base, &scene.saved),
            None => base,
        }
    }

    fn current_draft(&self) -> &[Edit] {
        self.selected().map_or(&self.draft, |s| &s.draft)
    }

    fn set_draft(&mut self, patch: Vec<Edit>) {
        if self.active == 0 {
            self.draft = patch;
        } else {
            self.scenes[self.active - 1].draft = patch;
        }
    }

    fn response_key(&self, (collection, request): Key) -> String {
        let id = self
            .selected()
            .map_or_else(|| "default".to_owned(), |s| s.id.to_string());
        format!("{collection}/{request}/{id}")
    }

    fn info(&self, key: Key, mut base: Request) -> SceneInfo {
        let mut result = SceneInfo {
            key: self.response_key(key),
            names: std::iter::once(DEFAULT.to_owned())
                .chain(self.scenes.iter().map(|s| s.name.clone()))
                .collect(),
            drafts: std::iter::once(!self.draft.is_empty())
                .chain(self.scenes.iter().map(|s| !s.draft.is_empty()))
                .collect(),
            active: self.active,
            warning: self.warning.clone(),
            ..SceneInfo::default()
        };
        let draft = self.current_draft();
        if draft.is_empty() {
            return result;
        }
        if draft.iter().any(Edit::sensitive) {
            result.warning = SENSITIVE.into();
        }
        // Response examples are never inherited overrides or draft inputs.
        // Avoid copying their potentially large bodies into every comparison.
        base.examples.clear();
        let saved = self.official(base);
        let working = apply(saved.clone(), draft);
        let before = object(&saved);
        let after = object(&working);
        result.changes = changes(&saved, &working)
            .iter()
            .map(|e| e.describe(&saved, &working, before.as_ref(), after.as_ref()))
            .collect();
        result.dirty = !result.changes.is_empty();
        if self.active == 0 {
            for s in &self.scenes {
                if apply(saved.clone(), &s.saved) != apply(working.clone(), &s.saved) {
                    result.affected.push(test_scene_label(&s.name).to_owned());
                    if !s.draft.is_empty() {
                        result.conflicts.push(test_scene_label(&s.name).to_owned());
                    }
                }
            }
        }
        result
    }
}

impl AppState {
    pub(crate) fn prune_scenarios(&mut self) {
        let Some(store) = &mut self.scenarios else {
            return;
        };
        let live: HashSet<Key> = self
            .collections
            .iter()
            .flat_map(|collection| {
                all_requests(collection)
                    .into_iter()
                    .map(|request| (collection.id, request.id))
            })
            .collect();
        store.retain(|key, _| {
            if live.contains(key) {
                return true;
            }
            let _ = std::fs::remove_file(self.workspace.resolve(&path(*key)));
            false
        });
    }

    /// Retyping a credential may update an existing draft reference, never a
    /// reference shared with a saved request, another scene, or a saved copy.
    pub(crate) fn draft_auth_reference(&self, c: usize, r: usize, prefix: &str) -> String {
        use apiclient_core::model::Auth;
        let fresh = || format!("{prefix}-{}", Uuid::new_v4());
        let Some(request) = self.request(c, r) else {
            return fresh();
        };
        let Some(auth) = request.auth else {
            return fresh();
        };
        let reference = match &auth {
            Auth::Basic { password, .. } => password,
            Auth::Bearer { token } => token,
            Auth::ApiKey { value, .. } => value,
            _ => return fresh(),
        };
        let key = reference.as_str();
        let using = |other: &Auth| match other {
            Auth::Basic { password, .. } => reference == password,
            Auth::Bearer { token } => reference == token,
            Auth::ApiKey { value, .. } => reference == value,
            _ => false,
        };
        if !key.starts_with(prefix)
            || self.collections.iter().any(|project| {
                all_requests(project)
                    .into_iter()
                    .any(|r| r.auth.as_ref().is_some_and(using))
            })
            || self.scenarios.as_ref().is_some_and(|store| {
                store.values().any(|book| {
                    book.scenes.iter().any(|s| {
                        s.saved
                            .iter()
                            .any(|e| matches!(e,Edit::Auth(Some(a)) if using(a)))
                    })
                })
            })
        {
            fresh()
        } else {
            key.to_owned()
        }
    }

    /// Enter workbench editing mode after opening or seeding the workspace.
    pub fn enable_scenarios(&mut self) {
        if self.scenarios.is_some() {
            return;
        }
        let mut store = SceneStore::new();
        for collection in &self.collections {
            let directory = self
                .workspace
                .root()
                .join("scenarios")
                .join(collection.id.to_string());
            if !directory.is_dir() {
                continue;
            }
            for request in all_requests(collection) {
                let key = (collection.id, request.id);
                let file = path(key);
                if !self.workspace.resolve(&file).exists() {
                    continue;
                }
                let book = match self.workspace.load_json::<Book>(&file) {
                    Ok(book) if book.validate() => book,
                    _ => Book {
                        locked: true,
                        warning: "场景文件无法读取，已保留原文件。请修复后重开工作台。".into(),
                        ..Book::default()
                    },
                };
                store.insert(key, book);
            }
        }
        self.scenarios = Some(store);
    }

    fn for_edit(&self, c: usize, r: usize) -> Result<(Key, Request, Book), String> {
        let base = self.saved_request(c, r).ok_or("接口不存在")?;
        let key = (self.collections[c].id, base.id);
        let store = self.scenarios.as_ref().ok_or("请先启用场景工作台")?;
        let book = store.get(&key).cloned().unwrap_or_default();
        if book.locked {
            return Err(book.warning);
        }
        Ok((key, base, book))
    }

    /// Failed autosaves keep the user's edit in memory and surface a warning.
    /// Explicit operations (delete, rename, save) only commit on success.
    fn persist_book(&mut self, key: Key, mut book: Book, editing: bool) -> Result<(), String> {
        book.warning.clear();
        let mut disk = book.clone();
        for draft in
            std::iter::once(&mut disk.draft).chain(disk.scenes.iter_mut().map(|s| &mut s.draft))
        {
            if draft.iter().any(Edit::sensitive) {
                draft.clear();
            }
        }
        let result = self
            .workspace
            .save_json(&path(key), &disk)
            .map_err(|e| format!("场景和草稿未能保存到磁盘：{e}"));
        if let Err(error) = &result {
            if !editing {
                return Err(error.clone());
            }
            book.warning.clone_from(error);
        }
        self.scenarios
            .as_mut()
            .ok_or("请先启用场景工作台")?
            .insert(key, book);
        result
    }

    pub(crate) fn editing_request(&self, c: usize, base: Request) -> Request {
        let key = (self.collections[c].id, base.id);
        match self.scenarios.as_ref().and_then(|s| s.get(&key)) {
            Some(book) => apply(book.official(base), book.current_draft()),
            None => base,
        }
    }

    pub(crate) fn edit_draft(
        &mut self,
        c: usize,
        r: usize,
        edit: impl FnOnce(&mut Request),
    ) -> Result<(), String> {
        let (key, base, mut book) = self.for_edit(c, r)?;
        let saved = book.official(base);
        let mut working = apply(saved.clone(), book.current_draft());
        edit(&mut working);
        if book.active > 0 && (working.url != saved.url || working.method != saved.method) {
            return Err(ADDRESS.into());
        }
        book.set_draft(diff(&saved, &working, false));
        self.persist_book(key, book, true)
    }

    pub fn scene_info(&self, c: usize, r: usize) -> SceneInfo {
        let Some(base) = self.saved_request(c, r) else {
            return SceneInfo::default();
        };
        let key = (self.collections[c].id, base.id);
        let empty = Book::default();
        self.scenarios
            .as_ref()
            .and_then(|s| s.get(&key))
            .unwrap_or(&empty)
            .info(key, base)
    }

    /// Stable response identity, independent of editable scene names and indices.
    pub fn scene_key(&self, c: usize, r: usize) -> String {
        let Some(collection) = self.collections.get(c) else {
            return String::new();
        };
        let Some(request) = all_requests(collection).get(r).copied() else {
            return String::new();
        };
        let key = (collection.id, request.id);
        let empty = Book::default();
        self.scenarios
            .as_ref()
            .and_then(|s| s.get(&key))
            .unwrap_or(&empty)
            .response_key(key)
    }

    pub fn select_scene(&mut self, c: usize, r: usize, index: usize) -> Result<(), String> {
        let (key, _, mut book) = self.for_edit(c, r)?;
        if index > book.scenes.len() {
            return Err("场景不存在".into());
        }
        if index == book.active {
            return Ok(());
        }
        book.active = index;
        self.persist_book(key, book, false)
    }

    pub fn save_scene(&mut self, c: usize, r: usize, confirmed: bool) -> Result<(), String> {
        let (key, base, mut book) = self.for_edit(c, r)?;
        if book.current_draft().is_empty() {
            return Ok(());
        }
        check_sensitive(book.current_draft())?;
        let working = apply(book.official(base.clone()), book.current_draft());
        check_for_save(&working)?;
        if book.active == 0 {
            let info = book.info(key, base.clone());
            if !info.conflicts.is_empty() {
                return Err(format!(
                    "请先保存或放弃关联草稿：{}",
                    info.conflicts.join("、")
                ));
            }
            if !confirmed && !info.affected.is_empty() {
                return Err(format!(
                    "请确认以下场景将继承本次修改：{}",
                    info.affected.join("、")
                ));
            }
            if object(&working).is_none()
                && book.scenes.iter().any(|s| {
                    s.saved
                        .iter()
                        .any(|e| matches!(e, Edit::Set(..) | Edit::Remove(_)))
                })
            {
                return Err("已有场景覆盖 JSON 字段，需先处理这些场景才能改变请求体类型".into());
            }
            self.update_saved_request(c, r, |stored| *stored = working)?;
        } else {
            let patch = overrides(&base, &working);
            check_sensitive(&patch)?;
            book.scenes[book.active - 1].saved = patch;
        }
        book.set_draft(Vec::new());
        let default_saved = book.active == 0;
        self.persist_book(key, book, default_saved)
    }

    pub fn discard_scene(&mut self, c: usize, r: usize) -> Result<(), String> {
        let (key, _, mut book) = self.for_edit(c, r)?;
        book.set_draft(Vec::new());
        self.persist_book(key, book, false)
    }

    pub fn create_scene(&mut self, c: usize, r: usize, name: &str) -> Result<(), String> {
        let (key, base, mut book) = self.for_edit(c, r)?;
        let name = book.check_name(name, None)?;
        let working = apply(book.official(base.clone()), book.current_draft());
        if working.method != base.method || working.url != base.url {
            return Err(ADDRESS.into());
        }
        check_for_save(&working)?;
        let saved = overrides(&base, &working);
        check_sensitive(&saved)?;
        book.scenes.push(Scene {
            id: Uuid::new_v4(),
            name,
            saved,
            draft: Vec::new(),
        });
        book.active = book.scenes.len();
        self.persist_book(key, book, false)
    }

    pub fn rename_scene(
        &mut self,
        c: usize,
        r: usize,
        index: usize,
        name: &str,
    ) -> Result<(), String> {
        let (key, _, mut book) = self.for_edit(c, r)?;
        let i = scene_index(index)?;
        let name = book.check_name(name, Some(i))?;
        book.scenes.get_mut(i).ok_or("场景不存在")?.name = name;
        self.persist_book(key, book, false)
    }

    pub fn delete_scene(&mut self, c: usize, r: usize, index: usize) -> Result<(), String> {
        let (key, _, mut book) = self.for_edit(c, r)?;
        let i = scene_index(index)?;
        if i >= book.scenes.len() {
            return Err("场景不存在".into());
        }
        book.scenes.remove(i);
        if book.active == index {
            book.active = 0;
        } else if book.active > index {
            book.active -= 1;
        }
        self.persist_book(key, book, false)
    }

    pub fn save_as_request(&mut self, c: usize, r: usize, name: &str) -> Result<usize, String> {
        let name = name_text(name)?;
        let mut working = self.request(c, r).ok_or("接口不存在")?;
        check_for_save(&working)?;
        if all_requests(&self.collections[c])
            .iter()
            .any(|r| r.name == name)
        {
            return Err("接口名称已存在，请换一个名称".into());
        }
        check_sensitive(&diff(&Request::new(""), &working, false))?;
        working.examples.clear();
        self.insert_request_copy(c, working, name)
    }

    /// Index 0 is the official default. Every result carries the endpoint UUID
    /// for resolving folder scripts and auth, even when its display name differs.
    pub fn saved_scenarios(&self, c: usize, r: usize) -> Vec<Request> {
        let Some(mut base) = self.saved_request(c, r) else {
            return vec![];
        };
        let key = (self.collections[c].id, base.id);
        base.name = DEFAULT.into();
        let mut result = vec![base.clone()];
        if let Some(book) = self.scenarios.as_ref().and_then(|s| s.get(&key)) {
            for scene in &book.scenes {
                let mut request = apply(base.clone(), &scene.saved);
                request.name = test_scene_label(&scene.name).to_owned();
                result.push(request);
            }
        }
        result
    }

    pub fn revert_change(&mut self, c: usize, r: usize, index: usize) -> Result<(), String> {
        let (key, base, mut book) = self.for_edit(c, r)?;
        let saved = book.official(base);
        let working = apply(saved.clone(), book.current_draft());
        let mut edits = changes(&saved, &working);
        if index >= edits.len() {
            return Err("修改项不存在".into());
        }
        edits.remove(index);
        book.set_draft(edits);
        self.persist_book(key, book, true)
    }

    pub fn scene_fields(&self, c: usize, r: usize) -> Vec<SceneField> {
        let Ok((_, base, book)) = self.for_edit(c, r) else {
            return vec![];
        };
        let defaults = object(&base).unwrap_or_default();
        let saved = book.official(base);
        let official = object(&saved).unwrap_or_default();
        let Some(working) = object(&apply(saved, book.current_draft())) else {
            return vec![];
        };
        keys(&[&defaults, &official, &working])
            .into_iter()
            .map(|key| {
                let modified = official.get(key) != working.get(key);
                let inherited = book.active > 0 && defaults.get(key) == working.get(key);
                let source = if modified {
                    "草稿"
                } else if inherited {
                    "继承"
                } else if book.active == 0 {
                    "基础"
                } else {
                    "覆盖"
                };
                SceneField {
                    key: key.clone(),
                    base: field_text(key, defaults.get(key)),
                    saved: field_text(key, official.get(key)),
                    value: field_text(key, working.get(key)),
                    source: source.into(),
                    modified,
                    inherited,
                }
            })
            .collect()
    }

    pub fn update_scene_field(
        &mut self,
        c: usize,
        r: usize,
        index: usize,
        value: &str,
    ) -> Result<(), String> {
        let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.into()));
        self.set_field(c, r, index, Some(value))
    }

    pub fn restore_scene_field(&mut self, c: usize, r: usize, index: usize) -> Result<(), String> {
        let field = self
            .scene_fields(c, r)
            .into_iter()
            .nth(index)
            .ok_or("字段不存在")?;
        let value = self
            .saved_request(c, r)
            .and_then(|base| object(&base))
            .and_then(|mut o| o.remove(&field.key));
        self.set_field(c, r, index, value)
    }

    pub fn remove_scene_field(&mut self, c: usize, r: usize, index: usize) -> Result<(), String> {
        self.set_field(c, r, index, None)
    }

    fn set_field(
        &mut self,
        c: usize,
        r: usize,
        index: usize,
        value: Option<Value>,
    ) -> Result<(), String> {
        let field = self
            .scene_fields(c, r)
            .into_iter()
            .nth(index)
            .ok_or("字段不存在")?;
        let (_, base, book) = self.for_edit(c, r)?;
        let saved = book.official(base);
        let working = apply(saved.clone(), book.current_draft());
        let mut current = object(&working).ok_or("请先检查请求体 JSON")?;
        match value {
            Some(v) => {
                current.insert(field.key, v);
            }
            None => {
                current.remove(&field.key);
            }
        }
        self.edit_draft(c, r, |req| {
            if object(&saved).as_ref() == Some(&current) {
                req.body = saved.body;
            } else {
                replace_object(req, current);
            }
        })
    }
}
