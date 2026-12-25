//! Explicit native headless entry, called before GPUI initialization.

use std::{ffi::OsString, process::ExitCode};

#[cfg(windows)]
mod console;
#[cfg(windows)]
mod deployment;
#[cfg(all(windows, feature = "desktop"))]
pub(crate) use deployment::start_command;
#[cfg(windows)]
pub(crate) mod profile;

pub const USAGE: &str = "用法：myshelltool-desktop --gateway --data-dir <本机绝对目录> [--import <加密包> | --configure-secret <服务器> <SSH端口> <挂载端口> <允许目标>... | --check | --status | --export-task <新 XML 文件>]\n导入或配置需要一个尚不存在的目录。省略子命令会启动网关。";

pub fn run(args: &[OsString]) -> ExitCode {
    #[cfg(windows)]
    console::attach_parent();
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    match profile::command(args) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(error) => eprintln!("{error}"),
    }
    #[cfg(not(windows))]
    eprintln!("原生网关需要 Windows DPAPI。");
    ExitCode::from(2)
}
