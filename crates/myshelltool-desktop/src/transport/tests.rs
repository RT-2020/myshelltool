use std::{path::PathBuf, sync::atomic::Ordering};

use tokio::time::sleep;

use super::*;

mod shell_stream;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(2);

fn stored_password_attempt(
    fixture: &fixture::Fixture,
    identities: crate::auth::IdentityStore,
    source: crate::auth::SecretSource,
) -> TransportHandle {
    spawn_authenticated(
        &Handle::current(),
        options(fixture),
        Authentication::password(source),
        Some(identities),
    )
}

struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    fn new() -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .expect("resolve test temp directory");
        let path = base.join(format!(
            "myshelltool-desktop-loopback-{:032x}",
            rand::random::<u128>()
        ));
        std::fs::create_dir(&path).expect("create unique local test directory");
        Self(path)
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        if self
            .0
            .canonicalize()
            .is_ok_and(|resolved| resolved == self.0)
        {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn options(fixture: &fixture::Fixture) -> ConnectOptions {
    ConnectOptions {
        host: fixture::HOST.to_owned(),
        port: fixture.port(),
        username: fixture::USERNAME.to_owned(),
        password: None,
        settings: NetworkSettings::default(),
        size: TerminalSize {
            columns: 80,
            rows: 24,
        },
    }
}

async fn next_event(transport: &mut TransportHandle) -> TransportEvent {
    timeout(TEST_TIMEOUT, async {
        loop {
            match transport.try_next_event() {
                Ok(event) => return event,
                Err(mpsc::error::TryRecvError::Empty) => sleep(POLL_INTERVAL).await,
                Err(error) => panic!("transport stopped without a final event: {error}"),
            }
        }
    })
    .await
    .expect("expected transport event")
}

async fn wait_until(description: &str, mut matches: impl FnMut() -> bool) {
    timeout(TEST_TIMEOUT, async {
        while !matches() {
            sleep(POLL_INTERVAL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {description}"));
}

fn authentication_attempts(fixture: &fixture::Fixture) -> usize {
    fixture
        .observations
        .authentication_attempts
        .load(Ordering::SeqCst)
}

fn terminated_sessions(fixture: &fixture::Fixture) -> usize {
    fixture
        .observations
        .terminated_sessions
        .load(Ordering::SeqCst)
}

#[tokio::test]
async fn saved_host_identity_skips_reprompt_and_reports_the_signed_key() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let fixture = fixture::start_accepting_password(&Handle::current()).unwrap();
    let mut first = stored_password_attempt(
        &fixture,
        identities.clone(),
        SecretSource::Memory("fixture-password".into()),
    );
    assert!(matches!(
        next_event(&mut first).await,
        TransportEvent::HostKey(HostKey {
            can_remember: true,
            previous_fingerprint: None,
            ..
        })
    ));
    assert!(first.accepted_host_key().is_none());
    assert!(first.answer_host_key_decision(HostKeyDecision::TrustOnce));
    assert!(matches!(
        next_event(&mut first).await,
        TransportEvent::Connected
    ));
    assert!(identities.trusted_hosts().unwrap().is_empty());
    drop(first);

    let mut remember = stored_password_attempt(
        &fixture,
        identities.clone(),
        SecretSource::Memory("fixture-password".into()),
    );
    wait_for_fingerprint(&mut remember, &fixture).await;
    assert!(remember.answer_host_key_decision(HostKeyDecision::Remember));
    assert!(matches!(
        next_event(&mut remember).await,
        TransportEvent::Connected
    ));
    let pin = remember.accepted_host_key().unwrap();
    assert_eq!(pin.fingerprint, fixture.fingerprint());
    drop(remember);

    let reopened = IdentityStore::new(profile.0.clone()).unwrap();
    let mut reconnect = stored_password_attempt(
        &fixture,
        reopened.clone(),
        SecretSource::Memory("fixture-password".into()),
    );
    assert!(matches!(
        next_event(&mut reconnect).await,
        TransportEvent::Connected
    ));
    assert_eq!(reconnect.accepted_host_key(), Some(pin.clone()));
    let endpoint = crate::auth::endpoint(fixture::HOST, fixture.port()).unwrap();
    assert!(
        reopened
            .forget_host(&endpoint, "wrong-expected-value")
            .is_err()
    );
    assert!(reopened.forget_host(&endpoint, &pin.fingerprint).unwrap());
    drop(reconnect);
    let mut again = stored_password_attempt(
        &fixture,
        reopened,
        SecretSource::Memory("fixture-password".into()),
    );
    wait_for_fingerprint(&mut again, &fixture).await;
}

#[tokio::test]
async fn process_diagnostic_uses_a_separate_exec_channel() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let snapshot = transport
        .diagnostic_client()
        .process_list(ProcessListQuery::new(ProcessSort::Mem, 20).unwrap())
        .await
        .unwrap();
    assert_eq!(snapshot.rows.len(), 2);
    assert_eq!(snapshot.rows[0].command, "fixture-process");
    drop(transport);
}

#[tokio::test]
async fn fixed_diagnostic_checks_stdout_and_ssh_receipts_independently() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));

    let diagnostics = transport.diagnostic_client();
    assert_eq!(
        diagnostics.service_status("sample.service").await.unwrap(),
        "Id=sample.service\n--- stderr ---\nrc_systemctl=0\n"
    );
    for unit in ["stderr-only.service", "no-exit.service"] {
        assert!(diagnostics.service_status(unit).await.is_err());
    }
}

#[tokio::test]
async fn shell_command_returns_separate_output_and_real_nonzero_exit_status() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(next_event(&mut transport).await, TransportEvent::Connected));
    let command = "printf synthetic-command-output; exit 7";
    let diagnostics = transport.diagnostic_client();
    let revoked = CancellationToken::new();
    revoked.cancel();
    assert!(diagnostics.approved_shell(command.into(), revoked).await.is_err());
    let result = diagnostics
        .approved_shell(command.into(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(result.exit_code, 7);
    assert_eq!(result.stdout, "synthetic-command-output");
    assert_eq!(result.stderr, "synthetic-command-warning");
}

#[tokio::test]
async fn sudo_service_sends_one_password_only_for_the_exact_stderr_prompt() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));

    let diagnostics = transport.diagnostic_client();
    let action = ServiceAction::Restart;
    let password = || zeroize::Zeroizing::new("fixturesudopassword".to_owned());
    let success = "服务操作已完成，远端服务状态已核实。";
    let ordinary = diagnostics
        .service_control("sample.service", action)
        .await
        .unwrap();
    assert!(ordinary.contains("Id=sample.service"));
    assert_eq!(fixture.sudo_requests_for_test(), 0);

    assert_eq!(
        diagnostics
            .service_control_with_sudo("sample.service", action, password())
            .await
            .unwrap(),
        success
    );
    assert_eq!(fixture.sudo_input_attempts_for_test(), 1);
    assert_eq!(
        diagnostics
            .service_control_with_sudo("sudo-no-password.service", action, password())
            .await
            .unwrap(),
        success
    );
    for unit in ["sudo-wrong-prompt.service", "sudo-duplicate-prompt.service"] {
        assert!(
            diagnostics
                .service_control_with_sudo(unit, action, password())
                .await
                .is_err()
        );
    }
    assert_eq!(fixture.sudo_input_attempts_for_test(), 1);

    let error = diagnostics
        .service_control_with_sudo(
            "sample.service",
            action,
            zeroize::Zeroizing::new("fixtureincorrect".into()),
        )
        .await
        .unwrap_err();
    assert!(!error.contains("fixtureincorrect"));
    assert!(!error.contains("myshelltool-sudo-"));
    assert_eq!(fixture.sudo_input_attempts_for_test(), 2);
    let error = diagnostics
        .service_control_with_sudo("sudo-echo.service", action, password())
        .await
        .unwrap_err();
    assert!(!error.contains("fixturesudopassword"));
    assert_eq!(fixture.sudo_input_attempts_for_test(), 3);
    assert!(
        diagnostics
            .service_control_with_sudo("sudo-missing-exit.service", action, password())
            .await
            .is_err()
    );
    assert_eq!(fixture.sudo_input_attempts_for_test(), 4);
}

