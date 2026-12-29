//! A tree inside the map's Loro document. The operation that created a
//! list is its durable ID. Loro's TreeIDs change when an admission rebuilds
//! the snapshot, so they never appear in queued edits or the app's model.
use crate::{
    document::{Item, LIMIT, decode, valid_name},
    valid_hex,
};
use anyhow::{Context, Result, ensure};
use loro::{LoroDoc, LoroTree, TreeID, ValueOrContainer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SharedList {
    pub id: String,
    pub parent: Option<String>,
    pub title: Item<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ListEdit {
    Create {
        parent: Option<String>,
        name: String,
    },
    Rename {
        id: String,
        name: String,
    },
    Move {
        id: String,
        parent: Option<String>,
    },
    Delete {
        id: String,
    },
}

#[derive(Default)]
pub struct Lists {
    pub ordered: Vec<SharedList>,
    nodes: HashMap<String, TreeID>,
}

impl Lists {
    pub fn read(doc: &LoroDoc) -> Result<Self> {
        let tree = doc.get_tree("lists");
        let mut lists = Self::default();
        let mut stack: Vec<_> = tree
            .roots()
            .into_iter()
            .rev()
            .map(|node| (node, None))
            .collect();
        // Walk iteratively, parent before children. Loro resolves concurrent
        // moves (including would-be cycles) and omits deleted subtrees.
        while let Some((node, parent)) = stack.pop() {
            ensure!(lists.ordered.len() < LIMIT, "too many lists");
            let (id, title) = Self::metadata(&tree, node)?;
            ensure!(lists.nodes.insert(id.clone(), node).is_none());
            if let Some(children) = tree.children(node) {
                ensure!(children.len() + stack.len() + lists.ordered.len() < LIMIT);
                stack.extend(
                    children
                        .into_iter()
                        .rev()
                        .map(|child| (child, Some(id.clone()))),
                );
            }
            lists.ordered.push(SharedList { id, parent, title });
        }
        Ok(lists)
    }

    fn metadata(tree: &LoroTree, node: TreeID) -> Result<(String, Item<String>)> {
        let meta = tree.get_meta(node)?;
        let field = |key| {
            let Some(ValueOrContainer::Value(value)) = meta.get(key) else {
                anyhow::bail!("incomplete shared list")
            };
            Ok(value)
        };
        let id: String = decode(field("id")?)?;
        let title: Item<String> = decode(field("title")?)?;
        title.validate()?;
        ensure!(valid_hex(&id, 32) && title.list.is_none() && valid_name(&title.value));
        Ok((id, title))
    }

    /// Loro can make a child visible again when a concurrent move takes it
    /// out of a deleted subtree. Authenticate title edits while hidden too.
    pub fn titles(doc: &LoroDoc) -> Result<HashMap<TreeID, (String, Item<String>)>> {
        let tree = doc.get_tree("lists");
        tree.nodes()
            .into_iter()
            .map(|node| Ok((node, Self::metadata(&tree, node)?)))
            .collect()
    }

    fn node(&self, id: &str) -> Result<TreeID> {
        self.nodes.get(id).copied().context("unknown list")
    }

    pub fn check_parent(&self, parent: Option<&str>) -> Result<Option<TreeID>> {
        parent.map(|id| self.node(id)).transpose()
    }

    fn create(&mut self, tree: &LoroTree, list: &SharedList) -> Result<()> {
        ensure!(self.nodes.len() < LIMIT && !self.nodes.contains_key(&list.id));
        let node = tree.create(self.check_parent(list.parent.as_deref())?)?;
        let meta = tree.get_meta(node)?;
        meta.insert("id", serde_json::to_string(&list.id)?)?;
        meta.insert("title", serde_json::to_string(&list.title)?)?;
        self.nodes.insert(list.id.clone(), node);
        Ok(())
    }

    pub fn rebuild(doc: &LoroDoc, ordered: &[SharedList]) -> Result<()> {
        let tree = doc.get_tree("lists");
        let mut lists = Self::default();
        for list in ordered {
            lists.create(&tree, list)?;
        }
        Ok(())
    }

    pub fn edit(&mut self, doc: &LoroDoc, edit: &ListEdit, author: &str, op: &str) -> Result<()> {
        let tree = doc.get_tree("lists");
        match edit {
            ListEdit::Create { parent, name } => {
                ensure!(valid_name(name));
                self.create(
                    &tree,
                    &SharedList {
                        id: op.into(),
                        parent: parent.clone(),
                        title: Item::new(name.clone(), author, op),
                    },
                )?;
            }
            ListEdit::Rename { id, name } => {
                ensure!(valid_name(name));
                tree.get_meta(self.node(id)?)?.insert(
                    "title",
                    serde_json::to_string(&Item::new(name, author, op))?,
                )?;
            }
            ListEdit::Move { id, parent } => {
                tree.mov(self.node(id)?, self.check_parent(parent.as_deref())?)?;
            }
            ListEdit::Delete { id } => tree.delete(self.node(id)?)?,
        }
        Ok(())
    }
}
