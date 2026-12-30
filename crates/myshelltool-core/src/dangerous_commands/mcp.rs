//! Additional hard stops for MCP. Only inspect the submitted text. Never expand
//! variables, open referenced files, or run a command to infer its effect.
use super::{detect_catastrophic_command, platform, sample, storage, system_paths, DangerousMatch};
use std::{iter::Peekable, str::Chars};

const MAX_DEPTH: usize = 16;
type Hit = Option<&'static str>;

/// Run the existing shared rules first. The additional checks are specific to
/// unattended MCP access. A match cannot be overridden by an approval prompt.
pub fn detect_mcp_catastrophic_command(text: &str) -> Option<DangerousMatch> {
    detect_catastrophic_command(text).or_else(|| {
        inspect(text, 0).map(|rule| DangerousMatch {
            pattern: rule.to_owned(),
            sample: sample(text),
        })
    })
}

#[derive(Default)]
struct Word {
    text: String,
    // POSIX shells expand unquoted wildcards only. Preserve quoting separately
    // because an interpreter's -c argument must be lexed again as literal text.
    glob: String,
    started: bool,
}
impl Word {
    fn push(&mut self, ch: char, literal: bool) {
        self.started = true;
        self.text.push(ch);
        if literal && ch == '*' {
            self.glob.push('\\');
        }
        self.glob.push(ch);
    }
}

#[derive(Default)]
struct Command {
    args: Vec<Word>,
    word: Word,
    redirect: Option<bool>,
}
impl Command {
    fn flush(&mut self) -> Hit {
        if !self.word.started {
            return None;
        }
        let word = std::mem::take(&mut self.word);
        if let Some(output) = self.redirect.take() {
            if output
                && (storage::block_target(&word.text)
                    || platform::physical_disk(&word.text)
                    || system_paths::protected_output(&word.text))
            {
                return Some("critical_output");
            }
        } else {
            self.args.push(word);
        }
        None
    }
}

fn inspect(text: &str, depth: usize) -> Hit {
    scan(&mut text.chars().peekable(), depth, None)
}

// Separators only end an unquoted command. Shell substitutions are separate
// command lists even inside double quotes. Bound recursion independently of
// the HTTP size budget so direct callers get the same behavior.
fn scan(input: &mut Peekable<Chars<'_>>, depth: usize, until: Option<char>) -> Hit {
    if depth > MAX_DEPTH {
        return Some("shell_nesting_limit");
    }
    let mut command = Command::default();
    let mut quote = None;
    let mut piped = None;
    while let Some(ch) = input.next() {
        if quote.is_none() && until == Some(ch) {
            break;
        }
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            } else {
                command.word.push(ch, true);
            }
            continue;
        }
        if ch == '\\' {
            let windows = command.word.text.as_bytes().get(1) == Some(&b':')
                || command.word.text.starts_with('\\')
                || command.word.text.starts_with('%') && command.word.text[1..].contains('%')
                || command
                    .word
                    .text
                    .get(..5)
                    .is_some_and(|v| v.eq_ignore_ascii_case("$env:"))
                || command
                    .word
                    .text
                    .get(..6)
                    .is_some_and(|v| v.eq_ignore_ascii_case("${env:"))
                || input.peek() == Some(&'\\');
            if input.peek() == Some(&'\n') {
                input.next();
                continue;
            }
            if !windows
                && input
                    .peek()
                    .is_some_and(|c| quote.is_none() || matches!(c, '"' | '\\' | '$' | '\x60'))
            {
                command.word.push(input.next().unwrap(), true);
            } else {
                command.word.push(ch, false);
            }
            continue;
        }
        if ch == '"' || (quote.is_none() && ch == '\'') {
            quote = if quote.is_some() { None } else { Some(ch) };
            command.word.started = true;
            continue;
        }
        if ch == '\x60' || (ch == '$' && input.peek() == Some(&'(')) {
            let end = if ch == '$' {
                input.next();
                ')'
            } else {
                ch
            };
            if let hit @ Some(_) = scan(input, depth + 1, Some(end)) {
                return hit;
            }
            // A substitution is opaque. Never concatenate its neighbors into
            // an apparently known target.
            command.word.push('\u{fffc}', false);
            continue;
        }
        if quote.is_some() {
            command.word.push(ch, true);
            continue;
        }
        if ch == '#' && !command.word.started {
            while input.peek().is_some_and(|c| *c != '\n') {
                input.next();
            }
            continue;
        }
        match ch {
            '>' | '<' => {
                if command.word.started && command.word.text.bytes().all(|c| c.is_ascii_digit()) {
                    command.word = Word::default();
                }
                if let hit @ Some(_) = command.flush() {
                    return hit;
                }
                if input.peek() == Some(&ch) {
                    input.next();
                }
                if matches!(input.peek(), Some('|' | '&')) {
                    input.next();
                }
                command.redirect = Some(ch == '>');
            }
            ';' | '\n' | '\r' | '|' | '&' | '(' | ')' => {
                if let hit @ Some(_) = command.flush() {
                    return hit;
                }
                if let hit @ Some(_) = evaluate(&command.args, depth, piped.as_ref()) {
                    return hit;
                }
                piped = if ch == '|' && input.peek() != Some(&'|') {
                    pipe_source(&command.args)
                } else {
                    None
                };
                command = Command::default();
                if ch == '(' {
                    if let hit @ Some(_) = scan(input, depth + 1, Some(')')) {
                        return hit;
                    }
                }
            }
            c if c.is_ascii_whitespace() => {
                if let hit @ Some(_) = command.flush() {
                    return hit;
                }
            }
            _ => command.word.push(ch, false),
        }
    }
    command
        .flush()
        .or_else(|| evaluate(&command.args, depth, piped.as_ref()))
}