#[tokio::test]
async fn dropping_sudo_reply_releases_the_channel_without_sending_password() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let diagnostics = transport.diagnostic_client();
    let waiting = {
        let diagnostics = diagnostics.clone();
        tokio::spawn(async move {
            diagnostics
                .service_control_with_sudo(
                    "sudo-cancel.service",
                    ServiceAction::Restart,
                    zeroize::Zeroizing::new("fixturesudopassword".into()),
                )
                .await
        })
    };
    tokio::time::timeout(TEST_TIMEOUT, async {
        while fixture.sudo_requests_for_test() == 0 {
            sleep(POLL_INTERVAL).await;
        }
    })
    .await
    .unwrap();
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    tokio::time::timeout(
        TEST_TIMEOUT,
        diagnostics.service_control("sample.service", ServiceAction::Restart),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fixture.sudo_input_attempts_for_test(), 0);
}

#[tokio::test]
async fn process_diagnostic_reports_busybox_degradation_and_missing_command() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    fixture.set_process_mode_for_test(1);
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let snapshot = transport
        .diagnostic_client()
        .process_list(ProcessListQuery::new(ProcessSort::Cpu, 20).unwrap())
        .await
        .unwrap();
    assert!(snapshot.degraded.is_some());
    drop(transport);

    fixture.set_process_mode_for_test(2);
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let error = transport
        .diagnostic_client()
        .process_list(ProcessListQuery::new(ProcessSort::Mem, 20).unwrap())
        .await
        .unwrap_err();
    assert!(error.contains("rc_chain=1"));
}

#[tokio::test]
async fn changed_host_key_blocks_both_approvals_and_never_authenticates() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let runtime = Handle::current();
    let previous = fixture::start_accepting_password(&runtime).unwrap();
    let current = fixture::start_accepting_password(&runtime).unwrap();
    let endpoint = crate::auth::endpoint(fixture::HOST, current.port()).unwrap();
    let old = AcceptedHostKey {
        algorithm: "ssh-ed25519".into(),
        fingerprint: previous.fingerprint().into(),
    };
    identities.verify_host(&endpoint, &old, true).unwrap();
    let mut transport = stored_password_attempt(
        &current,
        identities.clone(),
        SecretSource::Memory("fixture-password".into()),
    );
    assert!(matches!(next_event(&mut transport).await,
        TransportEvent::HostKey(HostKey { fingerprint, previous_fingerprint: Some(previous), can_remember: false, .. })
        if fingerprint == current.fingerprint() && previous == old.fingerprint
    ));
    assert!(!transport.answer_host_key_decision(HostKeyDecision::TrustOnce));
    assert!(!transport.answer_host_key_decision(HostKeyDecision::Remember));
    assert!(transport.answer_host_key_decision(HostKeyDecision::Reject));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Error(_)
    ));
    assert_eq!(authentication_attempts(&current), 0);
    assert_eq!(identities.trusted_hosts().unwrap()[0].key, old);
}

#[tokio::test]
async fn automatic_reconnect_rejects_a_pin_replaced_after_preflight_without_authentication() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let runtime = Handle::current();
    let previous = fixture::start_accepting_password(&runtime).unwrap();
    let current = fixture::start_accepting_password(&runtime).unwrap();
    let endpoint = crate::auth::endpoint(fixture::HOST, current.port()).unwrap();
    let previous = AcceptedHostKey {
        algorithm: "ssh-ed25519".into(),
        fingerprint: previous.fingerprint().into(),
    };
    let replacement = AcceptedHostKey {
        algorithm: "ssh-ed25519".into(),
        fingerprint: current.fingerprint().into(),
    };
    identities.verify_host(&endpoint, &previous, true).unwrap();
    let preflight = identities.find_host(&endpoint).unwrap().unwrap();
    identities
        .forget_host(&endpoint, &previous.fingerprint)
        .unwrap();
    identities
        .verify_host(&endpoint, &replacement, true)
        .unwrap();

    let connect = |expected| {
        spawn_reconnect(
            &runtime,
            options(&current),
            Authentication::password(SecretSource::Memory("fixture-password".into())),
            identities.clone(),
            Vec::new(),
            expected,
        )
    };
    let mut rejected = connect(preflight);
    assert!(
        matches!(next_event(&mut rejected).await, TransportEvent::Error(message) if message.contains("预检身份"))
    );
    assert!(rejected.accepted_host_key().is_none());
    assert_eq!(authentication_attempts(&current), 0);
    let mut accepted = connect(replacement.clone());
    assert!(matches!(
        next_event(&mut accepted).await,
        TransportEvent::Connected
    ));
    assert_eq!(accepted.accepted_host_key(), Some(replacement));
}

#[cfg(windows)]
#[tokio::test]
async fn verified_reconnect_uses_same_material_and_blocks_in_place_password_replacement() {
    let profile = TemporaryDirectory::new();
    let ids = IdentityStore::new(profile.0.clone()).unwrap();
    let credentials = ids.secret_store_for_asset_edit().unwrap();
    let reference = "reconnect-fixture:password";
    credentials
        .save(reference, "synthetic-first-credential")
        .unwrap();
    let fixture = fixture::start_reconnect_test(&Handle::current()).unwrap();
    let authentication = || Authentication::password(SecretSource::Stored(reference.into()));
    let mut first = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        authentication(),
        Some(ids.clone()),
    );
    wait_for_fingerprint(&mut first, &fixture).await;
    assert!(first.answer_host_key_decision(HostKeyDecision::Remember));
    assert!(matches!(
        next_event(&mut first).await,
        TransportEvent::Connected
    ));
    let evidence = first
        .reconnect_evidence()
        .expect("record exact authenticated material");
    fixture.interrupt_connections_for_test();
    loop {
        match next_event(&mut first).await {
            TransportEvent::Output(_) => {}
            TransportEvent::TransportLost => break,
            _ => panic!("abrupt loopback shutdown must be classified as a transport loss"),
        }
    }
    let reconnect = || {
        spawn_verified_reconnect(
            &Handle::current(),
            options(&fixture),
            authentication(),
            ids.clone(),
            Vec::new(),
            evidence.clone(),
        )
    };
    let mut retry = reconnect();
    assert!(matches!(
        next_event(&mut retry).await,
        TransportEvent::Connected
    ));
    assert_eq!(fixture.authentication_attempts_for_test(), 2);
    drop(retry);
    credentials
        .save(reference, "synthetic-second-credential")
        .unwrap();
    let mut rejected = reconnect();
    assert!(
        matches!(next_event(&mut rejected).await, TransportEvent::Error(message) if message.contains("凭据内容已改变"))
    );
    assert_eq!(
        fixture.authentication_attempts_for_test(),
        2,
        "replacement must send no additional authentication"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn verified_reconnect_rejects_replaced_jump_pin_before_any_peer_authenticates() {
    let profile = TemporaryDirectory::new();
    let ids = IdentityStore::new(profile.0.clone()).unwrap();
    let credentials = ids.secret_store_for_asset_edit().unwrap();
    credentials.save("jump:password", "synthetic-jump").unwrap();
    credentials
        .save("target:password", "synthetic-target")
        .unwrap();
    let runtime = Handle::current();
    let target = fixture::start_accepting_password(&runtime).unwrap();
    let jump = fixture::start_forwarding(&runtime, target.port()).unwrap();
    let replacement = fixture::start_accepting_password(&runtime).unwrap();
    let pin = |fixture: &fixture::Fixture| AcceptedHostKey {
        algorithm: "ssh-ed25519".into(),
        fingerprint: fixture.fingerprint().into(),
    };
    let jump_endpoint = endpoint(fixture::HOST, jump.port()).unwrap();
    ids.verify_host(&jump_endpoint, &pin(&jump), true).unwrap();
    ids.verify_host(
        &endpoint(fixture::HOST, target.port()).unwrap(),
        &pin(&target),
        true,
    )
    .unwrap();
    let auth = || Authentication::password(SecretSource::Stored("target:password".into()));
    let route = || {
        vec![JumpHost {
            host: fixture::HOST.into(),
            port: jump.port(),
            username: fixture::USERNAME.into(),
            authentication: Authentication::password(SecretSource::Stored("jump:password".into())),
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        }]
    };
    let mut first = spawn_with_jump_chain(&runtime, options(&target), auth(), ids.clone(), route());
    assert!(matches!(
        next_event(&mut first).await,
        TransportEvent::Connected
    ));
    let proof = first.reconnect_evidence().unwrap();
    drop(first);
    ids.forget_host(&jump_endpoint, jump.fingerprint()).unwrap();
    ids.verify_host(&jump_endpoint, &pin(&replacement), true)
        .unwrap();
    let mut retry =
        spawn_verified_reconnect(&runtime, options(&target), auth(), ids, route(), proof);
    assert!(
        matches!(next_event(&mut retry).await, TransportEvent::Error(message) if message.contains("跳板主机信任已改变"))
    );
    assert_eq!(
        authentication_attempts(&jump),
        1,
        "no authentication on the changed route"
    );
    assert_eq!(authentication_attempts(&target), 1);
    assert_eq!(authentication_attempts(&replacement), 0);
}

#[tokio::test]
async fn corrupt_host_store_is_preserved_and_blocks_authentication() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let path = profile.0.join("known-hosts.json");
    let corrupt = br#"{"127.0.0.1:22":null}"#;
    std::fs::write(&path, corrupt).unwrap();
    let fixture = fixture::start_accepting_password(&Handle::current()).unwrap();
    let mut transport = stored_password_attempt(
        &fixture,
        identities,
        SecretSource::Memory("fixture-password".into()),
    );
    assert!(
        matches!(next_event(&mut transport).await, TransportEvent::Error(message)
        if message.contains("主机信任记录"))
    );
    assert_eq!(authentication_attempts(&fixture), 0);
    assert_eq!(std::fs::read(path).unwrap(), corrupt);
}

