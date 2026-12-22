//! Independent temporary state for credentials in the native asset editor.
//!
//! Values are kept out of `ConnectionAsset`. `CredentialChanges` is the only
//! persistence handoff and keeps the three SecretStore entries independent.

use std::{fs::File, io::Read, path::Path};

use myshelltool_core::{AuthMethod, ConnectionAsset, asset_edit::CredentialChanges};
use zeroize::{Zeroize, Zeroizing};

const MAX_MANAGED_KEY_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrivateKeySource {
    #[default]
    LocalPath,
    Managed,
}

/// Secret input state for one editor session. Empty fields mean "leave the
/// stored value alone" unless that field's clear flag is set.
pub struct AssetSecrets {
    source: PrivateKeySource,
    managed_private_key: Zeroizing<String>,
    local_private_key_path: String,
    passphrase: Zeroizing<String>,
    password: Zeroizing<String>,
    clear_private_key: bool,
    clear_passphrase: bool,
    clear_password: bool,
}

impl Default for AssetSecrets {
    fn default() -> Self {
        Self {
            source: PrivateKeySource::LocalPath,
            managed_private_key: Zeroizing::new(String::new()),
            local_private_key_path: String::new(),
            passphrase: Zeroizing::new(String::new()),
            password: Zeroizing::new(String::new()),
            clear_private_key: false,
            clear_passphrase: false,
            clear_password: false,
        }
    }
}

impl AssetSecrets {
    /// Start a fresh edit session. Existing references stay on `previous` and
    /// are preserved by empty, uncleared values in `credential_changes`.
    pub fn load(previous: Option<&ConnectionAsset>) -> Self {
        let mut state = Self::default();
        if let Some(previous) = previous {
            state.source = if previous.private_key_credential_id.is_some() {
                PrivateKeySource::Managed
            } else {
                PrivateKeySource::LocalPath
            };
            state.local_private_key_path = previous.private_key_path.clone().unwrap_or_default();
        }
        state
    }

    pub fn source(&self) -> PrivateKeySource {
        self.source
    }

    /// Changing the source only changes which key input is active. It does not
    /// discard password, passphrase, or staged managed-key contents.
    pub fn set_source(&mut self, source: PrivateKeySource) {
        self.source = source;
    }

    pub fn select_local_key(&mut self) {
        self.source = PrivateKeySource::LocalPath;
        self.managed_private_key.zeroize();
        self.clear_private_key = true;
    }

    pub fn select_managed_key(&mut self) {
        self.source = PrivateKeySource::Managed;
        self.local_private_key_path.clear();
        if !self.managed_private_key.is_empty() {
            self.clear_private_key = false;
        }
    }

    pub fn local_private_key_path(&self) -> &str {
        &self.local_private_key_path
    }

    pub fn managed_private_key(&self) -> &str {
        &self.managed_private_key
    }

    pub fn clears_managed_private_key(&self) -> bool {
        self.clear_private_key
    }

    pub fn clears_passphrase(&self) -> bool {
        self.clear_passphrase
    }

    pub fn clears_password(&self) -> bool {
        self.clear_password
    }

    pub fn set_local_private_key_path(&mut self, path: String) {
        self.local_private_key_path = path;
    }

    pub fn set_managed_private_key(&mut self, key: String) {
        if !key.is_empty() {
            self.managed_private_key = Zeroizing::new(key);
        } else {
            self.managed_private_key.zeroize();
        }
    }

    pub fn set_passphrase(&mut self, passphrase: String) {
        if !passphrase.is_empty() {
            self.passphrase = Zeroizing::new(passphrase);
        } else {
            self.passphrase.zeroize();
        }
    }

    pub fn set_password(&mut self, password: String) {
        if !password.is_empty() {
            self.password = Zeroizing::new(password);
        } else {
            self.password.zeroize();
        }
    }

    pub fn clear_managed_private_key(&mut self) {
        self.managed_private_key.zeroize();
        self.clear_private_key = true;
    }

    pub fn clear_passphrase(&mut self) {
        self.passphrase.zeroize();
        self.clear_passphrase = true;
    }

    pub fn clear_password(&mut self) {
        self.password.zeroize();
        self.clear_password = true;
    }

    pub fn keep_managed_private_key(&mut self) {
        self.clear_private_key = false;
    }

