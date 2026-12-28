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
fn docker_command_and_import_share_one_mount_key_across_retries() {
    let fixture = Fixture::new();
    let path = fixture.0.join("gateway.json");
    let pass = password();
    let deployment = Deployment::new("relay.example", "22222", "2222").unwrap();
    let command = deployment.command();
    assert!(command.contains("--network host") && command.contains("-e PORT=22222"));
    assert!(command.ends_with("ghcr.io/rt-2020/myshelltool-relay:0.21.5"));
    assert!(command.contains(&deployment.public));
    assert!(!command.contains("PRIVATE") && !command.contains("GATEWAY_SECRET"));
    assert!(Deployment::new("relay.example", "22222", "22222").is_err());
    assert!(Deployment::new("relay.example", "invalid", "2222").is_err());
    assert!(Export::prepare(setup(), "invalid", path.clone(), &pass, Some(&deployment)).is_err());
    assert!(!path.exists());
    let (_, relay) = generated().unwrap();
    let other = Setup::parse("other.example", "22222", "2222", "192.0.2.10:22").unwrap();
    assert!(Export::prepare(other, &relay, path.clone(), &pass, Some(&deployment)).is_err());
    let export = Export::prepare(setup(), &relay, path.clone(), &pass, Some(&deployment)).unwrap();
    assert!(export.public_output.is_none());
    export.write_bundle().unwrap();
    let import = Import::prepare(&path, &pass).unwrap();
    let key = keys::decode_private_key(&import.bundle.0.vps.private_key, None).unwrap();
    assert!(command.contains(&keys::public_key_line(key.public_key()).unwrap()));
    assert_eq!(
        import.overview.relay_key,
        identity(&public_key(&relay).unwrap())
    );
}

#[test]
fn secret_relay_exports_only_jump_host_material_and_uses_a_separate_password() {
    let fixture = Fixture::new();
    let path = fixture.0.join("handoff.json");
    let relay = password();
    let pass = password();
    assert!(Export::from_secret(setup(), relay.clone(), path.clone(), &relay).is_err());
    assert!(
        Export::from_secret(setup(), Zeroizing::new(String::new()), path.clone(), &pass).is_err()
    );
    assert!(!path.exists());
    let mut export = Export::from_secret(setup(), relay.clone(), path.clone(), &pass).unwrap();
    assert!(!path.exists());
    assert!(export.public_output.is_none());
    assert!(export.write_public_key().is_err());
    export.write_bundle().unwrap();
    assert!(Import::prepare(&path, &relay).is_err());
    let import = Import::prepare(&path, &pass).unwrap();
    let imported = &import.bundle.0;
    let runtime = imported.to_runtime();
    assert_eq!(runtime.mode, config::MODE_BUNDLE);
    assert_eq!(runtime.allowed_targets, setup().0.targets);
    assert_eq!(import.overview.relay_key, export.overview.relay_key);
    assert_eq!(import.overview.gateway_key, export.overview.gateway_key);
    let mount = keys::decode_private_key(&imported.vps.private_key, None).unwrap();
    let (_, expected_mount) = keys::derive_ed25519(&relay, keys::LABEL_MOUNT).unwrap();
    assert_eq!(
        identity(mount.public_key()),
        identity(&public_key(&expected_mount).unwrap())
    );
    let client = keys::decode_private_key(&export.jump.private_key, None).unwrap();
    assert_eq!(
        identity(client.public_key()),
        identity(&public_key(&runtime.authorized_key).unwrap())
    );
    assert!(imported.vps.passphrase.is_none());
    assert!(
        imported.vps.private_key != *export.jump.private_key
            && imported.host_key_private != *export.jump.private_key
    );
    import.commit(&fixture.0).unwrap();
    assert!(
        !fixture
            .0
            .join(PROFILE_DIRECTORY)
            .join("credentials")
            .join(format!("{}.cred", config::SECRET_GATEWAY_SECRET))
            .exists()
    );
    assert!(!fixture.0.join("connection-assets.json").exists());

    // A repeat handoff for the same relay can use the operator's original
    // jump asset. Neither a new scope nor a different key can reuse it.
    let operator = Fixture::new();
    let original = Secret::prepare(setup(), relay).unwrap();
    original.jump.remember(&operator.0).unwrap();
    original.jump.save_asset(&operator.0, false).unwrap();
    let assets = operator.0.join("connection-assets.json");
    let before = fs::read(&assets).unwrap();
    assert_eq!(
        export.jump.save_asset(&operator.0, true).unwrap().0,
        AssetResult::Reused
    );
    export.jump.targets.push("192.0.2.40/32:22".to_owned());
    assert!(export.jump.save_asset(&operator.0, true).is_err());
    export.jump.targets.pop();
    export.jump.private_key = generated().unwrap().0;
    assert!(export.jump.save_asset(&operator.0, true).is_err());
    assert_eq!(fs::read(assets).unwrap(), before);
}

