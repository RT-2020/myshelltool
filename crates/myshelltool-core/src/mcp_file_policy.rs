//! Shared read-only remote path classification for both MCP frontends.

/// 规范化远程 Unix 风格路径，折叠 `.`、`..` 和冗余斜杠，杜绝路径穿越绕过。
pub fn normalize_remote_path(raw: &str) -> String {
    let raw = raw.trim().replace('\\', "/");
    let is_absolute = raw.starts_with('/');

    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            // 遇到 .. 弹出上一级目录，如已到顶则留在顶层
            parts.pop();
        } else {
            parts.push(seg);
        }
    }

    if is_absolute {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// 判定指定的远程路径是否属于高危敏感凭据/密钥/系统文件。
///
/// 命中此清单的文件：
/// - 读操作：即使在 Minimal 档也必须弹窗审批（D2 硬红线）；
/// - 内容本体绝对不录入执行日志（D4 硬红线）。
pub fn is_sensitive_remote_path(raw_path: &str) -> bool {
    let normalized = normalize_remote_path(raw_path);
    // 段匹配补前导分隔符：`sftp_list(path=".")` 返回的条目 path 形如
    // `./.ssh/id_rsa`（russh-sftp 原样拼接请求路径），归一后成 `.ssh/id_rsa`
    // ——相对形态没有前导 `/`，下面所有按 `/.ssh/`、`/etc/...` 的匹配全部落空，
    // 私钥会被当成普通文件**免审批**读出（D2 红线）。统一补一个前导 `/` 作为
    // 段边界哨兵：绝对路径本就是 `/` 开头（幂等），相对路径变成 `/x/y` 形态，
    // 段匹配语义不变（`/.ssh/` 仍要求 `.ssh` 是完整一段）。
    let lower = if normalized.starts_with('/') {
        normalized.to_ascii_lowercase()
    } else {
        format!("/{}", normalized.to_ascii_lowercase())
    };

    // 1. Linux/Unix 核心认证与敏感文件
    let exact_sensitive = [
        "/etc/shadow",
        "/etc/gshadow",
        "/etc/master.passwd",
        "/etc/sudoers",
    ];
    if exact_sensitive.iter().any(|&p| lower == p) {
        return true;
    }

    // 2. /etc/ssh 宿主私钥文件（排除 .pub 公钥）
    if lower.starts_with("/etc/ssh/") && !lower.ends_with(".pub") {
        if lower.contains("key") {
            return true;
        }
    }

    // 3. 用户主目录下的 .ssh 私钥文件
    if lower.contains("/.ssh/") {
        let filename = lower.split('/').last().unwrap_or("");
        // 排除已知的安全公钥或普通非密钥文件
        if !filename.ends_with(".pub")
            && !filename.ends_with("known_hosts")
            && !filename.ends_with("authorized_keys")
            && !filename.ends_with("config")
        {
            if filename.starts_with("id_")
                || filename.ends_with(".pem")
                || filename.ends_with(".key")
                || filename.ends_with(".pkcs12")
                || filename.ends_with(".p12")
            {
                return true;
            }
        }
    }

    // 4. 常见通用密钥与凭据文件后缀
    let sensitive_extensions = [
        ".pem", ".key", ".pkcs12", ".p12", ".pfx", ".kdbx",
    ];
    if sensitive_extensions.iter().any(|&ext| lower.ends_with(ext)) {
        return true;
    }

    // 5. 应用环境凭据文件（.env、数据库密码等）
    let filename = lower.split('/').last().unwrap_or("");
    let sensitive_filenames = [
        ".env",
        ".env.local",
        ".env.production",
        ".env.staging",
        ".env.secret",
        "wp-config.php",
    ];
    if sensitive_filenames.contains(&filename) {
        return true;
    }

    false
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_policy_covers_old_sensitive_credentials_and_normalized_paths() {
        for value in ["/etc/shadow", "home/user/../../etc/shadow", "./.ssh/id_rsa", "a\\..\\.env", "/x/key.p12", "/wp-config.php"] {
            assert!(is_sensitive_remote_path(value));
        }
        for value in ["/etc/hosts", "/home/user/.ssh/known_hosts", ".ssh/id_rsa.pub", "/ordinary/readme.txt"] {
            assert!(!is_sensitive_remote_path(value));
        }
        assert_eq!(normalize_remote_path("/a///b/../../c"), "/c");
    }
}
