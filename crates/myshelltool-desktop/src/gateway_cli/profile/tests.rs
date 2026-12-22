use super::*;
use myshelltool_gateway::config::{GatewayServerConfig, HostKeyPin, MountConfig, VpsEndpoint};

struct Fixture {
    temporary: Staging,
    profile: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temporary = Staging::create(&std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let profile = temporary.0.join("独立配置");
        Self { temporary, profile }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.profile.join(STATUS_FILE));
        let _ = fs::remove_file(self.temporary.0.join("unrelated.txt"));
        drop(Staging(std::mem::take(&mut self.profile)));
    }
}

fn fixture_bundle() -> ImportedBundle {
    let synthetic = zeroize::Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let (private_key, client_public) =
        keys::derive_ed25519(&synthetic, keys::LABEL_CLIENT).unwrap();
    let (host_key_private, _) =
        keys::derive_ed25519(&synthetic, keys::LABEL_GATEWAY_HOSTKEY).unwrap();
    let (key_type, key_hex) = keys::derive_relay_pin_fields(&synthetic).unwrap();
    ImportedBundle(GatewayBundle {
        version: config::BUNDLE_VERSION,
        vps: VpsEndpoint {
            host: "example.invalid".into(),
            port: 22222,
            username: "synthetic".into(),
            private_key,
            passphrase: None,
            host_key_pin: HostKeyPin { key_type, key_hex },
        },
        mount: MountConfig {
            bind_addr: "127.0.0.1".into(),
            remote_port: 2222,
        },
        gateway: GatewayServerConfig {
            listen_port: 40222,
            authorized_key: client_public,
            allowed_targets: vec!["192.0.2.1:22".into()],
        },
        host_key_private,
    })
}

#[test]
fn only_an_explicit_local_profile_and_one_action_are_accepted() {
    let fixture = Fixture::new();
    let valid = [
        "--data-dir".into(),
        fixture.profile.clone().into_os_string(),
        "--check".into(),
    ];
    assert!(matches!(parse(&valid), Ok((_, Action::Check))));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--data-dir".into(), "relative".into()]).is_err());
    assert!(parse(&["--data-dir".into(), r"\servershare".into()]).is_err());
    assert!(parse(&["--data-dir".into(), valid[1].clone(), "--import".into()]).is_err());
    assert!(
        parse(&[
            "--data-dir".into(),
            valid[1].clone(),
            "--check".into(),
            "--status".into()
        ])
        .is_err()
    );
    let unrelated = fixture.temporary.0.join("unrelated.txt");
    fs::write(&unrelated, b"keep").unwrap();
    assert!(verify_profile(&fixture.temporary.0).is_err());
    assert!(new_profile_destination(&fixture.temporary.0).is_err());
    assert_eq!(fs::read(unrelated).unwrap(), b"keep");
}

#[test]
fn offline_bundle_import_and_preflight_reject_damaged_optional_credentials() {
    let fixture = Fixture::new();
    let bundle = fixture_bundle();
    let password = zeroize::Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    let encrypted = config::export_bundle(&bundle.0, &password).unwrap();
    assert!(import(&fixture.profile, &encrypted, "incorrect").is_err());
    assert!(!fixture.profile.exists());
    import(&fixture.profile, &encrypted, &password).unwrap();
    verify_profile(&fixture.profile).unwrap();
    load(&fixture.profile).unwrap();
    let check = [
        "--data-dir".into(),
        fixture.profile.clone().into_os_string(),
        "--check".into(),
    ];
    command(&check).unwrap();
    let config_path = fixture.profile.join(RUNTIME_CONFIG_FILE);
    let original = fs::read(&config_path).unwrap();
    assert!(!String::from_utf8_lossy(&original).contains("PRIVATE KEY"));
    assert!(import(&fixture.profile, &encrypted, &password).is_err());
    assert_eq!(fs::read(config_path).unwrap(), original);
    let credentials = fixture.profile.join(CREDENTIALS);
    for id in [SECRET_HOST_KEY, SECRET_VPS_KEY] {
        assert!(
            fs::read(credentials.join(format!("{id}.cred")))
                .unwrap()
                .starts_with(b"DPAPI1")
        );
    }
    let optional = credentials.join(format!("{SECRET_VPS_PASSPHRASE}.cred"));
    fs::write(&optional, b"corrupt synthetic credential").unwrap();
    assert!(load(&fixture.profile).is_err());
    assert_eq!(fs::read(optional).unwrap(), b"corrupt synthetic credential");
    assert_eq!(status(&fixture.profile).unwrap(), "网关未运行。");
}

#[test]
fn status_requires_held_lock_and_a_current_heartbeat() {
    let fixture = Fixture::new();
    fs::create_dir(&fixture.profile).unwrap();
    fs::write(fixture.profile.join(MARKER), MARKER_BYTES).unwrap();
    File::create_new(fixture.profile.join(LOCK)).unwrap();
    let lock = open_lock(&fixture.profile).unwrap();
    lock.try_lock().unwrap();
    assert!(status(&fixture.profile).unwrap().contains("尚无运行状态"));
    let mut heartbeat = GatewayStatus {
        state: run::STATE_MOUNTED.into(),
        vps_host: "example.invalid".into(),
        vps_port: 22222,
        mount_port: 2222,
        detail: Some("synthetic detail".into()),
        updated_at: run::now_ms(),
        pid: std::process::id(),
    };
    let path = fixture.profile.join(STATUS_FILE);
    fs::write(&path, serde_json::to_vec(&heartbeat).unwrap()).unwrap();
    assert_eq!(status(&fixture.profile).unwrap(), "网关已挂载。");
    heartbeat.updated_at = run::now_ms().saturating_add(60_000);
    fs::write(&path, serde_json::to_vec(&heartbeat).unwrap()).unwrap();
    assert!(status(&fixture.profile).unwrap().contains("时钟异常"));
    drop(lock);
    assert_eq!(status(&fixture.profile).unwrap(), "网关未运行。");
}

#[test]
fn offline_secret_configuration_requires_target_ports_and_preserves_existing_data() {
    let fixture = Fixture::new();
    let host = OsStr::new("example.invalid");
    let relay = OsStr::new("22222");
    let public = OsStr::new("2222");
    assert!(SecretSetup::parse(host, relay, public, &[]).is_err());
    assert!(SecretSetup::parse(host, relay, public, &["0.0.0.0/0:22".into()]).is_err());
    assert!(SecretSetup::parse(host, relay, public, &["192.0.2.1".into()]).is_err());
    let make = || SecretSetup::parse(host, relay, public, &["192.0.2.1:22".into()]).unwrap();
    assert!(configure(&fixture.profile, make(), "short").is_err());
    assert!(!fixture.profile.exists());
    let synthetic = zeroize::Zeroizing::new(format!("{:032x}", rand::random::<u128>()));
    configure(&fixture.profile, make(), &synthetic).unwrap();
    let verified = load(&fixture.profile).unwrap();
    assert_eq!(verified.0.runtime.mode, MODE_SECRET);
    assert_eq!(verified.0.allowed_targets, ["192.0.2.1:22"]);
    let credential = fixture
        .profile
        .join(CREDENTIALS)
        .join(format!("{SECRET_GATEWAY_SECRET}.cred"));
    let bytes = fs::read(&credential).unwrap();
    assert!(bytes.starts_with(b"DPAPI1"));
    assert!(
        !bytes
            .windows(synthetic.len())
            .any(|window| window == synthetic.as_bytes())
    );
    assert!(configure(&fixture.profile, make(), &synthetic).is_err());
    assert_eq!(fs::read(credential).unwrap(), bytes);
}
