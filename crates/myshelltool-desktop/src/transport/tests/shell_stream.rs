use std::sync::atomic::AtomicUsize;

use super::*;
use crate::transport::diagnostics::{ShellEvent, ShellState};

async fn connected_fixture() -> (fixture::Fixture, TransportHandle) {
    let fixture = fixture::start(&Handle::current()).unwrap();
    let mut transport = spawn(&Handle::current(), options(&fixture));
    wait_for_fingerprint(&mut transport, &fixture).await;
    assert!(transport.answer_host_key(true));
    assert!(matches!(
        next_event(&mut transport).await,
        TransportEvent::Connected
    ));
    (fixture, transport)
}

#[tokio::test]
async fn streamed_shell_exceeds_fixed_diagnostic_deadline_and_output_budget() {
    let (_fixture, transport) = connected_fixture().await;
    let diagnostics = transport.diagnostic_client();
    let stdout = Arc::new(AtomicUsize::new(0));
    let stderr = Arc::new(AtomicUsize::new(0));
    let output = (stdout.clone(), stderr.clone());
    let receipt = timeout(
        Duration::from_secs(24),
        diagnostics.approved_shell_stream(
            "fixture-streaming-exec".into(),
            CancellationToken::new(),
            CancellationToken::new(),
            Duration::from_secs(22),
            || true,
            move |event| match event {
                ShellEvent::Stdout(data) => {
                    output.0.fetch_add(data.len(), Ordering::Relaxed);
                }
                ShellEvent::Stderr(data) => {
                    output.1.fetch_add(data.len(), Ordering::Relaxed);
                }
                _ => {}
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(stdout.load(Ordering::Relaxed), 192 * 1024);
    assert_eq!(stderr.load(Ordering::Relaxed), b"fixture warning".len());
    assert_eq!(receipt.state, ShellState::Failed);
    assert_eq!(receipt.exit_code, Some(7));
    assert!(receipt.output_complete && receipt.dispatched);
}

#[tokio::test]
async fn cancelled_shell_with_no_exit_receipt_is_unconfirmed_and_keeps_session() {
    let (_fixture, transport) = connected_fixture().await;
    let diagnostics = transport.diagnostic_client();
    let cancel = CancellationToken::new();
    let observed = cancel.clone();
    let interrupted = timeout(
        TEST_TIMEOUT,
        diagnostics.approved_shell_stream(
            "fixture-no-exit".into(),
            CancellationToken::new(),
            cancel,
            TEST_TIMEOUT,
            || true,
            move |event| {
                if matches!(event, ShellEvent::Stdout(_)) {
                    observed.cancel();
                }
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(interrupted.state, ShellState::Unconfirmed);
    assert_eq!(interrupted.exit_code, None);
    assert!(interrupted.dispatched);
    assert_eq!(
        diagnostics
            .approved_shell("whoami".into(), CancellationToken::new())
            .await
            .unwrap()
            .stdout,
        "sample-account"
    );
}

#[tokio::test]
async fn revoked_shell_does_not_dispatch() {
    let (_fixture, transport) = connected_fixture().await;
    let diagnostics = transport.diagnostic_client();
    let receipt = diagnostics
        .approved_shell_stream(
            "whoami".into(),
            CancellationToken::new(),
            CancellationToken::new(),
            TEST_TIMEOUT,
            || false,
            |_| panic!("revoked execution emitted an event"),
        )
        .await;
    assert_eq!(receipt.code, "authorization_revoked");
    assert!(!receipt.dispatched);
}
