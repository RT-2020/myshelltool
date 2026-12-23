param([switch]$InstallerOnly)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class InstallerDialog {
    private delegate bool EnumWindowsProc(IntPtr window, IntPtr unused);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr unused);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] private static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] private static extern IntPtr GetDlgItem(IntPtr window, int id);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int max);
    [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);

    public static IntPtr[] Windows(int processId) {
        var windows = new List<IntPtr>();
        EnumWindows((window, unused) => {
            uint pid;
            GetWindowThreadProcessId(window, out pid);
            if (pid == processId && IsWindowVisible(window)) windows.Add(window);
            return true;
        }, IntPtr.Zero);
        return windows.ToArray();
    }

    public static string Text(IntPtr window) {
        var caption = new StringBuilder(256);
        GetWindowText(window, caption, caption.Capacity);
        return caption.ToString();
    }

    public static string Continue(IntPtr window) {
        // NSIS uses IDOK for its license, install and close buttons.
        var button = GetDlgItem(window, 1);
        if (button == IntPtr.Zero || !IsWindowVisible(button) || !IsWindowEnabled(button)) return null;
        return PostMessage(window, 0x0111, (IntPtr)1, button) ? Text(button) : null;
    }
}
'@

$nativeKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\myshelltool-native-install-v1'
$nativeRoot = Join-Path $env:LOCALAPPDATA 'Programs\myshelltool-native-managed'
if ((Test-Path -LiteralPath $nativeKey) -or (Test-Path -LiteralPath $nativeRoot)) {
    throw 'The disposable Windows runner already has a native installation'
}
$legacy = $null
$installer = $null
$native = $null
try {
    if ($InstallerOnly) {
        $installerPath = (Resolve-Path -LiteralPath $env:NATIVE_ASSET).Path
        $installer = Start-Process -FilePath $installerPath -ArgumentList '/P','/R','/UPDATE','/ARGS' -PassThru
    } else {
        $legacyExe = (Resolve-Path -LiteralPath 'legacy/src-tauri/target/release/myshelltool.exe').Path
        if ((Get-Item -LiteralPath $legacyExe).VersionInfo.ProductVersion -ine '0.21.5') {
            throw 'Unexpected Tauri client version'
        }
        $legacy = Start-Process -FilePath $legacyExe -WorkingDirectory (Split-Path -Parent $legacyExe) -PassThru
        $statusPath = Join-Path $env:RUNNER_TEMP 'myshelltool-migration-status.txt'
        $deadline = [datetime]::UtcNow.AddSeconds(100)
        do {
            $installer = Get-Process -Name 'myshelltool-1.0.1-installer' -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($installer) { break }
            $status = Get-Content -LiteralPath $statusPath -Raw -ErrorAction SilentlyContinue
            if ($status -like 'Error:*') { throw $status }
            if ($legacy.HasExited -and $legacy.ExitCode -ne 0) {
                throw "Tauri process exited early with code $($legacy.ExitCode); last frontend step: $status"
            }
            Start-Sleep -Milliseconds 300
        } while ([datetime]::UtcNow -lt $deadline)
        if (-not $installer) { throw "Tauri did not launch the signed installer; last frontend step: $status" }
        # Get-Process must open a process handle before the child terminates to retain its exit code.
        $null = $installer.Handle
        $legacy.Refresh()
        if (-not $legacy.HasExited -and -not $legacy.WaitForExit(10000)) {
            throw 'The legacy process did not exit after handing off to the installer'
        }
        $installerPath = $installer.Path
    }
    if ((Get-FileHash -LiteralPath $installerPath).Hash.ToLowerInvariant() -cne $env:NATIVE_SHA256) {
        throw 'The executable differs from the published installer'
    }
    if ($legacy) {
        Write-Output 'Tauri found the candidate in its normal UI, verified its signature, launched the exact installer and exited'
    }

    $deadline = [datetime]::UtcNow.AddSeconds(90)
    $accepted = 0
    $titles = [Collections.Generic.HashSet[string]]::new()
    do {
        $installer.Refresh()
        if ($installer.HasExited) { break }
        foreach ($window in [InstallerDialog]::Windows($installer.Id)) {
            $caption = [InstallerDialog]::Text($window)
            if ($titles.Add($caption)) { Write-Output "Native installer window: $caption" }
            $buttonName = [InstallerDialog]::Continue($window)
            if ($null -ne $buttonName) {
                $accepted++
                Write-Output "Invoked native installer button: $buttonName"
                break
            }
        }
        Start-Sleep -Milliseconds 500
    } while ([datetime]::UtcNow -lt $deadline)
    $installer.Refresh()
    if (-not $installer.HasExited) { throw "The native installer did not exit. Dialogs: $($titles -join ', ')" }
    if ($installer.ExitCode -ne 0 -or $accepted -eq 0) {
        throw "Native installer exit code '$($installer.ExitCode)'; buttons clicked=$accepted; dialogs=$($titles -join ', ')"
    }
    $registration = Get-ItemProperty -LiteralPath $nativeKey
    $expectedNative = Join-Path $nativeRoot 'v1.0.1\myshelltool-desktop.exe'
    if ($registration.DisplayVersion -cne '1.0.1' -or $registration.NativeExecutable -ine $expectedNative -or
        -not (Test-Path -LiteralPath $expectedNative -PathType Leaf)) {
        throw 'The native installation is missing or registered incorrectly'
    }
    if ($legacy -and (Get-Item -LiteralPath $legacyExe).VersionInfo.ProductVersion -ine '0.21.5') {
        throw 'The legacy client did not remain available for rollback'
    }

    $native = Start-Process -FilePath $expectedNative -ArgumentList '--test-profile ci-tauri-native-migration' -PassThru
    $ready = $native.WaitForInputIdle(20000)
    if (-not $ready -or $native.HasExited) { throw 'The installed native application did not start' }
    Write-Output 'Native 1.0.1 installed, registered and started'
} finally {
    foreach ($process in @($native, $installer, $legacy)) {
        if ($process -and -not $process.HasExited) {
            Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
        }
    }
}
