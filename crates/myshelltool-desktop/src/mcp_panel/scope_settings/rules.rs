//! The draft and all previews use the core verdict. Only the workbench can
//! supply a verified identity. A group exception never grants a target or sudo.
use super::{
    AgentGrant, McpScope, McpScopeSnapshot, McpScopeState, SudoPolicy,
    catalog::{Asset, Catalog},
};
use myshelltool_core::mcp_scope::{DeniedGroup, ScopeVerdict, evaluate_fields, group_matches};

#[derive(Clone, PartialEq)]
pub(super) struct Rules {
    pub scope: McpScope,
    pub grants: Vec<AgentGrant>,
    pub all_assets: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Available,
    Denied,
    MissingGrant,
    Unavailable,
}

#[derive(Clone, Default, Copy)]
pub(super) struct Counts {
    pub total: usize,
    pub allowed: usize,
    pub denied: usize,
    pub missing: usize,
    pub unavailable: usize,
}

impl Counts {
    fn count_mut(&mut self, state: State) -> &mut usize {
        match state {
            State::Available => &mut self.allowed,
            State::Denied => &mut self.denied,
            State::MissingGrant => &mut self.missing,
            State::Unavailable => &mut self.unavailable,
        }
    }
    fn add(&mut self, state: State) {
        self.total += 1;
        *self.count_mut(state) += 1;
    }
    fn replace(&mut self, previous: State, next: State) {
        *self.count_mut(previous) -= 1;
        *self.count_mut(next) += 1;
    }
    pub fn label(self) -> String {
        if self.total == 0 {
            return "空分组".into();
        }
        [
            (self.allowed, "允许"),
            (self.denied, "排除"),
            (self.missing, "未授权"),
            (self.unavailable, "条件不足"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect::<Vec<_>>()
        .join(" / ")
    }
}

#[derive(Clone)]
pub(super) struct Outcome {
    pub state: State,
    pub reason: String,
    pub sudo: Option<SudoPolicy>,
    pub exception: bool,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "允许",
            Self::Denied => "排除",
            Self::MissingGrant => "未授权",
            Self::Unavailable => "条件不足",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Exclude,
    Inherit,
    Except,
    Grant,
    Revoke,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exclude => "单独排除",
            Self::Inherit => "恢复继承",
            Self::Except => "单独允许",
            Self::Grant => "加入允许",
            Self::Revoke => "移出允许",
        }
    }
}

pub(super) const SUDO: [(SudoPolicy, &str); 5] = [
    (SudoPolicy::Disabled, "不提权"),
    (SudoPolicy::Passwordless, "仅免密"),
    (SudoPolicy::Server, "服务器认证"),
    (SudoPolicy::Once, "单次密码"),
    (SudoPolicy::Saved, "本机代用"),
];
pub(super) fn sudo_label(sudo: Option<SudoPolicy>) -> &'static str {
    SUDO.iter()
        .find(|(mode, _)| Some(*mode) == sudo)
        .map_or("不提权", |(_, label)| label)
}

impl Rules {
    pub fn from_snapshot(snapshot: &McpScopeSnapshot) -> Self {
        let scope = match &snapshot.state {
            McpScopeState::Configured(scope) => scope.clone(),
            _ => McpScope::default(),
        };
        Self {
            scope,
            grants: snapshot.grants.clone(),
            all_assets: snapshot.all_assets,
        }
    }

