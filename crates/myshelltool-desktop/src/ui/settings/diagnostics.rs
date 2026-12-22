/// Keep diagnostics independent of Workbench state, filesystem and logs. Paths,
/// account names, SSH details and application data cannot enter this report.
pub(super) fn report(isolated: bool) -> String {
    let features = [
        ("资源监控", true),
        ("MCP", cfg!(feature = "mcp")),
        ("同步", cfg!(feature = "sync")),
        ("更新", cfg!(feature = "update")),
        ("网关", cfg!(feature = "gateway")),
    ]
    .into_iter()
    .filter_map(|(label, built)| built.then_some(label))
    .collect::<Vec<_>>()
    .join("、");
    myshelltool_core::redact::redact_output(&format!(
        "myshelltool 原生客户端 v{}\n平台 {} / {}\n构建 {}\n工作模式 {}\n已编译功能 {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        if cfg!(debug_assertions) {
            "调试"
        } else {
            "发布"
        },
        if isolated {
            "隔离测试"
        } else {
            "常用配置"
        },
        features,
    ))
}

#[cfg(test)]
mod tests {
    use super::report;

    #[test]
    fn only_non_identifying_build_information_is_in_the_report() {
        let ordinary = report(false);
        let isolated = report(true);
        assert_eq!(ordinary.replace("常用配置", "隔离测试"), isolated);
        assert_eq!(isolated.lines().count(), 5);
        assert!(isolated.starts_with("myshelltool 原生客户端 v"));
        assert!(!isolated.contains(['@', ':', '\\']));
        assert!(!isolated.contains("日志"));
    }
}
