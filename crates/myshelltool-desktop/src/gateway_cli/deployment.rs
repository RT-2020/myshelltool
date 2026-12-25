use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::Write,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::{Component, Path, PathBuf, Prefix},
    ptr,
};

use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree},
    Security::{
        Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use crate::auth::{verify_directory, verify_entry};

use super::profile::{move_without_replace, validate_local_path};

#[cfg(feature = "desktop")]
pub(crate) fn start_command(profile: &Path) -> Result<String, String> {
    let executable = std::env::current_exe().map_err(|_| "无法确定正在运行的网关程序。")?;
    powershell_command(
        &scheduler_path(&executable, false)?,
        &scheduler_path(profile, true)?,
    )
}

#[cfg(any(feature = "desktop", test))]
fn powershell_command(executable: &str, profile: &str) -> Result<String, String> {
    // PowerShell also accepts typographic quotes as string delimiters.
    let literal = |s: &str| {
        if s.chars().any(char::is_control) || s.contains(['‘', '’', '‚', '‛', '“', '”', '„', '‟'])
        {
            return Err("路径含无法安全复制到 PowerShell 的字符。".to_owned());
        }
        Ok(format!("'{}'", s.replace('\'', "''")))
    };
    Ok(format!(
        "& {} --gateway --data-dir {}",
        literal(executable)?,
        literal(profile)?
    ))
}

pub(super) fn export(profile: &Path, output: &Path) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|_| "无法确定正在运行的网关程序。")?;
    let executable = scheduler_path(&executable, false)?;
    let profile = scheduler_path(profile, true)?;
    let output = std::path::absolute(output).map_err(|_| "任务文件路径无效。")?;
    validate_local_path(&output)?;
    let xml = task_xml(&executable, &profile, &current_user_sid()?)?;
    write_new_task(&output, &xml)
}

fn scheduler_path(path: &Path, directory: bool) -> Result<String, String> {
    validate_local_path(path)?;
    let parent = if directory {
        path
    } else {
        path.parent().ok_or("网关程序路径无效。")?
    };
    verify_directory(parent)?;
    if !verify_entry(path, directory)? {
        return Err("网关程序或配置目录已不可用。".into());
    }
    let resolved = path.canonicalize().map_err(|_| "无法确认网关部署路径。")?;
    let ordinary = if let Some(Component::Prefix(prefix)) = resolved.components().next()
        && let Prefix::VerbatimDisk(letter) = prefix.kind()
    {
        let mut result = PathBuf::from(format!("{}:\\", char::from(letter)));
        result.extend(resolved.components().skip(2).map(|part| part.as_os_str()));
        result
    } else {
        resolved
    };
    validate_local_path(&ordinary)?;
    let path = ordinary.to_str().ok_or("任务配置路径不能无损写入 XML。")?;
    // Task Scheduler can expand Windows environment variables in Exec fields.
    // Reject this syntax so the checked executable and profile remain exact.
    if path.contains(['%', '"']) || path.chars().any(char::is_control) {
        return Err("任务配置路径含无法原样传给任务计划程序的字符。".into());
    }
    Ok(path.to_owned())
}

fn current_user_sid() -> Result<String, String> {
    const ERROR: &str = "无法确定当前 Windows 账号。";
    let mut token: HANDLE = ptr::null_mut();
    // The current process is a pseudo handle. The token returned on success
    // has its own lifetime and is closed by OwnedHandle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return Err(ERROR.into());
    }
    let _owned = unsafe { OwnedHandle::from_raw_handle(token.cast()) };
    let mut needed = 0_u32;
    unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed) };
    if !(size_of::<TOKEN_USER>()..=8192).contains(&(needed as usize)) {
        return Err(ERROR.into());
    }
    // A word buffer provides TOKEN_USER alignment. The SID is owned by and
    // read only while the buffer is alive.
    let mut storage = vec![0_usize; (needed as usize).div_ceil(size_of::<usize>())];
    let buffer = storage.as_mut_ptr().cast::<c_void>();
    if unsafe { GetTokenInformation(token, TokenUser, buffer, needed, &mut needed) } == 0
        || (needed as usize) < size_of::<TOKEN_USER>()
    {
        return Err(ERROR.into());
    }
    let user = unsafe { &*buffer.cast::<TOKEN_USER>() };
    let mut value = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut value) } == 0 || value.is_null() {
        return Err(ERROR.into());
    }
    struct SidString(*mut u16);
    impl Drop for SidString {
        fn drop(&mut self) {
            unsafe { LocalFree(self.0.cast()) };
        }
    }
    let sid = SidString(value);
    // A textual SID contains “S-” followed by decimal components. Stop at
    // the terminating NUL and bound the search as a safeguard.
    let len = (0..256)
        .find(|index| unsafe { *sid.0.add(*index) } == 0)
        .ok_or(ERROR)?;
    let value =
        String::from_utf16(unsafe { std::slice::from_raw_parts(sid.0, len) }).map_err(|_| ERROR)?;
    if !valid_sid(&value) {
        return Err(ERROR.into());
    }
    Ok(value)
}

