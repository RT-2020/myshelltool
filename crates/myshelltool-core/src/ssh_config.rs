//! OpenSSH client config（~/.ssh/config）解析（v0.20，SSH P0-1）。
//!
//! ## 目标
//!
//! 替换 FinalShell 的第一公里：目标用户手里已有几十台上百台机器的
//! `~/.ssh/config`，逐台手录直接劝退。本模块把 config 解析成**导入候选**
//! （不直接写库——预览/勾选/冲突检测由调用方做）。
//!
//! ## 支持面（保守子集，其余行安全忽略）
//!
//! - Host 支持精确别名、星号、单字符通配和否定模式。全局默认参数也参与首值匹配。
//! - `HostName` / `Port` / `User` / `IdentityFile`（首个生效）/ `ProxyJump`。
//! - **first-match-wins**：OpenSSH 对每个参数取**第一个**匹配块的值——不是
//!   后者覆盖前者。实现按此语义：解析期逐块记录，导出期对每个候选别名按
//!   块序找首个匹配。
//! - 注释（#）与空行忽略；键大小写不敏感；等号形式 `Host=web1` 同样支持。
//!
//! ## 不做（诚实边界）
//!
//! - `Include` 指令不递归（v1 观察：个人 config 极少用；要支持时在命令层
//!   展开后再喂本解析器，保持本模块纯函数）。
//! - `Match` 块忽略（语义复杂且与导入场景无关）。
//! - `~` 展开不在本模块做（identity_file 原样返回，由使用方决定如何落地——
//!   现有连接链路本就支持 `~/.ssh/id_ed25519` 形态）。

use serde::Serialize;

/// 一个 Host 别名的解析结果（导入候选的原始形态，未与资产库比对）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SshConfigHost {
    /// Host 行上的别名（如 `web1`；无 HostName 时它就是主机名）。
    pub alias: String,
    /// 实际主机名（无 HostName 行时 = alias）。
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    /// 首个 IdentityFile（原样，含 ~ 前缀）。
    pub identity_file: Option<String>,
    /// ProxyJump 目标原样（"host" / "user@host" / "host:port" 等形态）。
    pub proxy_jump: Option<String>,
}

/// 解析失败分类：整体可继续解析的部分错误不算失败（逐块容错），只有
/// 「一个 Host 块都解析不出来」才对上层报 Err。
#[derive(Debug)]
pub struct SshConfigParseError(pub String);

#[derive(Default)]
struct HostBlock {
    patterns: Vec<String>,
    host_name: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
}

/// 解析 config 文本为候选清单（按 Host 行出现序）。
///
/// 逐块容错：某块的 Port 非法等局部问题只丢该字段的值，不废整个文件
/// （真实世界的 config 常混着历史遗留块）。
pub fn parse_ssh_config(text: &str) -> Result<Vec<SshConfigHost>, SshConfigParseError> {
    let mut blocks: Vec<HostBlock> = Vec::new();
    let mut current = Some(HostBlock {
        patterns: vec!["*".into()],
        ..Default::default()
    });
    let mut saw_host = false;
    for (i, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = raw.trim_start();
        let key_end = line
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(line.len());
        let key_lower = line[..key_end].to_ascii_lowercase();
        if key_lower == "match" {
            if let Some(block) = current.take() {
                blocks.push(block);
            }
            continue;
        }
        if !matches!(
            key_lower.as_str(),
            "host" | "hostname" | "port" | "user" | "identityfile" | "proxyjump"
        ) {
            continue;
        }
        let rest = line[key_end..].trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
        let values = split_config_words(rest)
            .ok_or_else(|| SshConfigParseError(format!("第 {} 行引号未闭合", i + 1)))?;
        if values.is_empty() {
            continue;
        }
        let value = values.join(" ");
        match key_lower.as_str() {
            "host" => {
                saw_host = true;
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
                let patterns = values;
                if !patterns.is_empty() {
                    current = Some(HostBlock {
                        patterns,
                        host_name: None,
                        port: None,
                        username: None,
                        identity_file: None,
                        proxy_jump: None,
                    });
                }
            }
            "hostname" => {
                if let Some(b) = current.as_mut() {
                    if b.host_name.is_none() {
                        b.host_name = Some(value.to_string());
                    }
                }
            }
            "port" => {
                if let Some(b) = current.as_mut() {
                    if b.port.is_none() {
                        match value.parse::<u16>() {
                            Ok(p) => b.port = Some(p),
                            Err(_) => { /* 局部容错：非法端口丢字段不废文件 */ }
                        }
                    }
                }
            }
            "user" => {
                if let Some(b) = current.as_mut() {
                    if b.username.is_none() {
                        b.username = Some(value.to_string());
                    }
                }
            }
            "identityfile" => {
                if let Some(b) = current.as_mut() {
                    if b.identity_file.is_none() {
                        b.identity_file = Some(value.to_string());
                    }
                }
            }
            "proxyjump" => {
                if let Some(b) = current.as_mut() {
                    if b.proxy_jump.is_none() {
                        b.proxy_jump = Some(value.to_string());
                    }
                }
            }
            // 其余指令（Compression/KEX/...）与导入无关，安全忽略
            _ => {}
        }
    }
    if let Some(block) = current.take() {
        blocks.push(block);
    }

    if !saw_host {
        return Err(SshConfigParseError(
            "未找到任何 Host 块（文件为空或只有注释/无关指令）".to_string(),
        ));
    }

    // 导出：每个**可导入**别名一个候选。通配模式（*）不产出候选——
    // 它们是参数组不是机器；但参与 first-match 参数解析。
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for block in &blocks {
        for alias in &block.patterns {
            if alias.contains('*') || alias.contains('?') || alias.starts_with('!') {
                continue;
            }
            if !seen.insert(alias.to_ascii_lowercase()) {
                continue;
            }
            // first-match-wins：按块序找每个参数的首个匹配块（跨块继承，
            // 如 Host * 的 User / db-* 的 Port 供后面的精确别名取用）
            let host = first_match_string(&blocks, alias, |b| b.host_name.clone())
                .unwrap_or_else(|| alias.clone());
            let port = first_match_port(&blocks, alias);
            let username = first_match_string(&blocks, alias, |b| b.username.clone());
            let identity_file = first_match_string(&blocks, alias, |b| b.identity_file.clone());
            let proxy_jump = first_match_string(&blocks, alias, |b| b.proxy_jump.clone());
            out.push(SshConfigHost {
                alias: alias.clone(),
                host,
                port,
                username,
                identity_file,
                proxy_jump,
            });
        }
    }
    Ok(out)
}

