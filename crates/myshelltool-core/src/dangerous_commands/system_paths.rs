//! Classify explicit Unix path operands without resolving them on the local host.

const SYSTEM_TREES: &[&str] = &[
    "/bin",
    "/sbin",
    "/boot",
    "/efi",
    "/dev",
    "/etc",
    "/opt",
    "/srv",
    "/mnt",
    "/data",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/proc",
    "/sys",
    "/usr",
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib32",
    "/usr/lib64",
    "/usr/libexec",
    "/usr/local",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/share",
    "/var",
    "/var/lib",
    "/var/lib/mysql",
    "/var/lib/postgresql",
    "/var/lib/pgsql",
    "/var/lib/redis",
    "/var/lib/mongodb",
    "/var/lib/docker",
    "/var/lib/containers",
    "/var/lib/containerd",
    "/var/lib/kubelet",
    "/var/lib/etcd",
    "/var/db",
    "/var/spool",
    "/run",
    "/etc/init.d",
    "/etc/systemd",
    "/usr/lib/systemd",
    "/etc/ssh",
    "/etc/ssl",
    "/etc/network",
    "/etc/netplan",
    "/etc/NetworkManager",
    "/var/lib/dpkg",
    "/var/lib/rpm",
    "/var/lib/pacman",
    "/System",
    "/System/Library",
];

const BOOT_AND_AUTH_FILES: &[&str] = &[
    "/proc/sysrq-trigger",
    "/etc/passwd",
    "/etc/master.passwd",
    "/etc/shadow",
    "/etc/group",
    "/etc/gshadow",
    "/etc/fstab",
    "/etc/crypttab",
    "/etc/inittab",
    "/etc/rc",
    "/etc/rc.local",
    "/etc/default/grub",
    "/etc/sudoers",
    "/etc/doas.conf",
    "/etc/nsswitch.conf",
    "/etc/login.defs",
    "/etc/securetty",
    "/etc/ld.so.preload",
    "/etc/ld.so.cache",
    "/etc/pam.conf",
    "/etc/ssh/sshd_config",
    "/bin/sh",
    "/usr/bin/sh",
    "/bin/login",
    "/usr/bin/login",
    "/usr/bin/sudo",
    "/usr/sbin/sshd",
    "/sbin/init",
    "/usr/sbin/init",
    "/lib/systemd/systemd",
    "/usr/lib/systemd/systemd",
];

const BOOT_AND_AUTH_TREES: &[&str] = &[
    "/boot",
    "/efi",
    "/etc/grub.d",
    "/etc/pam.d",
    "/etc/security",
    "/etc/sudoers.d",
    "/etc/ssh/sshd_config.d",
];

pub(super) fn catastrophic(program: &str, args: &[&str]) -> bool {
    match program {
        "rm" | "rmdir" | "unlink" | "shred" => removes(program, args),
        "find" => find_writes(args),
        "cp" | "mv" | "install" | "ln" => copy_or_move(program, args),
        "chmod" | "chown" | "chgrp" | "chattr" => changes_permissions(program, args),
        "setfacl" => changes_acls(args),
        "truncate" | "tee" => {
            let options = if program == "truncate" {
                Options::parse(args, "rs", &["reference", "size"])
            } else {
                Options::parse(args, "", &[])
            };
            !options.help() && options.operands.iter().any(|path| protected_output(path))
        }
        "dd" => args
            .iter()
            .any(|arg| arg.strip_prefix("of=").is_some_and(protected_output)),
        "sed" | "perl" => edits_in_place(program, args),
        "rsync" => rsync_writes(args),
        _ => false,
    }
}

pub(super) fn protected_output(path: &str) -> bool {
    let path = normalized(path);
    protection(&path)
}

fn protection(path: &str) -> bool {
    BOOT_AND_AUTH_FILES.contains(&path)
        || BOOT_AND_AUTH_TREES
            .iter()
            .any(|tree| at_or_below(path, tree))
        || path
            .strip_prefix("/etc/ssh/ssh_host_")
            .is_some_and(|name| !name.contains('/') && name.ends_with("_key"))
        || path.rsplit_once("/.ssh/").is_some_and(|(home, name)| {
            is_home(home) && matches!(name, "authorized_keys" | "authorized_keys2" | "known_hosts")
        })
}

