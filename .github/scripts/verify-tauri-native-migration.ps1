param([switch]$InstallerOnly)
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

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
        $legacy.Refresh()
        if (-not $legacy.HasExited -and -not $legacy.WaitForExit(10000)) {
            throw 'The legacy process did not exit after handing off to the installer'
        }
        Write-Output 'Tauri found the candidate through its normal UI, verified its signature and launched the installer'
        $installerPath = $installer.Path
    }
    if ((Get-FileHash -LiteralPath $installerPath).Hash.ToLowerInvariant() -cne $env:NATIVE_SHA256) {
        throw 'The executable differs from the published installer'
    }

    $deadline = [datetime]::UtcNow.AddSeconds(90)
    $buttonType = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
        [System.Windows.Automation.ControlType]::Button
    )
    $accepted = 0
    do {
        $installer.Refresh()
        if ($installer.HasExited) { break }
        if ($installer.MainWindowHandle -ne [IntPtr]::Zero) {
            $window = [System.Windows.Automation.AutomationElement]::FromHandle($installer.MainWindowHandle)
            $buttons = $window.FindAll([System.Windows.Automation.TreeScope]::Descendants, $buttonType)
            foreach ($button in $buttons) {
                if (-not $button.Current.IsEnabled -or ($button.Current.AutomationId -ne '1' -and
                    $button.Current.Name -notmatch '(?i)接受|同意|下一步|安装|完成|关闭|I Agree|^&?Next|^&?Install|^&?Finish|^&?Close')) {
                    continue
                }
                $buttonName = $button.Current.Name
                $invoker = $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                $invoker.Invoke()
                $accepted++
                Write-Output "Invoked native installer button: $buttonName"
                break
            }
        }
        Start-Sleep -Milliseconds 500
    } while ([datetime]::UtcNow -lt $deadline)
    $installer.Refresh()
    if (-not $installer.HasExited -or $installer.ExitCode -ne 0 -or $accepted -eq 0) {
        throw 'The native installer did not complete successfully'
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
