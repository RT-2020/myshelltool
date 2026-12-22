use alacritty_terminal::vte::ansi::{NamedColor, Rgb};

// These colors follow the existing dark terminal theme in src/lib/terminalThemes.ts.
const ANSI: [u32; 16] = [
    0x1b1f27, 0xf06292, 0x4ec9b0, 0xd29922, 0x6cb6ff, 0xd2a8ff, 0x56d4dd, 0xc9d1d9, 0x6e7681,
    0xffa198, 0x56d4dd, 0xe3b341, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xf0f6fc,
];
pub(crate) const BACKGROUND: u32 = 0x0c0f17;
pub(crate) const FOREGROUND: u32 = 0xc9d1d9;

pub(super) fn default_color(index: usize) -> Rgb {
    match index {
        0..=15 => color(ANSI[index]),
        16..=231 => {
            const LEVEL: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let index = index - 16;
            Rgb {
                r: LEVEL[index / 36],
                g: LEVEL[index / 6 % 6],
                b: LEVEL[index % 6],
            }
        }
        232..=255 => {
            let level = 8 + (index - 232) as u8 * 10;
            Rgb {
                r: level,
                g: level,
                b: level,
            }
        }
        i if i == NamedColor::Background as usize => color(BACKGROUND),
        i if i == NamedColor::BrightForeground as usize => color(ANSI[15]),
        i if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&i) => {
            dim(color(ANSI[i - NamedColor::DimBlack as usize]))
        }
        i if i == NamedColor::DimForeground as usize => dim(color(FOREGROUND)),
        _ => color(FOREGROUND),
    }
}

pub(super) fn dim(rgb: Rgb) -> Rgb {
    let channel = |value: u8| (u16::from(value) * 2 / 3) as u8;
    Rgb {
        r: channel(rgb.r),
        g: channel(rgb.g),
        b: channel(rgb.b),
    }
}

fn color(value: u32) -> Rgb {
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}