fn removes(program: &str, args: &[&str]) -> bool {
    let options = if program == "shred" {
        Options::parse(args, "ns", &["iterations", "random-source", "size"])
    } else {
        Options::parse(args, "", &[])
    };
    !options.help()
        && options
            .operands
            .iter()
            .any(|path| destructive_target(path, true))
}

fn destructive_target(path: &str, include_user_home: bool) -> bool {
    !path.is_empty() && {
        let path = normalized(path);
        let base = bulk_base(&path);
        base.is_empty()
            || base == "/"
            || base.split('/').all(|part| part == "..")
            || matches!(base, "/home" | "/Users")
            || include_user_home && is_home(base)
            || SYSTEM_TREES.contains(&base)
            || protection(base)
    }
}

fn is_home(path: &str) -> bool {
    path == "/root"
        || matches!(path, "$HOME" | "${HOME}")
        || path.starts_with('~') && !path.contains('/')
        || ["/home/", "/Users/"].iter().any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|user| !user.is_empty() && !user.contains('/') && !user.contains('\\'))
        })
}

fn bulk_base(mut path: &str) -> &str {
    loop {
        let tail = path.rsplit('/').next().unwrap_or_default();
        if !matches!(tail, "*" | "**" | ".*" | "[!.]*" | ".[!.]*" | ".??*") {
            return path;
        }
        let Some((base, _)) = path.rsplit_once('/') else {
            return "";
        };
        if base.is_empty() {
            return "/";
        }
        path = base;
    }
}

fn normalized(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut components = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if components.last().is_some_and(|last| *last != "..") => {
                components.pop();
            }
            ".." if absolute => {}
            part => components.push(part),
        }
    }
    let mut result = String::new();
    if absolute {
        result.push('/');
    }
    result.push_str(&components.join("/"));
    if at_or_below(&result, "/private/etc") {
        result.drain(.."/private".len());
    }
    result
}