    pub fn mode(&self) -> &'static str {
        match self.all_assets {
            Some(true) => "全部授权 · 开",
            Some(false) => "全部授权 · 关",
            None => "沿用旧会话授权",
        }
    }

    pub fn group(&self, path: &str) -> Option<&DeniedGroup> {
        self.scope.denied_groups.iter().find(|g| g.path == path)
    }
    pub fn toggle_group(&mut self, path: String) {
        if let Some(i) = self.scope.denied_groups.iter().position(|g| g.path == path) {
            self.scope.denied_groups.remove(i);
        } else {
            self.scope.denied_groups.push(DeniedGroup {
                path,
                except_identities: vec![],
            });
        }
    }
    fn grant(&self, asset: &Asset) -> Option<SudoPolicy> {
        let identity = asset.identity.as_ref()?;
        self.grants
            .iter()
            .find(|g| g.identity == *identity)
            .map(|g| g.sudo)
    }

    pub fn active_exceptions(&self, asset: &Asset, path: &str) -> bool {
        asset.identity.as_ref().is_some_and(|id| {
            self.scope
                .denied_groups
                .iter()
                .any(|rule| group_matches(&rule.path, path) && rule.except_identities.contains(id))
        })
    }

    pub fn evaluate(&self, asset: &Asset, path: &str) -> Outcome {
        let identity = asset.identity.as_deref();
        let sudo = self.grant(asset);
        let exception = self.active_exceptions(asset, path);
        let (state, reason) =
            match evaluate_fields(&self.scope, &asset.id, path, &asset.tags, identity) {
                ScopeVerdict::DeniedId => (State::Denied, "单独排除".into()),
                ScopeVerdict::DeniedNoMatch => (State::Denied, "未在允许范围".into()),
                ScopeVerdict::DeniedAll => (State::Denied, "拒绝全部".into()),
                ScopeVerdict::DeniedGroup => {
                    let group = self
                        .scope
                        .denied_groups
                        .iter()
                        .filter(|r| r.excludes(path, identity))
                        .max_by_key(|r| r.path.len())
                        .map_or("", |g| g.path.as_str());
                    let reason = if group.is_empty() {
                        "分组路径无效".into()
                    } else {
                        format!(
                            "继承{}组",
                            super::safe_label(group.rsplit('/').next().unwrap_or(group))
                        )
                    };
                    (State::Denied, reason)
                }
                ScopeVerdict::DeniedLocalFs => (State::Denied, "禁止本机文件传输".into()),
                ScopeVerdict::Allowed if asset.unavailable.is_some() || identity.is_none() => (
                    State::Unavailable,
                    asset
                        .unavailable
                        .clone()
                        .unwrap_or_else(|| "身份待核实".into()),
                ),
                ScopeVerdict::Allowed if self.all_assets != Some(true) && sudo.is_none() => (
                    State::MissingGrant,
                    if self.all_assets.is_none() {
                        "仅会话审批"
                    } else {
                        "未加入允许清单"
                    }
                    .into(),
                ),
                ScopeVerdict::Allowed => (
                    State::Available,
                    if exception {
                        "单独允许"
                    } else if sudo.is_some() {
                        "已有身份授权"
                    } else if !self.scope.allowed_groups.is_empty()
                        || !self.scope.allowed_tags.is_empty()
                    {
                        "符合允许范围"
                    } else {
                        "默认允许"
                    }
                    .into(),
                ),
            };
        Outcome {
            state,
            reason,
            sudo,
            exception,
        }
    }

    pub fn primary(&self, asset: &Asset, path: &str) -> Change {
        let id = asset.identity.as_deref();
        if self.scope.denied_asset_ids.contains(&asset.id) {
            Change::Inherit
        } else if id.is_some()
            && self
                .scope
                .denied_groups
                .iter()
                .any(|g| g.excludes(path, id))
        {
            Change::Except
        } else if self.active_exceptions(asset, path) {
            Change::Inherit
        } else if self.all_assets != Some(true) && id.is_some() {
            if self.grant(asset).is_some() {
                Change::Revoke
            } else {
                Change::Grant
            }
        } else {
            Change::Exclude
        }
    }

    pub fn change(&mut self, asset: &Asset, path: &str, change: Change) {
        match change {
            Change::Exclude | Change::Inherit => {
                self.scope.denied_asset_ids.retain(|id| id != &asset.id);
                if change == Change::Exclude {
                    self.scope.denied_asset_ids.push(asset.id.clone());
                }
                if let Some(id) = asset.identity.as_ref() {
                    for rule in &mut self.scope.denied_groups {
                        if change == Change::Exclude || group_matches(&rule.path, path) {
                            rule.except_identities.retain(|identity| identity != id);
                        }
                    }
                }
            }
            Change::Except => {
                if let Some(id) = asset.identity.as_ref() {
                    for rule in &mut self.scope.denied_groups {
                        if rule.excludes(path, Some(id)) {
                            rule.except_identities.push(id.clone());
                        }
                    }
                }
            }
            Change::Grant => self.set_grant(asset, Some(SudoPolicy::Disabled)),
            Change::Revoke => self.set_grant(asset, None),
        }
    }

    pub fn set_grant(&mut self, asset: &Asset, mode: Option<SudoPolicy>) {
        let Some(identity) = &asset.identity else {
            return;
        };
        if let Some(i) = self.grants.iter().position(|g| g.identity == *identity) {
            if let Some(sudo) = mode {
                self.grants[i].sudo = sudo;
            } else {
                self.grants.remove(i);
            }
        } else if let Some(sudo) = mode {
            self.grants.push(AgentGrant {
                identity: identity.clone(),
                sudo,
            });
        }
    }

    pub fn needs_review(&self, old: &Self) -> bool {
        let before = &old.scope;
        let next = &self.scope;
        self.all_assets != old.all_assets
            || self.grants.iter().any(|g| !old.grants.contains(g))
            || old.scope.deny_all && !next.deny_all
            || before.denied_groups.iter().any(|rule| {
                self.group(&rule.path).is_none_or(|now| {
                    now.except_identities
                        .iter()
                        .any(|id| !rule.except_identities.contains(id))
                })
            })
            || before
                .denied_asset_ids
                .iter()
                .any(|id| !next.denied_asset_ids.contains(id))
            || ((!before.allowed_groups.is_empty() || !before.allowed_tags.is_empty())
                && (next.allowed_groups.is_empty() && next.allowed_tags.is_empty()
                    || next
                        .allowed_groups
                        .iter()
                        .any(|path| !before.allowed_groups.iter().any(|g| group_matches(g, path)))
                    || next
                        .allowed_tags
                        .iter()
                        .any(|tag| !before.allowed_tags.contains(tag))))
            || (!before.allow_local_fs && next.allow_local_fs)
            || (before.is_restricted() && !next.is_restricted())
    }
}

