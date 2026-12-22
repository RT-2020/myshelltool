use std::io::{self, BufRead, IsTerminal, Read, Write};

use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT,
        ENABLE_PROCESSED_INPUT, GetConsoleCP, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
        SetConsoleMode,
    },
};
use zeroize::Zeroizing;

pub(super) fn attach_parent() {
    // Release builds use the Windows subsystem. It is normal for a console
    // build to be already attached and for a service to have no parent console.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

pub(super) fn attached() -> bool {
    unsafe { GetConsoleCP() != 0 }
}

struct InputMode {
    handle: HANDLE,
    original: u32,
}

impl InputMode {
    fn hide_echo() -> Option<Self> {
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut original = 0;
        if handle.is_null()
            || handle == INVALID_HANDLE_VALUE
            || unsafe { GetConsoleMode(handle, &mut original) } == 0
        {
            return None;
        }
        let guard = Self { handle, original };
        let mut actual = 0;
        // Treat Ctrl+C as input while echo is disabled so the OS does not
        // terminate the process before the original console mode is restored.
        let disabled = ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT;
        if unsafe { SetConsoleMode(handle, (original | ENABLE_LINE_INPUT) & !disabled) } == 0
            || unsafe { GetConsoleMode(handle, &mut actual) } == 0
            || actual & disabled != 0
        {
            return None;
        }
        Some(guard)
    }

    fn restore(&self) -> bool {
        unsafe { SetConsoleMode(self.handle, self.original) != 0 }
    }
}

impl Drop for InputMode {
    fn drop(&mut self) {
        self.restore();
    }
}

pub(super) fn read_password(prompt: &'static str) -> Result<Zeroizing<String>, String> {
    let stdin = io::stdin();
    if !stdin.is_terminal() || !io::stderr().is_terminal() {
        return Err("请在交互式 Windows 控制台输入网关口令。".into());
    }
    let guard = InputMode::hide_echo().ok_or("无法确认控制台已关闭回显，已停止读取口令。")?;
    let mut output = io::stderr().lock();
    output
        .write_all(prompt.as_bytes())
        .and_then(|_| output.flush())
        .map_err(|_| "无法显示口令提示。")?;
    let mut password = Zeroizing::new(String::new());
    let read = stdin.lock().take(4097).read_line(&mut password);
    if !guard.restore() {
        return Err("无法恢复控制台输入模式，已停止导入。".into());
    }
    let _ = output.write_all(b"\r\n");
    if password.contains('\u{3}') {
        return Err("已取消口令输入。".into());
    }
    if read.is_err() || !password.ends_with('\n') || password.len() > 4096 {
        return Err("口令输入不完整或超出长度上限。".into());
    }
    let length = password.trim_end_matches(['\r', '\n']).len();
    password.truncate(length);
    if password.trim().is_empty() {
        return Err("网关口令不能为空。".into());
    }
    Ok(password)
}