fn at_or_below(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn copy_or_move(program: &str, args: &[&str]) -> bool {
    let options = match program {
        "install" => Options::parse(
            args,
            "gmoSt",
            &[
                "group",
                "mode",
                "owner",
                "strip-program",
                "suffix",
                "target-directory",
            ],
        ),
        _ => Options::parse(args, "St", &["suffix", "target-directory"]),
    };
    if options.help() || program == "install" && options.has('d', "directory") {
        return false;
    }
    let (target, sources) = if let Some(target) = options.target_dir {
        (target, options.operands.as_slice())
    } else if let Some((target, sources)) = options.operands.split_last() {
        (*target, sources)
    } else {
        return false;
    };
    if program == "mv" && sources.iter().any(|path| destructive_target(path, true)) {
        return true;
    }
    if sources.is_empty() {
        return program == "ln" && protected_output(target);
    }
    protected_output(target)
        || options.has('T', "no-target-directory") && destructive_target(target, false)
        || (options.has('R', "recursive") || options.short.contains(&'r'))
            && destructive_target(target, false)
            && sources.iter().any(|source| source.ends_with("/."))
        || sources.iter().any(|path| {
            let source = normalized(path);
            let base = source.rsplit('/').next().unwrap_or_default();
            !base.is_empty() && protected_output(&format!("{target}/{base}"))
        })
}

fn changes_permissions(program: &str, args: &[&str]) -> bool {
    let mode_symbols = match program {
        "chmod" => "rwxXst,",
        "chattr" => "aAcCdDeFijmPsStTux",
        _ => "",
    };
    let options = Options::parse_with(args, "", &["reference", "from"], mode_symbols, "");
    if options.help() {
        return false;
    }
    // With --reference every operand is a target. Otherwise the first operand
    // is the mode/owner, including symbolic modes beginning with a hyphen.
    let has_reference = options.long.contains(&"reference");
    let operands = options.operands.as_slice();
    let targets = if has_reference {
        operands
    } else {
        operands.get(1..).unwrap_or_default()
    };
    if options.has('R', "recursive") {
        return targets.iter().any(|path| destructive_target(path, false));
    }
    program == "chmod"
        && operands
            .first()
            .is_some_and(|mode| matches!(*mode, "0" | "00" | "000" | "0000" | "a-rwx"))
        && targets.iter().any(|path| destructive_target(path, false))
}

fn changes_acls(args: &[&str]) -> bool {
    let options = Options::parse(
        args,
        "mMxX",
        &[
            "modify",
            "modify-file",
            "remove",
            "remove-file",
            "set",
            "set-file",
        ],
    );
    !options.help()
        && !options.long.contains(&"test")
        && options.has('R', "recursive")
        && options
            .operands
            .iter()
            .any(|path| destructive_target(path, false))
}

fn edits_in_place(program: &str, args: &[&str]) -> bool {
    let options = if program == "sed" {
        Options::parse_with(args, "ef", &["expression", "file"], "", "i")
    } else {
        Options::parse_with(args, "eEIMm", &[], "", "i")
    };
    if options.help() || !options.has('i', "in-place") {
        return false;
    }
    let has_expression = options.has('e', "expression")
        || options.has('f', "file")
        || program == "perl" && options.short.contains(&'E');
    options
        .operands
        .iter()
        .filter(|path| !path.is_empty())
        .skip(usize::from(!has_expression))
        .any(|path| protected_output(path))
}

fn rsync_writes(args: &[&str]) -> bool {
    let options = Options::parse(
        args,
        "efBTM",
        &[
            "rsh",
            "rsync-path",
            "filter",
            "exclude",
            "exclude-from",
            "include",
            "include-from",
            "files-from",
            "backup-dir",
            "suffix",
            "temp-dir",
            "link-dest",
            "compare-dest",
            "copy-dest",
            "out-format",
        ],
    );
    if options.help() || options.has('n', "dry-run") || options.long.contains(&"list-only") {
        return false;
    }
    let Some((target, sources)) = options.operands.split_last() else {
        return false;
    };
    let target = rsync_target(target);
    !sources.is_empty()
        && (protected_output(target)
            || options.long.iter().any(|name| {
                matches!(
                    *name,
                    "delete"
                        | "delete-before"
                        | "delete-during"
                        | "delete-delay"
                        | "delete-after"
                        | "delete-excluded"
                        | "del"
                )
            }) && destructive_target(target, true)
            || options.long.contains(&"remove-source-files")
                && sources
                    .iter()
                    .any(|path| destructive_target(rsync_target(path), true)))
}

fn rsync_target(path: &str) -> &str {
    match path.split_once(':') {
        Some((host, remote)) if !host.contains('/') && remote.starts_with('/') => remote,
        _ => path,
    }
}

pub(super) fn find_includes_system_tree(args: &[&str]) -> bool {
    let mut args = args.iter().copied().peekable();
    while let Some(option) = args.peek().copied() {
        if option == "-D" || option == "-O" {
            args.next();
            args.next();
        } else if matches!(option, "-H" | "-L" | "-P" | "--") || option.starts_with("-O") {
            args.next();
        } else {
            break;
        }
    }
    let mut source = false;
    let mut broad = false;
    while let Some(path) = args.peek().copied() {
        if path.starts_with('-') || matches!(path, "(" | "!") {
            break;
        }
        source = true;
        broad |= destructive_target(path, true);
        args.next();
    }
    // Without operands find defaults to the current directory.
    broad || !source
}

fn find_writes(args: &[&str]) -> bool {
    let broad = find_includes_system_tree(args);
    let mut args = args.iter().copied().peekable();

    while let Some(action) = args.next() {
        match action {
            "-delete" if broad => return true,
            "-fprint" | "-fprint0" | "-fls" | "-fprintf" => {
                if args.next().is_some_and(protected_output) {
                    return true;
                }
                if action == "-fprintf" {
                    args.next();
                }
            }
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                let mut words = args
                    .by_ref()
                    .take_while(|word| !matches!(*word, ";" | "\\;" | "+"));
                let program = words
                    .next()
                    .unwrap_or_default()
                    .rsplit('/')
                    .next()
                    .unwrap_or_default();
                let invoked = words.collect::<Vec<_>>();
                let destructive = program != "find" && catastrophic(program, &invoked);
                let changes_each = matches!(
                    program,
                    "rm" | "rmdir"
                        | "unlink"
                        | "shred"
                        | "mv"
                        | "chmod"
                        | "chown"
                        | "chgrp"
                        | "truncate"
                ) && invoked.iter().any(|word| word.contains("{}"));
                if destructive || broad && changes_each {
                    return true;
                }
            }
            "-name" | "-iname" | "-lname" | "-ilname" | "-path" | "-ipath" | "-wholename"
            | "-iwholename" | "-regex" | "-iregex" | "-regextype" | "-type" | "-xtype"
            | "-perm" | "-user" | "-group" | "-uid" | "-gid" | "-samefile" | "-newer"
            | "-anewer" | "-cnewer" | "-size" | "-links" | "-inum" | "-fstype" | "-printf"
            | "-maxdepth" | "-mindepth" | "-atime" | "-ctime" | "-mtime" | "-amin" | "-cmin"
            | "-mmin" | "-used" | "-files0-from" => {
                args.next();
            }
            _ => {}
        }
    }
    false
}

