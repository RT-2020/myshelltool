//! In-memory SSH echo server for the native desktop test profile.

mod sftp_fixture;

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use rand::rngs::OsRng;
use russh::{
    Channel, ChannelId, CryptoVec, Error, MethodSet, Pty,
    keys::ssh_key::{Algorithm, PrivateKey},
    server::{self, Auth, Msg, Session},
};
use tokio::{
    net::TcpListener,
    runtime::Handle,
    task::{JoinHandle, JoinSet},
};

use super::{SocketGuard, TerminalSize, ssh_handler::MAX_PACKET_BYTES};
#[cfg(test)]
pub(crate) use sftp_fixture::TransferProbe;

pub const HOST: &str = "127.0.0.1";
pub const USERNAME: &str = "terminal-test";
const MAX_CONNECTIONS: usize = 8;
const BANNER: &str = "\x1b[1;36mSSH 回环测试终端\x1b[0m\r\n输入会原样回显。\r\n";

const PROCESS_FIXTURE_BUSYBOX: usize = 1;
const PROCESS_FIXTURE_MISSING: usize = 2;
#[cfg(any(
    test,
    feature = "test-support",
    all(windows, debug_assertions, feature = "mcp-native-acceptance")
))]
const FIXTURE_SUDO_REPLY: &[u8] = b"fixturesudopassword\n";

pub struct Fixture {
    port: u16,
    task: JoinHandle<()>,
    fingerprint: String,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) observations: Arc<Observations>,
    #[cfg(any(test, feature = "test-support"))]
    interruption: tokio::sync::watch::Sender<()>,
    #[cfg(any(test, feature = "test-support"))]
    authentication_paused: tokio::sync::watch::Sender<bool>,
}

