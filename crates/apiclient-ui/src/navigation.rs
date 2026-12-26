//! Resolve creation destinations and delete confirmations by UUID.
//! Only names are shown in the confirmation, never URLs, credentials or bodies.

use apiclient_core::model::CollectionItem;
use apiclient_ui::state::AppState;
use uuid::Uuid;

/// Follow the actual project tree, even when search or a collapsed folder
/// hides an ancestor. A stale folder must never look like a root-level target.
pub(crate) fn target_location(app: &AppState, project: &str, folder: &str) -> String {
    let Some(index) = app.collection_index_by_id(project) else {
        return if project.is_empty() {
            "新项目（自动创建）".into()
        } else {
            "项目已变更，请重新选择".into()
        };
    };
    let collection = &app.collections[index];
    if folder.is_empty() {
        return collection.name.clone();
    }
    let mut path = vec![collection.name.clone()];
    let target = Uuid::parse_str(folder).ok();
    for row in apiclient_core::model::flatten(collection) {
        if !row.is_request() {
            path.truncate(row.depth + 1);
            path.push(row.name);
            if Some(row.id) == target {
                return path.join(" / ");
            }
        }
    }
    "目标目录已变更，请重新选择".into()
}

/// A folder can move while a confirmation is open. Re-resolve its project
/// before deleting, just as AppState::locate_request does for a request.
pub(crate) fn folder_owner(app: &AppState, id: Uuid) -> Option<usize> {
    locate(app, "f", id).map(|(index, _)| index)
}

fn locate<'a>(app: &'a AppState, kind: &str, id: Uuid) -> Option<(usize, &'a CollectionItem)> {
    fn find<'a>(items: &'a [CollectionItem], kind: &str, id: Uuid) -> Option<&'a CollectionItem> {
        for item in items {
            match item {
                CollectionItem::Folder(folder) => {
                    if kind == "f" && folder.id == id {
                        return Some(item);
                    }
                    if let Some(found) = find(&folder.items, kind, id) {
                        return Some(found);
                    }
                }
                CollectionItem::Request(request) if kind == "r" && request.id == id => {
                    return Some(item);
                }
                CollectionItem::Request(_) => {}
            }
        }
        None
    }

    app.collections
        .iter()
        .enumerate()
        .find_map(|(index, project)| find(&project.items, kind, id).map(|item| (index, item)))
}

/// Missing or stale targets yield no confirmation. Count descendants only,
/// so deleting a folder does not count the folder itself as a child.
pub(crate) fn deletion_summary(app: &AppState, kind: &str, id: &str) -> String {
    match kind {
        "c" => {
            let Some(index) = app.collection_index_by_id(id) else {
                return String::new();
            };
            let project = &app.collections[index];
            describe("项目", &project.name, &project.items)
        }
        "f" | "r" => {
            let Some((_, item)) = id.parse().ok().and_then(|id| locate(app, kind, id)) else {
                return String::new();
            };
            match item {
                CollectionItem::Folder(folder) => describe("文件夹", &folder.name, &folder.items),
                CollectionItem::Request(request) => describe("接口", &request.name, &[]),
            }
        }
        _ => String::new(),
    }
}

#[derive(Default)]
struct Contents {
    folders: usize,
    requests: usize,
    examples: Vec<String>,
}

impl Contents {
    fn count(&mut self, items: &[CollectionItem]) {
        for item in items {
            match item {
                CollectionItem::Folder(folder) => {
                    self.folders += 1;
                    self.count(&folder.items);
                }
                CollectionItem::Request(request) => {
                    self.requests += 1;
                    if self.examples.len() < 2 {
                        let mut chars = request.name.trim().chars();
                        let mut name: String = chars.by_ref().take(12).collect();
                        if chars.next().is_some() {
                            name.push('…');
                        }
                        self.examples.push(name.replace(['\r', '\n'], " "));
                    }
                }
            }
        }
    }
}