#[derive(Default)]
struct Options<'a> {
    operands: Vec<&'a str>,
    long: Vec<&'a str>,
    short: Vec<char>,
    target_dir: Option<&'a str>,
}

impl<'a> Options<'a> {
    fn parse(args: &[&'a str], short_values: &str, long_values: &[&str]) -> Self {
        Self::parse_with(args, short_values, long_values, "", "")
    }

    fn parse_with(
        args: &[&'a str],
        short_values: &str,
        long_values: &[&str],
        mode_symbols: &str,
        suffix_flags: &str,
    ) -> Self {
        let mut parsed = Self::default();
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            if arg == "--" {
                parsed.operands.extend(args);
                break;
            }
            if let Some(option) = arg.strip_prefix("--") {
                let (name, inline) = option
                    .split_once('=')
                    .map_or((option, None), |(name, value)| (name, Some(value)));
                parsed.long.push(name);
                if long_values.contains(&name) {
                    let value = inline.or_else(|| args.next());
                    if name == "target-directory" {
                        parsed.target_dir = value;
                    }
                }
            } else if let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) {
                // chmod and chattr accept removal forms such as -w as mode operands.
                if flags.chars().all(|flag| mode_symbols.contains(flag)) {
                    parsed.operands.push(arg);
                    continue;
                }
                for (offset, flag) in flags.char_indices() {
                    parsed.short.push(flag);
                    if suffix_flags.contains(flag) {
                        break;
                    }
                    if short_values.contains(flag) {
                        let trailing = &flags[offset + flag.len_utf8()..];
                        let value = if trailing.is_empty() {
                            args.next()
                        } else {
                            Some(trailing)
                        };
                        if flag == 't' {
                            parsed.target_dir = value;
                        }
                        break;
                    }
                }
            } else {
                parsed.operands.push(arg);
            }
        }
        parsed
    }

    fn has(&self, short: char, long: &str) -> bool {
        self.short.contains(&short) || self.long.contains(&long)
    }

