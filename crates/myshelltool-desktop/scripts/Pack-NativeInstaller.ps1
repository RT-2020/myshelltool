[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $PortableDirectory,
    [Parameter(Mandatory)] [string] $OutputInstaller,
    [string] $NsisCompiler = 'makensis.exe',
    [string] $ArchiveInspector = '7z.exe'
)

$ErrorActionPreference = 'Stop'
$portable = (Resolve-Path -LiteralPath $PortableDirectory).Path
$icon = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '../../../src-tauri/icons/icon.ico')).FullName
$installer = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputInstaller)
$installerReport = "$installer.contents.txt"
$installerHash = "$installer.sha256"
if ($installer -notlike '*.exe' -or (Test-Path -LiteralPath $installer) -or
    (Test-Path -LiteralPath $installerReport) -or (Test-Path -LiteralPath $installerHash)) {
    throw '请使用新的 .exe 安装包路径。'
}
if ($portable -match '[\x00-\x1f$]' -or $installer -match '[\x00-\x1f$]' -or $icon -match '[\x00-\x1f$]') {
    throw '此次安装包构建路径包含 NSIS 不支持的输入字符。'
}

$payloadFiles = @('myshelltool-desktop.exe', 'LICENSE', '使用说明.md', '迁移进度.md', '原生更新渠道验证.md', 'Windows-DLL-Imports.txt')
$checksum = 'SHA256SUMS.txt'
$expectedHashes = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::Ordinal)
foreach ($line in (Get-Content -LiteralPath (Join-Path $portable $checksum) -Encoding utf8)) {
    if ($line -notmatch '^([a-fA-F0-9]{64})  (.+)$' -or $Matches[2] -cnotin $payloadFiles) {
        throw '便携包 SHA-256 清单含未知文件或格式无效。'
    }
    $expectedHashes.Add($Matches[2], $Matches[1].ToLowerInvariant())
}
if ($expectedHashes.Count -ne $payloadFiles.Count) { throw '便携包 SHA-256 清单缺少必需文件。' }
foreach ($file in $payloadFiles) {
    $data = Get-FileHash -LiteralPath (Join-Path $portable $file) -Algorithm SHA256
    if ($expectedHashes[$file] -ne $data.Hash) { throw "便携包文件 SHA-256 校验失败。$file" }
}
$expectedHashes.Add($checksum, (Get-FileHash -LiteralPath (Join-Path $portable $checksum) -Algorithm SHA256).Hash.ToLowerInvariant())

$query = [Diagnostics.ProcessStartInfo]::new((Join-Path $portable 'myshelltool-desktop.exe'))
$query.UseShellExecute = $false
$query.CreateNoWindow = $true
$query.RedirectStandardOutput = $true
$query.RedirectStandardError = $true
$query.WorkingDirectory = $portable
$query.Environment.Clear()
$query.Environment['SystemRoot'] = [Environment]::GetFolderPath([Environment+SpecialFolder]::Windows)
$query.Environment['PATH'] = [Environment]::GetFolderPath([Environment+SpecialFolder]::System)
$query.ArgumentList.Add('--version')
$process = [Diagnostics.Process]::Start($query)
try {
    $versionOutput = $process.StandardOutput.ReadToEndAsync()
    $errors = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(10000)) {
        $process.Kill()
        throw '无法在时限内读取原生程序的版本。'
    }
    if ($process.ExitCode -ne 0 -or $versionOutput.Result.Trim() -notmatch '^myshelltool-desktop (0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})\.(0|[1-9][0-9]{0,4})$') {
        throw "原生程序未报告可打包的稳定版本。$($errors.Result)"
    }
    $major, $minor, $patch = [int]$Matches[1], [int]$Matches[2], [int]$Matches[3]
    if ($major -gt 65535 -or $minor -gt 65535 -or $patch -gt 65535) { throw '原生版本超出 Windows PE 版本范围。' }
    $version = "$major.$minor.$patch"
} finally {
    $process.Dispose()
}

