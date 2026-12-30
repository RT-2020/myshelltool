[CmdletBinding()]
param(
    [string] $Toolchain,
    [int] $Jobs = 2,
    [switch] $Offline,
    [switch] $KeepHarness
)

$ErrorActionPreference = 'Stop'
$desktop = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$repository = (Resolve-Path -LiteralPath (Join-Path $desktop '../..')).Path
$toolchainArg = @(if ($Toolchain) { "+$Toolchain" })
$version = & rustc @toolchainArg -vV
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$hostTriple = ($version | Select-String -Pattern '^host: (.+)$').Matches[0].Groups[1].Value
$metadata = & cargo @toolchainArg metadata --locked --offline --manifest-path (Join-Path $desktop 'Cargo.toml') --format-version 1 --filter-platform $hostTriple
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$metadata = $metadata | ConvertFrom-Json
$gpui = @($metadata.packages | Where-Object { $_.name -eq 'gpui' -and $_.version -eq '0.3.0' })
if ($gpui.Count -ne 1) { throw '未找到当前锁文件中的 GPUI 0.3.0。' }

$target = [IO.Path]::GetFullPath($metadata.target_directory)
$scratchName = "headless-workbench-$([Guid]::NewGuid().ToString('N'))"
$scratch = Join-Path $target $scratchName
$harness = Join-Path $scratch 'crates/harness'
$library = Join-Path $scratch 'gpui'
$assets = Join-Path $harness 'assets'
$shaderDirectory = if ($env:GPUI_SHADERS_DIR) { $env:GPUI_SHADERS_DIR } else { Join-Path $target 'gpui-shaders-0.3.0/debug' }
if (-not (Test-Path -LiteralPath (Join-Path $shaderDirectory 'quad_vs.cso') -PathType Leaf)) {
    throw '请先运行原生开发构建以生成 debug shader，或设置 GPUI_SHADERS_DIR。'
}