    fn help(&self) -> bool {
        self.long.contains(&"help") || self.long.contains(&"version")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_complete_system_and_home_targets_without_treating_every_delete_as_global() {
        for args in [
            &["-r", "/"][..],
            &["-f", "./*"],
            &["--", "*"],
            &["prior.txt", "/*"],
            &["--recursive", "/home"],
            &["-rf", "$HOME/*"],
            &["-rf", "~"],
            &["-rf", "/root/"],
            &["-rf", "/home/fixture/*"],
            &["-rf", "/usr/lib/*"],
            &["-rf", "/var/tmp/../../etc//"],
            &["/etc/passwd"],
        ] {
            assert!(catastrophic("rm", args), "{args:?}");
        }
        for args in [
            &["-rf", "/tmp/*"][..],
            &["-rf", "/etc/yum.repos.d/*"],
            &["-rf", "*.log"],
            &["-rf", "\\*"],
            &["-rf", "/home/fixture/project"],
            &["some-file"],
            &["-f", "/etc/hosts.bak"],
            &["-r", "/tmp2/project"],
        ] {
            assert!(!catastrophic("rm", args), "{args:?}");
        }
    }

    #[test]
    fn distinguishes_find_search_filters_and_write_actions() {
        assert!(catastrophic(
            "find",
            &["-L", "/", "-name", "*.log", "-delete"]
        ));
        assert!(catastrophic(
            "find",
            &["/tmp", "/usr", "-execdir", "/bin/rm", "{}", "+"]
        ));
        assert!(catastrophic("find", &["/tmp", "-fprint", "/etc/passwd"]));
        assert!(!catastrophic("find", &["/", "-name", "-delete"]));
        assert!(!catastrophic(
            "find",
            &["/", "-exec", "grep", "-q", "{}", ";"]
        ));
        assert!(!catastrophic(
            "find",
            &["/tmp", "-name", "*.log", "-delete"]
        ));
    }

    #[test]
    fn recognizes_critical_destinations_and_keeps_read_operations_safe() {
        for path in [
            "/etc/passwd",
            "/private/etc/master.passwd",
            "/boot/grub/grub.cfg",
            "/etc/pam.d/sshd",
            "/etc/ssh/ssh_host_rsa_key",
            "/home/a/.ssh/authorized_keys",
        ] {
            assert!(protected_output(path), "{path}");
        }
        for path in [
            "/etc/passwd.bak",
            "/etc/yum.repos.d/x",
            "/etc/ssh/ssh_host_rsa_key.pub",
            "/tmp/etc/passwd",
            "/bootable/a",
        ] {
            assert!(!protected_output(path), "{path}");
        }
        for (command, args) in [
            ("cp", &["fixture", "/etc/passwd"][..]),
            ("mv", &["--target-directory=/tmp", "/etc/passwd"]),
            ("install", &["-m", "0644", "./passwd", "/etc"]),
            ("truncate", &["-s0", "/etc/shadow"]),
            ("tee", &["--append", "/etc/sudoers"]),
            ("sed", &["-i.bak", "-e", "substitution", "/etc/fstab"]),
            ("dd", &["of=/etc/fstab"]),
            ("rsync", &["-a", "--delete", "/tmp/staging/", "/usr/"]),
        ] {
            assert!(catastrophic(command, args), "{command} {args:?}");
        }
        for (command, args) in [
            ("cp", &["/etc/passwd", "/tmp/snapshot"][..]),
            ("mv", &["/etc/old.conf", "/tmp/backup.conf"]),
            ("truncate", &["-r", "/etc/passwd", "/tmp/snapshot"]),
            ("sed", &["-n", "pattern", "/etc/passwd"]),
            ("dd", &["if=/etc/fstab", "of=/tmp/fstab"]),
            ("rsync", &["-an", "--delete", "/tmp/staging/", "/usr/"]),
            (
                "rsync",
                &["-a", "--delete", "/tmp/staging/", "/usr/local/project/"],
            ),
        ] {
            assert!(!catastrophic(command, args), "{command} {args:?}");
        }
    }

    #[test]
    fn protects_recursive_permissions_on_system_trees_and_not_projects() {
        assert!(catastrophic("chmod", &["-R", "a-rwx", "/home"]));
        assert!(catastrophic("chmod", &["-R", "-w", "/usr"]));
        assert!(catastrophic(
            "chmod",
            &["--recursive", "--reference=/tmp/ref", "/etc"]
        ));
        assert!(catastrophic("chown", &["-Rh", "fixture", "/etc/*"]));
        assert!(catastrophic(
            "chgrp",
            &["--recursive", "fixture", "/usr/bin"]
        ));
        assert!(!catastrophic("chmod", &["-R", "755", "/home/fixture"]));
        assert!(!catastrophic(
            "chown",
            &["-R", "fixture", "/usr/local/project"]
        ));
        assert!(!catastrophic("chmod", &["u+x", "scripts/check"]));
    }
}