fn valid_sid(value: &str) -> bool {
    value.strip_prefix("S-1-").is_some_and(|rest| {
        rest.contains('-')
            && rest
                .split('-')
                .all(|item| !item.is_empty() && item.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn task_xml(executable: &str, profile: &str, sid: &str) -> Result<String, String> {
    if !valid_sid(sid) {
        return Err("无法确定任务的运行账号。".into());
    }
    let executable = xml_text(executable);
    let profile_argument = if profile.ends_with('\\') {
        format!("{profile}\\")
    } else {
        profile.to_owned()
    };
    let argument = xml_text(&format!("--gateway --data-dir \"{profile_argument}\""));
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>myshelltool 原生网关</Description></RegistrationInfo>
  <Triggers><BootTrigger><Enabled>true</Enabled><Delay>PT30S</Delay></BootTrigger></Triggers>
  <Principals><Principal id="GatewayUser">
    <UserId>{sid}</UserId><LogonType>Password</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="GatewayUser"><Exec>
    <Command>{executable}</Command><Arguments>{argument}</Arguments>
  </Exec></Actions>
</Task>
"#
    ))
}

fn xml_text(value: &str) -> String {
    use std::fmt::Write as _;
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            character => {
                let _ = escaped.write_char(character);
            }
        }
    }
    escaped
}

fn write_new_task(output: &Path, xml: &str) -> Result<(), String> {
    if !output
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
    {
        return Err("任务配置文件需要使用 .xml 扩展名。".into());
    }
    let parent = output.parent().ok_or("任务配置缺少父目录。")?;
    verify_directory(parent)?;
    if !verify_entry(parent, true)? || verify_entry(output, false)? {
        return Err("请选择已存在目录中的新 XML 文件，已有文件不会覆盖。".into());
    }
    let temporary = parent.join(format!(
        ".myshelltool-gateway-task-{:032x}.tmp",
        rand::random::<u128>()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| "无法创建任务配置暂存文件。")?;
    let result = publish_task(file, &temporary, output, xml);
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn publish_task(mut file: File, temporary: &Path, output: &Path, xml: &str) -> Result<(), String> {
    // A BOM and explicit UTF-16LE match the Task Scheduler export convention.
    let bytes: Vec<_> = "\u{feff}"
        .encode_utf16()
        .chain(
            xml.replace("encoding=\"UTF-8\"", "encoding=\"UTF-16\"")
                .encode_utf16(),
        )
        .flat_map(u16::to_le_bytes)
        .collect();
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "无法写入任务配置。")?;
    drop(file);
    if !move_without_replace(temporary, output) {
        return Err("无法保存任务配置，已有文件不会覆盖。".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_uses_literal_paths_and_never_carries_a_password() {
        let command = powershell_command(r"C:\程序 $a\app.exe", r"D:\a'b & c").unwrap();
        assert_eq!(
            command,
            r"& 'C:\程序 $a\app.exe' --gateway --data-dir 'D:\a''b & c'"
        );
        assert!(powershell_command("app", "a\nb").is_err());
        assert!(powershell_command("app", "a’b").is_err());
    }

    #[test]
    fn export_contains_a_fixed_command_and_escapes_paths() {
        let task = task_xml(
            r"C:\临时 & 目录\myshelltool.exe",
            r"C:\选定 & 目录",
            "S-1-5-21-1000",
        )
        .unwrap();
        assert!(task.contains("<BootTrigger>"));
        assert!(task.contains("<LogonType>Password</LogonType>"));
        assert!(task.contains("<Command>C:\\临时 &amp; 目录\\myshelltool.exe</Command>"));
        assert!(task.contains(
            "<Arguments>--gateway --data-dir &quot;C:\\选定 &amp; 目录&quot;</Arguments>"
        ));
        assert!(task.contains("<UserId>S-1-5-21-1000</UserId>"));
        assert!(!task.contains("<Password>"));
        assert!(task_xml("C:\\program.exe", "C:\\data", "<invalid>").is_err());
    }

    #[test]
    fn offline_task_write_produces_utf16_xml_and_never_overwrites_an_existing_file() {
        let parent = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "myshelltool-gateway-task-test-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir(&parent).unwrap();
        let output = parent.join("计划任务.xml");
        struct Cleanup(PathBuf, PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.1);
                let _ = fs::remove_dir(&self.0);
            }
        }
        let _cleanup = Cleanup(parent, output.clone());
        let task = task_xml(
            r"C:\应用 程序\myshelltool.exe",
            r"C:\独立 & 配置",
            "S-1-5-21-1000",
        )
        .unwrap();
        write_new_task(&output, &task).unwrap();
        let original = fs::read(&output).unwrap();
        assert!(original.starts_with(&[0xff, 0xfe]));
        let (words, remainder) = original[2..].as_chunks::<2>();
        assert!(remainder.is_empty());
        let decoded = String::from_utf16(
            &words
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(decoded.contains("encoding=\"UTF-16\""));
        assert!(decoded.contains("独立 &amp; 配置"));
        assert!(write_new_task(&output, "synthetic overwrite").is_err());
        assert_eq!(fs::read(output).unwrap(), original);
    }
}
