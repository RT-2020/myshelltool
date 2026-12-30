use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::Url;
use semver::Version;
use serde::Deserialize;

use super::{MAX_NOTES, UpdateError};

pub(super) const MAX_MANIFEST: u64 = 192 * 1024;
const MAX_PAYLOAD: usize = 128 * 1024;
pub(super) const MAX_INSTALLER: u64 = 192 * 1024 * 1024;
pub(super) const PRODUCT: &str = "myshelltool-native";
pub(super) const PLATFORM: &str = "windows-x86_64";
pub(super) const FORMAT: &str = "native-nsis-v1";
pub(super) const SIGNING_DOMAIN: &[u8] = b"myshelltool-native/windows-x86_64/update-manifest/v1\0";

struct Authority {
    endpoint: Url,
    github_repo: Option<(String, String)>,
    key: VerifyingKey,
}

#[derive(Clone)]
pub(super) struct Channel(Arc<Authority>);

#[derive(Clone)]
pub struct Release(Arc<ReleaseData>);

struct ReleaseData {
    version: Version,
    notes: String,
    url: Url,
    github_repo: Option<(String, String)>,
    filename: String,
    bytes: u64,
    digest: [u8; 32],
    authority: Arc<Authority>,
}

impl Release {
    #[cfg(feature = "test-support")]
    pub(crate) fn for_display_test(notes: &str) -> Self {
        let host = Url::parse("https://updates.example.invalid/manifest.json").unwrap();
        let seed = zeroize::Zeroizing::new(rand::random::<[u8; 32]>());
        let key = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
        Self(Arc::new(ReleaseData {
            version: Version::new(999, 1, 0),
            notes: notes.into(),
            url: host.clone(),
            github_repo: None,
            filename: "synthetic-installer.exe".into(),
            bytes: 25 * 1024 * 1024,
            digest: [0; 32],
            authority: Arc::new(Authority {
                endpoint: host,
                github_repo: None,
                key,
            }),
        }))
    }

    pub fn version(&self) -> &Version {
        &self.0.version
    }

    pub fn notes(&self) -> &str {
        &self.0.notes
    }

    pub fn bytes(&self) -> u64 {
        self.0.bytes
    }

    pub(super) fn url(&self) -> &Url {
        &self.0.url
    }

    pub(super) fn github_repo(&self) -> Option<&(String, String)> {
        self.0.github_repo.as_ref()
    }

    pub(super) fn filename(&self) -> &str {
        &self.0.filename
    }

    pub(super) fn digest(&self) -> [u8; 32] {
        self.0.digest
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    schema: u32,
    app: String,
    platform: String,
    installer: String,
    version: String,
    notes: String,
    url: String,
    bytes: u64,
    sha256: String,
}

impl Channel {
    pub(super) fn new(manifest: &str, key: &str) -> Result<Self, UpdateError> {
        let endpoint = https_url(manifest)?;
        if endpoint
            .path_segments()
            .and_then(|mut parts| parts.next_back())
            .is_none_or(|name| name.is_empty())
        {
            return Err(UpdateError::Format);
        }
        let key: [u8; 32] = STANDARD
            .decode(key)
            .map_err(|_| UpdateError::Signature)?
            .try_into()
            .map_err(|_| UpdateError::Signature)?;
        let key = VerifyingKey::from_bytes(&key).map_err(|_| UpdateError::Signature)?;
        if key.is_weak() {
            return Err(UpdateError::Signature);
        }
        let github_repo = github_release_repo(&endpoint);
        Ok(Self(Arc::new(Authority {
            endpoint,
            github_repo,
            key,
        })))
    }

    pub(super) fn endpoint(&self) -> &Url {
        &self.0.endpoint
    }

    pub(super) fn github_repo(&self) -> Option<&(String, String)> {
        self.0.github_repo.as_ref()
    }

    pub(super) fn issued(&self, release: &Release) -> bool {
        let authority = &release.0.authority;
        authority.endpoint == self.0.endpoint && authority.key == self.0.key
    }

