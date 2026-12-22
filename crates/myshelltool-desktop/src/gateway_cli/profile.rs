use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions, TryLockError},
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
};

use myshelltool_core::{SecretStore, write_atomic};
use myshelltool_gateway::{
    config::{
        self, GatewayBundle, GatewayRuntimeConfig, MODE_BUNDLE, MODE_SECRET, PortSpec,
        SECRET_GATEWAY_SECRET, SECRET_HOST_KEY, SECRET_VPS_KEY, SECRET_VPS_PASSPHRASE, TargetRule,
    },
    keys,
    mount::MountParams,
    run::{self, GatewayStatus, LoadedGateway, RUNTIME_CONFIG_FILE, STATUS_FILE},
    server::GatewayServerState,
};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, MoveFileExW};
use zeroize::Zeroize;

use crate::auth::{
    DpapiCodec, read_bounded, read_dpapi_credential, verify_directory, verify_entry,
};

const MARKER: &str = "native-gateway.profile";
const MARKER_BYTES: &[u8] = b"myshelltool-desktop-gateway-v1\n";
const LOCK: &str = "gateway.lock";
const CREDENTIALS: &str = "credentials";
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_CREDENTIAL_BYTES: u64 = 256 * 1024;
const MAX_BUNDLE_BYTES: u64 = 2 * 1024 * 1024;
const HEARTBEAT_AGE_MS: u64 = 25_000;

enum Action {
    Import(PathBuf),
    Configure(SecretSetup),
    ExportTask(PathBuf),
    Check,
    Status,
    Run,
}

#[derive(Clone)]
pub(crate) struct SecretSetup {
    pub(crate) host: String,
    pub(crate) vps_port: u16,
    pub(crate) mount_port: u16,
    pub(crate) targets: Vec<String>,
}

impl SecretSetup {
    pub(crate) fn parse(
        host: &OsStr,
        vps_port: &OsStr,
        mount_port: &OsStr,
        values: &[OsString],
    ) -> Result<Self, String> {
        let host = host.to_str().ok_or("服务器地址无效。")?;
        let port = |value: &OsStr| {
            value
                .to_str()
                .and_then(|value| value.parse::<u16>().ok())
                .filter(|number| *number != 0)
                .ok_or("网关端口应为 1 到 65535。")
        };
        let vps_port = port(vps_port)?;
        let mount_port = port(mount_port)?;
        crate::auth::endpoint(host, vps_port).map_err(|_| "服务器地址无效。")?;
        let targets = values
            .iter()
            .map(|value| {
                let text = value.to_str().ok_or("允许目标格式无效。")?;
                Ok(text.to_owned())
            })
            .collect::<Result<Vec<_>, &str>>()?;
        restricted_targets(targets.iter().map(String::as_str))?;
        Ok(Self {
            host: host.into(),
            vps_port,
            mount_port,
            targets,
        })
    }
}

pub(crate) fn restricted_targets<'a>(
    values: impl ExactSizeIterator<Item = &'a str>,
) -> Result<Vec<TargetRule>, String> {
    if !(1..=32).contains(&values.len()) {
        return Err("请明确提供 1 到 32 项允许转发的目标。".into());
    }
    values
        .map(|text| {
            let rule =
                TargetRule::parse(text).map_err(|_| "允许目标须为 IP:端口 或 CIDR:端口。")?;
            if rule.net.prefix_len() == 0 || matches!(rule.port, PortSpec::Any) {
                return Err("允许目标必须指定端口及有限 IP 范围。".into());
            }
            Ok(rule)
        })
        .collect()
}

fn parse(args: &[OsString]) -> Result<(&Path, Action), String> {
    let [flag, directory, rest @ ..] = args else {
        return Err(super::USAGE.into());
    };
    if flag != "--data-dir" {
        return Err(super::USAGE.into());
    }
    let directory = Path::new(directory);
    validate_local_path(directory)?;
    let action = match rest {
        [] => Action::Run,
        [flag] if flag == "--check" => Action::Check,
        [flag] if flag == "--status" => Action::Status,
        [flag, file] if flag == "--import" && !file.is_empty() => Action::Import(file.into()),
        [flag, file] if flag == "--export-task" && !file.is_empty() => {
            Action::ExportTask(file.into())
        }
        [flag, host, vps, mount, targets @ ..] if flag == "--configure-secret" => {
            Action::Configure(SecretSetup::parse(host, vps, mount, targets)?)
        }
        _ => return Err(super::USAGE.into()),
    };
    Ok((directory, action))
}

