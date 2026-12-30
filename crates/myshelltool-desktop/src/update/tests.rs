use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use reqwest::Url;
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    CheckResult, Unavailable, UpdateError, UpdateService, build_notes, configured_channel,
    protocol::{Channel, FORMAT, MAX_INSTALLER, MAX_MANIFEST, PLATFORM, PRODUCT, SIGNING_DOMAIN},
    transfer::{self, ResponseBody, Transport},
};

const ENDPOINT: &str = "https://updates.example.invalid/native/manifest.json";
const ARTIFACT: &str =
    "https://updates.example.invalid/native/myshelltool-native-0.2.0-windows-x86_64-setup.exe";
const FIXTURE: &[u8] = b"pure test data, cannot be executed";

#[cfg(all(windows, target_arch = "x86_64"))]
#[tokio::test]
#[ignore = "installs a verified candidate on a disposable GitHub Windows runner"]
async fn release_runner_downloads_and_installs_verified_candidate() {
    use std::{env, fs, process::Command};

    assert_eq!(env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    assert_eq!(env::var("MYSHELLTOOL_RELEASE_SMOKE").as_deref(), Ok("1"));
    let installed =
        super::parse_stable_version(&env::var("MYSHELLTOOL_RELEASE_SMOKE_FROM").unwrap()).unwrap();
    let expected = super::parse_stable_version(super::APP_VERSION).unwrap();
    assert!(installed < expected);

    let channel = Channel::new(super::MANIFEST.unwrap(), super::PUBLIC_KEY.unwrap()).unwrap();
    let signed_manifest =
        fs::read(env::var_os("MYSHELLTOOL_RELEASE_SMOKE_MANIFEST").unwrap()).unwrap();
    let release = channel
        .verify(&signed_manifest)
        .expect("signed candidate manifest");
    assert_eq!(release.version(), &expected);
    let service = UpdateService {
        channel,
        installed,
        transport: Arc::new(transfer::HttpTransport::new().unwrap()),
    };
    let installer = service
        .download(release, |_, _| {})
        .await
        .expect("download and verify PE");
    let setup = installer.path_for_release_smoke();
    let status = Command::new(&setup)
        .arg("/S")
        .status()
        .expect("start candidate installer");
    assert!(status.success(), "candidate NSIS exit status: {status}");
    println!("Downloaded, verified and installed native {expected}.");
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[tokio::test]
#[ignore = "queries the public latest release with the signed production configuration"]
async fn public_latest_matches_this_build() {
    let service = UpdateService::from_build(true, false).expect("configured release channel");
    assert!(
        matches!(service.check().await, Ok(CheckResult::Current)),
        "the public signed release must match the build version"
    );
}

struct FakeBody(VecDeque<Vec<u8>>);

#[async_trait]
impl ResponseBody for FakeBody {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, UpdateError> {
        Ok(self.0.pop_front())
    }
}

type RequestFixture = (String, u64, VecDeque<Vec<u8>>);

#[derive(Default)]
struct FakeTransport {
    requests: Mutex<VecDeque<RequestFixture>>,
}

impl FakeTransport {
    fn push(&self, url: &str, maximum: u64, bytes: &[u8]) {
        let chunks = bytes.chunks(317).map(<[u8]>::to_vec).collect();
        self.requests
            .lock()
            .unwrap()
            .push_back((url.into(), maximum, chunks));
    }

    fn assert_exhausted(&self) {
        assert!(self.requests.lock().unwrap().is_empty());
    }
}

#[async_trait]
impl Transport for FakeTransport {
    async fn get(
        &self,
        url: &Url,
        maximum: u64,
        _github_repo: Option<&(String, String)>,
    ) -> Result<Box<dyn ResponseBody>, UpdateError> {
        let (expected, bound, chunks) = self
            .requests
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected network request to fake transport");
        assert_eq!(url.as_str(), expected);
        assert_eq!(maximum, bound);
        Ok(Box::new(FakeBody(chunks)))
    }
}

fn signing_key() -> SigningKey {
    // An ephemeral signing key exists only in this process. No signing key fixture is written.
    let bytes = Zeroizing::new(rand::random::<[u8; 32]>());
    SigningKey::from_bytes(&bytes)
}

fn manifest() -> Value {
    json!({
        "schema": 1, "app": PRODUCT, "platform": PLATFORM, "installer": FORMAT,
        "version": "0.2.0", "notes": "原生合成发布说明", "url": ARTIFACT,
        "bytes": FIXTURE.len(), "sha256": format!("{:x}", Sha256::digest(FIXTURE)),
    })
}

fn sign(key: &SigningKey, payload: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(payload).unwrap();
    let message = [SIGNING_DOMAIN, payload.as_slice()].concat();
    json!({
        "payload": STANDARD.encode(payload),
        "signature": STANDARD.encode(key.sign(&message).to_bytes()),
    })
    .to_string()
    .into_bytes()
}

fn service(key: &SigningKey, transport: &Arc<FakeTransport>, installed: Version) -> UpdateService {
    let public = STANDARD.encode(key.verifying_key().as_bytes());
    UpdateService {
        channel: Channel::new(ENDPOINT, &public).unwrap(),
        installed,
        transport: transport.clone(),
    }
}

#[test]
fn default_offline_build_has_version_and_notes_and_isolation_wins() {
    assert!(super::protocol::parse_stable_version(super::APP_VERSION).is_ok());
    if super::APP_VERSION == "1.0.11" {
        assert!(super::protocol::valid_notes(super::EMBEDDED_NOTES));
        if super::BUILD_NOTES.is_none() {
            assert_eq!(
                build_notes().and_then(|notes| notes.lines().next()),
                Some("Windows 原生版 1.0.11")
            );
        }
    }
    use crate::update::InstallationStatus::{Managed, Portable, RegistrationMismatch};

    assert_eq!(
        configured_channel(Managed, true, true, Some(ENDPOINT), Some("ignored")),
        Err(Unavailable::Isolated)
    );
    assert_eq!(
        configured_channel(Managed, false, true, None, None),
        Err(Unavailable::MissingConfiguration)
    );
    assert_eq!(
        configured_channel(Portable, false, true, Some(ENDPOINT), Some("ignored")),
        Err(Unavailable::Portable)
    );
    assert_eq!(
        configured_channel(
            RegistrationMismatch,
            false,
            true,
            Some(ENDPOINT),
            Some("ignored"),
        ),
        Err(Unavailable::InstallRegistration)
    );
    assert_eq!(
        configured_channel(Managed, false, true, Some(ENDPOINT), None),
        Err(Unavailable::InvalidConfiguration)
    );
    assert_eq!(
        configured_channel(Managed, false, false, Some(ENDPOINT), Some("ignored")),
        Err(Unavailable::Platform)
    );
    if cfg!(all(windows, target_arch = "x86_64"))
        && super::MANIFEST.is_none()
        && super::PUBLIC_KEY.is_none()
    {
        assert!(matches!(
            UpdateService::from_build(true, false),
            Err(Unavailable::MissingConfiguration)
        ));
        assert!(
            Unavailable::MissingConfiguration
                .to_string()
                .contains("发行者尚未")
        );
    }
}

#[test]
fn transport_accepts_only_http_ok_and_rejects_oversized_headers() {
    use reqwest::StatusCode;
    for status in [
        StatusCode::MOVED_PERMANENTLY,
        StatusCode::FOUND,
        StatusCode::TEMPORARY_REDIRECT,
        StatusCode::PERMANENT_REDIRECT,
        StatusCode::PARTIAL_CONTENT,
    ] {
        assert_eq!(
            transfer::validate_headers(status, None, 1024),
            Err(UpdateError::Http)
        );
    }
    assert_eq!(
        transfer::validate_headers(StatusCode::OK, Some(1025), 1024),
        Err(UpdateError::TooLarge)
    );
    assert_eq!(
        transfer::validate_headers(StatusCode::OK, None, 1024),
        Ok(())
    );
}

#[tokio::test]
async fn signed_release_binds_version_notes_url_and_installer_and_streams_in_an_isolated_stage() {
    let key = signing_key();
    let fake = Arc::new(FakeTransport::default());
    fake.push(ENDPOINT, MAX_MANIFEST, &sign(&key, &manifest()));
    let service = service(&key, &fake, Version::new(0, 1, 0));
    let CheckResult::Available(release) = service.check().await.unwrap() else {
        panic!("signed newer release missing");
    };
    assert_eq!(release.notes(), "原生合成发布说明");
    assert_eq!(*release.version(), Version::new(0, 2, 0));
    fake.push(ARTIFACT, FIXTURE.len() as u64, FIXTURE);
    let progress = Arc::new(Mutex::new(Vec::new()));
    let values = progress.clone();
    let staged = transfer::stage(
        fake.as_ref(),
        release,
        move |bytes, _| values.lock().unwrap().push(bytes),
        |path, version| {
            assert!(path.is_absolute());
            assert_eq!(std::fs::read(path).unwrap(), FIXTURE);
            assert_eq!(*version, Version::new(0, 2, 0));
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(*staged.version(), Version::new(0, 2, 0));
    assert_eq!(*progress.lock().unwrap(), [0, FIXTURE.len() as u64]);
    fake.assert_exhausted();
    // This test validates staging only. It deliberately never launches the payload.
}

#[tokio::test]
async fn refuses_tampering_wrong_authority_other_product_foreign_urls_and_bad_versions() {
    let key = signing_key();
    let fake = Arc::new(FakeTransport::default());
    let service = service(&key, &fake, Version::new(0, 1, 0));
    let valid = sign(&key, &manifest());
    let envelope: Value = serde_json::from_slice(&valid).unwrap();
    for (name, value) in [
        ("notes", json!("tampered notes")),
        ("url", json!("https://elsewhere.example.invalid/setup.exe")),
    ] {
        let mut data = manifest();
        data[name] = value;
        let mut altered = envelope.clone();
        altered["payload"] = json!(STANDARD.encode(serde_json::to_vec(&data).unwrap()));
        fake.push(
            ENDPOINT,
            MAX_MANIFEST,
            &serde_json::to_vec(&altered).unwrap(),
        );
        assert!(matches!(service.check().await, Err(UpdateError::Signature)));
    }
    for (field, value, error) in [
        ("app", json!("myshelltool"), UpdateError::Identity),
        ("platform", json!("aarch64"), UpdateError::Identity),
        ("installer", json!("tauri-nsis"), UpdateError::Identity),
        (
            "url",
            json!(
                "https://elsewhere.example.invalid/myshelltool-native-0.2.0-windows-x86_64-setup.exe"
            ),
            UpdateError::Identity,
        ),
        ("version", json!("0.2.0-beta.1"), UpdateError::Version),
        ("bytes", json!(MAX_INSTALLER + 1), UpdateError::TooLarge),
        ("notes", json!("forged\u{202e}"), UpdateError::Format),
    ] {
        let mut data = manifest();
        data[field] = value;
        fake.push(ENDPOINT, MAX_MANIFEST, &sign(&key, &data));
        assert!(matches!(service.check().await, Err(actual) if actual == error));
    }
    let attacker = signing_key();
    fake.push(ENDPOINT, MAX_MANIFEST, &sign(&attacker, &manifest()));
    assert!(matches!(service.check().await, Err(UpdateError::Signature)));
    fake.assert_exhausted();
}

#[tokio::test]
async fn older_or_foreign_release_and_broken_download_do_not_reach_installer_identity_check() {
    let key = signing_key();
    let fake = Arc::new(FakeTransport::default());
    let current = service(&key, &fake, Version::new(0, 2, 0));
    fake.push(ENDPOINT, MAX_MANIFEST, &sign(&key, &manifest()));
    assert!(matches!(current.check().await, Ok(CheckResult::Current)));
    let newer = service(&key, &fake, Version::new(0, 3, 0));
    fake.push(ENDPOINT, MAX_MANIFEST, &sign(&key, &manifest()));
    assert!(matches!(newer.check().await, Err(UpdateError::Downgrade)));
    let old = service(&key, &fake, Version::new(0, 1, 0));
    let release = old.channel.verify(&sign(&key, &manifest())).unwrap();
    assert_eq!(
        current.check_download(&release),
        Err(UpdateError::Downgrade)
    );
    assert_eq!(
        service(&signing_key(), &fake, Version::new(0, 1, 0)).check_download(&release),
        Err(UpdateError::Identity)
    );
    fn must_not_inspect(_: &Path, _: &Version) -> Result<(), UpdateError> {
        panic!("unverified download reached installer inspection")
    }
    let mut altered = FIXTURE.to_vec();
    altered[0] ^= 1;
    for (bytes, expected) in [
        (altered.as_slice(), UpdateError::Digest),
        (&FIXTURE[..FIXTURE.len() - 1], UpdateError::Digest),
        (
            b"oversized data that is longer than the expected installer".as_slice(),
            UpdateError::TooLarge,
        ),
    ] {
        fake.push(ARTIFACT, FIXTURE.len() as u64, bytes);
        let result =
            transfer::stage(fake.as_ref(), release.clone(), |_, _| {}, must_not_inspect).await;
        assert!(matches!(result, Err(error) if error == expected));
    }
    fake.push(
        ENDPOINT,
        MAX_MANIFEST,
        &vec![0; (MAX_MANIFEST + 1) as usize],
    );
    assert!(matches!(old.check().await, Err(UpdateError::TooLarge)));
    fake.push(ARTIFACT, FIXTURE.len() as u64, FIXTURE);
    assert!(matches!(
        old.download(release, |_, _| {}).await,
        Err(UpdateError::Installer)
    ));
    fake.assert_exhausted();
}

#[tokio::test]
async fn github_releases_channel_pins_repo_tag_and_allows_only_github_asset_redirects() {
    use reqwest::StatusCode;
    let endpoint =
        "https://github.com/RT-2020/myshelltool/releases/latest/download/native-latest.json";
    let expected_url = "https://github.com/RT-2020/myshelltool/releases/download/native-v0.2.0/myshelltool-native-0.2.0-windows-x86_64-setup.exe";
    let key = signing_key();
    let public = STANDARD.encode(key.verifying_key().as_bytes());
    let channel = Channel::new(endpoint, &public).unwrap();
    let repo = channel.github_repo().unwrap().clone();
    assert_eq!(repo, ("RT-2020".to_owned(), "myshelltool".to_owned()));

    let mut payload = manifest();
    payload["url"] = json!(expected_url);
    let release = channel.verify(&sign(&key, &payload)).unwrap();
    assert_eq!(release.url().as_str(), expected_url);
    assert_eq!(release.github_repo(), Some(&repo));

    for bad_url in [
        "https://github.com/RT-2020/other/releases/download/native-v0.2.0/myshelltool-native-0.2.0-windows-x86_64-setup.exe",
        "https://github.com/RT-2020/myshelltool/releases/download/v0.2.0/myshelltool-native-0.2.0-windows-x86_64-setup.exe",
        "https://github.com/RT-2020/myshelltool/releases/latest/download/myshelltool-native-0.2.0-windows-x86_64-setup.exe",
        "https://evil.example.invalid/myshelltool-native-0.2.0-windows-x86_64-setup.exe",
    ] {
        let mut bad = payload.clone();
        bad["url"] = json!(bad_url);
        assert!(matches!(
            channel.verify(&sign(&key, &bad)),
            Err(UpdateError::Identity)
        ));
    }

    let current = Url::parse(endpoint).unwrap();
    let hop1 = transfer::resolve_github_redirect(
        &current,
        StatusCode::FOUND,
        Some("https://github.com/RT-2020/myshelltool/releases/download/native-v0.2.0/native-latest.json"),
        &repo,
    )
    .unwrap()
    .unwrap();
    assert_eq!(hop1.host_str(), Some("github.com"));

    let hop2 = transfer::resolve_github_redirect(
        &hop1,
        StatusCode::FOUND,
        Some("https://release-assets.githubusercontent.com/github-production-release-asset/123?sig=abc"),
        &repo,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        hop2.host_str(),
        Some("release-assets.githubusercontent.com")
    );

    assert!(
        transfer::resolve_github_redirect(
            &hop1,
            StatusCode::FOUND,
            Some(
                "https://objects.githubusercontent.com/github-production-release-asset/123?sig=abc"
            ),
            &repo,
        )
        .unwrap()
        .is_some()
    );

    assert_eq!(
        transfer::resolve_github_redirect(&hop1, StatusCode::OK, None, &repo),
        Ok(None)
    );

    for bad_location in [
        None,
        Some(
            "http://github.com/RT-2020/myshelltool/releases/download/native-v0.2.0/native-latest.json",
        ),
        Some(
            "https://github.com/other/myshelltool/releases/download/native-v0.2.0/native-latest.json",
        ),
        Some("https://github.com/RT-2020/myshelltool/releases/download/../evil"),
        Some(
            "https://github.com:8443/RT-2020/myshelltool/releases/download/native-v0.2.0/native-latest.json",
        ),
        Some("https://evil.example.invalid/asset"),
        Some("https://release-assets.githubusercontent.com/asset#frag"),
    ] {
        assert_eq!(
            transfer::resolve_github_redirect(&current, StatusCode::FOUND, bad_location, &repo),
            Err(UpdateError::Http),
            "expected redirect rejection for {bad_location:?}"
        );
    }

    let static_channel = Channel::new(ENDPOINT, &public).unwrap();
    assert!(static_channel.github_repo().is_none());
}
