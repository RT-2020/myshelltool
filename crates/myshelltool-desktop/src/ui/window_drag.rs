use gpui_kit::{Bounds, Pixels, Point, Window, point, px};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::Threading::{GetCurrentProcessId, GetCurrentThreadId},
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::GetCapture,
        WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetClientRect, GetDesktopWindow, GetForegroundWindow,
            GetMessagePos, GetShellWindow, GetWindowThreadProcessId, IsWindowVisible,
            WindowFromPoint,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeWindow(isize);

impl NativeWindow {
    pub(super) fn from_window(window: &Window) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let handle = Self(handle.hwnd.get());
        handle.is_local_window().then_some(handle)
    }

    fn hwnd(self) -> HWND {
        self.0 as HWND
    }

    fn is_local_window(self) -> bool {
        if self.0 == 0 {
            return false;
        }
        let mut owner = 0;
        // The integer is just a Windows handle. No process or window memory is dereferenced.
        unsafe {
            GetWindowThreadProcessId(self.hwnd(), &mut owner) == GetCurrentThreadId()
                && owner == GetCurrentProcessId()
                && GetAncestor(self.hwnd(), GA_ROOT) == self.hwnd()
        }
    }

    fn foreground(self) -> bool {
        self.is_local_window()
            && unsafe { IsWindowVisible(self.hwnd()) != 0 && GetForegroundWindow() == self.hwnd() }
    }

    fn dpi_matches(self, scale: f32) -> bool {
        let dpi = unsafe { GetDpiForWindow(self.hwnd()) };
        dpi != 0 && scale.is_finite() && (dpi as f32 / 96.0 - scale).abs() < 0.001
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenPoint {
    x: i32,
    y: i32,
}

impl ScreenPoint {
    fn point(self) -> POINT {
        POINT {
            x: self.x,
            y: self.y,
        }
    }
}

impl From<POINT> for ScreenPoint {
    fn from(value: POINT) -> Self {
        Self {
            x: value.x,
            y: value.y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropSurface {
    Desktop,
    Workbench(NativeWindow),
}

#[derive(Clone, Copy)]
pub(super) struct Capture {
    source: NativeWindow,
    dpi: f32,
}

impl Capture {
    pub(super) fn begin(window: &Window) -> Option<Self> {
        let source = NativeWindow::from_window(window)?;
        let proof = Self {
            source,
            dpi: window.scale_factor(),
        };
        proof.still_captured(window).then_some(proof)
    }

    pub(super) fn still_captured(self, window: &Window) -> bool {
        self.source.foreground()
            && self.source.dpi_matches(self.dpi)
            && window.scale_factor() == self.dpi
            && NativeWindow::from_window(window) == Some(self.source)
            && unsafe { GetCapture() == self.source.hwnd() }
    }

    pub(super) fn release(self, window: &Window, point: Point<Pixels>) -> Option<Release> {
        if !self.source.foreground()
            || window.scale_factor() != self.dpi
            || NativeWindow::from_window(window) != Some(self.source)
            || !self.source.dpi_matches(self.dpi)
        {
            return None;
        }
        let _dpi = PhysicalCoordinates::enter()?;
        let client = POINT {
            x: signed_physical_pixel(point.x.as_f32(), self.dpi)?,
            y: signed_physical_pixel(point.y.as_f32(), self.dpi)?,
        };
        if inside_client(self.source, client)? {
            return None;
        }
        let mut screen = client;
        // GPUI has released Win32 capture before delivering MouseUp. Match the point against
        // that queued Windows message to avoid guessing from the cursor's later position.
        let message = unsafe { GetMessagePos() };
        if unsafe { ClientToScreen(self.source.hwnd(), &mut screen) } == 0 {
            return None;
        }
        let screen = ScreenPoint::from(screen);
        if screen != signed_message_position(message) {
            return None;
        }
        let surface = hit_surface(screen, self.source)?;
        Some(Release {
            source: self.source,
            screen,
            surface,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Release {
    source: NativeWindow,
    screen: ScreenPoint,
    pub(super) surface: DropSurface,
}

impl Release {
    pub(super) fn still_matches(self) -> bool {
        let Some(_dpi) = PhysicalCoordinates::enter() else {
            return false;
        };
        self.source.foreground() && hit_surface(self.screen, self.source) == Some(self.surface)
    }

    pub(super) fn inside_session_strip(self, window: &Window, region: Bounds<Pixels>) -> bool {
        let DropSurface::Workbench(target) = self.surface else {
            return false;
        };
        let Some(_dpi) = PhysicalCoordinates::enter() else {
            return false;
        };
        let scale = window.scale_factor();
        let mut client = self.screen.point();
        if NativeWindow::from_window(window) != Some(target)
            || !target.dpi_matches(scale)
            || unsafe { ScreenToClient(target.hwnd(), &mut client) } == 0
            || inside_client(target, client) != Some(true)
        {
            return false;
        }
        let mut roundtrip = client;
        if unsafe { ClientToScreen(target.hwnd(), &mut roundtrip) } == 0
            || ScreenPoint::from(roundtrip) != self.screen
        {
            return false;
        }
        region.contains(&point(
            px(client.x as f32 / scale),
            px(client.y as f32 / scale),
        ))
    }
}

fn hit_surface(screen: ScreenPoint, source: NativeWindow) -> Option<DropSurface> {
    // Respect the actual topmost hit, even when a foreign window covers a registered member.
    let hit = unsafe { WindowFromPoint(screen.point()) };
    if hit.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if root.is_null() || root == source.hwnd() {
        return None;
    }
    let target = NativeWindow(root as isize);
    if target.is_local_window() && unsafe { IsWindowVisible(root) != 0 } {
        // The caller must also find this HWND in the current Desktop member registry.
        return Some(DropSurface::Workbench(target));
    }
    // Only the desktop or the HWND explicitly returned by the shell qualify. Explorer
    // folders, taskbars, other processes and unknown background hosts do not.
    let desktop = unsafe { GetDesktopWindow() };
    let shell = unsafe { GetShellWindow() };
    ((root == desktop && hit == desktop) || (!shell.is_null() && root == shell))
        .then_some(DropSurface::Desktop)
}

fn inside_client(window: NativeWindow, point: POINT) -> Option<bool> {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(window.hwnd(), &mut rect) } == 0 {
        return None;
    }
    Some(
        point.x >= rect.left
            && point.x < rect.right
            && point.y >= rect.top
            && point.y < rect.bottom,
    )
}

fn signed_physical_pixel(pixel: f32, scale: f32) -> Option<i32> {
    let pixel = (pixel * scale).round();
    (pixel.is_finite() && (f32::from(i16::MIN)..=f32::from(i16::MAX)).contains(&pixel))
        .then_some(pixel as i32)
}

fn signed_message_position(message: u32) -> ScreenPoint {
    let [x0, x1, y0, y1] = message.to_le_bytes();
    ScreenPoint {
        x: i32::from(i16::from_le_bytes([x0, x1])),
        y: i32::from(i16::from_le_bytes([y0, y1])),
    }
}

struct PhysicalCoordinates(DPI_AWARENESS_CONTEXT);

impl PhysicalCoordinates {
    fn enter() -> Option<Self> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        (!previous.is_null()).then_some(Self(previous))
    }
}

impl Drop for PhysicalCoordinates {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_release_keeps_signed_win32_positions_and_fails_closed_on_overflow() {
        assert_eq!(
            signed_message_position(0xffeb_fb00),
            ScreenPoint { x: -1280, y: -21 }
        );
        assert_eq!(signed_physical_pixel(-100.8, 1.25), Some(-126));
        assert_eq!(signed_physical_pixel(16384., 2.), None);
        assert_eq!(signed_physical_pixel(1., f32::NAN), None);
    }
}