pub(super) fn command(args: &[OsString]) -> Result<(), String> {
    let (directory, action) = parse(args)?;
    match action {
        Action::Import(path) => {
            new_profile_destination(directory)?;
            let path = std::path::absolute(path).map_err(|_| "引导包路径无效。")?;
            let input = read_bundle_file(&path)?;
            let password = super::console::read_password("请输入网关引导包口令并按 Enter。 ")?;
            import(directory, &input, &password)?;
            println!("已导入并完成网关本地预检。");
        }
        Action::Configure(setup) => {
            new_profile_destination(directory)?;
            let first =
                super::console::read_password("请输入与 relay 相同的网关口令并按 Enter。 ")?;
            let second = super::console::read_password("请再次输入网关口令并按 Enter。 ")?;
            if *first != *second {
                return Err("两次口令不一致，未创建配置。".into());
            }
            configure(directory, setup, &first)?;
            println!("已保存并完成离线预检。配置过程未连接 relay。");
        }
        Action::Check => {
            verify_profile(directory)?;
            let checked = load(directory)?;
            println!("网关配置与凭据通过本地预检。未监听端口或连接服务器。");
            describe_scope(&checked.0.runtime);
        }
        Action::Status => println!("{}", status(directory)?),
        Action::ExportTask(output) => {
            verify_profile(directory)?;
            drop(load(directory)?);
            super::deployment::export(directory, &output)?;
            println!("已导出 Windows 计划任务配置。请使用当前 Windows 账号手动导入。");
        }
        Action::Run => run_profile(directory)?,
    }
    Ok(())
}

pub(crate) fn validate_local_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || path.as_os_str().encode_wide().any(|value| value == 0)
        || path.components().any(|component| match component {
            Component::ParentDir => true,
            Component::Normal(name) => {
                name.encode_wide().any(|c| c == u16::from(b':'))
                    || name.to_string_lossy().ends_with(['.', ' '])
            }
            _ => false,
        })
    {
        return Err("网关需要本机盘符下的绝对路径。".into());
    }
    let root = path.ancestors().last().ok_or("无法确定本机盘符。")?;
    let root: Vec<_> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    // GetDriveTypeW distinguishes mapped network drives from local media.
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    if !matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_REMOVABLE | DRIVE_FIXED
    ) {
        return Err("网关文件须位于本机磁盘或本机可移动介质。".into());
    }
    Ok(())
}

fn new_profile_destination(directory: &Path) -> Result<&Path, String> {
    validate_local_path(directory)?;
    verify_directory(directory)?;
    if verify_entry(directory, true)? {
        return Err("网关导入需要尚不存在的独立目录，原目录未修改。".into());
    }
    let parent = directory.parent().ok_or("缺少网关目录的父目录。")?;
    if !verify_entry(parent, true)? {
        return Err("请指定一个已存在的本机父目录。".into());
    }
    Ok(parent)
}

fn verify_profile(directory: &Path) -> Result<(), String> {
    validate_local_path(directory)?;
    verify_directory(directory)?;
    if read_bounded(&directory.join(MARKER), 128)?.as_deref() != Some(MARKER_BYTES) {
        return Err("找不到有效的原生网关配置，请先导入到独立目录。".into());
    }
    Ok(())
}

pub(crate) struct ImportedBundle(pub(crate) GatewayBundle);

impl Drop for ImportedBundle {
    fn drop(&mut self) {
        self.0.host_key_private.zeroize();
        self.0.vps.private_key.zeroize();
        self.0.vps.passphrase.zeroize();
    }
}

fn import(directory: &Path, encrypted: &str, password: &str) -> Result<(), String> {
    new_profile_destination(directory)?;
    let bundle = ImportedBundle::parse(encrypted, password)?;
    bundle.commit(directory)
}

pub(crate) fn read_bundle_file(path: &Path) -> Result<String, String> {
    validate_local_path(path)?;
    verify_directory(path.parent().ok_or("引导包缺少父目录。")?)?;
    let input = read_bounded(path, MAX_BUNDLE_BYTES)?.ok_or("找不到网关引导包。")?;
    String::from_utf8(input).map_err(|_| "网关引导包编码无效。".into())
}

