#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assets;
mod jump_settings;
mod installation;
mod preferences;
mod ui;

use std::{cell::Cell, process::ExitCode, rc::Rc};

use myshelltool_desktop::theme::WorkspaceTheme;
use tokio::runtime::Runtime;

const USAGE: &str =
    "用法：myshelltool-desktop [--version | --test-profile <名称> [--allow-remote]]";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(feature = "gateway")]
    if let Some((flag, gateway_args)) = args.split_first()
        && flag == "--gateway"
    {
        return myshelltool_desktop::gateway_cli::run(gateway_args);
    }
    let (test_profile, allow_remote) = match args.as_slice() {
        [] => (None, true),
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [flag] if flag == "--version" => {
            println!("myshelltool-desktop {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        [flag, name]
            if flag == "--test-profile" && name.to_str().is_some_and(assets::valid_profile) =>
        {
            (name.to_str().map(str::to_owned), false)
        }
        [flag, name, remote]
            if flag == "--test-profile"
                && remote == "--allow-remote"
                && name.to_str().is_some_and(assets::valid_profile) =>
        {
            (name.to_str().map(str::to_owned), true)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let _lifecycle_lease = if test_profile.is_none() {
        match assets::AssetBook::profile_directory(None)
            .and_then(|directory| installation::exclusive_workbench_lease(&directory))
        {
            Ok(lease) => Some(lease),
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("无法初始化 SSH 运行时。{error}");
            return ExitCode::FAILURE;
        }
    };

    let exit_code = Rc::new(Cell::new(ExitCode::SUCCESS));
    let window_status = exit_code.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            WorkspaceTheme::apply(cx.window_appearance().into(), cx);
            cx.bind_keys(ui::workbench_shortcuts());
            let open = ui::Desktop::new(runtime, test_profile, allow_remote).open_startup(cx);
            cx.spawn(async move |cx| match open.await {
                Ok(_) => cx.update(|cx| cx.activate(true)),
                Err(error) => {
                    eprintln!("无法打开原生窗口。{error:#}");
                    window_status.set(ExitCode::FAILURE);
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    exit_code.get()
}