#[derive(Clone)]
pub(super) struct Projection {
    pub outcomes: Vec<Outcome>,
    pub groups: Vec<Counts>,
    pub counts: Counts,
}

impl Projection {
    pub fn update_asset(&mut self, rules: &Rules, catalog: &Catalog, index: usize) {
        let asset = &catalog.assets[index];
        let next = rules.evaluate(asset, &catalog.groups[asset.group].path);
        let prior = self.outcomes[index].state;
        if prior != next.state {
            for group in catalog.ancestors(asset.group) {
                self.groups[group].replace(prior, next.state);
            }
            self.counts.replace(prior, next.state);
        }
        self.outcomes[index] = next;
    }

    pub fn new(rules: &Rules, catalog: &Catalog) -> Self {
        let mut groups = vec![Counts::default(); catalog.groups.len()];
        let mut counts = Counts::default();
        let outcomes = catalog
            .assets
            .iter()
            .map(|asset| {
                let outcome = rules.evaluate(asset, &catalog.groups[asset.group].path);
                counts.add(outcome.state);
                for group in catalog.ancestors(asset.group) {
                    groups[group].add(outcome.state);
                }
                outcome
            })
            .collect();
        Self {
            outcomes,
            groups,
            counts,
        }
    }

    pub fn delta(&self, old: &Self) -> (usize, usize) {
        let mut added = 0;
        let mut removed = 0;
        for (next, prior) in self.outcomes.iter().zip(&old.outcomes) {
            match (
                next.state == State::Available,
                prior.state == State::Available,
            ) {
                (true, false) => added += 1,
                (false, true) => removed += 1,
                _ => {}
            }
        }
        (added, removed)
    }
}
