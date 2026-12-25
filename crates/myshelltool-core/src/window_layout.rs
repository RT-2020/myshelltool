//! 首屏几何只使用目标显示器的物理坐标。边框来自隐藏窗口的实际内外框差。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WindowRect {
    pub fn contains(self, other: Self) -> bool {
        other.width > 0
            && other.height > 0
            && other.x >= self.x
            && other.y >= self.y
            && i64::from(other.x) + i64::from(other.width)
                <= i64::from(self.x) + i64::from(self.width)
            && i64::from(other.y) + i64::from(other.height)
                <= i64::from(self.y) + i64::from(self.height)
    }
}

#[derive(Debug, PartialEq)]
pub struct InitialWindow {
    pub outer: WindowRect,
    pub client: (u32, u32),
    pub minimum: (u32, u32),
}

pub fn fit_window(
    area: WindowRect,
    scale: f64,
    chrome: (u32, u32),
    preferred: (f64, f64),
    minimum: (f64, f64),
) -> Option<InitialWindow> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let fit = |available: u32, frame: u32, logical: f64| {
        let size = available
            .checked_sub(frame)?
            .min((logical * scale).round() as u32);
        (size > 0).then_some(size)
    };
    let w = fit(area.width, chrome.0, preferred.0)?;
    let h = fit(area.height, chrome.1, preferred.1)?;
    let width = w + chrome.0;
    let height = h + chrome.1;
    let outer = WindowRect {
        x: area.x.checked_add(((area.width - width) / 2) as i32)?,
        y: area.y.checked_add(((area.height - height) / 2) as i32)?,
        width,
        height,
    };
    Some(InitialWindow {
        outer,
        client: (w, h),
        minimum: (
            fit(area.width, chrome.0, minimum.0)?.min(w),
            fit(area.height, chrome.1, minimum.1)?.min(h),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn small_work_area_includes_taskbar_and_chrome() {
        for (width, height) in [(800, 552), (1024, 720), (1920, 1040)] {
            for scale in [1.0, 1.25, 1.5] {
                let area = WindowRect {
                    x: -1920,
                    y: 48,
                    width,
                    height,
                };
                let size = fit_window(area, scale, (16, 9), (1366., 800.), (800., 600.)).unwrap();
                assert!(area.contains(size.outer));
                assert!(size.minimum.0 <= size.client.0 && size.minimum.1 <= size.client.1);
                if width == 800 {
                    assert_eq!(size.client, (784, 543));
                }
                if width == 1920 && scale == 1.0 {
                    assert_eq!(size.client, (1366, 800));
                }
            }
        }
    }
    #[test]
    fn unknown_area_or_scale_cannot_be_shown() {
        let area = WindowRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        let fit = |a, s| fit_window(a, s, (16, 9), (1366., 800.), (800., 600.));
        assert!(fit(area, 1.0).is_none());
        let restored = WindowRect {
            width: 800,
            height: 552,
            ..area
        };
        assert!(fit(restored, f64::NAN).is_none());
        assert!(fit(restored, 1.0).is_some());
    }
}