impl ImportedBundle {
    pub(crate) fn parse(encrypted: &str, password: &str) -> Result<Self, String> {
        let bundle = Self(
            config::parse_bundle(encrypted, password)
                .map_err(|_| "引导包无法解密或校验，未写入配置。")?,
        );
        restricted_targets(bundle.0.gateway.allowed_targets.iter().map(String::as_str))?;
        Ok(bundle)
    }

    pub(crate) fn commit(&self, directory: &Path) -> Result<(), String> {
        let parent = new_profile_destination(directory)?;
        let bundle = &self.0;
        restricted_targets(bundle.gateway.allowed_targets.iter().map(String::as_str))?;
        let stage = Staging::create(parent)?;
        let credentials = SecretStore::new(stage.0.join(CREDENTIALS), Box::new(DpapiCodec));
        credentials
            .save(SECRET_HOST_KEY, &bundle.host_key_private)
            .and_then(|_| credentials.save(SECRET_VPS_KEY, &bundle.vps.private_key))
            .and_then(|_| match &bundle.vps.passphrase {
                Some(passphrase) => credentials.save(SECRET_VPS_PASSPHRASE, passphrase),
                None => Ok(()),
            })
            .map_err(|_| "无法安全保存原生网关凭据。")?;
        publish_profile(stage, directory, &bundle.to_runtime())
    }
}

pub(crate) fn configure(
    directory: &Path,
    setup: SecretSetup,
    password: &str,
) -> Result<(), String> {
    new_profile_destination(directory)?;
    let runtime = GatewayRuntimeConfig::from_secret(
        &setup.host,
        setup.vps_port,
        setup.mount_port,
        password,
        setup.targets,
    )
    .map_err(|_| "无法派生配置。请检查口令强度和指定的转发目标。")?;
    configure_prepared(directory, &runtime, password)
}

pub(crate) fn configure_prepared(
    directory: &Path,
    runtime: &GatewayRuntimeConfig,
    password: &str,
) -> Result<(), String> {
    let parent = new_profile_destination(directory)?;
    if runtime.mode != MODE_SECRET {
        return Err("无法保存网关口令配置，运行模式无效。".into());
    }
    restricted_targets(runtime.allowed_targets.iter().map(String::as_str))?;
    let stage = Staging::create(parent)?;
    SecretStore::new(stage.0.join(CREDENTIALS), Box::new(DpapiCodec))
        .save(SECRET_GATEWAY_SECRET, password)
        .map_err(|_| "无法安全保存原生网关口令。")?;
    publish_profile(stage, directory, runtime)
}

fn publish_profile(
    stage: Staging,
    directory: &Path,
    runtime: &GatewayRuntimeConfig,
) -> Result<(), String> {
    let config = config::runtime_to_json(runtime).map_err(|_| "网关配置无效。")?;
    write_atomic(stage.0.join(RUNTIME_CONFIG_FILE), config).map_err(|_| "无法写入网关配置。")?;
    write_atomic(stage.0.join(MARKER), MARKER_BYTES).map_err(|_| "无法写入网关配置标识。")?;
    File::create_new(stage.0.join(LOCK)).map_err(|_| "无法建立网关运行锁。")?;
    verify_profile(&stage.0)?;
    load(&stage.0)?;
    stage.commit(directory)
}

struct Staging(PathBuf);

