use super::{
    Action, McpPolicyCatalog, McpScopeSnapshot, McpScopeState,
    catalog::Catalog,
    rules::{Projection, Rules},
};
use gpui_kit::UniformListScrollHandle;
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Node {
    Group(usize),
    Asset(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Tree,
    Advanced,
    Detail(usize),
    Group(usize),
    Pending,
}

#[derive(Default)]
pub(super) struct Navigation {
    pub collapsed: BTreeSet<usize>,
    pub selected: Option<Node>,
    pub scroll: UniformListScrollHandle,
}

pub(super) struct Editing {
    pub reviewed: McpScopeSnapshot,
    pub catalog: McpPolicyCatalog,
    pub draft: Rules,
    pub original: Rules,
    pub preview: Projection,
    pub before: Projection,
    pub stale: bool,
    pub confirmation: Option<Action>,
    pub page: Page,
    pub query: String,
    pub exceptions: bool,
    pub visible: Vec<Node>,
    pub pending_count: usize,
    normal: Navigation,
    filtered: Navigation,
}

impl Editing {
    pub fn new(reviewed: McpScopeSnapshot, catalog: McpPolicyCatalog, stale: bool) -> Self {
        let draft = Rules::from_snapshot(&reviewed);
        let page = if matches!(reviewed.state, McpScopeState::Invalid) {
            Page::Advanced
        } else {
            Page::Tree
        };
        let before = Projection::new(&draft, &catalog.data);
        let mut result = Self {
            preview: before.clone(),
            before,
            original: draft.clone(),
            draft,
            reviewed,
            catalog,
            stale,
            confirmation: None,
            page,
            query: String::new(),
            exceptions: false,
            visible: vec![],
            pending_count: 0,
            normal: Navigation::default(),
            filtered: Navigation::default(),
        };
        result.pending_count = result.pending().len();
        result.rebuild_rows();
        result
    }
    pub fn filtered(&self) -> bool {
        !self.query.is_empty() || self.exceptions
    }
    pub fn nav(&self) -> &Navigation {
        if self.filtered() {
            &self.filtered
        } else {
            &self.normal
        }
    }
    pub fn nav_mut(&mut self) -> &mut Navigation {
        if self.filtered() {
            &mut self.filtered
        } else {
            &mut self.normal
        }
    }
    pub fn search(&mut self, query: String) {
        self.query = query;
        self.filtered = Navigation::default();
        self.rebuild_rows();
    }
    pub fn modified(&mut self, asset: Option<usize>) {
        if let Some(idx) = asset {
            self.preview
                .update_asset(&self.draft, &self.catalog.data, idx);
        } else {
            self.preview = Projection::new(&self.draft, &self.catalog.data);
        }
        self.pending_count = self.pending().len();
        if self.exceptions {
            self.rebuild_rows();
        }
    }
    pub fn toggle(&mut self, idx: usize) {
        let nav = self.nav_mut();
        nav.selected = Some(Node::Group(idx));
        if !nav.collapsed.remove(&idx) {
            nav.collapsed.insert(idx);
        }
        self.rebuild_rows();
    }
    pub fn invalid(&self) -> bool {
        matches!(self.reviewed.state, McpScopeState::Invalid)
    }
    pub fn blocked(&self) -> bool {
        self.stale || self.catalog.guard.is_none() || self.invalid() && !self.reviewed.can_recover()
    }
    pub fn filtered_count(&self, idx: usize) -> usize {
        let data = &self.catalog.data;
        self.visible
            .iter()
            .filter(|row| match row {
                Node::Asset(i) => data.ancestors(data.assets[*i].group).any(|g| g == idx),
                _ => false,
            })
            .count()
    }
    pub fn rebuild_rows(&mut self) {
        let data = &self.catalog.data;
        let mut rows = Vec::with_capacity(data.assets.len() + data.groups.len());
        for &idx in &data.roots {
            self.append_rows(idx, data, &mut rows);
        }
        if self
            .nav()
            .selected
            .is_some_and(|node| !rows.contains(&node))
        {
            self.nav_mut().selected = None;
        }
        self.visible = rows;
    }
    fn append_rows(&self, idx: usize, data: &Catalog, rows: &mut Vec<Node>) {
        let group = &data.groups[idx];
        let start = rows.len();
        rows.push(Node::Group(idx));
        let collapsed = self.nav().collapsed.contains(&idx);
        if !collapsed || self.filtered() {
            for &i in &group.assets {
                let outcome = &self.preview.outcomes[i];
                if self.exceptions
                    && !(outcome.sudo.is_some()
                        || outcome.exception
                        || self
                            .draft
                            .scope
                            .denied_asset_ids
                            .contains(&data.assets[i].id))
                {
                    continue;
                }
                if self.query.is_empty() || data.assets[i].matches(&self.query, &group.path) {
                    rows.push(Node::Asset(i));
                }
            }
            for &child in &group.children {
                self.append_rows(child, data, rows);
            }
        }
        if self.filtered() && start + 1 == rows.len() {
            let explicit = self.draft.group(&group.path).is_some()
                || self.draft.scope.allowed_groups.contains(&group.path);
            let q = self
                .query
                .strip_prefix("group:")
                .or_else(|| self.query.strip_prefix("分组:"))
                .unwrap_or(&self.query)
                .trim();
            if self.exceptions && !explicit || !group.path.to_lowercase().contains(q) {
                rows.pop();
            }
        }
        if collapsed && rows.len() > start + 1 {
            rows.truncate(start + 1);
        }
    }

    pub fn pending(&self) -> Vec<Pending> {
        let data = &self.catalog.data;
        let scope = &self.draft.scope;
        let mut result = vec![];
        for (i, id) in scope.denied_asset_ids.iter().enumerate() {
            if !data.ids.contains_key(id) {
                result.push(Pending::Asset(i));
            }
        }
        if self.draft.grants.is_empty() && scope.denied_groups.is_empty() {
            return result;
        }
        let identities: HashSet<_> = data
            .assets
            .iter()
            .filter_map(|a| a.identity.as_ref())
            .collect();
        for (i, grant) in self.draft.grants.iter().enumerate() {
            if !identities.contains(&grant.identity) {
                result.push(Pending::Grant(i));
            }
        }
        for (i, rule) in scope.denied_groups.iter().enumerate() {
            if !data.paths.contains_key(&rule.path) {
                result.push(Pending::Group(i));
            }
            for (j, identity) in rule.except_identities.iter().enumerate() {
                if !data.assets.iter().any(|asset| {
                    asset.identity.as_ref() == Some(identity)
                        && myshelltool_core::mcp_scope::group_matches(
                            &rule.path,
                            &data.groups[asset.group].path,
                        )
                }) {
                    result.push(Pending::Exception(i, j));
                }
            }
        }
        result
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pending {
    Asset(usize),
    Grant(usize),
    Group(usize),
    Exception(usize, usize),
}

impl Pending {
    pub fn remove(self, draft: &mut Rules) {
        match self {
            Pending::Asset(i) => {
                draft.scope.denied_asset_ids.remove(i);
            }
            Pending::Grant(i) => {
                draft.grants.remove(i);
            }
            Pending::Group(i) => {
                draft.scope.denied_groups.remove(i);
            }
            Pending::Exception(i, j) => {
                draft.scope.denied_groups[i].except_identities.remove(j);
            }
        }
    }
}
