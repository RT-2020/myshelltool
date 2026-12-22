//! Manual, read-only verification of a single explicitly approved SSH endpoint.
//! The password is accepted only on redirected stdin and never written to output.

use std::{
    io::{self, BufRead, IsTerminal, Write},
    net::{Ipv4Addr, SocketAddrV4},
    time::Duration,
};

use alacritty_terminal::{
    Term,
    event::VoidListener,
    grid::Dimensions,
    index::{Column, Line, Point},
    term::Config,
    vte::ansi::Processor,
};
use myshelltool_desktop::{
    files::{FileClient, FileError, MonitorClient},
    transport::{self, ConnectOptions, TerminalSize, TransportEvent, TransportHandle},
};
use tokio::{
    runtime::Handle,
    sync::mpsc::error::TryRecvError,
    time::{sleep, timeout},
};

const TIME_LIMIT: Duration = Duration::from_secs(20);
const COLS: u16 = 93;
const ROWS: u16 = 28;

struct ScreenSize;

impl Dimensions for ScreenSize {
    fn columns(&self) -> usize {
        COLS as usize
    }
    fn screen_lines(&self) -> usize {
        ROWS as usize
    }
    fn total_lines(&self) -> usize {
        ROWS as usize
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match verify().await {
        Ok(Verification::Basic(file_count)) => {
            println!(
                "host_key=true password_auth=true pty_open=true pty_resize_sent=true terminal_unicode_echo=true sftp_realpath=true sftp_list=true sftp_entry_count={file_count} disconnected=true"
            );
            std::process::ExitCode::SUCCESS
        }
        Ok(Verification::WithMonitor) => {
            println!(
                "host_key=true password_auth=true pty_open=true pty_resize_sent=true terminal_unicode_echo=true sftp_realpath=true sftp_list=true monitor_first_sample=true monitor_second_sample=true monitor_closed=true sftp_after_monitor=true pty_after_monitor=true disconnected=true"
            );
            std::process::ExitCode::SUCCESS
        }
        Err(stage) => {
            println!("{stage}=false");
            std::process::ExitCode::FAILURE
        }
    }
}

enum Verification {
    Basic(usize),
    WithMonitor,
}

async fn verify() -> Result<Verification, &'static str> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (monitor, endpoint, user, fingerprint) = match args.as_slice() {
        [endpoint, user, fingerprint] => (false, endpoint, user, fingerprint),
        [option, endpoint, user, fingerprint] if option == "--monitor" => {
            (true, endpoint, user, fingerprint)
        }
        _ => return Err("arguments"),
    };
    let endpoint: SocketAddrV4 = endpoint.parse().map_err(|_| "arguments")?;
    if !Ipv4Addr::is_private(endpoint.ip())
        || endpoint.port() == 0
        || user.is_empty()
        || user.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        || !fingerprint.strip_prefix("SHA256:").is_some_and(|digest| {
            digest.len() == 43
                && digest
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'/'))
        })
    {
        return Err("arguments");
    }

    let input = io::stdin();
    if input.is_terminal() {
        return Err("redirected_stdin");
    }
    println!("ready_for_password=true");
    io::stdout().flush().map_err(|_| "output")?;
    let mut password = String::new();
    use std::io::Read as _;
    input
        .lock()
        .take(4097)
        .read_line(&mut password)
        .map_err(|_| "password_input")?;
    if !password.ends_with('\n') || password.len() > 4096 {
        return Err("password_input");
    }
    password.pop();
    if password.ends_with('\r') {
        password.pop();
    }
    if password.is_empty() || password.contains('\0') {
        return Err("password_input");
    }

    let mut transport = transport::spawn(
        &Handle::current(),
        ConnectOptions {
            host: endpoint.ip().to_string(),
            port: endpoint.port(),
            username: user.clone(),
            password: Some(password),
            settings: Default::default(),
            size: TerminalSize {
                columns: 80,
                rows: 24,
            },
        },
    );

    let verified = match next_event(&mut transport, "host_key").await? {
        TransportEvent::HostKey(key) if key.fingerprint == *fingerprint => {
            transport.answer_host_key(true)
        }
        TransportEvent::HostKey(_) => {
            transport.answer_host_key(false);
            false
        }
        _ => false,
    };
    if !verified {
        return Err("host_key");
    }

    match next_event(&mut transport, "password_auth_or_pty_open").await? {
        TransportEvent::Connected => {}
        _ => return Err("password_auth_or_pty_open"),
    }
    transport.resize(TerminalSize {
        columns: COLS,
        rows: ROWS,
    });
    let files = transport.file_client();
    let result = if monitor {
        let monitor = transport.monitor_client();
        tokio::try_join!(
            verify_listing(&files),
            verify_monitor(&monitor),
            verify_terminal(&mut transport)
        )?;
        monitor.close();
        if monitor.sample().await != Err(FileError::Disconnected) {
            return Err("monitor_closed");
        }
        tokio::try_join!(
            async { files.list(None).await.map_err(|_| "sftp_after_monitor") },
            async {
                verify_terminal(&mut transport)
                    .await
                    .map_err(|_| "pty_after_monitor")
            }
        )?;
        Verification::WithMonitor
    } else {
        let count = verify_listing(&files).await?;
        verify_terminal(&mut transport).await?;
        Verification::Basic(count)
    };

    transport.close();
    timeout(TIME_LIMIT, async {
        loop {
            match next_event(&mut transport, "disconnected").await? {
                TransportEvent::Closed => return Ok(()),
                TransportEvent::Output(_) => {}
                _ => return Err("disconnected"),
            }
        }
    })
    .await
    .map_err(|_| "disconnected")??;
    Ok(result)
}