#[test]
fn generated_export_imports_the_reviewed_runtime_without_overwriting() {
    let fixture = Fixture::new();
    let password = password();
    let export_path = fixture.0.join("gateway.json");
    let (_, relay_key) = generated().unwrap();
    let export =
        Export::prepare(setup(), &relay_key, export_path.clone(), &password, None).unwrap();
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
    let pub_file = fs::read_to_string(export.public_output.as_ref().unwrap()).unwrap();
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
    let export = Export::prepare(
        setup(),
        &public,
        fixture.0.join("good.json"),
        &password,
        None,
    )
    .unwrap();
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
        None,
    )
    .unwrap();
    let jump = &export.jump;
    let address = &export.overview.gateway;
    let store = IdentityStore::new(workspace.0.clone()).unwrap();
    let other_store = IdentityStore::new(other.0.clone()).unwrap();
    assert!(jump.save_asset(&workspace.0, false).is_err());
    let (_, wrong_pub) = generated().unwrap();
    let wrong = identity(&public_key(&wrong_pub).unwrap());
    other_store.verify_host(address, &wrong, true).unwrap();
    assert!(jump.remember(&other.0).is_err());
    assert!(jump.forget(&other.0).is_err());
    assert!(jump.save_asset(&other.0, true).is_err());
    assert_eq!(other_store.find_host(address).unwrap(), Some(wrong));
    jump.remember(&workspace.0).unwrap();
    jump.remember(&workspace.0).unwrap();
    assert_eq!(
        jump.save_asset(&workspace.0, false).unwrap().0,
        AssetResult::Created
    );
    let path = workspace.0.join("connection-assets.json");
    let first = fs::read(&path).unwrap();
    assert!(jump.save_asset(&workspace.0, false).is_err());
    assert_eq!(
        jump.save_asset(&workspace.0, true).unwrap().0,
        AssetResult::Reused
    );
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
fn lan_mount_address_does_not_change_the_exported_customer_relay() {
    let workspace = Fixture::new();
    let (_, relay_key) = generated().unwrap();
    let mut export = Export::prepare(
        setup(), &relay_key, workspace.0.join("gateway.json"), &password(), None,
    ).unwrap();
    export.jump.set_operator_host("192.0.2.45").unwrap();
    assert_eq!(export.overview.relay, "relay.example:22222");
    assert_eq!(export.jump.endpoint(), "192.0.2.45:2222");
    export.jump.remember(&workspace.0).unwrap();
    let store = IdentityStore::new(workspace.0.clone()).unwrap();
    assert!(store.find_host("relay.example:2222").unwrap().is_none());
    assert!(store.find_host("192.0.2.45:2222").unwrap().is_some());
}

#[test]
fn an_old_gateway_scope_requires_both_identity_proofs_and_only_fills_a_missing_scope() {
    let workspace = Fixture::new();
    let (_, relay_key) = generated().unwrap();
    let export = Export::prepare(
        setup(), &relay_key, workspace.0.join("gateway.json"), &password(), None,
    ).unwrap();
    let jump = &export.jump;
    jump.remember(&workspace.0).unwrap();
    jump.save_asset(&workspace.0, false).unwrap();
    let store = IdentityStore::new(workspace.0.clone()).unwrap();
    let mut asset = load_connection_asset_store(workspace.0.join("connection-assets.json")).unwrap().assets.remove(0);
    asset.tags.retain(|tag| tag == GATEWAY_TAG);
    let original = asset.clone();
    let client = keys::decode_private_key(&jump.private_key, None).unwrap().public_key().to_openssh().unwrap();
    let fingerprint = &jump.key.fingerprint;
    assert!(review_legacy_gateway_scope(&mut asset, &store, "wrong", &client, "192.0.2.10:22").is_err());
    assert!(review_legacy_gateway_scope(&mut asset, &store, fingerprint, &relay_key, "192.0.2.10:22").is_err());
    assert_eq!(asset, original);
    review_legacy_gateway_scope(&mut asset, &store, fingerprint, &client, "192.0.2.10:22").unwrap();
    assert!(verify_jump_target(&asset, "192.0.2.10", 22).is_ok());
    assert!(verify_jump_target(&asset, "192.0.2.11", 22).is_err());
    assert!(review_legacy_gateway_scope(&mut asset, &store, fingerprint, &client, "192.0.2.11:22").is_err());
    asset.tags = original.tags.clone();
    assert_eq!(asset, original);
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
        None,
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
    assert!(export.jump.save_asset(&workspace.0, true).is_err());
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