fn first_match_string(
    blocks: &[HostBlock],
    alias: &str,
    pick: fn(&HostBlock) -> Option<String>,
) -> Option<String> {
    for b in blocks {
        if matches_block(b, alias) {
            if let Some(v) = pick(b) {
                return Some(v);
            }
        }
    }
    None
}

fn first_match_port(blocks: &[HostBlock], alias: &str) -> u16 {
    for b in blocks {
        if matches_block(b, alias) {
            if let Some(p) = b.port {
                return p;
            }
        }
    }
    22
}

/// 只解释配置词法，不执行命令，不展开环境变量。保留 Windows 路径分隔符。
fn split_config_words(line: &str) -> Option<Vec<String>> {
    let mut chars = line.chars().peekable();
    let mut quote = None;
    let mut parts = Vec::new();
    let mut token = String::new();
    while let Some(c) = chars.next() {
        match c {
            '#' if quote.is_none() => break,
            '"' | '\'' if quote.is_none() => quote = Some(c),
            c if quote == Some(c) => quote = None,
            '\\' if chars
                .peek()
                .is_some_and(|c| matches!(c, '"' | '\'' | ' ' | '#')) =>
            {
                token.push(chars.next()?)
            }
            c if c.is_whitespace() && quote.is_none() => {
                if !token.is_empty() {
                    parts.push(std::mem::take(&mut token));
                }
            }
            _ => token.push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    if !token.is_empty() {
        parts.push(token);
    }
    Some(parts)
}

fn matches_block(block: &HostBlock, alias: &str) -> bool {
    let mut matched = false;
    for rule in &block.patterns {
        let negative = rule.starts_with('!');
        let pattern = rule.strip_prefix('!').unwrap_or(rule);
        if pattern_matches(pattern, alias) {
            if negative {
                return false;
            }
            matched = true;
        }
    }
    matched
}

// 两个游标加一个最近星号的回退点，避免为每一对模式、主机名重新编译正则。
fn pattern_matches(pattern: &str, alias: &str) -> bool {
    let p = pattern.as_bytes();
    let s = alias.as_bytes();
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < s.len() {
        if p.get(i) == Some(&b'*') {
            i += 1;
            star = Some(i);
            retry = j;
        } else if i < p.len() && (p[i] == b'?' || p[i].eq_ignore_ascii_case(&s[j])) {
            i += 1;
            j += 1;
        } else if let Some(pos) = star {
            retry += 1;
            j = retry;
            i = pos;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_paths_defaults_negation_and_match_boundary() {
        let text="\u{feff}User global\nHost a?*.local !a2.local\nPort 2200\nHost a1.local a2.local\nIdentityFile \"C:\\keys\\a #1=old\" # note\nMatch all\nProxyJump ignored\nHost A1.LOCAL\n";
        let result = parse_ssh_config(text).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].username.as_deref(), Some("global"));
        assert_eq!(result[0].port, 2200);
        assert_eq!(result[1].port, 22);
        assert_eq!(
            result[1].identity_file.as_deref(),
            Some("C:\\keys\\a #1=old")
        );
        assert!(result[1].proxy_jump.is_none());
        assert!(parse_ssh_config("Host x\nIdentityFile \"bad").is_err());
    }

    #[test]
    fn parses_typical_config() {
        let cfg = r#"
# 全局默认（无 Host 块的裸指令被忽略）
Host web1
  HostName 10.0.0.11
  User deploy
  Port 2222
  IdentityFile ~/.ssh/id_ed25519

Host db-*
  User admin

Host db-1
  HostName 10.0.1.5
  Port 22
  ProxyJump web1

Host web2  web3
  HostName 10.0.0.12
"#;
        let hosts = parse_ssh_config(cfg).unwrap();
        // web1 / db-1 / web2 / web3 四个别名（db-* 通配不出候选）
        let names: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, vec!["web1", "db-1", "web2", "web3"]);

        let web1 = &hosts[0];
        assert_eq!(web1.host, "10.0.0.11");
        assert_eq!(web1.port, 2222);
        assert_eq!(web1.username.as_deref(), Some("deploy"));
        assert_eq!(web1.identity_file.as_deref(), Some("~/.ssh/id_ed25519"));

        // db-1：User 继承 db-* 块（first-match-wins），HostName/Port/ProxyJump 自有块
        let db1 = &hosts[1];
        assert_eq!(db1.username.as_deref(), Some("admin"));
        assert_eq!(db1.host, "10.0.1.5");
        assert_eq!(db1.proxy_jump.as_deref(), Some("web1"));

        // 无 User/Port 的块：port 默认 22，username None
        let web2 = &hosts[2];
        assert_eq!(web2.port, 22);
        assert_eq!(web2.username, None);
        assert_eq!(web2.host, "10.0.0.12");
    }

    #[test]
    fn alias_without_hostname_uses_alias_as_host() {
        let cfg = "Host vps9\n  User root\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        assert_eq!(hosts[0].host, "vps9");
        assert_eq!(hosts[0].username.as_deref(), Some("root"));
    }

    #[test]
    fn first_match_wins_not_last() {
        // OpenSSH 语义：同参数取首个匹配块的值
        let cfg = "Host *\n  Port 10022\n\nHost box\n  Port 22\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        assert_eq!(hosts[0].port, 10022, "首个匹配块（Host *）的 Port 应胜出");
    }

    #[test]
    fn wildcard_patterns_do_not_become_candidates_but_supply_params() {
        let cfg =
            "Host *.internal\n  User ops\n  Port 2200\n\nHost api.internal\n  HostName 10.9.9.9\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        assert_eq!(hosts.len(), 1, "通配模式本身不出候选");
        assert_eq!(hosts[0].alias, "api.internal");
        // 从 *.internal 块继承参数（尾部 * 匹配）
        assert_eq!(hosts[0].username.as_deref(), Some("ops"));
        assert_eq!(hosts[0].port, 2200);
    }

    #[test]
    fn equals_form_and_comments_and_case_insensitive_keys() {
        let cfg = "Host=eq1\nhostname=1.2.3.4  # 行内注释\nPORT=2222\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        assert_eq!(hosts[0].alias, "eq1");
        assert_eq!(hosts[0].host, "1.2.3.4");
        assert_eq!(hosts[0].port, 2222);
    }

    #[test]
    fn invalid_port_is_dropped_not_fatal() {
        let cfg = "Host a\nHostName 1.1.1.1\nPort abc\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        assert_eq!(hosts[0].port, 22, "非法端口回落默认，不废整个解析");
    }

    #[test]
    fn empty_or_comment_only_file_is_error() {
        assert!(parse_ssh_config("# 只有注释\n\n").is_err());
        assert!(parse_ssh_config("").is_err());
    }

    #[test]
    fn exclusion_pattern_is_not_a_match_source() {
        // !excluded 不作为参数来源（保守处理）
        let cfg = "Host *\n  Port 10022\n\nHost !secret\n  Port 9999\n\nHost app\n";
        let hosts = parse_ssh_config(cfg).unwrap();
        // !secret 不产出候选，也不给 app 提供 Port 9999
        assert_eq!(hosts[0].alias, "app");
        assert_eq!(hosts[0].port, 10022);
    }
}
