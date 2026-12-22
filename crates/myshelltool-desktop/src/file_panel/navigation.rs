use std::{
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const FOLLOW_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct TerminalFollow {
    pub enabled: bool,
    last_report: Option<String>,
    pending: Option<String>,
    last_attempt: Option<Instant>,
}

impl TerminalFollow {
    pub fn new() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    pub fn reset(&mut self) {
        self.last_report = None;
        self.pending = None;
        self.last_attempt = None;
    }

    pub fn note(&mut self, path: String) {
        if self.last_report.as_deref() == Some(&path) {
            return;
        }
        self.last_report = Some(path.clone());
        if self.enabled {
            self.pending = Some(path);
        }
    }

    pub fn manual_navigation(&mut self) {
        self.pending = None;
    }

    pub fn toggle(&mut self) {
        self.enabled = !self.enabled;
        self.pending = if self.enabled {
            self.last_report.clone()
        } else {
            None
        };
    }

    pub fn defer_interrupted(&mut self, path: String) {
        if self.enabled && self.pending.is_none() && self.last_report.as_ref() == Some(&path) {
            self.pending = Some(path);
        }
    }

    pub fn take_ready(
        &mut self,
        blocked: bool,
        now: Instant,
        current: Option<&str>,
    ) -> Option<String> {
        if !self.enabled
            || blocked
            || self
                .last_attempt
                .is_some_and(|last| now.saturating_duration_since(last) < FOLLOW_INTERVAL)
        {
            return None;
        }
        let next = self
            .pending
            .take()
            .filter(|next| Some(next.as_str()) != current)?;
        self.last_attempt = Some(now);
        Some(next)
    }
}

pub(super) fn remote_crumbs(path: &str) -> Vec<(String, String)> {
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\0') {
        return Vec::new();
    }
    let mut crumbs = vec![("/".into(), "/".into())];
    let mut prefix = String::new();
    for component in path.split('/').filter(|value| !value.is_empty()) {
        if matches!(component, "." | "..") {
            return Vec::new();
        }
        prefix.push('/');
        prefix.push_str(component);
        crumbs.push((component.into(), prefix.clone()));
    }
    crumbs
}

pub(super) fn local_crumbs(root: &Path, current: &Path) -> Vec<(String, PathBuf)> {
    let Ok(relative) = current.strip_prefix(root) else {
        return Vec::new();
    };
    if !root.is_absolute() {
        return Vec::new();
    }
    // The UNC server and share form one prefix component. The chosen root is
    // kept intact even when it is a subdirectory inside that share.
    let mut prefix = root.to_path_buf();
    let mut crumbs = vec![(root.to_string_lossy().into_owned(), prefix.clone())];
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Vec::new();
        };
        prefix.push(name);
        crumbs.push((name.to_string_lossy().into_owned(), prefix.clone()));
    }
    crumbs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_coalesce_and_never_override_pending_transfer_or_manual_navigation() {
        let mut follow = TerminalFollow::new();
        let start = Instant::now();
        follow.note("/a".into());
        follow.note("/b".into());
        assert_eq!(follow.take_ready(true, start, None), None);
        assert_eq!(follow.take_ready(false, start, None).as_deref(), Some("/b"));
        follow.note("/c".into());
        assert_eq!(
            follow.take_ready(false, start + Duration::from_millis(399), None),
            None
        );
        follow.manual_navigation();
        follow.note("/c".into());
        assert_eq!(
            follow.take_ready(false, start + FOLLOW_INTERVAL, None),
            None
        );
        follow.toggle();
        follow.note("/d".into());
        assert_eq!(
            follow.take_ready(false, start + FOLLOW_INTERVAL, None),
            None
        );
        follow.toggle();
        assert_eq!(
            follow
                .take_ready(false, start + FOLLOW_INTERVAL, None)
                .as_deref(),
            Some("/d")
        );
        follow.reset();
        assert_eq!(follow.take_ready(false, start, None), None);
    }

    #[test]
    fn a_paused_follow_keeps_the_latest_eligible_report_only() {
        let start = Instant::now();
        let mut follow = TerminalFollow::new();
        follow.note("/a".into());
        let in_flight = follow.take_ready(false, start, None).unwrap();
        follow.note("/b".into());
        follow.defer_interrupted(in_flight);
        assert_eq!(
            follow
                .take_ready(false, start + FOLLOW_INTERVAL, None)
                .as_deref(),
            Some("/b")
        );
        follow.toggle();
        follow.defer_interrupted("/b".into());
        assert_eq!(
            follow.take_ready(false, start + FOLLOW_INTERVAL * 2, None),
            None
        );
    }

    #[test]
    fn remote_paths_and_local_roots_are_never_mixed() {
        assert_eq!(remote_crumbs("/home/中文").last().unwrap().1, "/home/中文");
        assert!(remote_crumbs("//host/share").is_empty());
        assert!(remote_crumbs("/home/../etc").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn unc_crumb_root_includes_the_server_and_share_without_escaping_selection() {
        let root = Path::new(r"\\server\share");
        let current = Path::new(r"\\server\share\folder\child");
        let crumbs = local_crumbs(root, current);
        assert_eq!(crumbs.first().unwrap().0, r"\\server\share");
        assert_eq!(crumbs.last().unwrap().1, current);
        assert!(local_crumbs(root, Path::new(r"\\server\another\child")).is_empty());
        let narrow = Path::new(r"\\server\share\folder");
        assert_eq!(local_crumbs(narrow, current).first().unwrap().1, narrow);
    }
}