impl Staging {
    fn create(parent: &Path) -> Result<Self, String> {
        let path = parent.join(format!(
            ".myshelltool-native-gateway-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&path).map_err(|_| "无法建立独立的网关暂存目录。")?;
        Ok(Self(path))
    }

    fn commit(mut self, destination: &Path) -> Result<(), String> {
        new_profile_destination(destination)?;
        if !move_without_replace(&self.0, destination) {
            return Err("无法落位原生网关配置，现有配置未替换。".into());
        }
        self.0.clear();
        Ok(())
    }
}

pub(crate) fn move_without_replace(source: &Path, destination: &Path) -> bool {
    let wide = |path: &OsStr| path.encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let source = wide(source.as_os_str());
    let destination = wide(destination.as_os_str());
    // Source and destination share the parent. No replacement flag means a
    // competing creator cannot cause an existing destination to be overwritten.
    unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) != 0 }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            return;
        }
        let credentials = self.0.join(CREDENTIALS);
        if verify_directory(&credentials).is_ok() {
            for id in [
                SECRET_HOST_KEY,
                SECRET_VPS_KEY,
                SECRET_VPS_PASSPHRASE,
                SECRET_GATEWAY_SECRET,
            ] {
                let _ = fs::remove_file(credentials.join(format!("{id}.cred")));
            }
            let _ = fs::remove_dir(credentials);
        }
        if verify_directory(&self.0).is_ok() {
            for name in [RUNTIME_CONFIG_FILE, MARKER, LOCK] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }
}

struct CheckedGateway(LoadedGateway);

impl Drop for CheckedGateway {
    fn drop(&mut self) {
        self.0.host_key_private.zeroize();
        self.0.mount_params.private_key_pem.zeroize();
        self.0.mount_params.passphrase.zeroize();
    }
}

fn load(directory: &Path) -> Result<CheckedGateway, String> {
    let bytes = read_bounded(&directory.join(RUNTIME_CONFIG_FILE), MAX_CONFIG_BYTES)?
        .ok_or("缺少原生网关配置文件。")?;
    let json = std::str::from_utf8(&bytes).map_err(|_| "网关配置编码无效。")?;
    let runtime = config::parse_runtime(json).map_err(|_| "网关运行配置校验失败。")?;
    let credentials = directory.join(CREDENTIALS);
    verify_directory(&credentials)?;
    let read = |id| {
        read_dpapi_credential(
            &credentials.join(format!("{id}.cred")),
            MAX_CREDENTIAL_BYTES,
        )
        .map_err(|_| "网关凭据损坏或无法由当前 Windows 用户解密，原文件已保留。")
    };
    let required = |id| read(id)?.ok_or("缺少必需的原生网关凭据。");
    let checked = CheckedGateway(match runtime.mode.as_str() {
        MODE_SECRET => {
            let secret = required(SECRET_GATEWAY_SECRET)?;
            run::loaded_from_secret(&runtime, &secret).map_err(|_| "网关口令派生校验失败。")?
        }
        MODE_BUNDLE => {
            let mut host = required(SECRET_HOST_KEY)?;
            let mut key = required(SECRET_VPS_KEY)?;
            let mut passphrase = read(SECRET_VPS_PASSPHRASE)?;
            LoadedGateway {
                mount_params: MountParams {
                    vps_host: runtime.vps_host.clone(),
                    vps_port: runtime.vps_port,
                    vps_username: runtime.vps_username.clone(),
                    private_key_pem: std::mem::take(&mut *key),
                    passphrase: passphrase
                        .as_mut()
                        .map(|value| std::mem::take(&mut **value)),
                    pin: runtime.host_key_pin.clone(),
                    mount: runtime.mount.clone(),
                    gateway_listen_port: runtime.listen_port,
                },
                host_key_private: std::mem::take(&mut *host),
                authorized_key_line: runtime.authorized_key.clone(),
                allowed_targets: runtime.allowed_targets.clone(),
                runtime,
            }
        }
        _ => return Err("网关运行模式无效。".into()),
    });
    let loaded = &checked.0;
    GatewayServerState::new(
        &loaded.host_key_private,
        &loaded.authorized_key_line,
        &loaded.allowed_targets,
    )
    .map_err(|_| "回环网关主机密钥、客户端公钥或目标规则无效。")?;
    keys::decode_private_key(
        &loaded.mount_params.private_key_pem,
        loaded.mount_params.passphrase.as_deref(),
    )
    .map_err(|_| "网关挂载私钥或口令无效。")?;
    Ok(checked)
}

fn open_lock(directory: &Path) -> Result<File, String> {
    let path = directory.join(LOCK);
    if !verify_entry(&path, false)? {
        return Err("原生网关缺少运行锁。".into());
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| "无法打开原生网关运行锁。".into())
}