    pub fn keep_passphrase(&mut self) {
        self.clear_passphrase = false;
    }

    pub fn keep_password(&mut self) {
        self.clear_password = false;
    }

    /// Mark all three stored credentials for removal when the target or auth
    /// method changes. Call this only for an explicit reset decision.
    pub fn clear_all_credentials(&mut self) {
        self.clear_managed_private_key();
        self.clear_passphrase();
        self.clear_password();
    }

    /// Read a user-selected key file into the managed-key field. The file is
    /// checked before opening and checked again through the opened handle.
    /// Errors intentionally omit paths and file contents.
    pub fn import_managed_key(&mut self, path: &Path) -> Result<(), &'static str> {
        if !path.is_absolute() {
            return Err("请选择私钥绝对路径。");
        }
        let before = std::fs::symlink_metadata(path).map_err(|_| "无法读取所选私钥文件。")?;
        if before.file_type().is_symlink() || !before.is_file() {
            return Err("所选私钥必须是普通文件。");
        }
        if before.len() == 0 || before.len() > MAX_MANAGED_KEY_BYTES {
            return Err("私钥文件为空或超过 1 MiB。");
        }
        let canonical = path.canonicalize().map_err(|_| "无法确认所选私钥文件。")?;
        let file = File::open(&canonical).map_err(|_| "无法读取所选私钥文件。")?;
        let opened = file.metadata().map_err(|_| "无法确认所选私钥文件。")?;
        if !opened.is_file() || opened.len() == 0 || opened.len() > MAX_MANAGED_KEY_BYTES {
            return Err("私钥文件为空或超过 1 MiB。");
        }
        let after = std::fs::symlink_metadata(path).map_err(|_| "无法确认所选私钥文件。")?;
        let canonical_after = path.canonicalize().map_err(|_| "无法确认所选私钥文件。")?;
        if after.file_type().is_symlink()
            || !after.is_file()
            || canonical_after != canonical
            || after.len() != opened.len()
        {
            return Err("所选私钥文件在读取期间发生变化。");
        }