function Convert-ToManifestPath([string] $Path) {
    return (ConvertTo-Json -Compress -InputObject ($Path.Replace('\', '/')))
}

$original = @{}
foreach ($name in @('CARGO_TARGET_DIR', 'GPUI_SHADERS_DIR', 'PATH', 'OPENSSL_DIR', 'OPENSSL_STATIC')) {
    $original[$name] = [Environment]::GetEnvironmentVariable($name)
}
try {
    New-Item -ItemType Directory -Path $harness,$assets -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $desktop 'src') -Destination (Join-Path $harness 'src') -Recurse
    Copy-Item -LiteralPath (Join-Path $desktop 'Cargo.lock') -Destination $harness
    Copy-Item -LiteralPath (Join-Path $desktop 'assets/32x32.png') -Destination $assets
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'workbench_smoke.rs') -Destination (Join-Path $harness 'src/ui/headless.rs')
    foreach ($module in @('editor_workbench', 'settings_workbench', 'cross_window_workbench', 'reconnect_workbench', 'layout_workbench', 'resource_monitor_workbench', 'terminal_links_workbench')) {
        $source = Join-Path $PSScriptRoot "$module.rs"
        if ($module -in 'resource_monitor_workbench','terminal_links_workbench' -and -not (Test-Path -LiteralPath $source -PathType Leaf)) { continue }
        Copy-Item -LiteralPath $source -Destination (Join-Path $harness "src/ui/$module.rs")
        Add-Content -LiteralPath (Join-Path $harness 'src/ui/headless.rs') -Encoding utf8 `
            -Value @('', ('#[path = "{0}.rs"]' -f $module), "mod $module;")
    }
    $mcpTests=Join-Path $PSScriptRoot 'mcp_workbench.rs'
    if (Test-Path -LiteralPath $mcpTests -PathType Leaf) {
        Copy-Item -LiteralPath $mcpTests -Destination (Join-Path $harness 'src/ui/mcp_workbench.rs')
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'mcp_jobs.rs') -Destination (Join-Path $harness 'src/ui/mcp_jobs.rs')
        Add-Content -LiteralPath (Join-Path $harness 'src/ui/headless.rs') -Encoding utf8 `
            -Value @('', '#[cfg(feature = "mcp")]', '#[path = "mcp_workbench.rs"]', 'mod mcp_workbench;')
    }
    $gatewayTests=Join-Path $PSScriptRoot 'gateway_workbench.rs'
    if (Test-Path -LiteralPath $gatewayTests -PathType Leaf) {
        Copy-Item -LiteralPath $gatewayTests -Destination (Join-Path $harness 'src/ui/gateway_workbench.rs')
        Add-Content -LiteralPath (Join-Path $harness 'src/ui/headless.rs') -Encoding utf8 `
            -Value @('', '#[cfg(all(feature = "gateway", windows))]', '#[path = "gateway_workbench.rs"]', 'mod gateway_workbench;')
    }
    Add-Content -LiteralPath (Join-Path $harness 'src/ui.rs') -Encoding utf8 -Value @('', '#[cfg(test)]', 'mod headless;')

    # GPUI's property-test defaults resolve a borsh requirement unavailable in the registry.
    # The harness runs regular tests. Keep the required APIs without those optional features.
    Copy-Item -LiteralPath (Split-Path -Parent $gpui[0].manifest_path) -Destination $library -Recurse
    $libraryManifest = Join-Path $library 'Cargo.toml'
    $content = Get-Content -LiteralPath $libraryManifest -Raw -Encoding utf8
    $match = '(?m)\[dependencies\.proptest\]\s*version = "1\.12\.0"\s*features = \["attr-macro"\]'
    if ([regex]::Matches($content, $match).Count -ne 1) { throw 'GPUI 的测试依赖清单与当前测试脚本预期不符。' }
    $replacement = @('[dependencies.proptest]', 'version = "1.12.0"', 'default-features = false', 'features = ["std", "attr-macro"]') -join "`n"
    $content -replace $match, $replacement | Set-Content -LiteralPath $libraryManifest -Encoding utf8
    # Expose actual observed test-frame bounds for clicking by native accessibility label.
    Get-Content -LiteralPath (Join-Path $PSScriptRoot 'observe_button.rs') -Encoding utf8 |
        Add-Content -LiteralPath (Join-Path $library 'src/window/a11y/debug.rs') -Encoding utf8

    $manifest = Join-Path $harness 'Cargo.toml'
    $template = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'Cargo.toml.in') -Raw -Encoding utf8
    $template.Replace('{{DESKTOP}}', (Convert-ToManifestPath $desktop)).
        Replace('{{CORE}}', (Convert-ToManifestPath (Join-Path $repository 'crates/myshelltool-core'))).
        Replace('{{VENDORED_SFTP}}', (Convert-ToManifestPath (Join-Path $repository 'third-party/russh-sftp'))) |
        Set-Content -LiteralPath $manifest -Encoding utf8

    $env:CARGO_TARGET_DIR = $target
    $env:GPUI_SHADERS_DIR = $shaderDirectory
    if ($hostTriple -eq 'x86_64-pc-windows-gnu') {
        $gcc = Get-Command x86_64-w64-mingw32-gcc.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
        $bin = Split-Path -Parent $gcc.Source
        $env:PATH = "$bin;$($original['PATH'])"
        $mingw = Split-Path -Parent $bin
        if (-not $env:OPENSSL_DIR -and (Test-Path -LiteralPath (Join-Path $mingw 'include/openssl/ssl.h'))) {
            $env:OPENSSL_DIR = $mingw
        }
        if (-not $env:OPENSSL_STATIC -and $env:OPENSSL_DIR -and
            (Test-Path -LiteralPath (Join-Path $env:OPENSSL_DIR 'lib/libssl.a')) -and
            (Test-Path -LiteralPath (Join-Path $env:OPENSSL_DIR 'lib/libcrypto.a'))) {
            $env:OPENSSL_STATIC = '1'
        }
    }
    $offlineArg = @(if ($Offline) { '--offline' })
    & cargo @toolchainArg test @offlineArg --manifest-path $manifest --bin headless-workbench --jobs $Jobs -- ui::headless --test-threads=1
    exit $LASTEXITCODE
} finally {
    foreach ($name in $original.Keys) { [Environment]::SetEnvironmentVariable($name, $original[$name]) }
    if ($KeepHarness) {
        Write-Output "已保留测试目录 $scratch"
    } elseif (Test-Path -LiteralPath $scratch) {
        $resolved = (Resolve-Path -LiteralPath $scratch).Path
        $resolvedTarget = (Resolve-Path -LiteralPath $target).Path
        if ((Split-Path -Parent $resolved) -ne $resolvedTarget -or (Split-Path -Leaf $resolved) -ne $scratchName) {
            throw '测试目录解析结果不在预期的构建目录中，已保留目录。'
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