impl Fixture {
    #[cfg(any(test, feature = "test-support"))]
    pub fn sudo_requests_for_test(&self) -> usize {
        self.observations
            .sudo_requests
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sudo_input_attempts_for_test(&self) -> usize {
        self.observations
            .sudo_input_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn interrupt_connections_for_test(&self) {
        self.interruption.send_replace(());
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn authentication_attempts_for_test(&self) -> usize {
        self.observations
            .authentication_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn accepted_connections_for_test(&self) -> usize {
        self.observations
            .accepted_connections
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resized_pty_for_test(&self) -> Option<(u16, u16)> {
        *self.observations.last_resize.lock().ok()?
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn reject_password_for_test(&self, reject: bool) {
        self.observations
            .reject_password
            .store(reject, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pause_authentication_for_test(&self, paused: bool) {
        self.authentication_paused.send_replace(paused);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn shell_requests_for_test(&self) -> usize {
        self.observations
            .shell_requests
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn diagnostic_sample_runs_for_test(&self) -> usize {
        self.observations
            .diagnostic_sample_runs
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn exec_requests_for_test(&self) -> usize {
        self.observations
            .exec_requests
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn public_key_attempts_for_test(&self) -> usize {
        self.observations
            .public_key_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn password_attempts_for_test(&self) -> usize {
        self.observations
            .password_attempts
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn auth_order_for_test(&self) -> Vec<&'static str> {
        self.observations.auth_order.lock().unwrap().clone()
    }

    #[cfg(test)]
    pub(crate) fn set_process_mode_for_test(&self, mode: usize) {
        self.observations
            .process_mode
            .store(mode as usize, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn start(runtime: &Handle) -> io::Result<Fixture> {
    start_with_auth(runtime, FixtureAuth::new(MethodSet::NONE))
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_reconnect_test(runtime: &Handle) -> io::Result<Fixture> {
    start_with_auth(runtime, FixtureAuth::new(MethodSet::PASSWORD))
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_mcp_transfer_test(runtime: &Handle) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::PASSWORD);
    auth.upload_test_directory = true;
    start_with_auth(runtime, auth)
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_retry_authentication_test(runtime: &Handle) -> io::Result<Fixture> {
    start_with_auth(
        runtime,
        FixtureAuth::new(MethodSet::PASSWORD | MethodSet::KEYBOARD_INTERACTIVE),
    )
}

#[cfg(test)]
pub(super) fn start_accepting_password(runtime: &Handle) -> io::Result<Fixture> {
    start_with_auth(runtime, FixtureAuth::new(MethodSet::PASSWORD))
}

#[cfg(test)]
pub(super) fn start_accepting_public_key(
    runtime: &Handle,
    public_key: russh::keys::ssh_key::PublicKey,
) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::PUBLICKEY);
    auth.public_key = Some(Arc::new(public_key));
    start_with_auth(runtime, auth)
}

#[cfg(test)]
pub(super) fn start_publickey_password(
    runtime: &Handle,
    public_key: russh::keys::ssh_key::PublicKey,
) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::PUBLICKEY | MethodSet::PASSWORD);
    auth.public_key = Some(Arc::new(public_key));
    auth.publickey_password = true;
    start_with_auth(runtime, auth)
}

#[cfg(test)]
pub(super) fn start_keyboard_fixture(runtime: &Handle) -> io::Result<Fixture> {
    start_with_auth(runtime, FixtureAuth::new(MethodSet::KEYBOARD_INTERACTIVE))
}

#[cfg(test)]
pub(super) fn start_forwarding(runtime: &Handle, allowed_port: u16) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::PASSWORD);
    auth.forward_port = Some(allowed_port);
    start_with_auth(runtime, auth)
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_remote_forward_fixture(runtime: &Handle) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::PASSWORD);
    auth.remote_forward = true;
    start_with_auth(runtime, auth)
}

#[cfg(any(test, feature = "test-support"))]
pub fn start_editor_fixture(runtime: &Handle, reject_rename: bool) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::NONE);
    auth.editor_rename = Some(if reject_rename {
        sftp_fixture::RenameReply::Denied
    } else {
        sftp_fixture::RenameReply::Success
    });
    start_with_auth(runtime, auth)
}

#[cfg(test)]
pub(crate) fn start_lost_rename_ack_fixture(runtime: &Handle) -> io::Result<Fixture> {
    let mut auth = FixtureAuth::new(MethodSet::NONE);
    auth.editor_rename = Some(sftp_fixture::RenameReply::MissingAcknowledgement);
    start_with_auth(runtime, auth)
}

#[cfg(test)]
pub(crate) fn start_observed_transfer(runtime: &Handle) -> io::Result<(Fixture, TransferProbe)> {
    let mut auth = FixtureAuth::new(MethodSet::NONE);
    let probe = TransferProbe::default();
    auth.transfer_probe = Some(probe.clone());
    auth.editor_rename = Some(sftp_fixture::RenameReply::Success);
    start_with_auth(runtime, auth).map(|fixture| (fixture, probe))
}

struct FixtureAuth {
    methods: MethodSet,
    #[cfg(any(test, feature = "test-support"))]
    upload_test_directory: bool,
    #[cfg(any(test, feature = "test-support"))]
    editor_rename: Option<sftp_fixture::RenameReply>,
    #[cfg(test)]
    transfer_probe: Option<TransferProbe>,
    #[cfg(test)]
    public_key: Option<Arc<russh::keys::ssh_key::PublicKey>>,
    #[cfg(any(test, feature = "test-support"))]
    publickey_password: bool,
    #[cfg(test)]
    forward_port: Option<u16>,
    #[cfg(any(test, feature = "test-support"))]
    remote_forward: bool,
}

impl FixtureAuth {
    fn new(methods: MethodSet) -> Self {
        Self {
            methods,
            #[cfg(any(test, feature = "test-support"))]
            upload_test_directory: false,
            #[cfg(any(test, feature = "test-support"))]
            editor_rename: None,
            #[cfg(test)]
            transfer_probe: None,
            #[cfg(test)]
            public_key: None,
            #[cfg(any(test, feature = "test-support"))]
            publickey_password: false,
            #[cfg(test)]
            forward_port: None,
            #[cfg(any(test, feature = "test-support"))]
            remote_forward: false,
        }
    }
}

fn start_with_auth(runtime: &Handle, auth: FixtureAuth) -> io::Result<Fixture> {
    let listener = std::net::TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let listener = {
        let _enter = runtime.enter();
        TcpListener::from_std(listener)?
    };
    let host_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519)
        .map_err(|_| io::Error::other("生成回环 SSH 主机密钥失败"))?;
    let fingerprint = host_key
        .public_key()
        .fingerprint(russh::keys::ssh_key::HashAlg::Sha256)
        .to_string();
    let config = Arc::new(server::Config {
        methods: auth.methods,
        keys: vec![host_key],
        // The echo service reads one packet at a time before writing it back.
        // A one-packet window prevents both peers from filling their TCP send buffers at once.
        window_size: MAX_PACKET_BYTES,
        maximum_packet_size: MAX_PACKET_BYTES,
        inactivity_timeout: Some(Duration::from_secs(120)),
        ..Default::default()
    });
    let files = sftp_fixture::MemoryFs::new();
    #[cfg(any(test, feature = "test-support"))]
    let files = files.editor_rename(auth.editor_rename);
    #[cfg(any(test, feature = "test-support"))]
    if auth.upload_test_directory {
        files.add_upload_test_directory()?;
    }
    #[cfg(test)]
    let files = files.observe_transfers(auth.transfer_probe);

    #[cfg(any(test, feature = "test-support"))]
    let observations = Arc::new(Observations::default());
    #[cfg(any(test, feature = "test-support"))]
    let counters = observations.clone();
    #[cfg(any(test, feature = "test-support"))]
    let (interruption, interruption_rx) = tokio::sync::watch::channel(());
    #[cfg(any(test, feature = "test-support"))]
    let (authentication_paused, authentication_pause) = tokio::sync::watch::channel(false);
    let task = runtime.spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                _ = connections.join_next(), if !connections.is_empty() => {}
                accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                    let Ok((socket, peer)) = accepted else { break };
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    counters
                        .accepted_connections
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let config = config.clone();
                    let handler = EchoShell {
                        files: files.clone(),
                        channel: None,
                        size: None,
                        shell_started: false,
                        file_channels: HashMap::new(),
                        exec_channels: std::collections::HashSet::new(),
                        #[cfg(any(test, feature = "test-support", all(windows, debug_assertions, feature = "mcp-native-acceptance")))]
                        sudo_channels: HashMap::new(),
                        #[cfg(any(test, feature = "test-support"))]
                        observations: counters.clone(),
                        #[cfg(any(test, feature = "test-support"))]
                        authentication_pause: authentication_pause.clone(),
                        #[cfg(test)]
                        public_key: auth.public_key.clone(),
                        #[cfg(any(test, feature = "test-support"))]
                        publickey_password: auth.publickey_password,
                        #[cfg(any(test, feature = "test-support"))]
                        publickey_verified: false,
                        #[cfg(any(test, feature = "test-support"))]
                        keyboard_round: 0,
                        #[cfg(test)]
                        forward_port: auth.forward_port,
                        #[cfg(test)]
                        forward_channels: Default::default(),
                        #[cfg(any(test, feature = "test-support"))]
                        allow_remote_forward: auth.remote_forward,
                        #[cfg(any(test, feature = "test-support"))]
                        remote_listener: None,
                    };
                    #[cfg(any(test, feature = "test-support"))]
                    let mut interruption = interruption_rx.clone();
                    #[cfg(any(test, feature = "test-support"))]
                    interruption.borrow_and_update();
                    connections.spawn(async move {
                        let Ok((socket, _guard)) = SocketGuard::attach(socket) else {
                            return;
                        };
                        let connection = async {
                            if let Ok(session) = server::run_stream(config, socket, handler).await {
                                let _ = session.await;
                            }
                        };
                        #[cfg(any(test, feature = "test-support"))]
                        tokio::select! {
                            _ = interruption.changed() => {}
                            () = connection => {}
                        }
                        #[cfg(not(any(test, feature = "test-support")))]
                        connection.await;
                    });
                }
            }
        }
    });

    Ok(Fixture {
        port,
        task,
        fingerprint,
        #[cfg(any(test, feature = "test-support"))]
        observations,
        #[cfg(any(test, feature = "test-support"))]
        interruption,
        #[cfg(any(test, feature = "test-support"))]
        authentication_paused,
    })
}

struct EchoShell {
    channel: Option<ChannelId>,
    size: Option<TerminalSize>,
    shell_started: bool,
    files: sftp_fixture::MemoryFs,
    file_channels: HashMap<ChannelId, Option<Channel<Msg>>>,
    exec_channels: std::collections::HashSet<ChannelId>,
    #[cfg(any(
        test,
        feature = "test-support",
        all(windows, debug_assertions, feature = "mcp-native-acceptance")
    ))]
    sudo_channels: HashMap<ChannelId, (&'static str, String)>,
    #[cfg(any(test, feature = "test-support"))]
    observations: Arc<Observations>,
    #[cfg(any(test, feature = "test-support"))]
    authentication_pause: tokio::sync::watch::Receiver<bool>,
    #[cfg(test)]
    public_key: Option<Arc<russh::keys::ssh_key::PublicKey>>,
    #[cfg(any(test, feature = "test-support"))]
    publickey_password: bool,
    #[cfg(any(test, feature = "test-support"))]
    publickey_verified: bool,
    #[cfg(any(test, feature = "test-support"))]
    keyboard_round: u8,
    #[cfg(test)]
    forward_port: Option<u16>,
    #[cfg(test)]
    forward_channels: std::collections::HashSet<ChannelId>,
    #[cfg(any(test, feature = "test-support"))]
    allow_remote_forward: bool,
    #[cfg(any(test, feature = "test-support"))]
    remote_listener: Option<(u16, JoinHandle<()>)>,
}

