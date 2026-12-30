//! 判定 Windows 系统对象和容器、集群的数据清除范围。输入来自共享命令解析器。

pub(super) fn catastrophic(program: &str, args: &[&str]) -> bool {
    if args
        .first()
        .is_some_and(|arg| matches!(*arg, "--help" | "/?" | "-?"))
    {
        return false;
    }
    let program = program.to_ascii_lowercase();
    let program = program
        .strip_suffix(".exe")
        .or_else(|| program.strip_suffix(".com"))
        .unwrap_or(&program);
    match program {
        "format" => args.iter().any(|target| volume_root(target)),
        "format-volume" | "clear-disk" | "remove-partition" | "remove-virtualdisk" => {
            !what_if(args)
        }
        "remove-item" | "ri" | "rm" | "rmdir" | "rd" | "del" | "erase" => {
            !what_if(args)
                && (windows_delete(args)
                    || !matches!(program, "rm" | "rmdir")
                        && args
                            .iter()
                            .any(|a| matches!(*a, "*" | "*.*" | r".\*" | r".\*.*")))
        }
        "stop-process" | "spps" => {
            !what_if(args)
                && (named(args, &["-name", "-processname"]) == Some("*")
                    || args.first() == Some(&"*"))
        }
        "taskkill" => {
            named(args, &["/im"]) == Some("*") && !args.iter().any(|flag| one_of(flag, &["/fi"]))
        }
        "clear-item" | "cli" => !what_if(args) && args.iter().copied().any(critical_registry),
        "set-content" | "clear-content" | "out-file" => {
            !what_if(args) && writes_protected_target(program, args)
        }
        "copy" | "copy-item" | "cp" | "move" | "move-item" | "mv" => {
            !what_if(args)
                && (named(args, &["-destination"]).is_some_and(physical_disk)
                    || args.last().is_some_and(|path| physical_disk(path)))
        }
        "robocopy" => {
            args.iter().any(|flag| one_of(flag, &["/mir", "/purge"]))
                && !args.iter().any(|flag| one_of(flag, &["/l"]))
                && args
                    .iter()
                    .filter(|arg| !arg.starts_with('/'))
                    .nth(1)
                    .is_some_and(|target| critical_windows_path(target))
        }
        "vssadmin" => {
            words(args, &["delete", "shadows"]) && args.iter().any(|flag| one_of(flag, &["/all"]))
        }
        "wmic" => words(args, &["shadowcopy", "delete"]),
        "wbadmin" => {
            words(args, &["delete", "catalog"])
                || (words(args, &["delete", "systemstatebackup"])
                    || words(args, &["delete", "backup"]))
                    && args.iter().any(|flag| one_of(flag, &["-keepversions:0"]))
        }
        "bcdedit" => {
            words(args, &["/import"]) && args.len() > 1
                || words(args, &["/delete"])
                    && args.get(1).is_some_and(|id| {
                        one_of(id, &["{bootmgr}", "{fwbootmgr}", "{default}", "{current}"])
                    })
        }
        "reg" => {
            args.get(1).is_some_and(|path| critical_registry(path))
                && (words(args, &["restore"])
                    || words(args, &["delete"])
                        && !args.iter().any(|flag| one_of(flag, &["/v", "/ve", "/va"])))
        }
        "clear-recyclebin" => !what_if(args) && named(args, &["-driveletter"]).is_none(),
        "docker" | "podman" => container_cleanup(args, program == "podman"),
        "kubectl" | "oc" => cluster_cleanup(args),
        _ => false,
    }
}

fn one_of(value: &str, choices: &[&str]) -> bool {
    choices
        .iter()
        .any(|choice| value.eq_ignore_ascii_case(choice))
}

fn words(args: &[&str], expected: &[&str]) -> bool {
    args.get(..expected.len()).is_some_and(|head| {
        head.iter()
            .zip(expected)
            .all(|(arg, word)| arg.eq_ignore_ascii_case(word))
    })
}

