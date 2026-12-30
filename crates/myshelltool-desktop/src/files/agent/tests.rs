use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

use sha2::{Digest, Sha256};
use tokio::{
    fs,
    io::{AsyncRead, AsyncWriteExt, ReadBuf, sink},
    runtime::Handle,
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::{
    files::{FileClient, FileError, TransferControl, mcp_transfer::Direction},
    transport::{
        self, ConnectOptions, NetworkSettings, TerminalSize, TransportEvent, TransportHandle,
        fixture,
    },
};

use super::*;

const COPY_CHUNK_BOUND: usize = 64 * 1024;
const BYTE_PATTERN: [u8; COPY_CHUNK_BOUND + 255] = {
    let mut bytes = [0; COPY_CHUNK_BOUND + 255];
    let mut index = 0;
    while index < bytes.len() {
        bytes[index] = (index % 256) as u8;
        index += 1;
    }
    bytes
};

struct SyntheticFile {
    total: u64,
    offset: u64,
    generate_bytes: bool,
}

impl AsyncRead for SyntheticFile {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        assert!(buffer.remaining() <= COPY_CHUNK_BOUND);
        let count = (self.total - self.offset).min(buffer.remaining() as u64) as usize;
        if self.generate_bytes {
            let start = (self.offset % 256) as usize;
            buffer.put_slice(&BYTE_PATTERN[start..start + count]);
        } else {
            // The production copy loop passes an already initialized slice.
            // Advance over it to exercise u64 counts without filling or storing 4 GiB.
            buffer.advance(count);
        }
        self.offset += count as u64;
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
#[ignore = "streams a 512 MiB test file through the production copy and digest path"]
async fn agent_copy_fixture_512_mib_bounded_stream_and_verified_digest() {
    const TOTAL: u64 = 512 * 1024 * 1024;
    const EXPECTED: &str = "c047731a3c134f3d34286d608e9c173027d50f43ab9d2064f3c360939977e908";
    let paths = Paths::create().await;
    let target = paths.0.join("bounded-transfer.bin");
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .await
        .unwrap();
    let (requests, _unused) = mpsc::channel(1);
    let client = FileClient::new(requests, CancellationToken::new());
    let mut source = SyntheticFile {
        total: TOTAL,
        offset: 0,
        generate_bytes: true,
    };
    let mut digest = Sha256::new();
    let copied = client
        .copy_file(
            &mut source,
            &mut output,
            TOTAL,
            &TransferControl::default(),
            Some(&mut digest),
        )
        .await
        .unwrap();
    output.sync_all().await.unwrap();
    drop(output);
    let actual = crate::files::local_file_version(&target).await.unwrap();
    assert_eq!(source.offset, TOTAL);
    assert_eq!(copied, TOTAL);
    assert_eq!(actual.bytes(), TOTAL);
    assert_eq!(hex(digest.finalize().into()), EXPECTED);
    assert_eq!(actual.sha256(), EXPECTED);
}

#[tokio::test]
async fn agent_copy_fixture_counts_past_u32_without_allocating_payload() {
    const TOTAL: u64 = (1 << 32) + 128 * 1024 + 1;
    let (requests, _unused) = mpsc::channel(1);
    let client = FileClient::new(requests, CancellationToken::new());
    let mut source = SyntheticFile {
        total: TOTAL,
        offset: 0,
        generate_bytes: false,
    };
    let copied = client
        .copy_file(
            &mut source,
            &mut sink(),
            TOTAL,
            &TransferControl::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(source.offset, TOTAL);
    assert_eq!(copied, TOTAL);
}

struct Paths(PathBuf);

impl Paths {
    async fn create() -> Self {
        let root = std::env::temp_dir().join(format!(
            "myshelltool-agent-files-test-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&root).await.unwrap();
        fs::create_dir(root.join("profile")).await.unwrap();
        Self(root)
    }

    fn profile(&self) -> PathBuf {
        self.0.join("profile")
    }
}

impl Drop for Paths {
    fn drop(&mut self) {
        // The test creates this private, unique directory before opening files.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn connect(fixture: &fixture::Fixture, password: bool) -> TransportHandle {
    let mut transport = transport::spawn(
        &Handle::current(),
        ConnectOptions {
            host: fixture::HOST.into(),
            port: fixture.port(),
            username: fixture::USERNAME.into(),
            password: password.then(|| "synthetic-loopback-only".into()),
            size: TerminalSize {
                columns: 80,
                rows: 24,
            },
            settings: NetworkSettings::default(),
        },
    );
    timeout(Duration::from_secs(10), async {
        loop {
            match transport.try_next_event() {
                Ok(TransportEvent::HostKey(key)) => {
                    assert_eq!(key.fingerprint, fixture.fingerprint());
                    assert!(transport.answer_host_key(true));
                }
                Ok(TransportEvent::Connected) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    sleep(Duration::from_millis(10)).await
                }
                event => panic!("loopback SSH connection failed: {event:?}"),
            }
        }
    })
    .await
    .unwrap();
    transport
}

async fn text_plan(client: &FileClient, path: &str, text: &str, profile: &Path) -> TransferPlan {
    TransferPlan::prepare(
        client.clone(),
        TransferRequest::Text {
            remote: path.into(),
            text: Zeroizing::new(text.into()),
        },
        profile,
        &TransferControl::default(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn capacity_unknown_never_creates_a_stage_and_reports_fallback_reason() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let transport = connect(&fixture, false).await;
    let client = transport.file_client();
    let paths = Paths::create().await;
    let target = "/unavailable/new.txt";
    let plan = text_plan(&client, target, "sample", &paths.profile()).await;
    let result = plan
        .execute(
            TransferControl::default(),
            async || panic!("unverified namespace must not open a shell"),
            || async { Ok(()) },
            |_| panic!("capacity failure recorded staging"),
        )
        .await;
    let Err(TransferError::Capacity(issue)) = result else {
        panic!("expected capacity error")
    };
    assert_eq!(issue.code, "capacity_unknown");
    assert!(!issue.write_started);
    let issue = serde_json::to_value(issue).unwrap();
    assert_eq!(issue["checks"][0]["reason"], "unsupported");
    assert_eq!(issue["checks"][1]["reason"], "path_mapping_unverified");
    assert!(client.stat(target).await.unwrap().is_none());
}

#[tokio::test]
async fn path_tools_create_read_page_list_and_recycle_on_the_loopback() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let transport = connect(&fixture, false).await;
    let client = transport.file_client();
    let paths = Paths::create().await;
    let path = "/demo/report.txt";
    let text = "one 世界\ntwo\n";
    let plan = text_plan(&client, path, text, &paths.profile()).await;
    let receipt = plan
        .execute(
            TransferControl::default(),
            async || None,
            || async { Ok(()) },
            |_| Ok(()),
        )
        .await
        .ok()
        .unwrap();
    assert_eq!(receipt.bytes, text.len() as u64);
    assert_eq!(receipt.cleanup, "cleaned");
    let control = TransferControl::default();
    let (page, revision) = read_page(&client, path, None, 0, 8, &control)
        .await
        .unwrap();
    assert_eq!(page.text, "one 世");
    let (page, _) = read_page(
        &client,
        path,
        Some(&revision),
        page.next_offset.unwrap(),
        65,
        &control,
    )
    .await
    .unwrap();
    assert_eq!(page.text, "界\ntwo\n");
    let (first, next) = list_page(client.clone(), "/demo", None, 1, &control)
        .await
        .unwrap();
    assert_eq!(first.entries.len(), 1);
    let (second, _) = list_page(client.clone(), "/demo", next, 20, &control)
        .await
        .unwrap();
    assert!(
        first
            .entries
            .iter()
            .chain(&second.entries)
            .any(|entry| entry.path == path)
    );
    let recycle = RecyclePlan::prepare(&client, path, &control).await.unwrap();
    let receipt = recycle.execute(&client, &control).await.unwrap();
    assert!(client.stat(path).await.unwrap().is_none());
    client.restore_entry(&receipt).await.unwrap();
    assert_eq!(client.read_file(path, 64).await.unwrap(), text.as_bytes());
}

#[tokio::test]
async fn cancelled_stage_is_cleaned_without_creating_final_target() {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let transport = connect(&fixture, false).await;
    let client = transport.file_client();
    let paths = Paths::create().await;
    let target = "/demo/cancelled.txt";
    let plan = text_plan(&client, target, "cancel before copying", &paths.profile()).await;
    let cancel = CancellationToken::new();
    let events = Mutex::new(Vec::new());
    let result = plan
        .execute(
            TransferControl {
                cancel: cancel.clone(),
                ..Default::default()
            },
            async || None,
            || async { Ok(()) },
            |event| {
                if event.event == "created" {
                    cancel.cancel();
                }
                events
                    .lock()
                    .unwrap()
                    .push((event.path.to_owned(), event.event.to_owned()));
                Ok(())
            },
        )
        .await;
    assert!(matches!(
        result,
        Err(TransferError::File(FileError::Cancelled))
    ));
    let events = events.into_inner().unwrap();
    assert_eq!(
        events
            .iter()
            .map(|(_, state)| state.as_str())
            .collect::<Vec<_>>(),
        ["intent", "created", "cleaned"]
    );
    assert!(client.stat(&events[0].0).await.unwrap().is_none());
    assert!(client.stat(target).await.unwrap().is_none());
}

#[tokio::test]
async fn plan_refuses_competing_file_and_lost_replacement_ack_preserves_verified_backup() {
    let fixture = fixture::start_lost_rename_ack_fixture(&Handle::current()).unwrap();
    let transport = connect(&fixture, false).await;
    let client = transport.file_client();
    let paths = Paths::create().await;
    let target = "/demo/race.txt";
    let plan = text_plan(&client, target, "new", &paths.profile()).await;
    let competitor = text_plan(&client, target, "competing data", &paths.profile()).await;
    assert!(
        competitor
            .execute(
                TransferControl::default(),
                async || None,
                || async { Ok(()) },
                |_| Ok(())
            )
            .await
            .is_ok()
    );
    let result = plan
        .execute(
            TransferControl::default(),
            async || None,
            || async { Ok(()) },
            |_| panic!("occupied target must not stage"),
        )
        .await;
    assert!(matches!(
        result,
        Err(TransferError::File(FileError::Conflict))
    ));
    let plan = text_plan(&client, target, "replacement", &paths.profile()).await;
    let retained = Mutex::new(None);
    let result = plan
        .execute(
            TransferControl::default(),
            async || None,
            || async { Ok(()) },
            |event| {
                if event.event == "retained" {
                    retained.lock().unwrap().replace(event.path.to_owned());
                }
                Ok(())
            },
        )
        .await;
    assert!(matches!(
        result,
        Err(TransferError::File(FileError::CommitUnconfirmed(_)))
    ));
    assert_eq!(
        client
            .read_file(&retained.into_inner().unwrap().unwrap(), 64)
            .await
            .unwrap(),
        b"competing data"
    );
    assert_eq!(client.read_file(target, 64).await.unwrap(), b"replacement");
}

#[cfg(windows)]
#[tokio::test]
async fn streams_binary_past_old_limit_both_directions_under_distinct_names() {
    let fixture = fixture::start_mcp_transfer_test(&Handle::current()).unwrap();
    let transport = connect(&fixture, true).await;
    let client = transport.file_client();
    let paths = Paths::create().await;
    let profile = paths.profile();
    let source = paths.0.join("upload.bin");
    let target = paths.0.join("downloaded.data");
    let remote = "/demo/transfer-lab/remote.bin";
    let mut input = fs::File::create(&source).await.unwrap();
    for chunk in [&[0xff; 65_536][..], &[0xc0; 65_536][..], &[0xee][..]] {
        input.write_all(chunk).await.unwrap();
    }
    drop(input);
    let local_version = crate::files::local_file_version(&source).await.unwrap();
    let callbacks = Arc::new(Mutex::new(Vec::new()));
    for (direction, local) in [
        (Direction::Upload, source),
        (Direction::Download, target.clone()),
    ] {
        let plan = TransferPlan::prepare(
            client.clone(),
            TransferRequest::Paths {
                direction,
                local,
                remote: remote.into(),
            },
            &profile,
            &TransferControl::default(),
        )
        .await
        .unwrap();
        let receipt = plan
            .execute(
                TransferControl::default(),
                async || None,
                || async { Ok(()) },
                |event| {
                    callbacks.lock().unwrap().push(event.event.to_owned());
                    Ok(())
                },
            )
            .await
            .ok()
            .unwrap();
        assert_eq!(receipt.bytes, 131_073);
        assert_eq!(receipt.sha256, local_version.sha256());
    }
    assert_eq!(
        crate::files::local_file_version(&target)
            .await
            .unwrap()
            .sha256(),
        local_version.sha256()
    );
    assert_eq!(
        callbacks.lock().unwrap().as_slice(),
        [
            "intent", "created", "cleaned", "intent", "created", "cleaned"
        ]
    );
}