impl EchoShell {
    #[cfg(any(
        test,
        feature = "test-support",
        all(windows, debug_assertions, feature = "mcp-native-acceptance")
    ))]
    fn sudo_fixture_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut Session,
    ) -> Result<bool, Error> {
        let Some((prompt, _)) = std::str::from_utf8(command)
            .ok()
            .and_then(|text| text.strip_prefix("/usr/bin/env LC_ALL=C /usr/bin/sudo -k -S -p '"))
            .and_then(|text| text.split_once('\''))
        else {
            return Ok(false);
        };
        let Some(nonce) = prompt
            .strip_prefix("myshelltool-sudo-")
            .and_then(|value| value.strip_suffix(':'))
        else {
            return Ok(false);
        };
        if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let Some(unit) = [
            "sample.service",
            "sudo-no-password.service",
            "sudo-wrong-prompt.service",
            "sudo-duplicate-prompt.service",
            "sudo-echo.service",
            "sudo-missing-exit.service",
            "sudo-cancel.service",
        ]
        .into_iter()
        .find(|unit| {
            super::diagnostics::sudo_service_command(unit, super::ServiceAction::Restart, prompt)
                .as_bytes()
                == command
        }) else {
            return Ok(false);
        };
        #[cfg(any(test, feature = "test-support"))]
        self.observations
            .sudo_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if unit == "sudo-no-password.service" {
            Self::sudo_fixture_complete(channel, unit, session)?;
        } else if unit == "sudo-wrong-prompt.service" {
            session.extended_data(
                channel,
                1,
                CryptoVec::from_slice(b"unexpected password prompt"),
            )?;
            session.exit_status_request(channel, 1)?;
            session.close(channel)?;
        } else if unit == "sudo-duplicate-prompt.service" {
            session.extended_data(
                channel,
                1,
                CryptoVec::from_slice(prompt.repeat(2).as_bytes()),
            )?;
            session.exit_status_request(channel, 1)?;
            session.close(channel)?;
        } else {
            self.sudo_channels
                .insert(channel, (unit, prompt.to_owned()));
            let (prefix, suffix) = prompt.as_bytes().split_at(16);
            session.extended_data(channel, 1, CryptoVec::from_slice(prefix))?;
            if unit != "sudo-cancel.service" {
                session.extended_data(channel, 1, CryptoVec::from_slice(suffix))?;
            }
        }
        Ok(true)
    }

    #[cfg(any(
        test,
        feature = "test-support",
        all(windows, debug_assertions, feature = "mcp-native-acceptance")
    ))]
    fn sudo_fixture_complete(
        channel: ChannelId,
        unit: &str,
        session: &mut Session,
    ) -> Result<(), Error> {
        let status = format!("Id={unit}\nActiveState=active\nSubState=running\n");
        session.data(channel, CryptoVec::from_slice(status.as_bytes()))?;
        if unit != "sudo-missing-exit.service" {
            session.exit_status_request(channel, 0)?;
        }
        session.close(channel)
    }

    fn update_size(&mut self, columns: u32, rows: u32) -> Result<TerminalSize, Error> {
        let size = TerminalSize {
            columns: u16::try_from(columns).map_err(|_| Error::Inconsistent)?,
            rows: u16::try_from(rows).map_err(|_| Error::Inconsistent)?,
        };
        self.size = Some(size);
        Ok(size)
    }

    fn report_size(
        channel: ChannelId,
        session: &mut Session,
        size: TerminalSize,
    ) -> Result<(), Error> {
        let message = format!("\r\n[PTY {}x{}]\r\n", size.columns, size.rows);
        session.data(channel, CryptoVec::from_slice(message.as_bytes()))
    }
}

