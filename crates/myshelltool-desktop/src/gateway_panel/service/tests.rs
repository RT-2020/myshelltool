use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let root = parent.join(format!(
            "myshelltool-offline-gateway-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn password() -> Zeroizing<String> {
    Zeroizing::new(format!("{:032x}", rand::random::<u128>()))
}

fn setup() -> Setup {
    Setup::parse(
        "relay.example",
        "22222",
        "2222",
        "192.0.2.10:22, 192.0.2.16/28:2222",
    )
    .unwrap()
}

#[test]
fn generated_export_imports_the_reviewed_runtime_without_overwriting() {
    let fixture = Fixture::new();
    let password = password();
    let export_path = fixture.0.join("gateway.json");
    let (_, relay_key) = generated().unwrap();
    let export = Export::prepare(setup(), &relay_key, export_path.clone(), &password).unwrap();
    assert!(!export_path.exists());
    assert_eq!(
        export.overview.relay_key,
        identity(&public_key(&relay_key).unwrap())
    );
    assert_eq!(
        export.overview.targets,
        ["192.0.2.10/32:22", "192.0.2.16/28:2222"]
    );
    export.write_bundle().unwrap();
    export.write_public_key().unwrap();
    let pub_file = fs::read_to_string(&export.public_output).unwrap();
    assert!(public_key(&pub_file).is_ok());
    assert!(!pub_file.contains("PRIVATE"));
    assert!(export.write_public_key().is_err());
    let original = fs::read(&export_path).unwrap();
    assert!(export.write_bundle().is_err());
    assert_eq!(fs::read(&export_path).unwrap(), original);
    assert!(Import::prepare(&export_path, "synthetic wrong password").is_err());
    assert!(!fixture.0.join(PROFILE_DIRECTORY).exists());
    let import = Import::prepare(&export_path, &password).unwrap();
    assert_eq!(import.overview.gateway_key, export.overview.gateway_key);
    assert_eq!(import.overview.targets, export.overview.targets);
    let mount_private = keys::decode_private_key(&import.bundle.0.vps.private_key, None).unwrap();
    assert_eq!(
        identity(mount_private.public_key()),
        identity(&public_key(&pub_file).unwrap())
    );
    let client_key = keys::decode_private_key(&export.jump.private_key, None).unwrap();
    let authorized = public_key(&import.bundle.0.gateway.authorized_key).unwrap();
    assert_eq!(identity(client_key.public_key()), identity(&authorized));
    import.commit(&fixture.0).unwrap();
    assert_eq!(
        crate::gateway_cli::profile::status(&fixture.0.join(PROFILE_DIRECTORY)).unwrap(),
        "网关未运行。"
    );
    assert!(import.commit(&fixture.0).is_err());
    assert!(!fixture.0.join("known-hosts.json").exists());
    assert!(!fixture.0.join("connection-assets.json").exists());
}

#[test]
fn rejects_unknown_or_unrestricted_targets_before_review() {
    for bad in [
        "",
        "192.0.2.10",
        "0.0.0.0/0:22",
        "::/0:22",
        "192.0.2.10:*",
        "dest.example:22",
        "192.0.2.10:0",
    ] {
        assert!(Setup::parse("relay.example", "22222", "2222", bad).is_err());
    }
    let fixture = Fixture::new();
    let password = password();
    let (_, public) = generated().unwrap();
    let export = Export::prepare(setup(), &public, fixture.0.join("good.json"), &password).unwrap();
    let mut bundle = ImportedBundle::parse(&export.encrypted, &password).unwrap();
    bundle.0.gateway.allowed_targets.clear();
    let unsafe_bundle = config::export_bundle(&bundle.0, &password).unwrap();
    assert!(ImportedBundle::parse(&unsafe_bundle, &password).is_err());
    assert!(!fixture.0.join(PROFILE_DIRECTORY).exists());
}

#[test]
fn confirmed_trust_and_managed_private_key_are_limited_to_one_profile() {
    let workspace = Fixture::new();
    let other = Fixture::new();
    let (_, public) = generated().unwrap();
    let export = Export::prepare(
        setup(),
        &public,
        workspace.0.join("gateway.json"),
        &password(),
    )
    .unwrap();
    let jump = &export.jump;
    let address = &export.overview.gateway;
    let store = IdentityStore::new(workspace.0.clone()).unwrap();
    let other_store = IdentityStore::new(other.0.clone()).unwrap();
    assert!(jump.save_asset(&workspace.0).is_err());
    let (_, wrong_pub) = generated().unwrap();
    let wrong = identity(&public_key(&wrong_pub).unwrap());
    other_store.verify_host(address, &wrong, true).unwrap();
    assert!(jump.remember(&other.0).is_err());
    assert!(jump.forget(&other.0).is_err());
    assert!(jump.save_asset(&other.0).is_err());
    assert_eq!(other_store.find_host(address).unwrap(), Some(wrong));
    jump.remember(&workspace.0).unwrap();
    jump.remember(&workspace.0).unwrap();
    jump.save_asset(&workspace.0).unwrap();
    let path = workspace.0.join("connection-assets.json");
    let first = fs::read(&path).unwrap();
    assert!(jump.save_asset(&workspace.0).is_err());
    assert_eq!(fs::read(&path).unwrap(), first);
    let assets = load_connection_asset_store(&path).unwrap();
    let [asset] = assets.assets.as_slice() else {
        panic!("expected only the synthesized gateway")
    };
    assert_eq!(asset.auth_method, AuthMethod::PrivateKey);
    assert_eq!(asset.username, "gateway");
    assert_eq!((asset.host.as_str(), asset.port), ("relay.example", 2222));
    let id = asset.private_key_credential_id.as_deref().unwrap();
    let managed = store.read_protected(id).unwrap().unwrap();
    let private = keys::decode_private_key(&managed, None).unwrap();
    assert_eq!(
        identity(private.public_key()),
        identity(
            keys::decode_private_key(&jump.private_key, None)
                .unwrap()
                .public_key()
        )
    );
    assert!(other_store.read_protected(id).unwrap().is_none());
    assert!(verify_jump_target(asset, "192.0.2.10", 22).is_ok());
    assert!(verify_jump_target(asset, "192.0.2.20", 2222).is_ok());
    assert!(verify_jump_target(asset, "192.0.2.10", 2222).is_err());
    assert!(verify_jump_target(asset, "gateway.example", 22).is_err());
    assert!(jump.forget(&workspace.0).unwrap());
    assert!(store.find_host(address).unwrap().is_none());
}

#[test]
fn damaged_native_asset_or_trust_file_blocks_writes_and_preserves_bytes() {
    let workspace = Fixture::new();
    let (_, public) = generated().unwrap();
    let export = Export::prepare(
        setup(),
        &public,
        workspace.0.join("gateway.json"),
        &password(),
    )
    .unwrap();
    let pin_path = workspace.0.join("known-hosts.json");
    fs::write(&pin_path, b"{invalid synthetic pin").unwrap();
    assert!(export.jump.remember(&workspace.0).is_err());
    assert_eq!(fs::read(&pin_path).unwrap(), b"{invalid synthetic pin");
    fs::remove_file(&pin_path).unwrap();
    export.jump.remember(&workspace.0).unwrap();
    let assets_path = workspace.0.join("connection-assets.json");
    fs::write(&assets_path, b"{invalid synthetic assets").unwrap();
    assert!(export.jump.save_asset(&workspace.0).is_err());
    assert_eq!(
        fs::read(&assets_path).unwrap(),
        b"{invalid synthetic assets"
    );
    assert!(!workspace.0.join("credentials").exists());
}

#[test]
fn derived_scope_and_identity_match_the_offline_runner_configuration() {
    let fixture = Fixture::new();
    let password = password();
    let secret = Secret::prepare(setup(), password).unwrap();
    let loaded =
        myshelltool_gateway::run::loaded_from_secret(&secret.runtime, &secret.password).unwrap();
    assert_eq!(loaded.allowed_targets, secret.runtime.allowed_targets);
    let host = keys::decode_private_key(&loaded.host_key_private, None).unwrap();
    assert_eq!(identity(host.public_key()), secret.overview.gateway_key);
    let managed = keys::decode_private_key(&secret.jump.private_key, None).unwrap();
    let authorized = public_key(&loaded.authorized_key_line).unwrap();
    assert_eq!(identity(managed.public_key()), identity(&authorized));
    secret.commit(&fixture.0).unwrap();
    assert!(secret.commit(&fixture.0).is_err());
    assert!(!fixture.0.join("connection-assets.json").exists());
    assert!(!fixture.0.join("known-hosts.json").exists());
}