pub(crate) fn status(directory: &Path) -> Result<&'static str, String> {
    verify_profile(directory)?;
    let lock = open_lock(directory)?;
    match lock.try_lock() {
        Ok(()) => return Ok("网关未运行。"),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(_)) => return Err("无法核对原生网关运行锁。".into()),
    }
    let Some(bytes) = read_bounded(&directory.join(STATUS_FILE), MAX_CONFIG_BYTES)? else {
        return Ok("网关进程持有运行锁，尚无运行状态。");
    };
    let heartbeat: GatewayStatus =
        serde_json::from_slice(&bytes).map_err(|_| "网关状态文件无法解析。")?;
    if run::now_ms()
        .checked_sub(heartbeat.updated_at)
        .is_none_or(|age| age > HEARTBEAT_AGE_MS)
    {
        return Ok("网关进程持有运行锁，运行状态已过期或时钟异常。");
    }
    match heartbeat.state.as_str() {
        run::STATE_MOUNTING => Ok("网关正在挂载。"),
        run::STATE_MOUNTED => Ok("网关已挂载。"),
        run::STATE_RECONNECTING => Ok("网关正在重连。"),
        _ => Err("网关状态未知。".into()),
    }
}

fn describe_scope(runtime: &GatewayRuntimeConfig) {
    if runtime.allowed_targets.is_empty() {
        eprintln!("当前网关配置未限制经公钥认证的转发目标。");
    }
    println!(
        "本机回环监听端口为 {}，远端挂载端口为 {}。",
        runtime.listen_port, runtime.mount.remote_port
    );
}

fn run_profile(directory: &Path) -> Result<(), String> {
    verify_profile(directory)?;
    let lock = open_lock(directory)?;
    lock.try_lock()
        .map_err(|_| "无法取得原生网关运行锁，可能已有实例。")?;
    let mut checked = load(directory)?;
    let status_file = directory.join(STATUS_FILE);
    verify_entry(&status_file, false)?;
    let runtime = tokio::runtime::Runtime::new().map_err(|_| "无法初始化原生网关运行时。")?;
    let result = runtime.block_on(async {
        let interrupt = if super::console::attached() {
            Some(tokio::signal::windows::ctrl_c().map_err(|_| "无法注册网关停止信号。")?)
        } else {
            None
        };
        let runtime_config = &checked.0.runtime;
        let initial = GatewayStatus {
            state: run::STATE_MOUNTING.into(),
            vps_host: runtime_config.vps_host.clone(),
            vps_port: runtime_config.vps_port,
            mount_port: runtime_config.mount.remote_port,
            detail: None,
            updated_at: run::now_ms(),
            pid: std::process::id(),
        };
        let json = serde_json::to_vec(&initial).map_err(|_| "无法生成网关运行状态。")?;
        write_atomic(&status_file, json).map_err(|_| "无法保存网关初始运行状态。")?;
        describe_scope(runtime_config);
        if interrupt.is_some() {
            println!("已进入网关挂载流程。按 Ctrl+C 停止，使用 --status 核对挂载状态。");
        }
        let loaded = LoadedGateway {
            runtime: checked.0.runtime.clone(),
            host_key_private: std::mem::take(&mut checked.0.host_key_private),
            authorized_key_line: std::mem::take(&mut checked.0.authorized_key_line),
            allowed_targets: std::mem::take(&mut checked.0.allowed_targets),
            mount_params: MountParams {
                vps_host: checked.0.mount_params.vps_host.clone(),
                vps_port: checked.0.mount_params.vps_port,
                vps_username: checked.0.mount_params.vps_username.clone(),
                private_key_pem: std::mem::take(&mut checked.0.mount_params.private_key_pem),
                passphrase: checked.0.mount_params.passphrase.take(),
                pin: checked.0.mount_params.pin.clone(),
                mount: checked.0.mount_params.mount.clone(),
                gateway_listen_port: checked.0.mount_params.gateway_listen_port,
            },
        };
        tokio::select! {
            result = run::run_loaded(loaded, Some(directory)) => {
                result.map_err(|_| "网关运行失败。请核对本机监听端口与本地配置。".into())
            }
            signal = async {
                match interrupt {
                    Some(mut signal) => signal.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if signal.is_none() {
                    return Err("网关停止信号通道已关闭。".into());
                }
                println!("网关已停止。");
                Ok(())
            }
        }
    });
    drop(runtime);
    drop(lock);
    result
}

#[cfg(test)]
mod tests;
