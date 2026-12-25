#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][ValidateRange(1, 16384)][int]$ExpectedWidth,
    [Parameter(Mandatory)][ValidateRange(1, 16384)][int]$ExpectedHeight,
    [ValidateRange(96, 768)][int]$ExpectedDpi = 96,
    [ValidateSet('Rdp', 'Console')][string]$ExpectedSession = 'Rdp',
    [ValidateRange(0, 600)][int]$InteractionSeconds = 0,
    [switch]$RequireWorkAreaRecovery,
    [ValidateRange(6, 600)][int]$StartupTimeoutSeconds = 15
)

$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) { throw '此测试需要 Windows。' }
if ($env:WEBVIEW2_USER_DATA_FOLDER) { throw '外部 WebView2 路径会破坏验收配置隔离。' }

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace MyShellTool.Acceptance {
    public static class StartupProbe {
        [StructLayout(LayoutKind.Sequential)]
        public struct Rect {
            public int Left, Top, Right, Bottom;
            public int Width { get { return Right - Left; } }
            public int Height { get { return Bottom - Top; } }
            public bool Contains(Rect window) {
                return window.Width > 0 && window.Height > 0 && window.Left >= Left &&
                    window.Top >= Top && window.Right <= Right && window.Bottom <= Bottom;
            }
        }
        [StructLayout(LayoutKind.Sequential)]
        private struct MonitorInfo {
            public int Size;
            public Rect Display, Work;
            public uint Flags;
        }
        public sealed class Sample {
            public readonly Rect Outer, Display, Work;
            public readonly uint Dpi;
            public Sample(Rect outer, Rect display, Rect work, uint dpi) {
                Outer = outer;
                Display = display;
                Work = work;
                Dpi = dpi;
            }
        }
        [DllImport("wtsapi32.dll", SetLastError = true)]
        private static extern bool WTSQuerySessionInformationW(
            IntPtr server, int session, int infoClass, out IntPtr data, out int bytes);
        [DllImport("wtsapi32.dll")]
        private static extern void WTSFreeMemory(IntPtr data);
        [DllImport("user32.dll", SetLastError = true)]
        private static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr FindWindowExW(
            IntPtr parent, IntPtr after, string className, string title);
        [DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
        [DllImport("user32.dll")]
        private static extern bool IsWindowVisible(IntPtr hwnd);
        [DllImport("user32.dll")]
        private static extern uint GetDpiForWindow(IntPtr hwnd);
        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
        [DllImport("user32.dll")]
        private static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint flags);
        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool GetMonitorInfoW(IntPtr monitor, ref MonitorInfo info);
        private delegate bool MonitorVisitor(IntPtr monitor, IntPtr device, IntPtr rect, IntPtr data);
        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool EnumDisplayMonitors(
            IntPtr dc, IntPtr clip, MonitorVisitor visitor, IntPtr data);
        [DllImport("user32.dll")]
        private static extern int GetSystemMetrics(int metric);

        public static int CountUsableWorkAreas() {
            // SM_CMONITORS excludes the invisible pseudo-monitors reported by EnumDisplayMonitors.
            const int MonitorCountMetric = 80;
            IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
            if (previous == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            try {
                int visibleMonitors = GetSystemMetrics(MonitorCountMetric);
                int usable = 0;
                bool incomplete = false;
                MonitorVisitor visit = delegate(IntPtr monitor, IntPtr dc, IntPtr rect, IntPtr data) {
                    var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
                    if (!GetMonitorInfoW(monitor, ref info)) {
                        incomplete = true;
                    } else if (info.Display.Contains(info.Work)) {
                        usable++;
                    }
                    return true;
                };
                if (!EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, visit, IntPtr.Zero)) return -1;
                // A zero metric can also signal failure. Require matching enumeration evidence.
                if (visibleMonitors == 0 && usable > 0) return -1;
                return usable == 0 && incomplete ? -1 : usable;
            } finally {
                SetThreadDpiAwarenessContext(previous);
            }
        }

        public static int SessionProtocol(int sessionId) {
            const int WTSClientProtocolType = 16;
            IntPtr data;
            int bytes;
            if (!WTSQuerySessionInformationW(IntPtr.Zero, sessionId, WTSClientProtocolType,
                                            out data, out bytes)) {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            try { return bytes == sizeof(ushort) ? (ushort) Marshal.ReadInt16(data) : -1; }
            finally { WTSFreeMemory(data); }
        }

        public static Sample ReadVisibleWindow(int processId) {
            // Per-monitor v2 keeps GetWindowRect in physical pixels, as used by GetMonitorInfoW.
            IntPtr previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
            if (previous == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            try {
                IntPtr hwnd = IntPtr.Zero;
                while ((hwnd = FindWindowExW(IntPtr.Zero, hwnd, "Tauri Window", null)) != IntPtr.Zero) {
                    int owner;
                    GetWindowThreadProcessId(hwnd, out owner);
                    if (owner != processId || !IsWindowVisible(hwnd)) continue;
                    Rect outer;
                    if (!GetWindowRect(hwnd, out outer))
                        throw new Win32Exception(Marshal.GetLastWin32Error());
                    IntPtr monitor = MonitorFromWindow(hwnd, 0);
                    MonitorInfo info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
                    if (monitor == IntPtr.Zero || !GetMonitorInfoW(monitor, ref info))
                        throw new InvalidOperationException("Visible main window has no measurable work area.");
                    return new Sample(outer, info.Display, info.Work, GetDpiForWindow(hwnd));
                }
                return null;
            } finally {
                SetThreadDpiAwarenessContext(previous);
            }
        }
    }
}
'@

function ConvertTo-StartupRectangle($Rect) {
    [ordered]@{ x = $Rect.Left; y = $Rect.Top; width = $Rect.Width; height = $Rect.Height }
}

function Remove-StartupProfile([string]$Root, [string]$Name) {
    $path = Join-Path $Root $Name
    $cleanup = [Diagnostics.Stopwatch]::StartNew()
    while (Test-Path -LiteralPath $path) {
        $entry = Get-Item -LiteralPath $path -Force
        if ($entry.LinkType -or $entry.Parent.FullName -ne $Root -or $entry.Name -cne $Name -or
            (Resolve-Path -LiteralPath $entry.FullName).Path -ne $path -or
            @(Get-ChildItem -LiteralPath $path -Recurse -Force -Attributes ReparsePoint).Count) {
            throw '验收目录归属已变化，停止清理。'
        }
        try {
            Remove-Item -LiteralPath $path -Recurse
            return
        } catch [IO.IOException] {
            # WebView2 may still be releasing cache files after the app exits.
            if ($cleanup.Elapsed.TotalSeconds -ge 6) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}

$sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
$protocol = [MyShellTool.Acceptance.StartupProbe]::SessionProtocol($sessionId)
$observedSession = switch ($protocol) { 0 { 'Console' }; 2 { 'Rdp' }; default { 'Unknown' } }
if ($observedSession -ne $ExpectedSession) {
    throw "当前会话为 $observedSession，要求 $ExpectedSession。未启动客户端。"
}
$exe = Get-Item -LiteralPath $Executable
if ($exe.PSIsContainer -or $exe.Name -cne 'myshelltool.exe') { throw '请选择解包的 myshelltool.exe。' }
$hash = (Get-FileHash -LiteralPath $exe.FullName -Algorithm SHA256).Hash
$profile = 'startup-' + [guid]::NewGuid().ToString('N').Substring(0, 16)
$name = "com.redtei.myshelltool.test.$profile"
$roots = @([Environment]::GetFolderPath('ApplicationData'), [Environment]::GetFolderPath('LocalApplicationData'))
$roots = @($roots | ForEach-Object { (Resolve-Path -LiteralPath $_).Path } | Select-Object -Unique)
foreach ($root in $roots) {
    if (Test-Path -LiteralPath (Join-Path $root $name)) { throw '验收配置已存在。' }
}

$arguments = [Diagnostics.ProcessStartInfo]::new($exe.FullName)
$arguments.UseShellExecute = $false
$arguments.WorkingDirectory = $exe.DirectoryName
# The generated profile contains ASCII letters, digits and a hyphen only.
$arguments.Arguments = "--test-profile $profile"
$clock = [Diagnostics.Stopwatch]::StartNew()
$client = [Diagnostics.Process]::Start($arguments)
$first = $null
$count = 0
$outside = 0
$mismatch = 0
$last = 0.0
$maxGap = 0.0
$passed = $false
$unavailableCount = 0
$uncertainCount = 0
$earlyVisibleCount = 0
$observedRecoveryAt = $null
$recoveryMs = $null
try {
    while ($clock.Elapsed.TotalSeconds -lt $StartupTimeoutSeconds -and
        ($null -eq $first -or $last -lt $first.ms + 1800)) {
        if ($client.HasExited) { throw '客户端在采样结束之前退出。' }
        if ($RequireWorkAreaRecovery -and $null -eq $observedRecoveryAt) {
            $workAreaCount = [MyShellTool.Acceptance.StartupProbe]::CountUsableWorkAreas()
            if ($workAreaCount -lt 0) {
                $uncertainCount++
            } elseif ($workAreaCount -eq 0) {
                $unavailableCount++
            } elseif ($unavailableCount -gt 0) {
                $observedRecoveryAt = $clock.Elapsed.TotalMilliseconds
            }
        }
        $sample = [MyShellTool.Acceptance.StartupProbe]::ReadVisibleWindow($client.Id)
        if ($null -ne $sample) {
            $now = $clock.Elapsed.TotalMilliseconds
            if ($RequireWorkAreaRecovery -and $null -eq $observedRecoveryAt) { $earlyVisibleCount++ }
            if ($null -eq $first) {
                if ($null -ne $observedRecoveryAt) {
                    $recoveryMs = [Math]::Round($now - $observedRecoveryAt, 2)
                }
                $first = [ordered]@{
                    ms = [Math]::Round($now, 2)
                    outer = ConvertTo-StartupRectangle $sample.Outer
                    workArea = ConvertTo-StartupRectangle $sample.Work
                    display = ConvertTo-StartupRectangle $sample.Display
                    dpi = $sample.Dpi
                }
            } else {
                $maxGap = [Math]::Max($maxGap, $now - $last)
            }
            $last = $now
            $count++
            if (!$sample.Work.Contains($sample.Outer)) { $outside++ }
            if ($sample.Dpi -ne $ExpectedDpi -or $sample.Display.Width -ne $ExpectedWidth -or
                $sample.Display.Height -ne $ExpectedHeight) { $mismatch++ }
        }
        Start-Sleep -Milliseconds 8
    }
    $passed = $null -ne $first -and $count -gt 1 -and $last -ge $first.ms + 1800 -and
        $outside -eq 0 -and $mismatch -eq 0
    if ($RequireWorkAreaRecovery) {
        $passed = $passed -and $null -ne $recoveryMs -and $recoveryMs -le 5000 -and
            $earlyVisibleCount -eq 0 -and $uncertainCount -eq 0
    }
    [ordered]@{
        passed = $passed
        sha256 = $hash
        session = $observedSession
        firstVisible = $first
        visibleSamples = $count
        outOfBoundsSamples = $outside
        unexpectedEnvironmentSamples = $mismatch
        maxVisibleSampleGapMs = [Math]::Round($maxGap, 2)
        workAreaRecovery = if ($RequireWorkAreaRecovery) {
            [ordered]@{
                unavailableSamples = $unavailableCount
                uncertainSamples = $uncertainCount
                visibleBeforeRecoverySamples = $earlyVisibleCount
                workAreaFirstAvailableMs = if ($null -ne $observedRecoveryAt) {
                    [Math]::Round($observedRecoveryAt, 2)
                } else { $null }
                recoveryToFirstVisibleMs = $recoveryMs
            }
        } else { $null }
        interactionSeconds = $InteractionSeconds
        testProfile = $profile
        processId = $client.Id
    } | ConvertTo-Json -Depth 5
    if (!$passed) { throw '真实会话的窗口或环境未满足验收条件。' }
    if ($InteractionSeconds -gt 0) {
        $null = $client.WaitForExit($InteractionSeconds * 1000)
    }
} finally {
    if (!$client.HasExited) {
        if (!$client.CloseMainWindow() -or !$client.WaitForExit(5000)) {
            if (!$client.HasExited) { Stop-Process -InputObject $client }
            if (!$client.WaitForExit(5000)) { throw '验收客户端仍在运行，停止清理。' }
        }
    }
    foreach ($root in $roots) { Remove-StartupProfile $root $name }
    $client.Dispose()
}