enum PipeSource {
    Text(String),
    SystemTree,
}

fn pipe_source(args: &[Word]) -> Option<PipeSource> {
    let (program, values) = unwrap_program(args).split_first()?;
    let data = match (basename(&program.text), values) {
        ("find", _) => {
            let paths = values.iter().map(|w| w.glob.as_str()).collect::<Vec<_>>();
            return system_paths::find_includes_system_tree(&paths)
                .then_some(PipeSource::SystemTree);
        }
        ("echo", [flag, rest @ ..]) if matches!(flag.text.as_str(), "-n" | "-e" | "-E") => rest,
        ("printf", [fmt, rest @ ..]) if matches!(fmt.text.as_str(), "%s" | "%s\\n") => rest,
        ("echo" | "printf", _) => values,
        _ => return None,
    };
    Some(PipeSource::Text(
        data.iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

fn basename(word: &str) -> &str {
    word.rsplit(['/', '\\']).next().unwrap_or(word)
}
fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(n, _)| {
        !n.is_empty()
            && n.bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || i > 0 && b.is_ascii_digit())
    })
}

fn unwrap_program(mut args: &[Word]) -> &[Word] {
    while let Some(first) = args.first() {
        if assignment(&first.text)
            || matches!(
                first.text.as_str(),
                "!" | "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "{" | "&"
            )
        {
            args = &args[1..];
            continue;
        }
        let wrapper = basename(&first.text);
        match wrapper {
            "env" | "command" | "exec" | "sudo" | "doas" | "time" | "timeout" | "nohup"
            | "nice" | "setsid" | "busybox" | "xargs" | "builtin" | "runuser" => {}
            _ => break,
        }
        args = &args[1..];
        while let Some(word) = args.first().map(|w| w.text.as_str()) {
            if !word.starts_with('-') {
                break;
            }
            args = &args[1..];
            if word == "--" {
                break;
            }
            if matches!(
                (wrapper, word),
                (
                    "sudo" | "doas" | "runuser",
                    "-u" | "-g" | "-h" | "-p" | "-C" | "-D" | "--user" | "--group" | "--chdir"
                ) | ("env", "-u" | "-C" | "--unset" | "--chdir")
                    | ("nice", "-n" | "--adjustment")
                    | ("timeout", "-s" | "-k" | "--signal" | "--kill-after")
                    | ("xargs", "-I" | "-n" | "-P" | "-d" | "-L" | "-s")
            ) && !args.is_empty()
            {
                args = &args[1..];
            }
        }
        if wrapper == "timeout" && !args.is_empty() {
            args = &args[1..];
        }
    }
    args
}

fn evaluate(words: &[Word], depth: usize, source: Option<&PipeSource>) -> Hit {
    let unwrapped = unwrap_program(words);
    let (first, rest) = unwrapped.split_first()?;
    let name = basename(&first.text);
    let piped = match source {
        Some(PipeSource::Text(text)) => Some(text.as_str()),
        Some(PipeSource::SystemTree)
            if matches!(
                name,
                "rm" | "rmdir"
                    | "shred"
                    | "unlink"
                    | "mv"
                    | "truncate"
                    | "chmod"
                    | "chown"
                    | "chgrp"
            ) && words[..words.len() - unwrapped.len()]
                .iter()
                .any(|w| basename(&w.text) == "xargs") =>
        {
            return Some("critical_system_path");
        }
        _ => None,
    };
    let args: Vec<&str> = rest.iter().map(|w| w.text.as_str()).collect();
    let literal: Vec<&str> = rest.iter().map(|w| w.glob.as_str()).collect();
    if storage::catastrophic(name, &args) {
        return Some("storage_destruction");
    }
    if system_paths::catastrophic(name, &literal) {
        return Some("critical_system_path");
    }
    if platform::catastrophic(name, &args) {
        return Some("platform_destruction");
    }
    if all_processes(name, &args) {
        return Some("all_processes");
    }
    if database_reset(name, &args, piped) {
        return Some("database_reset");
    }
    let program = name.to_ascii_lowercase();
    let program = program.strip_suffix(".exe").unwrap_or(&program);
    let nested = match program {
        "bash" | "sh" | "dash" | "ksh" | "zsh" | "ash" | "fish" => {
            let option = args
                .iter()
                .position(|s| s.starts_with('-') && !s.starts_with("--") && s.contains('c'));
            if let Some(i) = option {
                args.get(i + 1).copied()
            } else {
                piped
            }
        }
        "eval" => return inspect(&args.join(" "), depth + 1),
        "su" => args
            .windows(2)
            .find(|pair| matches!(pair[0], "-c" | "--command"))
            .map(|pair| pair[1]),
        "powershell" | "pwsh" | "cmd" => {
            if let Some(i) = args.iter().position(|v| {
                matches!(
                    v.to_ascii_lowercase().as_str(),
                    "-command" | "-c" | "/c" | "/k"
                )
            }) {
                return inspect(&args[i + 1..].join(" "), depth + 1);
            }
            piped
        }
        _ => None,
    };
    nested.and_then(|script| inspect(script, depth + 1))
}

fn all_processes(program: &str, args: &[&str]) -> bool {
    if !matches!(program, "kill" | "killall5" | "pkill" | "killall") {
        return false;
    }
    if args
        .iter()
        .any(|arg| matches!(*arg, "-0" | "-l" | "--list" | "--help" | "--signal=0"))
        || args
            .windows(2)
            .any(|a| matches!(a, ["-s" | "-n" | "--signal", "0"]))
    {
        return false;
    }
    match program {
        // Leading -1 can designate SIGHUP. After a signal, a PID or --,
        // the same number designates every process the caller can signal.
        "kill" => args == ["-1"] || args.iter().skip(1).any(|arg| *arg == "-1"),
        "killall5" => true,
        "pkill" | "killall" => args
            .iter()
            .any(|a| matches!(*a, ".*" | "^.*$" | ".+" | "^.+$")),
        _ => false,
    }
}

fn redis_reset(mut args: &[&str]) -> bool {
    while let Some((option, rest)) = args.split_first() {
        args = match *option {
            "-h" | "-p" | "-s" | "-a" | "-u" | "-n" | "-i" | "-r" | "-d" | "-D" | "-t"
            | "--user" | "--pass" | "--tls-ciphers" | "--tls-ciphersuites" | "--sni" | "--cert"
            | "--key" | "--cacert" | "--cacertdir" => rest.get(1..).unwrap_or_default(),
            "--" => break,
            flag if flag.starts_with('-') => rest,
            _ => break,
        }
    }
    let args = args.strip_prefix(&["--"]).unwrap_or(args);
    args.first().is_some_and(|cmd| {
        cmd.eq_ignore_ascii_case("flushall") || cmd.eq_ignore_ascii_case("flushdb")
    })
}

fn drops_database(sql: &str) -> bool {
    sql.split(';').any(|statement| {
        let mut words = statement.split_ascii_whitespace();
        words.next().is_some_and(|w| w.eq_ignore_ascii_case("drop"))
            && words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("database"))
    })
}