async fn verify_listing(files: &FileClient) -> Result<usize, &'static str> {
    let realpath = files.canonicalize(".").await.map_err(|_| "sftp_realpath")?;
    let listing = files.list(None).await.map_err(|_| "sftp_list")?;
    if listing.path != realpath {
        return Err("sftp_list");
    }
    Ok(listing.entries.len())
}

async fn verify_monitor(monitor: &MonitorClient) -> Result<(), &'static str> {
    let first = monitor.sample().await.map_err(|_| "monitor_first_sample")?;
    if first.cpu_usage.is_some()
        || first.cpu_cores == 0
        || first.mem_total == 0
        || first.mem_used > first.mem_total
    {
        return Err("monitor_first_sample");
    }
    sleep(Duration::from_secs(2)).await;
    let second = monitor
        .sample()
        .await
        .map_err(|_| "monitor_second_sample")?;
    if second
        .cpu_usage
        .is_none_or(|usage| !(0.0..=100.0).contains(&usage))
        || second.cpu_cores == 0
        || second.mem_total == 0
        || second.mem_used > second.mem_total
    {
        return Err("monitor_second_sample");
    }
    Ok(())
}

async fn verify_terminal(transport: &mut TransportHandle) -> Result<(), &'static str> {
    let nonce = format!("终端验收{:016x}", rand::random::<u64>());
    // Send text on the editable line only. No Enter, command execution, or
    // shell history mutation is needed to observe UTF-8 echo.
    transport
        .try_send_input(nonce.as_bytes())
        .map_err(|_| "terminal_input")?;
    let mut terminal = Term::new(Config::default(), &ScreenSize, VoidListener);
    let mut parser: Processor = Processor::new();
    timeout(TIME_LIMIT, async {
        loop {
            match next_event(transport, "terminal_unicode_echo").await? {
                TransportEvent::Output(bytes) => {
                    parser.advance(&mut terminal, &bytes);
                    if screen_has(&terminal, &nonce) {
                        return Ok(());
                    }
                }
                _ => return Err("terminal_unicode_echo"),
            }
        }
    })
    .await
    .map_err(|_| "terminal_unicode_echo")??;
    transport
        .try_send_input(&[0x15])
        .map_err(|_| "terminal_clear_input")?;
    sleep(Duration::from_millis(100)).await;
    Ok(())
}

fn screen_has(terminal: &Term<VoidListener>, text: &str) -> bool {
    (0..i32::from(ROWS)).any(|row| {
        let line: String = (0..usize::from(COLS))
            .map(|column| terminal.grid()[Point::new(Line(row), Column(column))].c)
            .collect();
        line.replace(' ', "").contains(text)
    })
}

async fn next_event(
    transport: &mut TransportHandle,
    stage: &'static str,
) -> Result<TransportEvent, &'static str> {
    timeout(TIME_LIMIT, async {
        loop {
            match transport.try_next_event() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => sleep(Duration::from_millis(5)).await,
                Err(TryRecvError::Disconnected) => return Err(stage),
            }
        }
    })
    .await
    .map_err(|_| stage)?
}
