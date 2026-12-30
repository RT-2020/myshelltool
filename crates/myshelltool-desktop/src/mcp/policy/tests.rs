use super::*;
use myshelltool_core::mcp_scope::McpScope;

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("mcp-policy-test-{:032x}", rand::random::<u128>()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("mcp-secrets")).unwrap();
        Self(path)
    }

    fn store(&self) -> PolicyStore {
        PolicyStore::for_profile(&self.0)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let secrets = self.0.join("mcp-secrets");
        for directory in [&secrets, &self.0] {
            if let Ok(entries) = fs::read_dir(directory) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
        let _ = fs::remove_dir(secrets);
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn initializes_minimal_only_without_any_older_mcp_evidence() {
    let fresh = Profile::new();
    assert_eq!(
        fresh.store().initialize(false).unwrap().mode,
        PolicyMode::Minimal
    );
    assert_eq!(
        fresh.store().initialize(true).unwrap().mode,
        PolicyMode::Minimal
    );

    let old_lock = Profile::new();
    assert_eq!(
        old_lock.store().initialize(true).unwrap().mode,
        PolicyMode::Compatibility
    );

    for evidence in [
        scope::FILE,
        scope::MARKER,
        "mcp-secrets/mcp-http-token.cred",
        "mcp-secrets/loopback-port",
        "mcp-secrets/transport-sessions.json",
        "mcp-secrets/audit.json",
    ] {
        let old = Profile::new();
        let path = old.0.join(evidence);
        fs::write(&path, b"legacy evidence").unwrap();
        assert_eq!(
            old.store().initialize(false).unwrap().mode,
            PolicyMode::Compatibility
        );
        assert_eq!(fs::read(path).unwrap(), b"legacy evidence");
    }
}

#[tokio::test]
async fn mode_changes_recheck_the_scope_and_catalog_before_upgrading() {
    let profile = Profile::new();
    let scopes = McpScopeStore::for_profile(&profile.0);
    let scope = scopes.refresh();
    let mut rules = McpScope {
        denied_asset_ids: vec!["excluded".into()],
        ..McpScope::default()
    };
    let scope = scopes.save(&scope, rules.clone()).await.unwrap();
    let modes = profile.store();
    let review = modes.initialize(false).unwrap();
    assert_eq!(review.mode, PolicyMode::Compatibility);
    let mode_bytes = fs::read(profile.0.join(FILE)).unwrap();
    assert!(
        modes
            .save(
                review.clone(),
                scope.clone(),
                Arc::new(|| false),
                PolicyMode::Minimal
            )
            .await
            .is_err()
    );
    assert_eq!(fs::read(profile.0.join(FILE)).unwrap(), mode_bytes);

    rules.denied_asset_ids.push("new-exclusion".into());
    let updated_scope = scopes.save(&scope, rules).await.unwrap();
    assert!(
        modes
            .save(
                review.clone(),
                scope,
                Arc::new(|| true),
                PolicyMode::Minimal
            )
            .await
            .is_err()
    );
    assert_eq!(modes.refresh().mode, PolicyMode::Compatibility);

    let scope_bytes = fs::read(profile.0.join(scope::FILE)).unwrap();
    let strict = modes
        .save(
            review.clone(),
            updated_scope.clone(),
            Arc::new(|| true),
            PolicyMode::Strict,
        )
        .await
        .unwrap();
    assert_eq!(strict.mode, PolicyMode::Strict);
    assert!(strict.revision() > review.revision());
    assert!(
        modes
            .save(
                review,
                updated_scope.clone(),
                Arc::new(|| true),
                PolicyMode::Minimal
            )
            .await
            .is_err()
    );
    assert_eq!(modes.refresh(), strict);

    let minimal = modes
        .save(
            strict.clone(),
            updated_scope,
            Arc::new(|| true),
            PolicyMode::Minimal,
        )
        .await
        .unwrap();
    assert_eq!(minimal.mode, PolicyMode::Minimal);
    assert!(minimal.revision() > strict.revision());
    assert_eq!(fs::read(profile.0.join(scope::FILE)).unwrap(), scope_bytes);
    drop(modes);
    assert_eq!(profile.store().refresh().mode, PolicyMode::Minimal);
}

#[tokio::test]
async fn damaged_and_missing_mode_records_require_explicit_recovery() {
    let profile = Profile::new();
    let modes = profile.store();
    let initial = modes.initialize(false).unwrap();
    let raw = br#"{"schema":5,"revision":42,"mode":"minimal"}"#;
    fs::write(profile.0.join(FILE), raw).unwrap();
    assert!(modes.initialize(true).is_err());
    assert_eq!(fs::read(profile.0.join(FILE)).unwrap(), raw);
    let damaged = modes.refresh();
    assert_eq!(damaged.mode, PolicyMode::Unavailable);
    assert!(damaged.can_recover());
    assert!(damaged.revision() > initial.revision());
    let scope = McpScopeStore::for_profile(&profile.0).refresh();
    assert!(
        modes
            .save(
                damaged.clone(),
                scope.clone(),
                Arc::new(|| true),
                PolicyMode::Minimal
            )
            .await
            .is_err()
    );
    let recovered = modes
        .save(
            damaged,
            scope.clone(),
            Arc::new(|| true),
            PolicyMode::Compatibility,
        )
        .await
        .unwrap();
    assert_eq!(recovered.mode, PolicyMode::Compatibility);
    let backup = fs::read_dir(&profile.0)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("native-mcp-policy.corrupt-")
        })
        .unwrap();
    assert_eq!(fs::read(backup.path()).unwrap(), raw);

    fs::remove_file(profile.0.join(FILE)).unwrap();
    assert!(modes.initialize(false).is_err());
    let lost = modes.refresh();
    assert_eq!(lost.mode, PolicyMode::Unavailable);
    assert!(lost.can_recover());
    assert_eq!(
        modes
            .save(lost, scope, Arc::new(|| true), PolicyMode::Compatibility)
            .await
            .unwrap()
            .mode,
        PolicyMode::Compatibility
    );
}