$nsisPath = (Get-Command $NsisCompiler -CommandType Application | Select-Object -First 1).Source
$archivePath = (Get-Command $ArchiveInspector -CommandType Application | Select-Object -First 1).Source
$nsisBin = Split-Path -Parent $nsisPath
$nsisPlugin = @(
    (Join-Path $nsisBin 'Plugins/x86-unicode/System.dll')
    (Join-Path (Split-Path -Parent $nsisBin) 'Plugins/x86-unicode/System.dll')
) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if (-not $nsisPlugin) { throw '指定 NSIS 安装目录中未找到 System.dll 插件。' }
$embeddedPlugin = '$PLUGINSDIR\System.dll'
$expectedHashes.Add($embeddedPlugin, (Get-FileHash -LiteralPath $nsisPlugin -Algorithm SHA256).Hash.ToLowerInvariant())
$script = Join-Path $PSScriptRoot 'NativeDesktop.nsi'
$setupDirectory = Split-Path -Parent $installer
New-Item -ItemType Directory -Force -Path $setupDirectory | Out-Null
$compilerOutput = @(& $nsisPath /INPUTCHARSET UTF8 /WX "/DNATIVE_PAYLOAD=$portable" "/DSETUP_OUTPUT=$installer" `
    "/DAPP_ICON=$icon" "/DNATIVE_VERSION=$version" "/DNATIVE_MAJOR=$major" "/DNATIVE_MINOR=$minor" "/DNATIVE_PATCH=$patch" $script)
$compilerOutput | Write-Output
if ($LASTEXITCODE -ne 0) { throw 'NSIS 未能构建独立安装包。' }
if (-not ($compilerOutput -match '^Uninstall: [1-9][0-9]* pages')) { throw 'NSIS 未报告卸载程序代码。' }
$resource = (Get-Item -LiteralPath $installer).VersionInfo
if ($resource.ProductName -cne 'myshelltool Native Preview' -or
    $resource.InternalName -cne 'myshelltool-native-windows-x86_64-setup' -or
    $resource.OriginalFilename -cne 'myshelltool-native-setup.exe' -or
    $resource.FileMajorPart -ne $major -or $resource.FileMinorPart -ne $minor -or
    $resource.FileBuildPart -ne $patch -or $resource.FilePrivatePart -ne 0) {
    throw '安装器 PE 版本声明与原生程序不一致。'
}

# List and stream payloads without invoking the installer or writing installed files.
$listing = @(& $archivePath l -slt -sccUTF-8 -- $installer)
if ($LASTEXITCODE -ne 0 -or $listing -notcontains 'Type = Nsis') { throw '未能读取 NSIS 安装包内容。' }
& $archivePath t -bb0 -sccUTF-8 -- $installer | Out-Null
if ($LASTEXITCODE -ne 0) { throw '安装包压缩数据完整性验证失败。' }
$entries = @($listing | ForEach-Object {
    if ($_ -match '^Path = (.+)$' -and $Matches[1] -ne $installer) { $Matches[1] }
})
$archiveHashes = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::Ordinal)
foreach ($name in ($payloadFiles + @($checksum))) { $archiveHashes.Add("v$version\$name", $expectedHashes[$name]) }
$archiveHashes.Add($embeddedPlugin, $expectedHashes[$embeddedPlugin])
$expected = @($archiveHashes.Keys)
if ($entries.Count -ne $expected.Count -or (Compare-Object $expected $entries -CaseSensitive)) {
    throw "安装包文件列表异常。实际文件为 $($entries -join '，')"
}

function Get-ArchiveEntrySha256([string] $Path, [string] $Type, [string] $Name) {
    $info = [Diagnostics.ProcessStartInfo]::new($archivePath)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($argument in @('x', '-so', '-y', "-t$Type", '--', $Path, $Name)) { $info.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::Start($info)
    try {
        $diagnostic = $process.StandardError.ReadToEndAsync()
        $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($process.StandardOutput.BaseStream)).ToLowerInvariant()
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { throw "无法从 $Path 核对 $Name。$($diagnostic.Result)" }
        return $hash
    } finally {
        $process.Dispose()
    }
}

# ICO directory entries point to the same image bytes stored as PE RT_ICON resources.
$iconBytes = [IO.File]::ReadAllBytes($icon)
if ($iconBytes.Length -lt 6 -or [BitConverter]::ToUInt32($iconBytes, 0) -ne 0x00010000) {
    throw '项目 ICO 文件头无效。'
}
$iconCount = [BitConverter]::ToUInt16($iconBytes, 4)
if ($iconCount -eq 0 -or $iconBytes.Length -lt (6 + 16 * $iconCount)) {
    throw '项目 ICO 图像目录无效。'
}
$iconImageHashes = @(for ($index = 0; $index -lt $iconCount; $index++) {
    $entry = 6 + 16 * $index
    $length = [BitConverter]::ToUInt32($iconBytes, $entry + 8)
    $offset = [BitConverter]::ToUInt32($iconBytes, $entry + 12)
    if ($length -eq 0 -or ([long]$offset + $length) -gt $iconBytes.Length) {
        throw '项目 ICO 图像范围无效。'
    }
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($iconBytes[$offset..($offset + $length - 1)]))
})

foreach ($executable in @((Join-Path $portable 'myshelltool-desktop.exe'), $installer)) {
    $peListing = @(& $archivePath l -slt -sccUTF-8 -tPE -- $executable)
    $iconGroups = @($peListing -match '^Path = \.rsrc\\(?:\d+\\)?GROUP_ICON\\\d+$')
    if ($LASTEXITCODE -ne 0 -or $iconGroups.Count -ne 1) {
        throw "无法在 PE 文件中找到唯一的图标组。$executable"
    }
    $peHashes = @(foreach ($line in $peListing) {
        if ($line -match '^Path = (\.rsrc\\(?:\d+\\)?ICON\\\d+)$') {
            Get-ArchiveEntrySha256 $executable 'PE' $Matches[1]
        }
    })
    if ($peHashes.Count -ne $iconImageHashes.Count -or
        (Compare-Object ($iconImageHashes | Sort-Object) ($peHashes | Sort-Object))) {
        throw "PE 图标与项目 ICO 不匹配。$executable"
    }
}

$report = foreach ($name in $expected) {
    $actual = Get-ArchiveEntrySha256 $installer 'Nsis' $name
    if ($actual -ne $archiveHashes[$name]) {
        throw "安装包文件 SHA-256 与便携包不符。$name"
    }
    "$actual  $name"
}
@($report
    '安装器和原生程序的 PE 图标图像与项目 ICO 一致。'
    '卸载程序由 NSIS 在安装时生成，7-Zip 成员列表不展开此内嵌代码。NSIS 编译确认卸载页与卸载节，安装器压缩数据整体校验已通过。') |
    Set-Content -LiteralPath $installerReport -Encoding utf8
$final = Get-FileHash -LiteralPath $installer -Algorithm SHA256
"$($final.Hash.ToLowerInvariant())  $(Split-Path -Leaf $installer)" | Set-Content -LiteralPath $installerHash -Encoding utf8
$final