#[cfg(windows)]
#[tokio::test]
async fn protected_credential_store_uses_dpapi_and_rejects_legacy_without_migration() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let secret = format!("fixture-{:032x}", rand::random::<u128>());
    let id = "loopback-1:password";
    identities
        .secret_store_for_asset_edit()
        .unwrap()
        .save(id, &secret)
        .unwrap();
    let path = profile.0.join("credentials/loopback-1password.cred");
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"DPAPI1"));
    assert!(
        !bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );
    assert!(identities.credential_exists(id).unwrap());
    let fixture = fixture::start_accepting_password(&Handle::current()).unwrap();
    let mut transport = stored_password_attempt(
        &fixture,
        identities.clone(),
        SecretSource::Stored(id.into()),
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    drop(transport);

    let legacy = b"fixture bytes without a protected envelope";
    std::fs::write(&path, legacy).unwrap();
    assert!(identities.credential_exists(id).is_err());
    let mut transport =
        stored_password_attempt(&fixture, identities, SecretSource::Stored(id.into()));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Error(_)
    ));
    assert_eq!(authentication_attempts(&fixture), 1);
    assert_eq!(std::fs::read(path).unwrap(), legacy);
}

#[tokio::test]
async fn encrypted_private_key_file_authenticates_only_after_host_decision() {
    use crate::auth::{AuthMethod, PrivateKeySource};
    use rand::rngs::OsRng;
    use russh::keys::ssh_key::{Algorithm, LineEnding, PrivateKey};

    let profile = TemporaryDirectory::new();
    let key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
    let public = key.public_key().clone();
    let fixture = fixture::start_accepting_public_key(&Handle::current(), public).unwrap();
    let passphrase = format!("fixture-{:032x}", rand::random::<u128>());
    let encrypted = key
        .encrypt(&mut OsRng, &passphrase)
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let key_file = profile.0.join("loopback_key");
    std::fs::write(&key_file, encrypted.as_bytes()).unwrap();
    let mut transport = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        Authentication {
            method: AuthMethod::PrivateKey,
            password: None,
            private_key: Some(PrivateKeySource::File(key_file)),
            passphrase: Some(SecretSource::Memory(passphrase)),
            keyboard_fallback: false,
        },
        None,
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert_eq!(authentication_attempts(&fixture), 0);
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn dpapi_managed_private_key_and_passphrase_authenticate() {
    use crate::auth::{AuthMethod, PrivateKeySource};
    use rand::rngs::OsRng;
    use russh::keys::ssh_key::{Algorithm, LineEnding, PrivateKey};
    use zeroize::Zeroizing;

    let profile = TemporaryDirectory::new();
    let identity = IdentityStore::new(profile.0.clone()).unwrap();
    let key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
    let fixture =
        fixture::start_accepting_public_key(&Handle::current(), key.public_key().clone()).unwrap();
    let passphrase = Zeroizing::new(format!("fixture-{:032x}", rand::random::<u128>()));
    let cipher = key
        .encrypt(&mut OsRng, passphrase.as_bytes())
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let secrets = identity.secret_store_for_asset_edit().unwrap();
    secrets.save("managed:private_key", &cipher).unwrap();
    secrets.save("managed:passphrase", &passphrase).unwrap();
    let mut transport = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        Authentication {
            method: AuthMethod::PrivateKey,
            password: None,
            private_key: Some(PrivateKeySource::Stored("managed:private_key".into())),
            passphrase: Some(SecretSource::Stored("managed:passphrase".into())),
            keyboard_fallback: false,
        },
        Some(identity),
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn publickey_password_requires_both_stored_factors_before_opening_a_pty() {
    use crate::auth::{AuthMethod, PrivateKeySource};
    use rand::rngs::OsRng;
    use russh::keys::ssh_key::{Algorithm, LineEnding, PrivateKey};

    let profile = TemporaryDirectory::new();
    let identity = IdentityStore::new(profile.0.clone()).unwrap();
    let secrets = identity.secret_store_for_asset_edit().unwrap();
    let key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
    let passphrase = "synthetic-key-passphrase";
    let encrypted = key
        .encrypt(&mut OsRng, passphrase)
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    secrets.save("two-factor:private_key", &encrypted).unwrap();
    secrets.save("two-factor:passphrase", passphrase).unwrap();
    secrets
        .save("two-factor:password", "synthetic-second-factor")
        .unwrap();
    secrets
        .save("two-factor-wrong:password", "synthetic-wrong-second-factor")
        .unwrap();
    let fixture =
        fixture::start_publickey_password(&Handle::current(), key.public_key().clone()).unwrap();
    let authentication = |password_reference: Option<&str>| Authentication {
        method: AuthMethod::PrivateKey,
        password: password_reference.map(|id| SecretSource::Stored(id.into())),
        private_key: Some(PrivateKeySource::Stored("two-factor:private_key".into())),
        passphrase: Some(SecretSource::Stored("two-factor:passphrase".into())),
        keyboard_fallback: false,
    };

    let mut missing = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        authentication(None),
        Some(identity.clone()),
    );
    wait_for_fingerprint(&mut missing, &fixture).await;
    assert!(missing.answer_host_key_decision(HostKeyDecision::TrustOnce));
    assert!(matches!(
        next_event(&mut missing).await,
        TransportEvent::Error(_)
    ));
    assert_eq!(fixture.shell_requests_for_test(), 0);
    assert_eq!(fixture.auth_order_for_test(), vec!["publickey"]);

    let mut wrong = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        authentication(Some("two-factor-wrong:password")),
        Some(identity.clone()),
    );
    wait_for_fingerprint(&mut wrong, &fixture).await;
    assert!(wrong.answer_host_key_decision(HostKeyDecision::TrustOnce));
    let wrong_result = next_event(&mut wrong).await;
    assert!(
        matches!(wrong_result, TransportEvent::Error(_)),
        "wrong factor must fail, got {wrong_result:?}"
    );
    assert_eq!(fixture.shell_requests_for_test(), 0);
    assert_eq!(
        fixture.auth_order_for_test(),
        vec!["publickey", "publickey", "password"]
    );

    let mut accepted = spawn_authenticated(
        &Handle::current(),
        options(&fixture),
        authentication(Some("two-factor:password")),
        Some(identity),
    );
    wait_for_fingerprint(&mut accepted, &fixture).await;
    assert!(accepted.answer_host_key_decision(HostKeyDecision::TrustOnce));
    assert!(matches!(
        next_event(&mut accepted).await,
        TransportEvent::Connected
    ));
    assert_eq!(fixture.shell_requests_for_test(), 1);
    assert_eq!(
        fixture.auth_order_for_test(),
        vec![
            "publickey",
            "publickey",
            "password",
            "publickey",
            "password"
        ]
    );
    assert_eq!(fixture.public_key_attempts_for_test(), 3);
    assert_eq!(fixture.password_attempts_for_test(), 2);
}