#[test]
fn rejects_ambiguous_preferences_and_broken_initialization_proof() {
    for raw in [
        br#"{"schema":1,"revision":0,"mode":"minimal"}"#.as_slice(),
        br#"{"schema":1,"revision":1,"mode":"minimal","mode":"strict"}"#,
        br#"{"schema":1,"revision":1,"mode":"minimal","unknown":true}"#,
        br#"{"schema":1,"revision":1,"mode":"unavailable"}"#,
        br#"[1,1,"minimal"]"#,
    ] {
        assert!(Document::decode(raw).is_none());
    }
    let profile = Profile::new();
    let raw = br#"{"schema":1,"revision":1,"mode":"minimal"}"#;
    let path = profile.0.join(FILE);
    fs::write(&path, raw).unwrap();
    let modes = profile.store();
    assert!(modes.initialize(false).is_err());
    assert_eq!(modes.refresh().mode, PolicyMode::Unavailable);
    assert_eq!(fs::read(path).unwrap(), raw);
}

#[test]
fn ordinary_shell_auto_execution_respects_mode_and_managed_sudo() {
    let command = |text: &str, sudo| ShellCommand {
        command: text.into(),
        intent: "synthetic test".into(),
        sudo,
    };
    for mode in [PolicyMode::Compatibility, PolicyMode::Strict] {
        assert!(!approval_required(
            mode,
            Operation::SshExec,
            Some(&command("uptime", false))
        ));
        assert!(approval_required(
            mode,
            Operation::SshExec,
            Some(&command("uptime; whoami", false))
        ));
        assert!(approval_required(
            mode,
            Operation::SshExec,
            Some(&command("uptime ", false))
        ));
        assert!(approval_required(mode, Operation::ProcessList, None));
        assert!(!approval_required(mode, Operation::ServiceStatus, None));
    }
    let mode = PolicyMode::Minimal;
    assert!(!approval_required(
        mode,
        Operation::SshExec,
        Some(&command("systemctl reboot", false))
    ));
    assert!(!approval_required(mode, Operation::ProcessList, None));
    assert!(approval_required(
        mode,
        Operation::SshExec,
        Some(&command("systemctl restart app.service", true))
    ));
    assert!(approval_required(mode, Operation::ServiceControl, None));
    assert!(approval_required(mode, Operation::SftpRecycle, None));
    assert!(approval_required(
        PolicyMode::Unavailable,
        Operation::ServiceStatus,
        None
    ));
}