    pub(super) fn verify(&self, envelope: &[u8]) -> Result<Release, UpdateError> {
        if envelope.len() as u64 > MAX_MANIFEST {
            return Err(UpdateError::TooLarge);
        }
        let envelope: Envelope =
            serde_json::from_slice(envelope).map_err(|_| UpdateError::Format)?;
        let payload = STANDARD
            .decode(envelope.payload)
            .map_err(|_| UpdateError::Format)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(UpdateError::TooLarge);
        }
        let signature = STANDARD
            .decode(envelope.signature)
            .map_err(|_| UpdateError::Signature)?;
        let signature = Signature::from_slice(&signature).map_err(|_| UpdateError::Signature)?;
        let mut message = Vec::with_capacity(SIGNING_DOMAIN.len() + payload.len());
        message.extend_from_slice(SIGNING_DOMAIN);
        message.extend_from_slice(&payload);
        self.0
            .key
            .verify_strict(&message, &signature)
            .map_err(|_| UpdateError::Signature)?;
        let payload: Payload = serde_json::from_slice(&payload).map_err(|_| UpdateError::Format)?;
        if payload.schema != 1
            || payload.app != PRODUCT
            || payload.platform != PLATFORM
            || payload.installer != FORMAT
        {
            return Err(UpdateError::Identity);
        }
        let version = parse_stable_version(&payload.version)?;
        if !valid_notes(&payload.notes) {
            return Err(UpdateError::Format);
        }
        if payload.bytes == 0 || payload.bytes > MAX_INSTALLER {
            return Err(UpdateError::TooLarge);
        }
        let filename = format!("{PRODUCT}-{version}-{PLATFORM}-setup.exe");
        let expected = if let Some((owner, repo)) = &self.0.github_repo {
            https_url(&format!(
                "https://github.com/{owner}/{repo}/releases/download/native-v{version}/{filename}"
            ))?
        } else {
            let mut expected = self.0.endpoint.clone();
            expected
                .path_segments_mut()
                .map_err(|_| UpdateError::Format)?
                .pop()
                .push(&filename);
            expected
        };
        let url = https_url(&payload.url)?;
        if url != expected {
            return Err(UpdateError::Identity);
        }
        Ok(Release(Arc::new(ReleaseData {
            version,
            notes: payload.notes,
            url,
            github_repo: self.0.github_repo.clone(),
            filename,
            bytes: payload.bytes,
            digest: sha256_hex(&payload.sha256)?,
            authority: self.0.clone(),
        })))
    }
}

pub(super) fn parse_stable_version(text: &str) -> Result<Version, UpdateError> {
    let version = Version::parse(text).map_err(|_| UpdateError::Version)?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || [version.major, version.minor, version.patch]
            .into_iter()
            .any(|part| part > u64::from(u16::MAX))
    {
        return Err(UpdateError::Version);
    }
    Ok(version)
}

pub(super) fn valid_notes(notes: &str) -> bool {
    notes.len() <= MAX_NOTES
        && !notes.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn github_release_repo(endpoint: &Url) -> Option<(String, String)> {
    if endpoint.scheme() != "https"
        || endpoint.host_str() != Some("github.com")
        || endpoint.port().is_some()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return None;
    }
    let segments: Vec<&str> = endpoint.path_segments()?.collect();
    let [owner, repo, "releases", "latest", "download", file] = segments.as_slice() else {
        return None;
    };
    let valid_segment = |value: &str| {
        !value.is_empty()
            && !matches!(value, "." | "..")
            && !value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
            && !value.to_ascii_lowercase().contains("%2f")
            && !value.to_ascii_lowercase().contains("%5c")
    };
    if !valid_segment(owner) || !valid_segment(repo) || !valid_segment(file) {
        return None;
    }
    Some(((*owner).to_owned(), (*repo).to_owned()))
}

fn https_url(text: &str) -> Result<Url, UpdateError> {
    let url = Url::parse(text).map_err(|_| UpdateError::Format)?;
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || url.as_str() != text
    {
        return Err(UpdateError::Identity);
    }
    Ok(url)
}

fn sha256_hex(text: &str) -> Result<[u8; 32], UpdateError> {
    let mut result = [0; 32];
    let bytes = text.as_bytes();
    if bytes.len() != result.len() * 2 {
        return Err(UpdateError::Format);
    }
    for (output, [hi, lo]) in result.iter_mut().zip(bytes.as_chunks::<2>().0) {
        let nibble = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(UpdateError::Format),
        };
        *output = (nibble(*hi)? << 4) | nibble(*lo)?;
    }
    Ok(result)
}