#[async_trait]
impl server::Handler for EchoShell {
    type Error = Error;

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Error> {
        #[cfg(any(test, feature = "test-support"))]
        self.observations.record_auth();
        if user == USERNAME {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
            })
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Error> {
        self.observations.record_auth();
        #[cfg(test)]
        self.observations
            .password_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        self.observations
            .auth_order
            .lock()
            .unwrap()
            .push("password");
        if self
            .authentication_pause
            .wait_for(|paused| !paused)
            .await
            .is_err()
        {
            return Ok(Auth::Reject {
                proceed_with_methods: None,
            });
        }
        if user == USERNAME
            && (!self.publickey_password
                || (self.publickey_verified && password == "synthetic-second-factor"))
            && !self
                .observations
                .reject_password
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
            })
        }
    }

    #[cfg(test)]
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<Auth, Error> {
        self.observations.record_auth();
        self.observations
            .public_key_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.observations
            .auth_order
            .lock()
            .unwrap()
            .push("publickey");
        if user == USERNAME && self.public_key.as_deref() == Some(key) {
            if self.publickey_password {
                self.publickey_verified = true;
                Ok(Auth::Reject {
                    proceed_with_methods: Some(MethodSet::PASSWORD),
                })
            } else {
                Ok(Auth::Accept)
            }
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
            })
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn auth_keyboard_interactive(
        &mut self,
        user: &str,
        _: &str,
        response: Option<server::Response<'async_trait>>,
    ) -> Result<Auth, Error> {
        use std::borrow::Cow;
        if user != USERNAME {
            return Ok(Auth::Reject {
                proceed_with_methods: None,
            });
        }
        match (self.keyboard_round, response) {
            (0, None) => {
                self.observations.record_auth();
                self.keyboard_round = 1;
                Ok(Auth::Partial {
                    name: Cow::Borrowed("回环挑战"),
                    instructions: Cow::Borrowed("测试服务器的合成提示"),
                    prompts: Cow::Owned(vec![(Cow::Borrowed("答复一"), false)]),
                })
            }
            (1, Some(mut response)) => {
                if response
                    .next()
                    .is_none_or(|answer| answer.as_ref() != b"one")
                {
                    return Ok(Auth::Reject {
                        proceed_with_methods: None,
                    });
                }
                self.keyboard_round = 2;
                Ok(Auth::Partial {
                    name: Cow::Borrowed("下一项挑战"),
                    instructions: Cow::Borrowed("第二轮合成提示"),
                    prompts: Cow::Owned(vec![(Cow::Borrowed("答复二"), true)]),
                })
            }
            (2, Some(mut response)) => {
                if response
                    .next()
                    .is_some_and(|answer| answer.as_ref() == b"two")
                {
                    Ok(Auth::Accept)
                } else {
                    Ok(Auth::Reject {
                        proceed_with_methods: None,
                    })
                }
            }
            _ => Ok(Auth::Reject {
                proceed_with_methods: None,
            }),
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        _: &mut Session,
    ) -> Result<bool, Error> {
        if self.channel.is_none() {
            self.channel = Some(channel.id());
            return Ok(true);
        }
        if self.file_channels.len() >= 4 {
            return Ok(false);
        }
        self.file_channels.insert(channel.id(), Some(channel));
        Ok(true)
    }

    #[cfg(test)]
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        target_host: &str,
        target_port: u32,
        _: &str,
        _: u32,
        _: &mut Session,
    ) -> Result<bool, Error> {
        if target_host != HOST || self.forward_port.map(u32::from) != Some(target_port) {
            return Ok(false);
        }
        let Ok(mut socket) = tokio::net::TcpStream::connect((HOST, target_port as u16)).await
        else {
            return Ok(false);
        };
        self.forward_channels.insert(channel.id());
        tokio::spawn(async move {
            let mut channel = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel).await;
        });
        Ok(true)
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut Session,
    ) -> Result<bool, Error> {
        if !self.allow_remote_forward
            || address != HOST
            || *port != 0
            || self.remote_listener.is_some()
        {
            return Ok(false);
        }
        let listener = TcpListener::bind((HOST, 0)).await?;
        let listening = listener.local_addr()?.port();
        *port = u32::from(listening);
        let ssh = session.handle();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => {}
                    accepted = listener.accept(), if connections.len() < 4 => {
                        let Ok((mut socket, peer)) = accepted else { break };
                        let ssh = ssh.clone();
                        connections.spawn(async move {
                            let Ok(channel) = ssh.channel_open_forwarded_tcpip(
                                HOST, u32::from(listening), peer.ip().to_string(), u32::from(peer.port()),
                            ).await else { return; };
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut channel.into_stream()).await;
                        });
                    }
                }
            }
        });
        self.remote_listener = Some((listening, task));
        Ok(true)
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _: &mut Session,
    ) -> Result<bool, Error> {
        if address != HOST
            || self
                .remote_listener
                .as_ref()
                .is_none_or(|(bound, _)| u32::from(*bound) != port)
        {
            return Ok(false);
        }
        if let Some((_, listener)) = self.remote_listener.take() {
            listener.abort();
            let _ = listener.await;
        }
        Ok(true)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Error> {
        if name != "sftp" {
            return session.channel_failure(channel);
        }
        let Some(channel_stream) = self.file_channels.get_mut(&channel).and_then(Option::take)
        else {
            return session.channel_failure(channel);
        };
        session.channel_success(channel)?;
        russh_sftp::server::run(channel_stream.into_stream(), self.files.open_session()).await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        _command: &[u8],
        session: &mut Session,
    ) -> Result<(), Error> {
        #[cfg(any(test, feature = "test-support"))]
        self.observations
            .exec_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // A diagnostic-only connection can use its first session for exec.
        // Keep refusing exec on a channel already allocated to a PTY or shell.
        let fresh_first =
            self.channel == Some(channel) && self.size.is_none() && !self.shell_started;
        if !fresh_first && self.file_channels.remove(&channel).is_none() {
            return session.channel_failure(channel);
        }
        if !self.exec_channels.insert(channel) {
            return session.channel_failure(channel);
        }
        session.channel_success(channel)?;
        #[cfg(test)]
        if _command == b"fixture-streaming-exec" {
            let peer = session.handle();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(16)).await;
                for _ in 0..8 {
                    if peer.data(channel, CryptoVec::from_slice(&[b'x'; 24 * 1024])).await.is_err() {
                        return;
                    }
                }
                let _ = peer.extended_data(channel, 1, CryptoVec::from_slice(b"fixture warning")).await;
                let _ = peer.exit_status_request(channel, 7).await;
                let _ = peer.eof(channel).await;
                let _ = peer.close(channel).await;
            });
            return Ok(());
        }
        // Return a synthetic receipt only. No command is passed to an OS shell.
        #[cfg(any(test, feature = "test-support"))]
        if matches!(_command, b"atrm 42" | b"systemctl reboot") {
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            return session.close(channel);
        }
        #[cfg(any(test, feature = "test-support"))]
        if _command == b"fixture-no-exit" {
            session.data(channel, CryptoVec::from_slice(b"fixture job begun\n"))?;
            return Ok(());
        }
        #[cfg(any(
            test,
            feature = "test-support",
            all(windows, debug_assertions, feature = "mcp-native-acceptance")
        ))]
        {
            if self.sudo_fixture_request(channel, _command, session)? {
                return Ok(());
            }
            if matches!(
                _command,
                b"/usr/bin/sudo -k -n -- whoami" | b"/usr/bin/sudo -n -- whoami" | b"whoami"
            ) {
                let user: &[u8] = match _command {
                    b"whoami" => b"sample-account",
                    b"/usr/bin/sudo -k -n -- whoami" => b"passwordless-account",
                    _ => b"server-authorized-account",
                };
                session.data(channel, CryptoVec::from_slice(user))?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                return session.close(channel);
            }
            if _command == b"printf synthetic-command-output; exit 7" {
                #[cfg(any(test, feature = "test-support"))]
                self.observations
                    .diagnostic_sample_runs
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                session.data(channel, CryptoVec::from_slice(b"synthetic-command-output"))?;
                session.extended_data(channel, 1, CryptoVec::from_slice(b"synthetic-command-warning"))?;
                session.exit_status_request(channel, 7)?;
                session.eof(channel)?;
                return session.close(channel);
            }
            if super::service_control_command("sample.service", super::ServiceAction::Restart)
                .is_ok_and(|command| command.as_bytes() == _command)
            {
                session.data(channel, CryptoVec::from_slice(b"Id=sample.service\nActiveState=active\nSubState=running\nrc_service_control=0\n"))?;
                session.exit_status_request(channel, 0)?;
                return session.close(channel);
            }
        }
        #[cfg(test)]
        for (unit, stdout, status) in [
            (
                "sample.service",
                &b"Id=sample.service\nrc_systemctl=0\n"[..],
                Some(0),
            ),
            (
                "stderr-only.service",
                &b"Id=stderr-only.service\n"[..],
                Some(0),
            ),
            (
                "no-exit.service",
                &b"Id=no-exit.service\nrc_systemctl=0\n"[..],
                None,
            ),
        ] {
            if super::service_status_command(unit)
                .is_ok_and(|command| command.as_bytes() == _command)
            {
                session.data(channel, CryptoVec::from_slice(stdout))?;
                session.extended_data(channel, 1, CryptoVec::from_slice(b"rc_systemctl=0\n"))?;
                if let Some(status) = status {
                    session.exit_status_request(channel, status)?;
                }
                return session.close(channel);
            }
        }
        #[cfg(all(
            not(test),
            any(
                feature = "test-support",
                all(windows, debug_assertions, feature = "mcp-native-acceptance")
            )
        ))]
        {
            let sample_journal = super::JournalQuery {
                unit: Some("sample.service".into()),
                since: None,
                until: None,
                grep: Some("fixture".into()),
                limit: 5,
            };
            let status_cmd = super::service_status_command("sample.service");
            let journal_cmd = super::journal_query_command(&sample_journal);
            let (_, port_cmd) = super::port_listen_command(true);
            let matched = if status_cmd
                .as_deref()
                .is_ok_and(|command| command.as_bytes() == _command)
            {
                Some(&b"Id=sample.service\nLoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\nrc_systemctl=0\n"[..])
            } else if journal_cmd
                .as_deref()
                .is_ok_and(|command| command.as_bytes() == _command)
            {
                Some(
                    &b"2026-12-21T11:00:00+0800 loopback sample[1]: fixture ready\nrc_query=0\n"[..],
                )
            } else if port_cmd.as_bytes() == _command {
                Some(&b"LISTEN 0 128 127.0.0.1:2222 0.0.0.0:* users:((\"fixture\",pid=1,fd=3))\nrc_query=0\n"[..])
            } else {
                None
            };
            if let Some(stdout) = matched {
                session.data(channel, CryptoVec::from_slice(stdout))?;
                session.exit_status_request(channel, 0)?;
                return session.close(channel);
            }
        }
        #[cfg(test)]
        let mode = self
            .observations
            .process_mode
            .load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let mode = 0;
        let output = match mode {
            PROCESS_FIXTURE_BUSYBOX => "# busybox ps 无 %cpu/%mem 列：sortBy 已按 RSS(kB) 降序替代\n1 0 root 4096 S fixture-process\nrc_chain=0\n".as_bytes(),
            PROCESS_FIXTURE_MISSING => "process_list: 所有 ps 形态均失败（procps 与 busybox 列集都不可用）\nrc_chain=1\n".as_bytes(),
            _ => "1 0 root 12.0 3.0 4096 S 00:01 fixture-process\n2 1 root 1.0 1.0 2048 S 00:02 helper\nrc_chain=0\n".as_bytes(),
        };
        session.data(channel, CryptoVec::from_slice(output))?;
        session.exit_status_request(channel, 0)?;
        session.close(channel)
    }

    async fn channel_close(&mut self, channel: ChannelId, _: &mut Session) -> Result<(), Error> {
        self.file_channels.remove(&channel);
        self.exec_channels.remove(&channel);
        #[cfg(any(
            test,
            feature = "test-support",
            all(windows, debug_assertions, feature = "mcp-native-acceptance")
        ))]
        self.sudo_channels.remove(&channel);
        #[cfg(test)]
        self.forward_channels.remove(&channel);
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        col_width: u32,
        row_height: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Error> {
        if self.channel != Some(channel) || term != "xterm-256color" {
            return session.channel_failure(channel);
        }
        self.update_size(col_width, row_height)?;
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Error> {
        let Some(size) = self.size.filter(|_| self.channel == Some(channel)) else {
            return session.channel_failure(channel);
        };
        if self.shell_started {
            return session.channel_failure(channel);
        }
        self.shell_started = true;
        #[cfg(any(test, feature = "test-support"))]
        self.observations
            .shell_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        session.channel_success(channel)?;
        session.data(channel, CryptoVec::from_slice(BANNER.as_bytes()))?;
        Self::report_size(channel, session, size)
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Error> {
        if self.channel != Some(channel) || !self.shell_started {
            return Ok(());
        }
        #[cfg(test)]
        if self
            .observations
            .stall_window_changes
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            // Stop all SSH replies while the TCP connection itself remains open.
            std::future::pending::<()>().await;
        }
        let size = self.update_size(col_width, row_height)?;
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(mut resize) = self.observations.last_resize.lock() {
            *resize = Some((size.columns, size.rows));
        }
        Self::report_size(channel, session, size)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Error> {
        #[cfg(any(
            test,
            feature = "test-support",
            all(windows, debug_assertions, feature = "mcp-native-acceptance")
        ))]
        if let Some((unit, prompt)) = self.sudo_channels.remove(&channel) {
            #[cfg(any(test, feature = "test-support"))]
            self.observations
                .sudo_input_attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if data != FIXTURE_SUDO_REPLY {
                session.extended_data(channel, 1, CryptoVec::from_slice(prompt.as_bytes()))?;
                session.exit_status_request(channel, 1)?;
                return session.close(channel);
            }
            if unit == "sudo-echo.service" {
                session.extended_data(channel, 1, CryptoVec::from_slice(FIXTURE_SUDO_REPLY))?;
                session.exit_status_request(channel, 1)?;
                return session.close(channel);
            }
            return Self::sudo_fixture_complete(channel, unit, session);
        }
        #[cfg(test)]
        if self.forward_channels.contains(&channel) {
            return Ok(());
        }
        #[cfg(any(test, feature = "test-support"))]
        if self.remote_listener.is_some() && self.channel.is_none() {
            // This dedicated test SSH connection does not open a PTY or SFTP channel.
            return Ok(());
        }
        if self.file_channels.contains_key(&channel) {
            return Ok(());
        }
        if self.channel != Some(channel) || !self.shell_started {
            return Err(Error::Inconsistent);
        }
        session.data(channel, CryptoVec::from_slice(data))
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(super) struct Observations {
    sudo_requests: std::sync::atomic::AtomicUsize,
    sudo_input_attempts: std::sync::atomic::AtomicUsize,
    last_resize: std::sync::Mutex<Option<(u16, u16)>>,
    pub(super) authentication_attempts: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    shell_requests: std::sync::atomic::AtomicUsize,
    diagnostic_sample_runs: std::sync::atomic::AtomicUsize,
    exec_requests: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    public_key_attempts: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    password_attempts: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    auth_order: std::sync::Mutex<Vec<&'static str>>,
    accepted_connections: std::sync::atomic::AtomicUsize,
    reject_password: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) stall_window_changes: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) process_mode: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(super) terminated_sessions: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl Observations {
    fn record_auth(&self) {
        self.authentication_attempts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for EchoShell {
    fn drop(&mut self) {
        if let Some((_, task)) = self.remote_listener.take() {
            task.abort();
        }
        #[cfg(test)]
        self.observations
            .terminated_sessions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