        let mut bytes = Zeroizing::new(Vec::with_capacity(opened.len() as usize));
        file.take(MAX_MANAGED_KEY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "无法读取所选私钥文件。")?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_MANAGED_KEY_BYTES {
            return Err("私钥文件为空或超过 1 MiB。");
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| "私钥文件编码无效。")?;
        self.set_managed_private_key(text.to_owned());
        self.source = PrivateKeySource::Managed;
        Ok(())
    }

    /// Verify unencrypted keys immediately. Encrypted keys are accepted here
    /// and checked by `validate_for_save` once a passphrase is available.
    pub fn validate_key_input(&self) -> Result<(), &'static str> {
        if self.source != PrivateKeySource::Managed || self.managed_private_key.is_empty() {
            return Ok(());
        }
        match russh::keys::decode_secret_key(&self.managed_private_key, None) {
            Ok(_) => Ok(()),
            Err(_) if !self.passphrase.is_empty() => self.validate_for_save(),
            Err(_) => Err("托管私钥格式无效，或需要有效的 passphrase。"),
        }
    }

    pub fn validate_for_save(&self) -> Result<(), &'static str> {
        if self.source != PrivateKeySource::Managed || self.managed_private_key.is_empty() {
            return Ok(());
        }
        russh::keys::decode_secret_key(
            &self.managed_private_key,
            (!self.passphrase.is_empty()).then(|| self.passphrase.as_str()),
        )
        .map(|_| ())
        .map_err(|_| "托管私钥无法解密，请检查私钥和 passphrase。")
    }

    /// Consume staged secret text into the existing transactional asset edit
    /// contract. The core layer persists each populated field independently.
    pub fn credential_changes(&mut self, method: &AuthMethod) -> CredentialChanges {
        let use_managed_key =
            *method == AuthMethod::PrivateKey && self.source == PrivateKeySource::Managed;
        let password_active = *method == AuthMethod::Password || *method == AuthMethod::PrivateKey;
        CredentialChanges {
            password: (password_active && !self.clear_password && !self.password.is_empty())
                .then(|| self.password.to_string()),
            passphrase: (*method == AuthMethod::PrivateKey
                && !self.clear_passphrase
                && !self.passphrase.is_empty())
            .then(|| self.passphrase.to_string()),
            private_key: (use_managed_key
                && !self.clear_private_key
                && !self.managed_private_key.is_empty())
            .then(|| self.managed_private_key.to_string()),
            clear_password: self.clear_password,
            clear_passphrase: self.clear_passphrase,
            clear_private_key: self.clear_private_key,
        }
    }

    /// Discard staged text after cancel or a completed save while retaining the
    /// local path field, which is public asset metadata.
    pub fn clear_temporary_secrets(&mut self) {
        self.managed_private_key.zeroize();
        self.passphrase.zeroize();
        self.password.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_state() -> AssetSecrets {
        let mut state = AssetSecrets::default();
        state.source = PrivateKeySource::Managed;
        state.set_managed_private_key("managed key fixture".into());
        state.set_passphrase("passphrase fixture".into());
        state.set_password("password fixture".into());
        state
    }

    #[test]
    fn credentials_are_returned_in_separate_fields() {
        let mut state = secret_state();
        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert_eq!(changes.private_key.as_deref(), Some("managed key fixture"));
        assert_eq!(changes.passphrase.as_deref(), Some("passphrase fixture"));
        assert_eq!(changes.password.as_deref(), Some("password fixture"));
        assert!(!changes.clear_private_key);
        assert!(!changes.clear_passphrase);
        assert!(!changes.clear_password);
    }

    #[test]
    fn clearing_one_secret_preserves_the_other_staged_values() {
        let mut state = secret_state();
        state.clear_passphrase();
        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert_eq!(changes.private_key.as_deref(), Some("managed key fixture"));
        assert_eq!(changes.passphrase, None);
        assert_eq!(changes.password.as_deref(), Some("password fixture"));
        assert!(changes.clear_passphrase);
        assert!(!changes.clear_private_key);
        assert!(!changes.clear_password);
    }

    #[test]
    fn manually_emptying_each_input_discards_staging_without_requesting_clear() {
        let mut state = secret_state();
        state.set_managed_private_key(String::new());
        state.set_passphrase(String::new());
        state.set_password(String::new());

        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert!(changes.private_key.is_none());
        assert!(changes.passphrase.is_none());
        assert!(changes.password.is_none());
        assert!(!changes.clear_private_key);
        assert!(!changes.clear_passphrase);
        assert!(!changes.clear_password);
    }

    #[test]
    fn manually_emptying_after_explicit_clear_keeps_only_the_clear_marker() {
        let mut state = secret_state();
        state.clear_managed_private_key();
        state.clear_passphrase();
        state.clear_password();
        state.set_managed_private_key(String::new());
        state.set_passphrase(String::new());
        state.set_password(String::new());

        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert!(changes.private_key.is_none());
        assert!(changes.passphrase.is_none());
        assert!(changes.password.is_none());
        assert!(changes.clear_private_key);
        assert!(changes.clear_passphrase);
        assert!(changes.clear_password);
    }

    #[test]
    fn typing_after_clear_keeps_clear_intent_until_explicit_keep() {
        let mut state = secret_state();
        state.clear_managed_private_key();
        state.clear_passphrase();
        state.clear_password();
        state.set_managed_private_key("replacement key".into());
        state.set_passphrase("replacement phrase".into());
        state.set_password("replacement password".into());

        let cleared = state.credential_changes(&AuthMethod::PrivateKey);
        assert!(cleared.private_key.is_none() && cleared.clear_private_key);
        assert!(cleared.passphrase.is_none() && cleared.clear_passphrase);
        assert!(cleared.password.is_none() && cleared.clear_password);

        state.keep_managed_private_key();
        state.keep_passphrase();
        state.keep_password();
        let retained = state.credential_changes(&AuthMethod::PrivateKey);
        assert_eq!(retained.private_key.as_deref(), Some("replacement key"));
        assert_eq!(retained.passphrase.as_deref(), Some("replacement phrase"));
        assert_eq!(retained.password.as_deref(), Some("replacement password"));
        assert!(!retained.clear_private_key);
        assert!(!retained.clear_passphrase);
        assert!(!retained.clear_password);
    }

    #[cfg(feature = "sync")]
    #[test]
    fn manually_emptied_values_leave_existing_secret_store_entries_unchanged() {
        use myshelltool_core::{
            ConnectionStatus, PlaintextCodec, SecretStore,
            asset_edit::{self, AssetEdit},
            asset_store::load_connection_asset_store,
        };

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("assets.json");
        let secrets = SecretStore::new(
            directory.path().join("credentials"),
            Box::new(PlaintextCodec),
        );
        let asset = ConnectionAsset {
            id: "synthetic-empty-edit".into(),
            name: "synthetic".into(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            auth_method: AuthMethod::PrivateKey,
            private_key_path: None,
            group: "未分组".into(),
            tags: vec![],
            status: ConnectionStatus::Idle,
            last_connected: String::new(),
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            jump_host: None,
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        let initial = asset_edit::save(
            &path,
            &secrets,
            asset,
            AssetEdit {
                previous: None,
                credentials: CredentialChanges {
                    password: Some("synthetic-password".into()),
                    passphrase: Some("synthetic-passphrase".into()),
                    private_key: Some("synthetic-key".into()),
                    ..Default::default()
                },
            },
        )
        .unwrap()
        .assets
        .remove(0);

        let mut staged = secret_state();
        staged.set_managed_private_key(String::new());
        staged.set_passphrase(String::new());
        staged.set_password(String::new());
        let mut edited = initial.clone();
        edited.name = "synthetic edited".into();
        asset_edit::save(
            &path,
            &secrets,
            edited,
            AssetEdit {
                previous: Some(initial.clone()),
                credentials: staged.credential_changes(&AuthMethod::PrivateKey),
            },
        )
        .unwrap();

        let saved = load_connection_asset_store(&path).unwrap();
        let edited = &saved.assets[0];
        assert_eq!(edited.credential_id, initial.credential_id);
        assert_eq!(
            edited.passphrase_credential_id,
            initial.passphrase_credential_id
        );
        assert_eq!(
            edited.private_key_credential_id,
            initial.private_key_credential_id
        );
        assert_eq!(
            secrets
                .read(edited.credential_id.as_deref().unwrap())
                .unwrap()
                .as_deref(),
            Some("synthetic-password")
        );
        assert_eq!(
            secrets
                .read(edited.passphrase_credential_id.as_deref().unwrap())
                .unwrap()
                .as_deref(),
            Some("synthetic-passphrase")
        );
        assert_eq!(
            secrets
                .read(edited.private_key_credential_id.as_deref().unwrap())
                .unwrap()
                .as_deref(),
            Some("synthetic-key")
        );
    }

    #[test]
    fn empty_fresh_inputs_preserve_existing_secret_references() {
        let mut previous = ConnectionAsset {
            id: "synthetic-empty".into(),
            name: "synthetic".into(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            auth_method: AuthMethod::PrivateKey,
            private_key_path: None,
            group: "未分组".into(),
            tags: vec![],
            status: myshelltool_core::ConnectionStatus::Idle,
            last_connected: String::new(),
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            jump_host: None,
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        previous.credential_id = Some("asset:password".into());
        previous.passphrase_credential_id = Some("asset:passphrase".into());
        previous.private_key_credential_id = Some("asset:private_key".into());
        let mut state = AssetSecrets::load(Some(&previous));
        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert!(changes.password.is_none() && !changes.clear_password);
        assert!(changes.passphrase.is_none() && !changes.clear_passphrase);
        assert!(changes.private_key.is_none() && !changes.clear_private_key);
    }

    #[test]
    fn switching_source_does_not_discard_key_or_other_credentials() {
        let mut state = secret_state();
        state.set_source(PrivateKeySource::LocalPath);
        state.set_local_private_key_path("C:\\keys\\id_ed25519".into());
        state.set_source(PrivateKeySource::Managed);
        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert_eq!(changes.private_key.as_deref(), Some("managed key fixture"));
        assert_eq!(changes.passphrase.as_deref(), Some("passphrase fixture"));
        assert_eq!(changes.password.as_deref(), Some("password fixture"));
        assert_eq!(state.local_private_key_path(), "C:\\keys\\id_ed25519");
    }

    #[test]
    fn selecting_key_source_preserves_unrelated_staged_credentials() {
        let mut state = secret_state();
        state.set_local_private_key_path("C:\\keys\\id_ed25519".into());
        state.select_local_key();
        assert_eq!(state.source(), PrivateKeySource::LocalPath);
        assert!(state.clears_managed_private_key());

        state.select_managed_key();
        assert_eq!(state.source(), PrivateKeySource::Managed);
        assert_eq!(state.local_private_key_path(), "");
        let changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert!(changes.private_key.is_none());
        assert!(changes.clear_private_key);
        assert_eq!(changes.passphrase.as_deref(), Some("passphrase fixture"));
        assert_eq!(changes.password.as_deref(), Some("password fixture"));
    }

    #[test]
    fn changing_auth_method_filters_handoff_without_discarding_staged_values() {
        let mut state = secret_state();
        let agent_changes = state.credential_changes(&AuthMethod::Agent);
        assert!(agent_changes.password.is_none());
        assert!(agent_changes.passphrase.is_none());
        assert!(agent_changes.private_key.is_none());

        let key_changes = state.credential_changes(&AuthMethod::PrivateKey);
        assert_eq!(key_changes.password.as_deref(), Some("password fixture"));
        assert_eq!(
            key_changes.passphrase.as_deref(),
            Some("passphrase fixture")
        );
        assert_eq!(
            key_changes.private_key.as_deref(),
            Some("managed key fixture")
        );
    }

    #[test]
    fn malformed_managed_key_is_rejected_without_echoing_input() {
        let mut state = AssetSecrets::default();
        state.set_source(PrivateKeySource::Managed);
        state.set_managed_private_key("synthetic invalid key body".into());
        let error = state.validate_for_save().unwrap_err();
        assert!(!error.contains("synthetic invalid key body"));
    }

    #[cfg(all(windows, feature = "sync"))]
    #[test]
    fn credential_handoff_writes_independent_dpapi_references_without_asset_leakage() {
        use myshelltool_core::{
            ConnectionStatus,
            asset_edit::{self, AssetEdit},
            asset_store::load_connection_asset_store,
            save_connection_asset_store,
        };

        let directory = tempfile::tempdir().unwrap();
        let directory = directory.path().canonicalize().unwrap();
        let identity = crate::auth::IdentityStore::new(directory.clone()).unwrap();
        let path = directory.join("connection-assets.json");
        let asset = myshelltool_core::ConnectionAsset {
            id: format!("synthetic-{:032x}", rand::random::<u128>()),
            name: "synthetic".into(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "tester".into(),
            auth_method: AuthMethod::PrivateKey,
            private_key_path: None,
            group: "未分组".into(),
            tags: vec![],
            status: ConnectionStatus::Idle,
            last_connected: String::new(),
            credential_id: None,
            passphrase_credential_id: None,
            private_key_credential_id: None,
            jump_host: None,
            connect_timeout_secs: None,
            keepalive_interval_secs: None,
        };
        save_connection_asset_store(
            &path,
            &myshelltool_core::ConnectionAssetStore {
                assets: Vec::new(),
                groups: Vec::new(),
            },
        )
        .unwrap();

        let mut staged = secret_state();
        let credentials = staged.credential_changes(&AuthMethod::PrivateKey);
        asset_edit::save(
            &path,
            &identity.secret_store_for_asset_edit().unwrap(),
            asset,
            AssetEdit {
                previous: None,
                credentials,
            },
        )
        .unwrap();

        let saved = load_connection_asset_store(&path).unwrap();
        let saved_asset = &saved.assets[0];
        assert_eq!(
            identity
                .read_protected(saved_asset.private_key_credential_id.as_deref().unwrap())
                .unwrap()
                .as_ref()
                .map(|secret| secret.as_str()),
            Some("managed key fixture")
        );
        assert_eq!(
            identity
                .read_protected(saved_asset.passphrase_credential_id.as_deref().unwrap())
                .unwrap()
                .as_ref()
                .map(|secret| secret.as_str()),
            Some("passphrase fixture")
        );
        assert_eq!(
            identity
                .read_protected(saved_asset.credential_id.as_deref().unwrap())
                .unwrap()
                .as_ref()
                .map(|secret| secret.as_str()),
            Some("password fixture")
        );
        let json = std::fs::read_to_string(path).unwrap();
        for secret in [
            "managed key fixture",
            "passphrase fixture",
            "password fixture",
        ] {
            assert!(!json.contains(secret));
        }
    }
}