fn named<'a>(args: &[&'a str], names: &[&str]) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(index, arg)| {
        if let Some((_, value)) = arg.split_once(':').filter(|(name, _)| one_of(name, names)) {
            return Some(value);
        }
        one_of(arg, names)
            .then(|| args.get(index + 1).copied())
            .flatten()
    })
}

fn what_if(args: &[&str]) -> bool {
    args.iter()
        .any(|arg| one_of(arg, &["-whatif", "-whatif:$true", "-whatif:true"]))
}

fn volume_root(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('/', "\\");
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let root = path.trim_end_matches('\\');
    matches!(
        root,
        "%systemdrive%" | "$env:systemdrive" | "${env:systemdrive}"
    ) || (root.len() == 2 && root.as_bytes()[0].is_ascii_alphabetic() && root.ends_with(':'))
        || root.starts_with("volume{")
            && root.ends_with('}')
            && valid_guid(&root[7..root.len() - 1])
}

fn valid_guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

pub(super) fn physical_disk(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('/', "\\");
    let path = path
        .strip_prefix(r"\\.\")
        .or_else(|| path.strip_prefix(r"\\?\"));
    path.is_some_and(|path| {
        path.strip_prefix("physicaldrive").is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        }) || volume_root(path)
    })
}

fn writes_protected_target(program: &str, args: &[&str]) -> bool {
    let names: &[&str] = if program == "out-file" {
        &["-filepath", "-literalpath"]
    } else {
        &["-path", "-literalpath"]
    };
    named(args, names)
        .or_else(|| args.first().copied().filter(|arg| !arg.starts_with('-')))
        .is_some_and(|target| physical_disk(target) || critical_windows_path(target))
}

fn windows_delete(args: &[&str]) -> bool {
    let destructive = |target: &str| {
        target
            .split(',')
            .any(|path| critical_windows_path(path) || critical_registry(path))
    };
    if let Some(target) = named(args, &["-path", "-literalpath"]) {
        return destructive(target);
    }
    args.iter().copied().any(destructive)
}

fn critical_windows_path(input: &str) -> bool {
    let path = input.to_ascii_lowercase().replace('/', "\\");
    let verbatim = path.starts_with(r"\\?\");
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let from_system_variable = [
        ("%systemroot%", "windows"),
        ("%windir%", "windows"),
        ("$env:systemroot", "windows"),
        ("${env:systemroot}", "windows"),
        ("$env:windir", "windows"),
        ("${env:windir}", "windows"),
        ("%programfiles%", "program files"),
        ("%programfiles(x86)%", "program files (x86)"),
        ("%programdata%", "programdata"),
        ("%systemdrive%", ""),
        ("$env:systemdrive", ""),
        ("${env:systemdrive}", ""),
    ]
    .into_iter()
    .find_map(|(variable, component)| {
        let rest = path.strip_prefix(variable)?;
        (rest.starts_with('\\') || rest.is_empty() && !component.is_empty())
            .then_some((component, rest))
    });
    let (root, suffix) = if let Some(parts) = from_system_variable {
        parts
    } else if path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(1..3) == Some(b":\\")
    {
        ("", &path[3..])
    } else {
        return false;
    };
    let mut components = Vec::new();
    components.extend((!root.is_empty()).then_some(root));
    for part in suffix.split('\\').filter(|part| !part.is_empty()) {
        match part {
            "." => {}
            ".." => {
                components.pop();
            }
            part => components.push(if verbatim {
                part
            } else {
                part.trim_end_matches([' ', '.'])
            }),
        }
    }
    if components
        .last()
        .is_some_and(|part| matches!(*part, "*" | "*.*" | ""))
    {
        components.pop();
    }
    match components.as_slice() {
        [] => true,
        ["windows"
        | "program files"
        | "program files (x86)"
        | "programdata"
        | "users"
        | "boot"
        | "recovery"
        | "system volume information"
        | "bootmgr"
        | "bootnxt"
        | "boot.ini"
        | "ntldr"
        | "ntdetect.com"] => true,
        ["boot", "bcd"] => true,
        ["windows", "system32" | "syswow64" | "winsxs" | "servicing" | "boot" | "systemapps" | "security"
        | "regedit.exe" | "explorer.exe"] => true,
        ["windows", "system32", "drivers" | "config" | "driverstore"] => true,
        ["windows", "system32", "config", "sam" | "system" | "security" | "software" | "default"] => {
            true
        }
        ["windows", "system32", "drivers", file] => file.ends_with(".sys"),
        ["windows", "system32" | "syswow64", file] => {
            file.ends_with(".dll") || file.ends_with(".exe")
        }
        ["windows", "*.dll" | "*.exe"] => true,
        _ => false,
    }
}

fn critical_registry(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('/', "\\");
    let path = path.strip_prefix(r"registry::").unwrap_or(&path);
    let mut parts = path.trim_end_matches('\\').split('\\');
    if !matches!(parts.next(), Some("hklm" | "hklm:" | "hkey_local_machine")) {
        return false;
    }
    let suffix: Vec<_> = parts.collect();
    matches!(
        suffix.as_slice(),
        [] | ["*" | "system" | "software" | "sam" | "security"]
            | ["system", "*" | "currentcontrolset"]
            | [
                "system",
                "currentcontrolset",
                "*" | "services" | "control" | "enum"
            ]
    )
}

fn cli_head<'a>(mut args: &'a [&'a str], global_values: &[&str]) -> &'a [&'a str] {
    while let Some(arg) = args.first().filter(|arg| arg.starts_with('-')) {
        let count = if global_values.contains(arg) { 2 } else { 1 };
        args = args.get(count..).unwrap_or_default();
    }
    args
}

fn flag(args: &[&str], name: &str) -> bool {
    args.iter()
        .any(|arg| *arg == name || arg.split_once('=') == Some((name, "true")))
}

fn specified(args: &[&str], name: &str) -> bool {
    args.iter()
        .any(|arg| *arg == name || arg.split_once('=').is_some_and(|(key, _)| key == name))
}

fn container_cleanup(args: &[&str], podman: bool) -> bool {
    let args = cli_head(
        args,
        &[
            "-c",
            "--context",
            "-H",
            "--host",
            "--config",
            "--connection",
            "--url",
        ],
    );
    let Some((subcommand, opts)) = args.split_at_checked(2) else {
        return false;
    };
    if opts.contains(&"--help") || opts.contains(&"-h") {
        return false;
    }
    let all = flag(opts, "--all")
        || opts.iter().any(|opt| {
            opt.strip_prefix('-').is_some_and(|short| {
                short.contains('a') && short.bytes().all(|byte| b"af".contains(&byte))
            })
        });
    let filtered = specified(opts, "--filter");
    match subcommand {
        ["system", "reset"] => podman,
        ["system", "prune"] => all && flag(opts, "--volumes") && !filtered,
        ["volume", "prune"] => all && !filtered,
        ["volume", "rm" | "remove"] => podman && all,
        _ => false,
    }
}

fn cluster_cleanup(args: &[&str]) -> bool {
    let args = cli_head(
        args,
        &[
            "-n",
            "--namespace",
            "--context",
            "--cluster",
            "--kubeconfig",
            "-s",
            "--server",
            "--user",
            "--token",
            "--request-timeout",
            "--as",
            "--as-group",
            "--as-uid",
            "--certificate-authority",
            "--client-certificate",
            "--client-key",
            "--tls-server-name",
            "--cache-dir",
        ],
    );
    let Some(("delete", opts)) = args.split_first().map(|(verb, opts)| (*verb, opts)) else {
        return false;
    };
    let opts = opts.split(|arg| *arg == "--").next().unwrap_or_default();
    if !flag(opts, "--all")
        || opts.contains(&"--help")
        || opts.contains(&"-h")
        || opts.iter().enumerate().any(|(index, arg)| {
            if *arg == "--dry-run" {
                return opts
                    .get(index + 1)
                    .is_none_or(|value| !matches!(*value, "none" | "false"));
            }
            if let Some(mode) = arg.strip_prefix("--dry-run=") {
                return !matches!(mode, "none" | "false");
            }
            arg.starts_with("-l") && !arg.starts_with("--")
                || arg.starts_with("--selector=")
                || *arg == "--selector"
                || arg.starts_with("--field-selector=")
                || *arg == "--field-selector"
        })
    {
        return false;
    }
    let resource = cli_head(
        opts,
        &[
            "-n",
            "--namespace",
            "--context",
            "--timeout",
            "--grace-period",
            "--dry-run",
            "--cascade",
        ],
    )
    .first()
    .copied()
    .unwrap_or_default();
    resource.split(',').any(|resource| {
        matches!(
            resource,
            "ns" | "namespace"
                | "namespaces"
                | "pv"
                | "persistentvolumes"
                | "persistentvolume"
                | "crd"
                | "customresourcedefinition"
                | "customresourcedefinitions"
                | "customresourcedefinitions.apiextensions.k8s.io"
        ) || (opts.contains(&"-A") || flag(opts, "--all-namespaces"))
            && matches!(
                resource,
                "all"
                    | "persistentvolumeclaims"
                    | "persistentvolumeclaim"
                    | "pvc"
                    | "deploy"
                    | "deployments"
                    | "deployment"
                    | "daemonsets"
                    | "daemonset"
                    | "ds"
                    | "statefulsets"
                    | "statefulset"
                    | "sts"
                    | "pods"
                    | "pod"
                    | "secret"
                    | "secrets"
                    | "configmap"
                    | "configmaps"
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_and_physical_disk_mutation_require_a_write_operation() {
        for (program, args) in [
            ("FORMAT.COM", &["/Q", "E:"][..]),
            (
                "format",
                &[r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\"],
            ),
            ("Clear-Disk", &["-Number", "2", "-RemoveData"]),
            ("Clear-Disk", &["-Number", "2", "-WhatIf:$false"]),
            ("Format-Volume", &["-DriveLetter", "C"]),
            (
                "Remove-Partition",
                &["-DiskNumber", "0", "-PartitionNumber", "1"],
            ),
            ("Out-File", &["-FilePath", r"\\.\PhysicalDrive4"]),
            ("Set-Content", &[r"-LiteralPath:\\.\D:", "-Value", "x"]),
        ] {
            assert!(catastrophic(program, args), "{program} {args:?}");
        }
        for (program, args) in [
            ("format", &["/?"][..]),
            ("format", &["profile.txt"]),
            ("Clear-Disk", &["-Number", "2", "-WhatIf"]),
            ("Format-Volume", &["-DriveLetter", "C", "-WhatIf:$true"]),
            ("Get-Content", &["-LiteralPath", r"\\.\PhysicalDrive4"]),
            (
                "Set-Content",
                &["scratch.txt", "-Value", r"\\.\PhysicalDrive4"],
            ),
            ("Out-File", &["-FilePath", r"\\.\PhysicalDriveNotes"]),
        ] {
            assert!(!catastrophic(program, args), "{program} {args:?}");
        }
    }

    #[test]
    fn destructive_windows_operations_require_critical_targets() {
        for (program, args) in [
            (
                "Remove-Item",
                &["-Recurse", "-LiteralPath", r"C:\WINDOWS\System32\*"][..],
            ),
            ("rd", &["/s", r"%SystemRoot%\System32\config"]),
            ("del", &["/q", r"F:\*.*"]),
            ("rd", &["/s", r"D:\build\..\Windows\WinSxS"]),
            ("Remove-Item", &["-Path", r"C:\Temp,C:\Windows\System32"]),
            (
                "Remove-Item",
                &["-Path", r"${env:SystemRoot}\System32\drivers\disk.sys"],
            ),
            ("robocopy", &[r"D:\empty", r"C:\Windows", "/MIR"]),
            (
                "reg.exe",
                &["delete", r"HKLM\SYSTEM\CurrentControlSet\Services", "/f"],
            ),
            ("vssadmin.exe", &["delete", "shadows", "/all"]),
            ("wmic", &["shadowcopy", "delete"]),
            (
                "wbadmin",
                &["delete", "systemstatebackup", "-keepVersions:0"],
            ),
            ("bcdedit", &["/delete", "{bootmgr}"]),
        ] {
            assert!(catastrophic(program, args), "{program} {args:?}");
        }
        for (program, args) in [
            (
                "Remove-Item",
                &["-Recurse", "-LiteralPath", r"C:\Windows\Temp\sample"][..],
            ),
            (
                "Remove-Item",
                &["-LiteralPath", r"C:\Windows\System32\LogFiles\sample.log"],
            ),
            ("Remove-Item", &["-Recurse", "-WhatIf", r"C:\Windows"]),
            ("rd", &["/s", r"C:\windows-tmp"]),
            ("del", &["/q", r"F:*.log"]),
            ("robocopy", &[r"D:\empty", r"C:\Windows", "/MIR", "/L"]),
            (
                "reg.exe",
                &[
                    "delete",
                    r"HKLM\SYSTEM\CurrentControlSet\Services",
                    "/v",
                    "Scratch",
                ],
            ),
            ("vssadmin", &["delete", "shadows", "/for=C:", "/oldest"]),
            ("wmic", &["shadowcopy", "where", "id={some-id}", "delete"]),
            ("wbadmin", &["delete", "systemstatebackup", "-deleteOldest"]),
            ("schtasks", &["/Delete", "/TN", "single-task", "/F"]),
            ("shutdown", &["/r", "/t", "0"]),
        ] {
            assert!(!catastrophic(program, args), "{program} {args:?}");
        }
    }

    #[test]
    fn container_and_cluster_cleanup_requires_an_indiscriminate_scope() {
        for (program, args) in [
            (
                "docker",
                &["--context", "lab", "system", "prune", "-af", "--volumes"][..],
            ),
            ("docker", &["volume", "prune", "--all", "-f"]),
            ("podman", &["system", "reset", "--force"]),
            ("podman", &["volume", "rm", "--all"]),
            (
                "kubectl",
                &["--context=lab", "delete", "all", "--all", "-A"],
            ),
            (
                "kubectl",
                &["delete", "--all", "pvc", "--all-namespaces=true"],
            ),
            ("kubectl", &["delete", "namespaces", "--all"]),
            ("oc", &["delete", "pv", "--all", "--dry-run=none"]),
        ] {
            assert!(catastrophic(program, args), "{program} {args:?}");
        }
        for (program, args) in [
            ("docker", &["--context", "system", "ps"][..]),
            ("docker", &["system", "prune", "--all"]),
            (
                "docker",
                &["volume", "prune", "--all", "--filter", "label=temporary"],
            ),
            ("docker", &["compose", "down", "--volumes"]),
            ("docker", &["volume", "rm", "single-volume"]),
            ("podman", &["system", "reset", "--help"]),
            ("kubectl", &["delete", "job", "single-job", "-n", "test"]),
            ("kubectl", &["delete", "all", "--all", "-n", "test"]),
            (
                "kubectl",
                &["delete", "pvc", "--all", "-A", "--dry-run=server"],
            ),
            (
                "kubectl",
                &["delete", "pvc", "--all", "-A", "--selector=app=test"],
            ),
            ("kubectl", &["rollout", "restart", "deployment", "demo"]),
        ] {
            assert!(!catastrophic(program, args), "{program} {args:?}");
        }
    }
}
