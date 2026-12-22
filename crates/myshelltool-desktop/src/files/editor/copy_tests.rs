use super::{
    FileError, read_local_snapshot, review_editor_local_copy_destination,
    tests::{Fixture, verified_loopback},
    write_reviewed_editor_local_copy,
};
use crate::transport::fixture;
use tokio::{fs, runtime::Handle};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn reviewed_editor_copy_local_requires_the_exact_reviewed_bytes() {
    let fixture = Fixture::new();
    let source = fixture.0.join("source.txt");
    let target = fixture.0.join("target.txt");
    fs::write(&source, b"source").await.unwrap();
    fs::write(&target, b"before").await.unwrap();
    let cancel = CancellationToken::new();
    let review = review_editor_local_copy_destination(&target, Some(&source), &cancel)
        .await
        .unwrap();
    let original = review.original().unwrap();
    assert_eq!(original.bytes, b"before");
    let modified = fs::metadata(&target).await.unwrap().modified().unwrap();
    fs::write(&target, b"change").await.unwrap();
    std::fs::File::options()
        .write(true)
        .open(&target)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(
        read_local_snapshot(&target).await.unwrap().revision,
        original.revision
    );
    assert_eq!(
        write_reviewed_editor_local_copy(review, b"edited".to_vec(), cancel.clone()).await,
        Err(FileError::Conflict)
    );
    let review = review_editor_local_copy_destination(&target, Some(&source), &cancel)
        .await
        .unwrap();
    assert_eq!(review.original().unwrap().bytes, b"change");
    let saved = write_reviewed_editor_local_copy(review, b"edited".to_vec(), cancel)
        .await
        .unwrap();
    assert_eq!(saved.bytes, b"edited");
    assert_eq!(fs::read(&source).await.unwrap(), b"source");
    assert_eq!(fs::read(&target).await.unwrap(), b"edited");
    assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 2);
}

#[tokio::test]
async fn reviewed_editor_copy_local_rejects_aliases_and_revoked_approvals() {
    let fixture = Fixture::new();
    let source = fixture.0.join("Source.txt");
    let target = fixture.0.join("target.txt");
    let alias = fixture.0.join("alias.txt");
    fs::write(&source, b"source").await.unwrap();
    fs::write(&target, b"before").await.unwrap();
    fs::hard_link(&source, &alias).await.unwrap();
    let cancel = CancellationToken::new();
    assert!(
        review_editor_local_copy_destination(&alias, Some(&source), &cancel)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("相同")
    );
    #[cfg(windows)]
    if fixture.0.join("source.txt").exists() {
        assert!(
            review_editor_local_copy_destination(
                &fixture.0.join("source.txt"),
                Some(&source),
                &cancel
            )
            .await
            .is_err()
        );
    }
    let review = review_editor_local_copy_destination(&target, Some(&source), &cancel)
        .await
        .unwrap();
    cancel.cancel();
    assert!(
        write_reviewed_editor_local_copy(review, b"edited".to_vec(), cancel)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&target).await.unwrap(), b"before");
    assert_eq!(fs::read(&source).await.unwrap(), b"source");
}