#[cfg(windows)]
#[tokio::test]
async fn ssh_agent_signs_over_an_isolated_memory_pipe() {
    use rand::rngs::OsRng;
    use russh::keys::{
        agent::{client::AgentClient, server},
        ssh_key::{Algorithm, PrivateKey},
    };
    use std::collections::HashSet;

    let key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
    let fixture =
        fixture::start_accepting_public_key(&Handle::current(), key.public_key().clone()).unwrap();
    let (client_stream, server_stream) = tokio::io::duplex(32 * 1024);
    server::serve(tokio_stream::once(Ok(server_stream)), ())
        .await
        .unwrap();
    let mut agent = AgentClient::connect(client_stream);
    agent.add_identity(&key, &[]).await.unwrap();
    drop(key);

    let (events, mut receiver) = mpsc::channel(2);
    let stop = CancellationToken::new();
    let verify = HostVerification::new(
        crate::auth::endpoint(fixture::HOST, fixture.port()).unwrap(),
        None,
    );
    let handler = SshHandler::new(
        events,
        stop.clone(),
        InboundChannels::default(),
        verify.clone(),
    );
    let connect = async {
        let mut ssh = client::connect(
            Arc::new(client::Config::default()),
            (fixture::HOST, fixture.port()),
            handler,
        )
        .await
        .unwrap();
        assert_eq!(
            verify.confirm_signed_key(&stop).await.unwrap().fingerprint,
            fixture.fingerprint()
        );
        assert!(
            authenticate::try_agent_keys(
                &mut ssh,
                fixture::USERNAME,
                &mut agent,
                &mut HashSet::new()
            )
            .await
            .unwrap()
        );
        ssh.disconnect(Disconnect::ByApplication, "", "")
            .await
            .unwrap();
    };
    let approve = async {
        let Some(WorkerEvent::ConfirmHostKey { key, answer }) = receiver.recv().await else {
            panic!("expected isolated agent host key challenge");
        };
        assert_eq!(key.fingerprint, fixture.fingerprint());
        assert!(answer.send(HostKeyDecision::TrustOnce).is_ok());
    };
    timeout(TEST_TIMEOUT, async {
        tokio::join!(connect, approve);
    })
    .await
    .unwrap();
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[tokio::test]
async fn keyboard_interactive_delivers_each_challenge_and_masks_server_requested_secrets() {
    use crate::auth::AuthMethod;
    let runtime = Handle::current();
    let fixture = fixture::start_keyboard_fixture(&runtime).unwrap();
    let create = || {
        spawn_authenticated(
            &runtime,
            options(&fixture),
            Authentication {
                method: AuthMethod::KeyboardInteractive,
                password: None,
                private_key: None,
                passphrase: None,
                keyboard_fallback: false,
            },
            None,
        )
    };

    let mut transport = create();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(!transport.answer_keyboard_interactive(Some(vec!["too early".into()])));
    assert!(transport.answer_host_key(true));
    assert!(matches!(next_event(&mut transport).await,
        TransportEvent::KeyboardInteractive(challenge) if challenge.prompts.len() == 1 && !challenge.prompts[0].echo));
    assert!(!transport.answer_keyboard_interactive(Some(Vec::new())));
    assert!(transport.answer_keyboard_interactive(Some(vec!["one".into()])));
    assert!(matches!(next_event(&mut transport).await,
        TransportEvent::KeyboardInteractive(challenge) if challenge.prompts.len() == 1 && challenge.prompts[0].echo));
    assert!(transport.answer_keyboard_interactive(Some(vec!["two".into()])));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    drop(transport);

    let mut cancelled = create();
    wait_for_fingerprint(&mut cancelled, &fixture).await;
    assert!(cancelled.answer_host_key(true));
    assert!(matches!(
        next_event(&mut cancelled).await,
        TransportEvent::KeyboardInteractive(_)
    ));
    assert!(cancelled.answer_keyboard_interactive(None));
    assert!(matches!(
        next_event(&mut cancelled).await,
        TransportEvent::Error(_)
    ));
}

async fn wait_for_fingerprint(transport: &mut TransportHandle, fixture: &fixture::Fixture) {
    assert!(matches!(
        next_event(transport).await,
        TransportEvent::HostKey(HostKey { algorithm, fingerprint, .. })
            if algorithm == "ssh-ed25519" && fingerprint == fixture.fingerprint()
    ));
}

async fn collect_output(
    transport: &mut TransportHandle,
    is_complete: impl Fn(&[u8]) -> bool,
) -> Vec<u8> {
    timeout(TEST_TIMEOUT, async {
        let mut output = Vec::new();
        loop {
            match next_event(transport).await {
                TransportEvent::Output(bytes) => output.extend(bytes),
                event => panic!("expected SSH terminal output, got {event:?}"),
            }
            if is_complete(&output) {
                return output;
            }
        }
    })
    .await
    .expect("expected complete terminal output")
}

#[tokio::test]
async fn rejecting_fingerprint_never_authenticates() {
    let runtime = Handle::current();
    let fixture = fixture::start_accepting_password(&runtime).unwrap();
    let mut options = options(&fixture);
    options.password = Some(rand::random::<u128>().to_string());
    let mut transport = spawn(&runtime, options);
    assert!(!transport.answer_host_key(true));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert_eq!(authentication_attempts(&fixture), 0);
    assert!(transport.answer_host_key(false));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Error(message) if message == "未接受 SSH 主机密钥"
    ));
    wait_until("rejected fixture connection to close", || {
        terminated_sessions(&fixture) == 1
    })
    .await;
    assert_eq!(authentication_attempts(&fixture), 0);
}

