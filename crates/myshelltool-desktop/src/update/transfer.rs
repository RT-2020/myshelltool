use std::{path::Path, process::Child, time::Duration};

use async_trait::async_trait;
use reqwest::{Client, Url};
use sha2::{Digest, Sha256};
use tokio::{fs, io::AsyncWriteExt};

use super::{Release, UpdateError, protocol::MAX_MANIFEST};

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_GITHUB_REDIRECTS: usize = 3;
const GITHUB_HOST: &str = "github.com";
const GITHUB_ASSET_HOSTS: &[&str] = &[
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];

#[async_trait]
pub(super) trait ResponseBody: Send {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, UpdateError>;
}

#[async_trait]
pub(super) trait Transport: Send + Sync {
    async fn get(
        &self,
        url: &Url,
        maximum: u64,
        github_repo: Option<&(String, String)>,
    ) -> Result<Box<dyn ResponseBody>, UpdateError>;
}

pub(super) struct HttpTransport(Client);

impl HttpTransport {
    pub(super) fn new() -> Result<Self, UpdateError> {
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            // Cargo feature unification can enable decoders through another consumer. The
            // updater checks the transferred bytes, so keep content decoding disabled here.
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(20))
            .timeout(DOWNLOAD_TIMEOUT)
            .build()
            .map_err(|_| UpdateError::Network)?;
        Ok(Self(client))
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn get(
        &self,
        url: &Url,
        maximum: u64,
        github_repo: Option<&(String, String)>,
    ) -> Result<Box<dyn ResponseBody>, UpdateError> {
        let mut current = url.clone();
        let mut redirects = 0usize;
        loop {
            let response = self
                .0
                .get(current.clone())
                .send()
                .await
                .map_err(transport_error)?;
            if let Some(repo) = github_repo {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .map(|value| value.to_str().map_err(|_| UpdateError::Http))
                    .transpose()?;
                if let Some(next) =
                    resolve_github_redirect(&current, response.status(), location, repo)?
                {
                    if redirects >= MAX_GITHUB_REDIRECTS {
                        return Err(UpdateError::Http);
                    }
                    redirects += 1;
                    current = next;
                    continue;
                }
            }
            if response
                .headers()
                .get_all(reqwest::header::CONTENT_ENCODING)
                .iter()
                .any(|encoding| encoding != "identity")
            {
                return Err(UpdateError::Http);
            }
            validate_headers(response.status(), response.content_length(), maximum)?;
            return Ok(Box::new(response));
        }
    }
}

pub(super) fn resolve_github_redirect(
    current: &Url,
    status: reqwest::StatusCode,
    location: Option<&str>,
    repo: &(String, String),
) -> Result<Option<Url>, UpdateError> {
    if !matches!(
        status,
        reqwest::StatusCode::MOVED_PERMANENTLY
            | reqwest::StatusCode::FOUND
            | reqwest::StatusCode::TEMPORARY_REDIRECT
            | reqwest::StatusCode::PERMANENT_REDIRECT
    ) {
        return Ok(None);
    }
    let location = location.ok_or(UpdateError::Http)?;
    let target = current.join(location).map_err(|_| UpdateError::Http)?;
    if target.scheme() != "https"
        || !target.has_host()
        || target.port().is_some()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err(UpdateError::Http);
    }
    let lower_path = target.path().to_ascii_lowercase();
    if lower_path.contains("%2f") || lower_path.contains("%5c") {
        return Err(UpdateError::Http);
    }
    if target
        .path_segments()
        .is_some_and(|mut segments| segments.any(|segment| matches!(segment, "." | "..")))
    {
        return Err(UpdateError::Http);
    }
    match target.host_str() {
        Some(GITHUB_HOST) => {
            let prefix = format!("/{}/{}/releases/download/", repo.0, repo.1);
            if !target.path().starts_with(&prefix) {
                return Err(UpdateError::Http);
            }
        }
        Some(host) if GITHUB_ASSET_HOSTS.contains(&host) => {}
        _ => return Err(UpdateError::Http),
    }
    Ok(Some(target))
}

