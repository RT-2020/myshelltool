use std::path::Path;
#[cfg(windows)]
use std::process::Command;

use super::{FileError, LocalFileVersion, local_file_version};

pub(crate) async fn reveal_download_if_current(
    path: &Path,
    expected: &LocalFileVersion,
) -> Result<(), FileError> {
    reveal_with(path, expected, |path| reveal_in_explorer(path)).await
}

async fn reveal_with(
    path: &Path,
    expected: &LocalFileVersion,
    reveal: impl FnOnce(&Path) -> Result<(), FileError>,
) -> Result<(), FileError> {
    if !path.is_absolute() {
        return Err(FileError::Other("下载目标路径无效，未打开文件夹。".into()));
    }
    let current = local_file_version(path).await?;
    if &current != expected {
        return Err(FileError::Conflict);
    }
    reveal(expected.path())
}

#[cfg(windows)]
fn reveal_in_explorer(path: &Path) -> Result<(), FileError> {
    Command::new("explorer.exe")
        .arg("/select,")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|_| FileError::Other("无法在资源管理器中显示下载文件。".into()))
}

#[cfg(not(windows))]
fn reveal_in_explorer(_: &Path) -> Result<(), FileError> {
    Err(FileError::Other(
        "仅 Windows 桌面版支持在资源管理器中显示下载文件。".into(),
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Mutex},
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "myshelltool-download-reveal-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::write(&path, "synthetic completed download").unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[tokio::test]
    async fn mock_reveal_receives_only_the_unchanged_absolute_download_path() {
        let fixture = Fixture::new();
        let expected = local_file_version(&fixture.0).await.unwrap();
        let revealed = Arc::new(Mutex::new(None));
        let observed = revealed.clone();
        reveal_with(&fixture.0, &expected, move |path| {
            *observed.lock().unwrap() = Some(path.to_owned());
            Ok(())
        })
        .await
        .unwrap();
        let revealed = revealed.lock().unwrap();
        let revealed = revealed.as_deref().expect("reveal callback was not called");
        assert_eq!(revealed, expected.path());
        assert_eq!(revealed, fs::canonicalize(&fixture.0).unwrap());
    }

    #[tokio::test]
    async fn changed_download_is_not_passed_to_the_reveal_action() {
        let fixture = Fixture::new();
        let expected = local_file_version(&fixture.0).await.unwrap();
        fs::write(&fixture.0, "changed after completion").unwrap();
        let called = Arc::new(Mutex::new(false));
        let observed = called.clone();
        assert!(
            reveal_with(&fixture.0, &expected, move |_| {
                *observed.lock().unwrap() = true;
                Ok(())
            })
            .await
            .is_err()
        );
        assert!(!*called.lock().unwrap());
    }

    #[tokio::test]
    async fn relative_path_is_rejected_before_fingerprinting_or_reveal() {
        let fixture = Fixture::new();
        let expected = local_file_version(&fixture.0).await.unwrap();
        let called = Arc::new(Mutex::new(false));
        let observed = called.clone();
        assert!(
            reveal_with(Path::new("relative-file"), &expected, move |_| {
                *observed.lock().unwrap() = true;
                Ok(())
            })
            .await
            .is_err()
        );
        assert!(!*called.lock().unwrap());
    }

    #[tokio::test]
    async fn missing_download_is_not_passed_to_the_reveal_action() {
        let fixture = Fixture::new();
        let expected = local_file_version(&fixture.0).await.unwrap();
        fs::remove_file(&fixture.0).unwrap();
        let called = Arc::new(Mutex::new(false));
        let observed = called.clone();
        assert!(
            reveal_with(&fixture.0, &expected, move |_| {
                *observed.lock().unwrap() = true;
                Ok(())
            })
            .await
            .is_err()
        );
        assert!(!*called.lock().unwrap());
    }
}
