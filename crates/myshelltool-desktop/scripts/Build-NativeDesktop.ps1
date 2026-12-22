[CmdletBinding()]
param(
    [string] $FxcPath = $env:GPUI_FXC_PATH,
    [string] $Toolchain,
    [ValidateSet('build', 'test', 'check')]
    [string] $Action = 'build',
    [ValidateSet('sync', 'mcp', 'gateway', 'update')]
    [string[]] $Features = @(),
    [int] $Jobs = 3,
    [switch] $Offline,
    [switch] $Release
)

$ErrorActionPreference = 'Stop'
$manifest = Join-Path $PSScriptRoot '../Cargo.toml'

if (-not $FxcPath) {
    $fxc = Get-Command fxc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($fxc) {
        $FxcPath = $fxc.Source
    } else {
        $sdk = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue
        if ($sdk.KitsRoot10) {
            $FxcPath = Get-ChildItem -Path (Join-Path $sdk.KitsRoot10 'bin/*/x64/fxc.exe') -File -ErrorAction SilentlyContinue |
                Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
                Select-Object -First 1 -ExpandProperty FullName
        }
    }
}
if (-not $FxcPath -or -not (Test-Path -LiteralPath $FxcPath -PathType Leaf)) {
    throw '请用 -FxcPath 指定 Windows SDK 的 fxc.exe，或将 fxc.exe 加入当前进程的 PATH。'
}
$FxcPath = (Resolve-Path -LiteralPath $FxcPath).Path

$toolchainArg = @(if ($Toolchain) { "+$Toolchain" })
$rustVersionInfo = & rustc @toolchainArg -vV
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$hostTarget = ($rustVersionInfo | Select-String -Pattern '^host: (.+)$').Matches.Groups[1].Value
$rustVersion = ($rustVersionInfo | Select-String -Pattern '^release: (\d+\.\d+\.\d+)').Matches.Groups[1].Value
if ([version]$rustVersion -lt [version]'1.100.0') { throw 'GPUI 0.3.0 构建需要 Rust 1.100 或更新版本。' }
$featureArgs = @()
if ($Features.Count) { $featureArgs = @('--features', ($Features -join ',')) }
$networkArgs = @(if ($Offline) { '--offline' })
$metadataJson = & cargo @toolchainArg metadata --locked @networkArgs --format-version 1 --filter-platform $hostTarget --manifest-path $manifest @featureArgs
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$metadata = $metadataJson | ConvertFrom-Json
$renderer = $metadata.packages | Where-Object { $_.name -eq 'gpui_renderer_d3d11' -and $_.version -eq '0.3.0' }
if (-not $renderer) { throw '未找到锁文件中的 gpui_renderer_d3d11 0.3.0。' }

# GPUI 0.3.0 的 build.rs 使用 fxc 不接受的 vertex_4_1 / fragment_4_1。
# 通过上游支持的 GPUI_SHADERS_DIR 提供相同源码编译后的 shader。
$shaderSource = Join-Path (Split-Path -Parent $renderer.manifest_path) 'src/shaders.hlsl'
$profile = if ($Release) { 'release' } else { 'debug' }
$shaderDirectory = Join-Path $metadata.target_directory "gpui-shaders-0.3.0/$profile"
New-Item -ItemType Directory -Force -Path $shaderDirectory | Out-Null
$optimization = @(if ($Release) { '/O3' } else { '/Od', '/Zi' })
foreach ($shader in @('quad', 'opaque_quad', 'shadow', 'path_tile', 'underline', 'monochrome_sprite', 'subpixel_sprite', 'polychrome_sprite')) {
    foreach ($stage in @(@('vertex', 'vs'), @('fragment', 'ps'))) {
        $entryPoint = "${shader}_$($stage[0])"
        $fileSuffix = $stage[1]
        $output = Join-Path $shaderDirectory "${shader}_${fileSuffix}.cso"
        & $FxcPath /nologo /T "${fileSuffix}_4_1" /E $entryPoint /Fo $output @optimization $shaderSource
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
}

$originalShaders = $env:GPUI_SHADERS_DIR
$originalPath = $env:PATH
$originalOpenSslDirectory = $env:OPENSSL_DIR
$originalOpenSslStatic = $env:OPENSSL_STATIC
$cargoOptions = @('--locked', '--manifest-path', $manifest, '--jobs', $Jobs) + $featureArgs + $networkArgs
if ($Release) { $cargoOptions += '--release' }
try {
    if ($hostTarget -eq 'x86_64-pc-windows-gnu') {
        $gcc = Get-Command x86_64-w64-mingw32-gcc.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($gcc) {
            # windres 的 GCC 预处理器需要加载同一套 MinGW DLL。
            $mingwBin = Split-Path -Parent $gcc.Source
            $env:PATH = "$mingwBin;$originalPath"
            $mingwRoot = Split-Path -Parent $mingwBin
            if (-not $env:OPENSSL_DIR -and (Test-Path -LiteralPath (Join-Path $mingwRoot 'include/openssl/ssl.h') -PathType Leaf)) {
                $env:OPENSSL_DIR = $mingwRoot
            }
            if (-not $env:OPENSSL_STATIC -and $env:OPENSSL_DIR -and
                (Test-Path -LiteralPath (Join-Path $env:OPENSSL_DIR 'lib/libssl.a') -PathType Leaf) -and
                (Test-Path -LiteralPath (Join-Path $env:OPENSSL_DIR 'lib/libcrypto.a') -PathType Leaf)) {
                $env:OPENSSL_STATIC = '1'
            }
        }
    }
    $env:GPUI_SHADERS_DIR = $shaderDirectory
    & cargo @toolchainArg $Action @cargoOptions
    exit $LASTEXITCODE
} finally {
    $env:GPUI_SHADERS_DIR = $originalShaders
    $env:PATH = $originalPath
    $env:OPENSSL_DIR = $originalOpenSslDirectory
    $env:OPENSSL_STATIC = $originalOpenSslStatic
}