fn describe(kind: &str, name: &str, items: &[CollectionItem]) -> String {
    let name = name.trim().replace(['\r', '\n'], " ");
    let mut text = format!("将删除{kind}「{name}」");
    if !items.is_empty() {
        let mut contents = Contents::default();
        contents.count(items);
        let mut counts = Vec::new();
        if contents.folders > 0 {
            let label = if kind == "项目" {
                "文件夹"
            } else {
                "子文件夹"
            };
            counts.push(format!("{} 个{label}", contents.folders));
        }
        if contents.requests > 0 {
            counts.push(format!("{} 个接口", contents.requests));
        }
        text.push_str("及其中的 ");
        text.push_str(&counts.join("、"));
        if !contents.examples.is_empty() {
            text.push('（');
            text.push_str(&contents.examples.join("、"));
            if contents.requests > contents.examples.len() {
                text.push('等');
            }
            text.push('）');
        }
    }
    text.push('。');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use apiclient_core::model::{Collection, Folder, Request};

    #[test]
    fn a_confirmation_matches_the_subtree_removed_by_delete_folder() {
        let root = std::env::temp_dir().join(format!("apiclient-navigation-{}", Uuid::new_v4()));
        let mut app = AppState::open(&root).unwrap();
        let mut other = Collection::new("另一个项目");
        other.items.push(Folder::new("订单服务").into());
        app.collections.push(other);

        let mut project = Collection::new("商城");
        let mut orders = Folder::new("订单服务");
        let mut nested = Folder::new("查询");
        let query = Request::new("查询订单");
        let request_id = query.id.to_string();
        let folder_id = orders.id;
        let project_id = project.id.to_string();
        let nested_id = nested.id.to_string();
        nested.items.push(query.into());
        orders.items.push(Request::new("创建订单").into());
        orders.items.push(nested.into());
        project.items.push(orders.into());
        project.items.push(Request::new("用户列表").into());
        app.collections.push(project);

        assert_eq!(folder_owner(&app, folder_id), Some(1));
        assert_eq!(target_location(&app, &project_id, ""), "商城");
        assert_eq!(
            target_location(&app, &project_id, &nested_id),
            "商城 / 订单服务 / 查询"
        );
        let other_id = app.collections[0].id.to_string();
        assert_eq!(
            target_location(&app, &other_id, &nested_id),
            "目标目录已变更，请重新选择"
        );
        assert_eq!(
            deletion_summary(&app, "c", &project_id),
            "将删除项目「商城」及其中的 2 个文件夹、3 个接口（创建订单、查询订单等）。"
        );
        assert_eq!(
            deletion_summary(&app, "f", &folder_id.to_string()),
            "将删除文件夹「订单服务」及其中的 1 个子文件夹、2 个接口（创建订单、查询订单）。"
        );
        assert_eq!(
            deletion_summary(&app, "r", &request_id),
            "将删除接口「查询订单」。"
        );
        assert!(deletion_summary(&app, "f", &request_id).is_empty());
        assert!(deletion_summary(&app, "c", "bad-id").is_empty());
        assert!(deletion_summary(&app, "?", &project_id).is_empty());

        app.delete_folder(1, folder_id).unwrap();
        assert_eq!(folder_owner(&app, folder_id), None);
        assert!(deletion_summary(&app, "r", &request_id).is_empty());
        assert_eq!(
            deletion_summary(&app, "c", &project_id),
            "将删除项目「商城」及其中的 1 个接口（用户列表）。"
        );
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_folders_and_empty_subfolders_do_not_imply_lost_requests() {
        assert_eq!(describe("文件夹", "空", &[]), "将删除文件夹「空」。");
        let children = [Folder::new("子目录").into()];
        assert_eq!(
            describe("文件夹", "空目录", &children),
            "将删除文件夹「空目录」及其中的 1 个子文件夹。"
        );
    }
}