#[tokio::test]
async fn password_authentication_only_starts_after_approval() {
    let runtime = Handle::current();
    let fixture = fixture::start_accepting_password(&runtime).unwrap();
    let mut options = options(&fixture);
    options.password = Some(rand::random::<u128>().to_string());
    let mut transport = spawn(&runtime, options);
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert_eq!(authentication_attempts(&fixture), 0);
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[tokio::test]
async fn approving_fingerprint_allows_a_pty_roundtrip_resize_and_close() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert_eq!(authentication_attempts(&fixture), 0);
    assert!(transport.answer_host_key(true));
    assert!(!transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(authentication_attempts(&fixture), 1);
    let welcome = collect_output(&mut transport, |bytes| bytes.ends_with(b"[PTY 80x24]\r\n")).await;
    assert!(welcome.starts_with(b"\x1b[1;36mSSH "));

    let bytes = b"\x1b[31m\xef\xbb\xbf\x00\xff\x1b[0m".repeat(8000);
    for chunk in bytes.chunks(MAX_INPUT_BYTES) {
        assert_eq!(transport.try_send_input(chunk), Ok(()));
    }
    assert_eq!(
        collect_output(&mut transport, |output| output.len() >= bytes.len()).await,
        bytes,
    );

    transport.resize(TerminalSize {
        columns: 132,
        rows: 45,
    });
    assert_eq!(
        collect_output(&mut transport, |bytes| bytes.ends_with(b"[PTY 132x45]\r\n")).await,
        b"\r\n[PTY 132x45]\r\n",
    );
    transport.close();
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Closed
    ));
    wait_until("connected fixture session to close", || {
        terminated_sessions(&fixture) == 1
    })
    .await;

    let mut reconnect = spawn(&runtime, options(&fixture));
    wait_for_fingerprint(&mut reconnect, &fixture).await;
    assert_eq!(authentication_attempts(&fixture), 1);
    drop(reconnect);
    wait_until("reconnect socket to close", || {
        terminated_sessions(&fixture) == 2
    })
    .await;
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[tokio::test]
async fn cancellation_invalidates_the_pending_answer_and_bounds_preconnection_input() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    for _ in 0..INPUT_QUEUE_CAPACITY {
        assert_eq!(transport.try_send_input(b"x"), Ok(()));
    }
    assert_eq!(transport.try_send_input(b"x"), Err(InputError::Full));
    assert_eq!(
        transport.try_send_input(&vec![0; MAX_INPUT_BYTES + 1]),
        Err(InputError::TooLarge)
    );
    transport.close();
    assert!(!transport.answer_host_key(true));
    assert_eq!(transport.try_send_input(b"x"), Err(InputError::Closed));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Closed
    ));
    wait_until("unapproved fixture connection to close", || {
        terminated_sessions(&fixture) == 1
    })
    .await;
    assert_eq!(authentication_attempts(&fixture), 0);
}

#[tokio::test]
async fn close_releases_the_socket_while_output_queue_is_full() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));

    let chunk = vec![b'x'; MAX_INPUT_BYTES];
    for _ in 0..INPUT_QUEUE_CAPACITY {
        assert_eq!(transport.try_send_input(&chunk), Ok(()));
    }
    wait_until("the terminal output queue to fill", || {
        transport.events.capacity() == 0
    })
    .await;
    transport.close();
    wait_until("fixture session to close under backpressure", || {
        terminated_sessions(&fixture) == 1
    })
    .await;
    timeout(TEST_TIMEOUT, async {
        loop {
            match next_event(&mut transport).await {
                TransportEvent::Output(_) => {}
                TransportEvent::Closed => break,
                event => panic!("expected the terminal to close, got {event:?}"),
            }
        }
    })
    .await
    .expect("closed after the remaining output events");
}

#[tokio::test]
async fn dropping_the_fixture_stops_the_listener_and_active_connection() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let port = fixture.port();
    let mut transport = spawn(&runtime, options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let observations = fixture.observations.clone();
    drop(fixture);
    timeout(TEST_TIMEOUT, async {
        loop {
            match next_event(&mut transport).await {
                TransportEvent::Output(_) => {}
                TransportEvent::TransportLost => break,
                event => panic!("expected fixture shutdown to close the terminal, got {event:?}"),
            }
        }
    })
    .await
    .expect("fixture shutdown should close the connection");
    wait_until("fixture session to finish shutting down", || {
        observations.terminated_sessions.load(Ordering::SeqCst) == 1
    })
    .await;
    assert!(TcpStream::connect((fixture::HOST, port)).await.is_err());
}

#[tokio::test]
async fn sftp_uses_the_authenticated_pty_session_and_transfers_without_overwriting() {
    use crate::files::{
        EntryKind, FileError, TransferControl, create_local_dir, list_local, read_local, stat_local,
    };
    let directory = TemporaryDirectory::new();

    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));

    assert_eq!(files.canonicalize(".").await.unwrap(), "/demo");
    let listing = files.list(None).await.unwrap();
    assert_eq!(listing.path, "/demo");
    #[cfg(all(feature = "desktop", feature = "mcp"))]
    {
        let disk = files.sample_mcp_disk_capacity("/demo").await.unwrap();
        assert_eq!(
            (disk.total_bytes, disk.used_bytes, disk.available_bytes),
            (51200, 35840, 10240)
        );
        assert!(disk.sampled_at_ms.is_some());
        assert!(
            files
                .sample_mcp_disk_capacity("/demo/跳过的链接")
                .await
                .is_err()
        );
        assert!(
            files
                .sample_mcp_disk_capacity("/demo/hello.txt")
                .await
                .is_err()
        );
    }
    assert!(
        listing
            .entries
            .iter()
            .any(|entry| entry.name == "示例" && entry.kind == EntryKind::Directory)
    );
    assert_eq!(files.stat("/demo/missing").await.unwrap(), None);
    let readme = files.read_file("/demo/hello.txt", 100).await.unwrap();
    assert_eq!(readme, "SSH 回环示例文件\n".as_bytes());
    #[cfg(all(feature = "desktop", feature = "mcp"))]
    {
        let (bytes, canonical) = files
            .read_verified_preview("/demo/hello.txt", 100)
            .await
            .unwrap();
        let approved = crate::mcp::TextPreview::new(
            "/demo/hello.txt".into(),
            canonical.as_deref().unwrap(),
            String::from_utf8(bytes).unwrap(),
        )
        .unwrap();
        assert_eq!(approved.path(), "/demo/hello.txt");
        assert_eq!(approved.page(0, 100).unwrap(), "SSH 回环示例文件\n");
    }
    assert!(files.read_file("/demo/hello.txt", 3).await.is_err());
    assert_eq!(
        files
            .stat("/demo/hello.txt")
            .await
            .unwrap()
            .unwrap()
            .permissions,
        Some(0o600)
    );
    #[cfg(feature = "desktop")]
    {
        assert_eq!(
            files
                .list_terminal_directory("/demo/示例")
                .await
                .unwrap()
                .path,
            "/demo/示例"
        );
        assert!(
            files
                .list_terminal_directory("/demo/../demo")
                .await
                .is_err()
        );
        assert!(
            files
                .list_terminal_directory("/demo/跳过的链接")
                .await
                .is_err()
        );
        assert!(
            files
                .list_terminal_directory("/demo/hello.txt")
                .await
                .is_err()
        );
        assert_eq!(
            files.read_link("/demo/跳过的链接").await.unwrap(),
            "/demo/示例"
        );
        assert!(files.read_link("/demo/hello.txt").await.is_err());
    }
    files.create_dir("/demo/新目录").await.unwrap();
    assert_eq!(
        files.create_dir("/demo/新目录").await,
        Err(FileError::Conflict)
    );
    assert!(
        files
            .list(Some("/demo/新目录"))
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    assert_eq!(authentication_attempts(&fixture), 1);

    let pty_input = b"file-channel-did-not-replace-terminal";
    transport.try_send_input(pty_input).unwrap();
    let echoed = collect_output(&mut transport, |bytes| bytes.ends_with(pty_input)).await;
    assert!(echoed.ends_with(pty_input));

    let data = (0..131_088u32).map(|n| (n & 255) as u8).collect::<Vec<_>>();
    let source_path = directory.0.join("source.bin");
    let target_path = directory.0.join("target.bin");
    let subfolder = directory.0.join("new-local-dir");
    let remote_path = "/demo/新目录/上传.bin";
    std::fs::write(&source_path, &data).unwrap();
    create_local_dir(&subfolder).await.unwrap();
    assert_eq!(create_local_dir(&subfolder).await, Err(FileError::Conflict));
    assert!(
        list_local(Some(&directory.0))
            .await
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.name == "new-local-dir")
    );
    let (progress, received_progress) = watch::channel(Default::default());

    let uploaded = files
        .upload(
            &source_path,
            remote_path,
            TransferControl {
                progress: Some(progress),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(uploaded, data.len() as u64);
    assert_eq!(received_progress.borrow().transferred, uploaded);
    let existing = files
        .upload(&source_path, remote_path, TransferControl::default())
        .await;
    assert_eq!(existing, Err(FileError::Conflict));
    let size = files
        .download(remote_path, &target_path, TransferControl::default())
        .await
        .unwrap();
    assert_eq!(size, uploaded);
    assert_eq!(stat_local(&target_path).await.unwrap().unwrap().size, size);
    assert_eq!(read_local(&target_path, data.len()).await.unwrap(), data);
    assert_eq!(
        files
            .download("/demo/hello.txt", &target_path, TransferControl::default())
            .await,
        Err(FileError::Conflict)
    );
    assert_eq!(read_local(&target_path, data.len()).await.unwrap(), data);

    let cancelled = TransferControl::default();
    cancelled.cancel.cancel();
    assert_eq!(
        files
            .upload(&source_path, "/demo/not-created", cancelled)
            .await,
        Err(FileError::Cancelled)
    );
    assert_eq!(files.stat("/demo/not-created").await.unwrap(), None);
    assert!(
        files
            .list(Some("/demo/新目录"))
            .await
            .unwrap()
            .entries
            .iter()
            .all(|entry| !entry.name.ends_with(".transfer"))
    );
    assert!(
        list_local(Some(&directory.0))
            .await
            .unwrap()
            .entries
            .iter()
            .all(|entry| !entry.name.ends_with(".transfer"))
    );
    transport.close();
    assert_eq!(files.list(None).await, Err(FileError::Disconnected));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Closed
    ));
}

