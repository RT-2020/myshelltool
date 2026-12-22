[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Executable,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [string] $Inspector = 'objdump.exe'
)

$ErrorActionPreference = 'Stop'
$executablePath = (Resolve-Path -LiteralPath $Executable).Path
if ((Split-Path -Leaf $executablePath) -ne 'myshelltool-desktop.exe') {
    throw '请选择 myshelltool-desktop.exe 构建产物。'
}
$inspectorPath = (Get-Command $Inspector -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
$outputPath = [IO.Path]::TrimEndingDirectorySeparator(
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
)
$archivePath = "$outputPath.zip"
if ((Test-Path -LiteralPath $outputPath) -or (Test-Path -LiteralPath $archivePath)) {
    throw '便携目录或压缩包已存在，请使用未使用的输出路径。'
}

$imports = @(& $inspectorPath -p $executablePath | ForEach-Object {
    if ($_ -match '^\s*DLL Name:\s*([\w.-]+\.dll)\s*$') { $Matches[1].ToLowerInvariant() }
} | Sort-Object -Unique)
if ($LASTEXITCODE -ne 0 -or -not $imports.Count) { throw '无法读取可执行文件的 DLL 导入表。' }
$windowsSystem = [Environment]::GetFolderPath([Environment+SpecialFolder]::System)
$nonSystem = @($imports | Where-Object {
    $_ -notmatch '^(api|ext)-ms-' -and -not (Test-Path -LiteralPath (Join-Path $windowsSystem $_) -PathType Leaf)
})
if ($nonSystem.Count) { throw "以下 DLL 不在 Windows 系统目录，便携包没有生成。$($nonSystem -join ', ')" }

$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../../..')).Path
$desktop = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
New-Item -ItemType Directory -Path $outputPath | Out-Null
Copy-Item -LiteralPath $executablePath -Destination $outputPath
Copy-Item -LiteralPath (Join-Path $root 'LICENSE') -Destination $outputPath
Copy-Item -LiteralPath (Join-Path $desktop '使用说明.md') -Destination $outputPath
Copy-Item -LiteralPath (Join-Path $desktop '迁移进度.md') -Destination $outputPath
Copy-Item -LiteralPath (Join-Path $desktop '原生更新渠道验证.md') -Destination $outputPath
$imports | Set-Content -LiteralPath (Join-Path $outputPath 'Windows-DLL-Imports.txt') -Encoding utf8

$smoke = [Diagnostics.ProcessStartInfo]::new((Join-Path $outputPath 'myshelltool-desktop.exe'))
$smoke.UseShellExecute = $false
$smoke.CreateNoWindow = $true
$smoke.RedirectStandardOutput = $true
$smoke.RedirectStandardError = $true
$smoke.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$smoke.WorkingDirectory = $outputPath
$smoke.Environment.Clear()
$smoke.Environment['SystemRoot'] = [Environment]::GetFolderPath([Environment+SpecialFolder]::Windows)
$smoke.Environment['PATH'] = $windowsSystem
$smoke.ArgumentList.Add('--gateway')
$smoke.ArgumentList.Add('--help')
$process = [Diagnostics.Process]::Start($smoke)
try {
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(10000)) {
        $process.Kill()
        throw '便携文件执行网关帮助超时。'
    }
    if ($process.ExitCode -ne 0 -or -not $stdout.Result.Contains('--gateway --data-dir')) {
        throw "便携文件网关帮助检查失败，退出码 $($process.ExitCode)。$($stderr.Result)"
    }
} finally {
    $process.Dispose()
}

$files = @(Get-ChildItem -LiteralPath $outputPath -File | Sort-Object Name)
$hashes = [Collections.Generic.Dictionary[string, string]]::new([StringComparer]::Ordinal)
foreach ($file in $files) {
    $hashes.Add($file.Name, (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant())
}
$checksumName = 'SHA256SUMS.txt'
$checksums = $files | ForEach-Object { "$($hashes[$_.Name])  $($_.Name)" }
$checksums | Set-Content -LiteralPath (Join-Path $outputPath $checksumName) -Encoding utf8
$hashes.Add($checksumName, (Get-FileHash -LiteralPath (Join-Path $outputPath $checksumName) -Algorithm SHA256).Hash.ToLowerInvariant())
[IO.Compression.ZipFile]::CreateFromDirectory($outputPath, $archivePath)
$zip = [IO.Compression.ZipFile]::OpenRead($archivePath)
try {
    if ($zip.Entries.Count -ne $hashes.Count) { throw '压缩包的文件数与便携目录不同。' }
    foreach ($entry in $zip.Entries) {
        $stream = $entry.Open()
        try {
            $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
            if (-not $hashes.ContainsKey($entry.FullName) -or $hashes[$entry.FullName] -ne $hash) {
                throw '压缩包文件与 SHA-256 清单不符。'
            }
        } finally {
            $stream.Dispose()
        }
    }
} finally {
    $zip.Dispose()
}
Get-FileHash -LiteralPath $archivePath -Algorithm SHA256