#[tokio::test]
async fn reviewed_editor_copy_local_rejects_replaced_directory_and_serializes_writes() {
    let fixture = Fixture::new();
    let dir = fixture.0.join("before");
    fs::create_dir(&dir).await.unwrap();
    let path = dir.join("target.txt");
    fs::write(&path, b"before").await.unwrap();
    let cancel = CancellationToken::new();
    let review = review_editor_local_copy_destination(&path, None, &cancel)
        .await
        .unwrap();
    let saved_dir = fixture.0.join("original");
    fs::rename(&dir, &saved_dir).await.unwrap();
    fs::create_dir(&dir).await.unwrap();
    fs::write(&path, b"before").await.unwrap();
    assert_eq!(
        write_reviewed_editor_local_copy(review, b"edited".to_vec(), cancel.clone()).await,
        Err(FileError::Conflict)
    );
    let first = review_editor_local_copy_destination(&path, None, &cancel)
        .await
        .unwrap();
    let second = review_editor_local_copy_destination(&path, None, &cancel)
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        write_reviewed_editor_local_copy(first, b"first".to_vec(), cancel.clone()),
        write_reviewed_editor_local_copy(second, b"second".to_vec(), cancel)
    );
    assert!(matches!(
        (first, second),
        (Ok(_), Err(FileError::Conflict)) | (Err(FileError::Conflict), Ok(_))
    ));
    assert_eq!(
        fs::read(saved_dir.join("target.txt")).await.unwrap(),
        b"before"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_editor_copy_remote_rejects_stale_bytes_and_serializes_writes() {
    let fixture = fixture::start_editor_fixture(&Handle::current(), false).unwrap();
    let transport = verified_loopback(&fixture).await;
    let files = transport.file_client();
    let other_transport = verified_loopback(&fixture).await;
    let other = other_transport.file_client();
    let path = "/demo/hello.txt";
    let cancel = CancellationToken::new();
    let stale = files
        .review_editor_remote_copy_destination(path, None, &cancel)
        .await
        .unwrap();
    let original = stale.original().unwrap();
    let other_bytes = vec![b'z'; original.bytes.len()];
    let replacement = other
        .replace_editor_snapshot(path, other_bytes.clone(), original)
        .await
        .unwrap();
    assert_eq!(original.revision, replacement.revision);
    assert_eq!(
        files
            .write_reviewed_editor_remote_copy(stale, b"edited".to_vec(), cancel.clone())
            .await,
        Err(FileError::Conflict)
    );
    assert_eq!(
        files.read_editor_snapshot(path).await.unwrap().bytes,
        other_bytes
    );
    let first = files
        .review_editor_remote_copy_destination(path, None, &cancel)
        .await
        .unwrap();
    let second = other
        .review_editor_remote_copy_destination(path, None, &cancel)
        .await
        .unwrap();
    let (first, second) = tokio::join!(
        files.write_reviewed_editor_remote_copy(first, b"first".to_vec(), cancel.clone()),
        other.write_reviewed_editor_remote_copy(second, b"second".to_vec(), cancel)
    );
    assert!(matches!(
        (first, second),
        (Ok(_), Err(FileError::Conflict)) | (Err(FileError::Conflict), Ok(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_editor_copy_remote_enforces_target_type_alias_and_revocation() {
    let fixture = fixture::start_editor_fixture(&Handle::current(), false).unwrap();
    let transport = verified_loopback(&fixture).await;
    let files = transport.file_client();
    let path = "/demo/hello.txt";
    let cancel = CancellationToken::new();
    let original = files.read_editor_snapshot(path).await.unwrap();
    for (target, source) in [
        ("/demo/示例/../hello.txt", Some(path)),
        ("/demo/跳过的链接", None),
        ("/proc/stat", None),
    ] {
        assert!(
            files
                .review_editor_remote_copy_destination(target, source, &cancel)
                .await
                .is_err()
        );
    }
    assert!(
        files
            .review_editor_new_destination(path, &cancel)
            .await
            .is_err()
    );
    let review = files
        .review_editor_remote_copy_destination(path, None, &cancel)
        .await
        .unwrap();
    cancel.cancel();
    assert!(
        files
            .write_reviewed_editor_remote_copy(review, b"edited".to_vec(), cancel)
            .await
            .is_err()
    );
    assert_eq!(files.read_editor_snapshot(path).await.unwrap(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_editor_copy_remote_without_extension_rejects_overwrite_and_can_create() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let transport = verified_loopback(&fixture).await;
    let files = transport.file_client();
    let cancel = CancellationToken::new();
    let path = "/demo/hello.txt";
    let original = files.read_editor_snapshot(path).await.unwrap();
    let error = files
        .review_editor_remote_copy_destination(path, None, &cancel)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("未协商"));
    let review = files
        .review_editor_remote_copy_destination("/demo/new.txt", Some(path), &cancel)
        .await
        .unwrap();
    assert!(review.original().is_none());
    assert_eq!(review.path(), "/demo/new.txt");
    let saved = files
        .write_reviewed_editor_remote_copy(review, b"new".to_vec(), cancel)
        .await
        .unwrap();
    assert_eq!(saved.bytes, b"new");
    assert_eq!(files.read_editor_snapshot(path).await.unwrap(), original);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewed_editor_copy_remote_distinguishes_refusal_and_unconfirmed_commit() {
    for lost_ack in [false, true] {
        let runtime = Handle::current();
        let fixture = if lost_ack {
            fixture::start_lost_rename_ack_fixture(&runtime)
        } else {
            fixture::start_editor_fixture(&runtime, true)
        }
        .unwrap();
        let transport = verified_loopback(&fixture).await;
        let files = transport.file_client();
        let path = "/demo/hello.txt";
        let cancel = CancellationToken::new();
        let review = files
            .review_editor_remote_copy_destination(path, None, &cancel)
            .await
            .unwrap();
        let original = review.original().unwrap().bytes.clone();
        let edited = b"new content".to_vec();
        let error = files
            .write_reviewed_editor_remote_copy(review, edited.clone(), cancel)
            .await
            .unwrap_err();
        if lost_ack {
            assert!(matches!(error, FileError::CommitUnconfirmed(_)));
        } else {
            assert!(error.to_string().contains("服务端拒绝原子替换"));
        }
        assert_eq!(
            files.read_editor_snapshot(path).await.unwrap().bytes,
            if lost_ack { edited } else { original }
        );
        assert!(
            files
                .list(Some("/demo"))
                .await
                .unwrap()
                .entries
                .iter()
                .all(|entry| !entry.name.ends_with(".editor"))
        );
    }
}