#[cfg(feature = "desktop")]
#[tokio::test]
async fn permission_update_uses_the_selected_handle_and_rejects_a_stale_review() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let path = "/demo/hello.txt";
    let file = files.stat(path).await.unwrap().unwrap();
    assert_eq!(file.permissions, Some(0o600));
    assert!(file.modified.is_some());
    let stale = files.review_remote_permissions(&file, 0o644).await.unwrap();
    let replacement = files.review_remote_permissions(&file, 0o640).await.unwrap();
    assert_eq!(replacement.previous(), 0o600);
    replacement.apply().await.unwrap();
    assert_eq!(stale.apply().await, Err(crate::files::FileError::Conflict));
    assert_eq!(
        files.stat(path).await.unwrap().unwrap().permissions,
        Some(0o640)
    );
    assert!(files.review_remote_permissions(&file, 0o600).await.is_err());
    assert!(
        files
            .review_remote_permissions(&file, 0o4755)
            .await
            .is_err()
    );
    let link = files.stat("/demo/跳过的链接").await.unwrap().unwrap();
    assert!(files.review_remote_permissions(&link, 0o644).await.is_err());
    let directory = files.stat("/demo/示例").await.unwrap().unwrap();
    assert!(
        files
            .review_remote_permissions(&directory, 0o644)
            .await
            .is_err()
    );
    assert_eq!(
        files.read_file(path, 100).await.unwrap(),
        "SSH 回环示例文件\n".as_bytes()
    );
}

#[tokio::test]
async fn sftp_tree_skips_symlinks_and_preserves_existing_destinations() {
    use crate::files::{FileError, TransferControl, join_remote_path, list_local_below};

    let directory = TemporaryDirectory::new();
    let other_directory = TemporaryDirectory::new();
    assert!(
        list_local_below(&directory.0, &other_directory.0)
            .await
            .is_err()
    );
    assert!(join_remote_path("/demo", "../escape").is_err());
    let source = directory.0.join("source");
    let nested = source.join("层");
    let empty = nested.join("空目录");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(nested.join("mock.txt"), b"unchanged").unwrap();

    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));

    let upload_root = "/demo/new-tree";
    let uploaded = files
        .upload_tree(&source, upload_root, TransferControl::default())
        .await
        .unwrap();
    assert_eq!(uploaded.files_completed, 1);
    assert_eq!(uploaded.bytes, 9);
    assert!(
        files
            .list(Some("/demo/new-tree/层/空目录"))
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    let request = files
        .upload_tree(&source, upload_root, TransferControl::default())
        .await
        .unwrap_err();
    assert_eq!(request.error, FileError::Conflict);
    assert_eq!(request.summary.files_completed, 0);
    assert_eq!(
        files
            .read_file("/demo/new-tree/层/mock.txt", 100)
            .await
            .unwrap(),
        b"unchanged"
    );

    let destination = directory.0.join("download");
    let downloaded = files
        .download_tree("/demo", &destination, TransferControl::default())
        .await
        .unwrap();
    assert_eq!(downloaded.files_total, 2);
    assert_eq!(downloaded.files_completed, 2);
    assert_eq!(downloaded.symlinks_skipped, 1);
    assert!(!destination.join("跳过的链接").exists());
    assert_eq!(
        std::fs::read(destination.join("new-tree/层/mock.txt")).unwrap(),
        b"unchanged"
    );
    assert_eq!(
        files
            .download_tree("/demo", &destination, TransferControl::default())
            .await
            .unwrap_err()
            .error,
        FileError::Conflict
    );

    let invalid = directory.0.join("linked-directory");
    assert!(
        files
            .download_tree("/demo/跳过的链接", &invalid, TransferControl::default())
            .await
            .is_err()
    );
    assert!(!invalid.exists());
    let cancelled = TransferControl::default();
    cancelled.cancel.cancel();
    let result = files
        .download_tree("/demo", &invalid, cancelled)
        .await
        .unwrap_err();
    assert_eq!(result.error, FileError::Cancelled);
    assert!(!invalid.exists());
}

mod tree_concurrency;