pub(super) fn validate_headers(
    status: reqwest::StatusCode,
    content_length: Option<u64>,
    maximum: u64,
) -> Result<(), UpdateError> {
    if status != reqwest::StatusCode::OK {
        return Err(UpdateError::Http);
    }
    if content_length.is_some_and(|length| length > maximum) {
        return Err(UpdateError::TooLarge);
    }
    Ok(())
}

#[async_trait]
impl ResponseBody for reqwest::Response {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, UpdateError> {
        Ok(self
            .chunk()
            .await
            .map_err(transport_error)?
            .map(|bytes| bytes.to_vec()))
    }
}

fn transport_error(error: reqwest::Error) -> UpdateError {
    if error.is_timeout() {
        UpdateError::Timeout
    } else {
        UpdateError::Network
    }
}

pub(super) async fn get_manifest(
    transport: &dyn Transport,
    endpoint: &Url,
    github_repo: Option<&(String, String)>,
) -> Result<Vec<u8>, UpdateError> {
    tokio::time::timeout(CHECK_TIMEOUT, async {
        let mut response = transport.get(endpoint, MAX_MANIFEST, github_repo).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            checked_length(bytes.len() as u64, chunk.len(), MAX_MANIFEST)?;
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| UpdateError::Timeout)?
}

fn checked_length(current: u64, chunk: usize, maximum: u64) -> Result<u64, UpdateError> {
    current
        .checked_add(chunk as u64)
        .filter(|length| *length <= maximum)
        .ok_or(UpdateError::TooLarge)
}

pub struct StagedInstaller {
    stage: tempfile::TempDir,
    release: Release,
}

impl StagedInstaller {
    pub fn version(&self) -> &semver::Version {
        self.release.version()
    }

    #[cfg(all(test, windows, target_arch = "x86_64"))]
    pub(super) fn path_for_release_smoke(&self) -> std::path::PathBuf {
        self.stage.path().join(self.release.filename())
    }

    /// Called only after the desktop has obtained explicit confirmation and checked all windows.
    /// Reopens the staged file without write/delete sharing and rechecks its signed digest and
    /// native PE version information while holding that handle through CreateProcess.
    pub fn launch_verified(&self) -> Result<Child, UpdateError> {
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            let path = self.stage.path().join(self.release.filename());
            super::windows::launch(&path, self.stage.path(), &self.release)
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        {
            let _ = &self.stage;
            Err(UpdateError::Launch)
        }
    }
}

pub(super) async fn stage(
    transport: &dyn Transport,
    release: Release,
    progress: impl Fn(u64, u64) + Send,
    inspect: impl FnOnce(&Path, &semver::Version) -> Result<(), UpdateError> + Send + 'static,
) -> Result<StagedInstaller, UpdateError> {
    let expected = release.bytes();
    tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
        let stage = tempfile::Builder::new()
            .prefix("myshelltool-native-update-")
            .tempdir()
            .map_err(|_| UpdateError::Storage)?;
        let path = stage.path().join(release.filename());
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .await
            .map_err(|_| UpdateError::Storage)?;
        let mut response = transport
            .get(release.url(), expected, release.github_repo())
            .await?;
        let mut hasher = Sha256::new();
        let mut bytes = 0;
        progress(0, expected);
        while let Some(chunk) = response.chunk().await? {
            bytes = checked_length(bytes, chunk.len(), expected)?;
            file.write_all(&chunk)
                .await
                .map_err(|_| UpdateError::Storage)?;
            hasher.update(chunk);
            progress(bytes, expected);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if bytes != expected || digest != release.digest() {
            return Err(UpdateError::Digest);
        }
        file.sync_all().await.map_err(|_| UpdateError::Storage)?;
        drop(file);
        let version = release.version().clone();
        // Move the temporary directory into the worker so aborting the async owner cannot remove
        // it while the platform verifier is reading the version resource.
        let stage = tokio::task::spawn_blocking(move || {
            inspect(&path, &version)?;
            Ok(stage)
        })
        .await
        .map_err(|_| UpdateError::Storage)??;
        Ok(StagedInstaller { stage, release })
    })
    .await
    .map_err(|_| UpdateError::Timeout)?
}
