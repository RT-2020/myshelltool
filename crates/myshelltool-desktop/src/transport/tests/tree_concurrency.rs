use std::{collections::HashSet, path::Path};

use super::*;
use crate::files::{
    FileError, TransferControl, TransferSlots, TreeMergeDecision, TreeMergeRequest,
};

const FILE_BYTES: usize = 384 * 1024;

fn control(slots: &TransferSlots) -> TransferControl {
    TransferControl {
        slots: Some(slots.clone()),
        ..Default::default()
    }
}

async fn connect(fixture: &fixture::Fixture) -> TransportHandle {
    let runtime = Handle::current();
    let mut transport = spawn(&runtime, options(fixture));
    wait_for_fingerprint(&mut transport, fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    transport
}

fn populate(root: &Path, names: &[&str], bytes: usize) {
    std::fs::create_dir(root).unwrap();
    for (index, name) in names.iter().enumerate() {
        std::fs::write(root.join(name), vec![b'a' + index as u8; bytes]).unwrap();
    }
}

fn interleaves(chunks: &[(String, bool)], write: bool) -> bool {
    let mut seen = HashSet::new();
    let mut stream = None;
    for (path, writable) in chunks {
        if *writable == write && stream != Some(path) {
            if !seen.insert(path) {
                return true;
            }
            stream = Some(path);
        }
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_overlaps_distinct_sftp_files_in_both_directions() {
    let home = TemporaryDirectory::new();
    let source = home.0.join("source");
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    populate(&source, &names, FILE_BYTES);
    let (fixture, probe) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let slots = TransferSlots::new(3);
    let summary = files
        .upload_tree(&source, "/demo/parallel", control(&slots))
        .await
        .unwrap();
    assert_eq!(summary.files_completed, names.len());
    {
        let trace = probe.trace.lock().unwrap();
        assert!(
            (2..=3).contains(&trace.write_peak),
            "simultaneous SFTP write handles {}",
            trace.write_peak
        );
        assert!(interleaves(&trace.chunks, true));
        assert_eq!(
            trace
                .opened
                .iter()
                .filter(|(path, write)| *write && path.starts_with("/demo/parallel/"))
                .count(),
            names.len()
        );
    }
    let downloaded = home.0.join("downloaded");
    let summary = files
        .download_tree("/demo/parallel", &downloaded, control(&slots))
        .await
        .unwrap();
    assert_eq!(summary.files_completed, names.len());
    assert_eq!(summary.bytes, (names.len() * FILE_BYTES) as u64);
    {
        let trace = probe.trace.lock().unwrap();
        assert!(
            (2..=3).contains(&trace.read_peak),
            "simultaneous SFTP read handles {}",
            trace.read_peak
        );
        assert!(interleaves(&trace.chunks, false));
    }
    for name in names {
        assert_eq!(
            std::fs::read(source.join(name)).unwrap(),
            std::fs::read(downloaded.join(name)).unwrap()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_shares_one_slot_across_two_trees_and_an_ordinary_file() {
    let home = TemporaryDirectory::new();
    let sources = [home.0.join("one"), home.0.join("two")];
    for source in &sources {
        populate(source, &["a.txt", "b.txt", "c.txt"], FILE_BYTES);
    }
    let (fixture, probe) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let slots = TransferSlots::new(1);
    let ordinary = sources[0].join("c.txt");
    let destinations = ["/demo/one", "/demo/two"];
    let (first, second, single) = timeout(Duration::from_secs(15), async {
        tokio::join!(
            files.upload_tree(&sources[0], destinations[0], control(&slots)),
            files.upload_tree(&sources[1], destinations[1], control(&slots)),
            files.upload(&ordinary, "/demo/ordinary.txt", control(&slots))
        )
    })
    .await
    .unwrap();
    assert_eq!(first.unwrap().files_completed, 3);
    assert_eq!(second.unwrap().files_completed, 3);
    assert_eq!(single.unwrap(), FILE_BYTES as u64);
    let trace = probe.trace.lock().unwrap();
    assert_eq!(trace.peak, 1);
    assert_eq!(trace.opened.len(), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_keeps_a_single_destination_owner() {
    let home = TemporaryDirectory::new();
    let first = home.0.join("first");
    let second = home.0.join("second");
    populate(&first, &["a.txt", "b.txt", "c.txt"], FILE_BYTES);
    populate(&second, &["a.txt", "b.txt", "c.txt"], 4);
    let (fixture, probe) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let other_transport = connect(&fixture).await;
    let files = transport.file_client();
    let other = other_transport.file_client();
    let slots = TransferSlots::new(3);
    let target = "/demo/shared";
    let (a, b) = tokio::join!(
        files.upload_tree(&first, target, control(&slots)),
        other.upload_tree(&second, target, control(&slots))
    );
    let (winner, failure) = match (a, b) {
        (Ok(summary), Err(failure)) | (Err(failure), Ok(summary)) => (summary, failure),
        results => panic!("expected exactly one tree to publish: {results:?}"),
    };
    assert_eq!(failure.error, FileError::Conflict);
    assert_eq!(failure.summary.files_completed, 0);
    assert_eq!(winner.files_completed, 3);
    assert_eq!(probe.trace.lock().unwrap().opened.len(), 3);
    let entries = files.list(Some(target)).await.unwrap().entries;
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|entry| entry.size * 3 == winner.bytes));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_retains_committed_files_on_a_known_failure() {
    let home = TemporaryDirectory::new();
    let source = home.0.join("source");
    populate(&source, &["a.txt", "denied.txt", "z.txt"], 64);
    let (fixture, probe) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let result = files
        .upload_tree(&source, "/demo/failed", control(&TransferSlots::new(1)))
        .await
        .unwrap_err();
    assert!(!matches!(result.error, FileError::CommitUnconfirmed(_)));
    assert_eq!(result.summary.files_total, 3);
    assert_eq!(result.summary.files_completed, 1);
    assert_eq!(result.summary.files_failed, 1);
    assert_eq!(result.summary.bytes, 64);
    assert_eq!(probe.trace.lock().unwrap().opened.len(), 2);
    let entries = files.list(Some("/demo/failed")).await.unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "a.txt");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_merge_requests_approval_when_a_target_appears_during_commit() {
    let home = TemporaryDirectory::new();
    let source = home.0.join("source");
    populate(&source, &["raced.txt", "z.txt"], 64);
    let (fixture, _) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let slots = TransferSlots::new(1);
    let (decisions, mut requests) = mpsc::channel(1);
    let task = tokio::spawn({
        let files = files.clone();
        async move {
            files
                .merge_upload_tree(&source, "/demo", control(&slots), decisions)
                .await
        }
    });
    let Some(TreeMergeRequest::Conflict {
        answer,
        target,
        may_replace,
        ..
    }) = timeout(Duration::from_secs(10), requests.recv())
        .await
        .unwrap()
    else {
        panic!("concurrent target was not offered for review")
    };
    assert_eq!(target, "/demo/raced.txt");
    assert!(may_replace);
    assert_eq!(
        files.read_file(&target, 64).await.unwrap(),
        b"concurrent original"
    );
    assert!(files.stat("/demo/z.txt").await.unwrap().is_none());
    answer.send(TreeMergeDecision::Skip).ok().unwrap();
    let summary = timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(summary.files_skipped, 1);
    assert_eq!(summary.files_completed, 1);
    assert_eq!(
        files.read_file(&target, 64).await.unwrap(),
        b"concurrent original"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_cancellation_waits_for_uncertain_commit_and_does_not_replay() {
    let home = TemporaryDirectory::new();
    let source = home.0.join("source");
    populate(&source, &["a.txt", "uncertain.txt", "z.txt"], 64);
    let (fixture, probe) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let mut published = probe.uncertain.subscribe();
    probe.hold_uncertain.send_replace(true);
    let control = control(&TransferSlots::new(1));
    let cancel = control.cancel.clone();
    let target = "/demo/uncertain";
    let task = tokio::spawn({
        let files = files.clone();
        async move { files.upload_tree(&source, target, control).await }
    });
    timeout(
        Duration::from_secs(10),
        published.wait_for(|paths| !paths.is_empty()),
    )
    .await
    .unwrap()
    .unwrap();
    cancel.cancel();
    assert!(!task.is_finished());
    probe.hold_uncertain.send_replace(false);
    let failure = timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    let FileError::CommitUnconfirmed(detail) = failure.error else {
        panic!("lost acknowledgement must supersede cancellation");
    };
    assert!(detail.contains("/demo/uncertain/uncertain.txt"));
    assert_eq!(failure.summary.files_completed, 1);
    assert_eq!(failure.summary.unconfirmed.len(), 1);
    assert_eq!(&*published.borrow(), &["/demo/uncertain/uncertain.txt"]);
    let entries = files.list(Some(target)).await.unwrap().entries;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["a.txt", "uncertain.txt"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_concurrency_merge_does_not_hold_slot_or_start_later_files_at_confirmation() {
    let home = TemporaryDirectory::new();
    let source = home.0.join("source");
    populate(&source, &["hello.txt", "z.txt"], 64);
    let (fixture, _) = fixture::start_observed_transfer(&Handle::current()).unwrap();
    let transport = connect(&fixture).await;
    let files = transport.file_client();
    let slots = TransferSlots::new(1);
    let prior = files.read_file("/demo/hello.txt", 512).await.unwrap();
    let ordinary = source.join("z.txt");
    let (decisions, mut requests) = mpsc::channel(1);
    let task = tokio::spawn({
        let files = files.clone();
        let control = control(&slots);
        async move {
            files
                .merge_upload_tree(&source, "/demo", control, decisions)
                .await
        }
    });
    let Some(TreeMergeRequest::Conflict { answer, target, .. }) =
        timeout(Duration::from_secs(10), requests.recv())
            .await
            .unwrap()
    else {
        panic!("missing conflict decision")
    };
    assert_eq!(target, "/demo/hello.txt");
    answer.send(TreeMergeDecision::Overwrite).ok().unwrap();
    let Some(TreeMergeRequest::ConfirmReplacement { answer, detail }) =
        timeout(Duration::from_secs(10), requests.recv())
            .await
            .unwrap()
    else {
        panic!("missing replacement decision")
    };
    assert!(detail.contains("SHA-256"));
    assert!(files.stat("/demo/z.txt").await.unwrap().is_none());
    assert_eq!(
        files.read_file("/demo/hello.txt", 512).await.unwrap(),
        prior
    );
    assert_eq!(
        timeout(
            Duration::from_secs(10),
            files.upload(&ordinary, "/volume/ordinary.txt", control(&slots))
        )
        .await
        .unwrap()
        .unwrap(),
        64,
    );
    answer.send(true).unwrap();
    let summary = timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(summary.files_completed, 2);
    assert_eq!(summary.backups.len(), 1);
    assert_eq!(
        files.read_file(&summary.backups[0], 512).await.unwrap(),
        prior
    );
    assert_eq!(
        files.read_file("/demo/hello.txt", 512).await.unwrap(),
        vec![b'a'; 64]
    );
    assert_eq!(
        files.read_file("/demo/z.txt", 512).await.unwrap(),
        vec![b'b'; 64]
    );
}