#[tokio::test]
async fn cancelling_directory_download_preserves_committed_files_without_publishing_remaining_files()
 {
    use crate::files::{FileError, TransferControl};

    let directory = TemporaryDirectory::new();
    let source = directory.0.join("upload-source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("a.txt"), b"first").unwrap();
    std::fs::write(source.join("b.bin"), vec![0x5a; 128 * 1024]).unwrap();

    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    files
        .upload_tree(&source, "/demo/cancel-tree", TransferControl::default())
        .await
        .unwrap();

    let destination = directory.0.join("cancel-destination");
    let (progress, mut observed) = watch::channel(Default::default());
    let cancel = CancellationToken::new();
    let action = files.download_tree(
        "/demo/cancel-tree",
        &destination,
        TransferControl {
            cancel: cancel.clone(),
            progress: Some(progress),
            slots: Some(crate::files::TransferSlots::new(1)),
            ..Default::default()
        },
    );
    let stop_after_first_file = async {
        while observed.changed().await.is_ok() {
            if observed.borrow().transferred >= 5 {
                cancel.cancel();
                break;
            }
        }
    };
    let (outcome, ()) = tokio::join!(action, stop_after_first_file);
    let failure = outcome.unwrap_err();
    assert_eq!(failure.error, FileError::Cancelled);
    assert_eq!(failure.summary.files_completed, 1);
    assert_eq!(failure.summary.files_total, 2);
    assert_eq!(std::fs::read(destination.join("a.txt")).unwrap(), b"first");
    assert!(!destination.join("b.bin").exists());
    assert_eq!(std::fs::read_dir(destination).unwrap().count(), 1);
}

#[tokio::test]
async fn monitoring_has_a_separate_channel_and_stops_without_closing_files_or_terminal() {
    use crate::files::FileError;

    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(files.list(None).await.unwrap().path, "/demo");

    let monitor = transport.monitor_client();
    let initial = monitor.sample().await.unwrap();
    assert_eq!(initial.cpu_cores, 1);
    assert_eq!(initial.mem_total, 1_073_741_824);
    assert_eq!(initial.mem_used, 268_435_456);
    assert_eq!(initial.cpu_usage, None);
    assert_eq!(initial.net_rx_bytes_per_sec, None);
    let next = monitor.sample().await.unwrap();
    assert!((next.cpu_usage.unwrap() - 33.333_33).abs() < 0.01);
    assert!(next.net_tx_bytes_per_sec.is_some_and(|rate| rate > 0));
    assert!(next.disk_write_bytes_per_sec.is_some_and(|rate| rate > 0));
    monitor.close();
    assert_eq!(monitor.sample().await, Err(FileError::Disconnected));
    assert_eq!(files.list(None).await.unwrap().path, "/demo");
    let retry = transport.monitor_client();
    assert_eq!(retry.sample().await.unwrap().cpu_usage, None);
    drop(retry);

    let input = b"pty-is-alive-after-monitor-close";
    transport.try_send_input(input).unwrap();
    assert!(
        collect_output(&mut transport, |output| output.ends_with(input))
            .await
            .ends_with(input)
    );
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[tokio::test]
async fn unexpected_server_stop_disconnects_files_monitor_and_terminal() {
    use crate::files::FileError;

    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut transport = spawn(&runtime, options(&fixture));
    let files = transport.file_client();
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    assert_eq!(files.list(None).await.unwrap().path, "/demo");
    let monitor = transport.monitor_client();
    assert!(monitor.sample().await.is_ok());
    drop(fixture);
    loop {
        match next_event(&mut transport).await {
            TransportEvent::TransportLost => break,
            TransportEvent::Output(_) => {}
            event => panic!("unexpected event after server stop: {event:?}"),
        }
    }
    assert_eq!(files.list(None).await, Err(FileError::Disconnected));
    assert_eq!(monitor.sample().await, Err(FileError::Disconnected));
}

#[tokio::test]
async fn proxy_jump_requires_a_known_identity_before_opening_the_target() {
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let runtime = Handle::current();
    let target = fixture::start_accepting_password(&runtime).unwrap();
    let jump = fixture::start_forwarding(&runtime, target.port()).unwrap();
    let chain = || {
        vec![JumpHost {
            host: fixture::HOST.into(),
            port: jump.port(),
            username: fixture::USERNAME.into(),
            authentication: Authentication::password(SecretSource::Memory("jump-fixture".into())),
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        }]
    };
    let target_auth = || Authentication::password(SecretSource::Memory("target-fixture".into()));
    let mut denied = spawn_with_jump_chain(
        &runtime,
        options(&target),
        target_auth(),
        identities.clone(),
        chain(),
    );
    assert!(matches!(
        next_event(&mut denied).await,
        TransportEvent::Error(message) if message.contains("中转 SSH 主机密钥")
    ));
    assert_eq!(authentication_attempts(&jump), 0);
    assert_eq!(authentication_attempts(&target), 0);

    identities
        .verify_host(
            &crate::auth::endpoint(fixture::HOST, jump.port()).unwrap(),
            &AcceptedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: jump.fingerprint().into(),
            },
            true,
        )
        .unwrap();
    let mut connected = spawn_with_jump_chain(
        &runtime,
        options(&target),
        target_auth(),
        identities,
        chain(),
    );
    wait_for_fingerprint(&mut connected, &target).await;
    assert_eq!(authentication_attempts(&jump), 1);
    assert_eq!(authentication_attempts(&target), 0);
    assert!(connected.answer_host_key(true));
    assert!(matches!(
        next_event(&mut connected).await,
        TransportEvent::Connected
    ));
    assert_eq!(
        connected.accepted_host_key().unwrap().fingerprint,
        target.fingerprint()
    );
    assert_eq!(
        connected.file_client().list(None).await.unwrap().path,
        "/demo"
    );
    connected.try_send_input(b"proxy-jump-pty").unwrap();
    collect_output(&mut connected, |buffer| buffer.ends_with(b"proxy-jump-pty")).await;
    connected.close();
    assert!(matches!(
        next_event(&mut connected).await,
        TransportEvent::Closed
    ));
    wait_until("jump and target connections to close", || {
        terminated_sessions(&jump) >= 2 && terminated_sessions(&target) >= 1
    })
    .await;
}

#[tokio::test]
async fn same_session_local_tcp_forward_uses_a_random_loopback_listener_and_supports_half_close() {
    use tokio::io::AsyncReadExt;

    let echo = tokio::net::TcpListener::bind((fixture::HOST, 0))
        .await
        .unwrap();
    let service_port = echo.local_addr().unwrap().port();
    let echo = tokio::spawn(async move {
        let (mut connection, _) = echo.accept().await.unwrap();
        let mut buffer = Vec::new();
        connection.read_to_end(&mut buffer).await.unwrap();
        connection.write_all(&buffer).await.unwrap();
        connection.shutdown().await.unwrap();
    });
    let runtime = Handle::current();
    let fixture = fixture::start_forwarding(&runtime, service_port).unwrap();
    let mut transport = spawn_authenticated(
        &runtime,
        options(&fixture),
        Authentication::password(SecretSource::Memory("forward-fixture".into())),
        None,
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let client = transport.tunnel_client();
    let tunnel = client
        .local_forward(LocalForwardOptions {
            listen_port: 0,
            destination_host: fixture::HOST.into(),
            destination_port: service_port,
        })
        .await
        .unwrap();
    let local = tunnel.local_address();
    assert!(local.ip().is_loopback());
    assert_ne!(local.port(), 0);
    let result = timeout(TEST_TIMEOUT, async {
        let mut forwarded = TcpStream::connect(local).await.unwrap();
        let message = "TCP 转发数据".as_bytes();
        forwarded.write_all(message).await.unwrap();
        forwarded.shutdown().await.unwrap();
        let mut returned = Vec::new();
        forwarded.read_to_end(&mut returned).await.unwrap();
        returned
    })
    .await
    .unwrap();
    assert_eq!(result, "TCP 转发数据".as_bytes());
    echo.await.unwrap();
    tunnel.stop();
    wait_until("local forwarded port to stop", || {
        tunnel.state() == TunnelState::Stopped
    })
    .await;
    assert!(TcpStream::connect(local).await.is_err());
    transport.try_send_input(b"pty-after-forward").unwrap();
    collect_output(&mut transport, |output| {
        output.ends_with(b"pty-after-forward")
    })
    .await;
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn dedicated_remote_forward_requires_known_key_connects_only_loopback_and_releases_listener()
{
    use tokio::io::AsyncReadExt;

    let echo = tokio::net::TcpListener::bind((fixture::HOST, 0))
        .await
        .unwrap();
    let destination = echo.local_addr().unwrap().port();
    let echo = tokio::spawn(async move {
        let (mut connection, _) = echo.accept().await.unwrap();
        let mut input = Vec::new();
        connection.read_to_end(&mut input).await.unwrap();
        connection.write_all(&input).await.unwrap();
        connection.shutdown().await.unwrap();
    });
    let fixture = fixture::start_remote_forward_fixture(&Handle::current()).unwrap();
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    identities
        .secret_store_for_asset_edit()
        .unwrap()
        .save("forward-fixture:password", "synthetic-forward-only")
        .unwrap();
    let config = || RemoteForwardConfig {
        host: fixture::HOST.into(),
        port: fixture.port(),
        username: fixture::USERNAME.into(),
        authentication: Authentication::password(SecretSource::Stored(
            "forward-fixture:password".into(),
        )),
        identities: identities.clone(),
        jumps: Vec::new(),
        expected_host_key: AcceptedHostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: fixture.fingerprint().into(),
        },
        settings: NetworkSettings::default(),
    };
    let options = || RemoteForwardOptions {
        remote_listen_port: 0,
        local_destination_port: destination,
    };
    let stop = CancellationToken::new();
    assert!(
        start_remote_forward(config(), options(), stop.clone())
            .await
            .is_err()
    );
    assert_eq!(authentication_attempts(&fixture), 0);
    identities
        .verify_host(
            &crate::auth::endpoint(fixture::HOST, fixture.port()).unwrap(),
            &AcceptedHostKey {
                algorithm: "ssh-ed25519".into(),
                fingerprint: fixture.fingerprint().into(),
            },
            true,
        )
        .unwrap();
    let alternate = fixture::start_accepting_password(&Handle::current()).unwrap();
    let mut changed = config();
    changed.expected_host_key.fingerprint = alternate.fingerprint().into();
    assert!(
        start_remote_forward(changed, options(), stop.clone())
            .await
            .is_err()
    );
    assert_eq!(authentication_attempts(&fixture), 0);
    let tunnel = start_remote_forward(config(), options(), stop.clone())
        .await
        .unwrap();
    let address = tunnel.bound_address();
    assert!(address.ip().is_loopback());
    let echoed = timeout(TEST_TIMEOUT, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(b"isolated remote forwarding")
            .await
            .unwrap();
        socket.shutdown().await.unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap();
    assert_eq!(echoed, b"isolated remote forwarding");
    echo.await.unwrap();
    stop.cancel();
    wait_until("remote listener released", || {
        tunnel.state() == TunnelState::Stopped
    })
    .await;
    assert!(TcpStream::connect(address).await.is_err());
    assert_eq!(authentication_attempts(&fixture), 1);
}

#[tokio::test]
async fn tcp_refusal_reports_network_unreachable_without_a_handshake_error() {
    let reservation = std::net::TcpListener::bind((fixture::HOST, 0)).unwrap();
    let target = reservation.local_addr().unwrap();
    drop(reservation);
    let mut transport = spawn(
        &Handle::current(),
        ConnectOptions {
            host: target.ip().to_string(),
            port: target.port(),
            username: fixture::USERNAME.into(),
            password: None,
            settings: NetworkSettings::default(),
            size: TerminalSize {
                columns: 80,
                rows: 24,
            },
        },
    );
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::NetworkUnreachable
    ));
}

#[test]
fn keepalive_matches_the_existing_default_and_zero_clamp() {
    for (value, expected) in [(None, 30), (Some(0), 1), (Some(9), 9)] {
        let config = client_config(value);
        assert_eq!(
            config.keepalive_interval,
            Some(Duration::from_secs(expected))
        );
        assert_eq!(
            config.inactivity_timeout,
            Some(Duration::from_secs(expected * 10))
        );
    }
}

#[tokio::test]
async fn keepalive_detects_an_unresponsive_ssh_peer_before_inactivity_timeout() {
    let runtime = Handle::current();
    let fixture = fixture::start(&runtime).unwrap();
    let mut config = options(&fixture);
    config.settings.keepalive_interval_secs = Some(1);
    let mut transport = spawn(&runtime, config);
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    fixture
        .observations
        .stall_window_changes
        .store(true, Ordering::SeqCst);
    transport.resize(TerminalSize {
        columns: 92,
        rows: 36,
    });
    wait_until("SSH peer stopped replying without closing TCP", || {
        !fixture
            .observations
            .stall_window_changes
            .load(Ordering::SeqCst)
    })
    .await;
    // The fixture leaves TCP open. Its ten-second inactivity timer cannot explain this loss.
    timeout(Duration::from_secs(8), async {
        loop {
            match next_event(&mut transport).await {
                TransportEvent::Output(_) => {}
                TransportEvent::TransportLost => break,
                event => panic!("expected keepalive transport loss, got {event:?}"),
            }
        }
    })
    .await
    .expect("keepalive must detect the silent peer");
}

#[tokio::test]
async fn explicit_direct_timeout_revokes_pending_host_approval_without_authentication() {
    let runtime = Handle::current();
    let fixture = fixture::start_accepting_password(&runtime).unwrap();
    let mut config = options(&fixture);
    config.settings.connect_timeout_secs = Some(1);
    let mut transport = spawn_authenticated(
        &runtime,
        config,
        Authentication::password(SecretSource::Memory("fixture-password".into())),
        None,
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(
        matches!(next_event(&mut transport).await, TransportEvent::Error(message) if message.contains("超时"))
    );
    assert!(!transport.answer_host_key_decision(HostKeyDecision::TrustOnce));
    assert!(!transport.is_active());
    assert_eq!(authentication_attempts(&fixture), 0);
}

#[tokio::test]
async fn unsupported_jump_and_reconnect_authentication_fail_before_connecting() {
    let runtime = Handle::current();
    let fixture = fixture::start_accepting_password(&runtime).unwrap();
    let jump = fixture::start_accepting_password(&runtime).unwrap();
    let profile = TemporaryDirectory::new();
    let identities = IdentityStore::new(profile.0.clone()).unwrap();
    let unsupported = || Authentication {
        method: crate::auth::AuthMethod::KeyboardInteractive,
        password: None,
        private_key: None,
        passphrase: None,
        keyboard_fallback: false,
    };
    let mut transport = spawn_with_jump_chain(
        &runtime,
        options(&fixture),
        Authentication::password(SecretSource::Memory("fixture-password".into())),
        identities.clone(),
        vec![JumpHost {
            host: fixture::HOST.into(),
            port: jump.port(),
            username: fixture::USERNAME.into(),
            authentication: unsupported(),
            connect_timeout_secs: None,
            keepalive_interval_secs: Some(0),
        }],
    );
    assert!(
        matches!(next_event(&mut transport).await, TransportEvent::Error(message) if message.contains("非交互"))
    );
    let mut reconnect = spawn_reconnect(
        &runtime,
        options(&fixture),
        unsupported(),
        identities,
        Vec::new(),
        AcceptedHostKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: fixture.fingerprint().into(),
        },
    );
    assert!(
        matches!(next_event(&mut reconnect).await, TransportEvent::Error(message) if message.contains("不支持键盘"))
    );
    assert_eq!(authentication_attempts(&jump), 0);
    assert_eq!(authentication_attempts(&fixture), 0);
}

#[tokio::test]
async fn loopback_socks5_supports_tcp_connect_and_rejects_unsupported_authentication() {
    use tokio::io::AsyncReadExt;
    let service = tokio::net::TcpListener::bind((fixture::HOST, 0))
        .await
        .unwrap();
    let destination = service.local_addr().unwrap().port();
    let echo = tokio::spawn(async move {
        let (mut socket, _) = service.accept().await.unwrap();
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await.unwrap();
        socket.write_all(&bytes).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let runtime = Handle::current();
    let fixture = fixture::start_forwarding(&runtime, destination).unwrap();
    let mut transport = spawn_authenticated(
        &runtime,
        options(&fixture),
        Authentication::password(SecretSource::Memory("socks-fixture".into())),
        None,
    );
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    let socks = transport.tunnel_client().dynamic_forward(0).await.unwrap();
    let address = socks.bound_address();
    assert!(address.ip().is_loopback());
    timeout(TEST_TIMEOUT, async {
        let mut unsupported = TcpStream::connect(address).await.unwrap();
        unsupported.write_all(&[5, 1, 2]).await.unwrap();
        assert_eq!(unsupported.read_u16().await.unwrap(), 0x05ff);
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket.write_all(&[5, 1, 0]).await.unwrap();
        assert_eq!(socket.read_u16().await.unwrap(), 0x0500);
        let [high, low] = destination.to_be_bytes();
        socket
            .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, high, low])
            .await
            .unwrap();
        let mut reply = [0; 10];
        socket.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply[..4], &[5, 0, 0, 1]);
        socket.write_all(b"isolated SOCKS5").await.unwrap();
        socket.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        socket.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"isolated SOCKS5");
    })
    .await
    .unwrap();
    echo.await.unwrap();
    transport.close();
    wait_until("SOCKS listener closed on session stop", || {
        socks.state() == TunnelState::Stopped
    })
    .await;
    assert!(TcpStream::connect(address).await.is_err());
}