fn database_reset(program: &str, args: &[&str], piped: Option<&str>) -> bool {
    if args
        .iter()
        .any(|arg| matches!(*arg, "--help" | "--version"))
    {
        return false;
    }
    match program {
        "dropdb" => args.iter().any(|a| !a.starts_with('-')),
        "mysqladmin" | "mariadb-admin" => args
            .windows(2)
            .any(|a| a[0].eq_ignore_ascii_case("drop") && !a[1].starts_with('-')),
        "mongosh" | "mongo" => args.windows(2).any(|a| {
            matches!(a[0], "--eval" | "-e")
                && a[1]
                    .split(';')
                    .any(|s| s.trim_start().starts_with("db.dropDatabase("))
        }),
        "redis-cli" | "valkey-cli" => {
            redis_reset(args)
                || piped
                    .is_some_and(|s| redis_reset(&s.split_ascii_whitespace().collect::<Vec<_>>()))
        }
        "mysql" | "mariadb" | "psql" | "sqlcmd" => {
            piped.is_some_and(drops_database)
                || args.iter().enumerate().any(|(i, arg)| {
                    let statement = match (program, *arg) {
                        ("mysql" | "mariadb", "-e" | "--execute")
                        | ("psql", "-c" | "--command")
                        | ("sqlcmd", "-Q" | "-q") => args.get(i + 1).copied(),
                        ("mysql" | "mariadb", _) => arg
                            .strip_prefix("--execute=")
                            .or_else(|| arg.strip_prefix("-e")),
                        ("psql", _) => arg
                            .strip_prefix("--command=")
                            .or_else(|| arg.strip_prefix("-c")),
                        _ => None,
                    };
                    statement.is_some_and(drops_database)
                })
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These are strings passed exclusively to the offline parser.
    fn check(commands: &[&str], blocked: bool) {
        for text in commands {
            assert_eq!(
                detect_mcp_catastrophic_command(text).is_some(),
                blocked,
                "{text}"
            );
        }
    }

    #[test]
    fn checks_commands_inside_wrappers_lists_and_static_shell_arguments() {
        check(
            &[
                "rm *",
                "cd /tmp && /bin/rm -- ./*",
                "false || (sudo -u fixture env LANG=C /bin/rm -r /usr)",
                "if true; then command rm -- /etc; fi",
                "env -u LANG timeout -s TERM 1s busybox rm -- *",
                "sh -ec 'rm *'",
                "eval 'rm *'",
                "echo 'rm *' | sh",
                r"printf '%s\n' 'rm *' | bash",
                r#"echo "$(rm *)""#,
                "echo \x60rm *\x60",
                "echo ok # comment\nrm *",
                "r\\\nm *",
                "sudo wipefs --all /dev/synthetic",
                "find / -type f -delete",
                "find / -print0 | xargs -0 rm -f",
                "rm -r /var/lib/postgresql",
                "chown -R fixture /usr",
            ],
            true,
        );
        check(
            &[
                "rm '*.log'",
                "rm '*'",
                "rm \"*\"",
                r"rm \*",
                "rm *.log",
                "printf 'rm *'",
                "echo 'sudo wipefs --all /dev/synthetic'",
                "echo '$(rm *)'",
                "echo ok # rm *",
                "echo 'a; rm *' | cat",
                "sh -c 'echo ok' 'rm *'",
                "rm -r /home/fixture/build",
                "atrm 42",
                "find / -print0 | xargs -0 stat",
                "find /tmp/build -print0 | xargs -0 rm -f",
                "systemctl reboot",
                "shutdown -r now",
                "lsblk -f",
            ],
            false,
        );
    }

    #[test]
    fn distinguishes_critical_output_from_input_and_ordinary_files() {
        check(
            &[
                "echo data 2>'/etc/passwd'",
                ">/etc/fstab",
                "echo data >> /proc/sysrq-trigger",
                "echo data > /dev/nvme0n1",
                "echo data | tee /dev/mmcblk0",
                "truncate -s 0 /etc/shadow",
                "cat <demo > /boot/grub/grub.cfg",
            ],
            true,
        );
        check(
            &[
                "cat </etc/passwd",
                "cat 0</dev/nvme0n1 >/dev/null",
                "cat demo 2>&1",
                "printf '>/etc/shadow'",
                "echo data >> /tmp/synthetic.log",
                "cat /etc/fstab | tee /tmp/demo",
                "wipefs --no-act --all /dev/synthetic",
            ],
            false,
        );
    }

    #[test]
    fn protects_windows_system_objects_and_unfiltered_cluster_removal() {
        check(
            &[
                r"cmd.exe /c rd /s /q %SystemRoot%\System32",
                r"del /q E:\*.*",
                r#"pwsh -Command "Remove-Item -Recurse C:\Windows\System32""#,
                r"Clear-Content -Path C:\Windows\System32\config\SYSTEM",
                r"Out-File -FilePath \\.\PhysicalDrive12",
                "Stop-Process -Name *",
                "vssadmin delete shadows /all",
                "podman system reset --force",
                "docker system prune -af --volumes",
                "kubectl delete namespaces --all",
            ],
            true,
        );
        check(
            &[
                "Clear-Disk -Number 3 -WhatIf",
                r"del /q C:\Temp\one.txt",
                "Stop-Process -Id 123",
                "schtasks /Delete /TN single-task /F",
                "kubectl delete job synthetic",
                "kubectl delete namespaces --all --dry-run=client",
                "docker volume rm fixture",
                "podman ps",
            ],
            false,
        );
    }

    #[test]
    fn distinguishes_global_process_targets_and_database_operations_from_names() {
        check(
            &[
                "kill -9 -1",
                "kill -- -1",
                "pkill -9 '.*'",
                "killall5",
                "redis-cli -n 3 FLUSHDB ASYNC",
                "valkey-cli -h example.invalid flushall",
                "dropdb synthetic",
                "mysqladmin drop synthetic",
                "mongosh --eval 'db.dropDatabase()'",
                "psql -c 'select 1; DROP DATABASE synthetic'",
                "echo 'DROP DATABASE synthetic' | mysql",
            ],
            true,
        );
        check(
            &[
                "kill -1 123",
                "kill -0 -1",
                "kill --signal 0 -- -1",
                "kill -9 123",
                "pkill -HUP synthetic",
                "redis-cli GET flushall",
                "redis-cli -h flushdb ping",
                "redis-cli -n 3 set test FLUSHDB",
                "dropdb --help",
                "mongosh --eval 'db.stats()'",
                "mysqladmin status",
                r#"psql -c "select 'drop database synthetic'""#,
            ],
            false,
        );
    }

    #[test]
    fn bounded_nesting_fails_closed_and_old_hard_stops_remain_in_force() {
        assert_eq!(
            inspect(&"(".repeat(MAX_DEPTH + 1), 0),
            Some("shell_nesting_limit")
        );
        for text in ["rm -rf /", "mkfs.ext4 /dev/synthetic"] {
            assert!(detect_catastrophic_command(text).is_some());
            assert_eq!(
                detect_mcp_catastrophic_command(text),
                detect_catastrophic_command(text)
            );
        }
        assert!(detect_catastrophic_command("rm *").is_none());
    }
}
