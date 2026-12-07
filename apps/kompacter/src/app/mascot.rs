//! The mascot's color, and the app colors that follow it.
//!
//! "blue" ("Classic") is the original look: the blob keeps its pre-drawn images and the
//! theme its own accents (blue in Kompacter style, blurple in Discord style). Any other
//! color tints
//! the blob at run time (frontend/blob-mask.png colorized, frontend/blob-tone.png over it;
//! see tools/art.py) and replaces the accent in both styles.

use slint::Color;

pub struct Mascot {
    /// Saved in settings.json; never rename one.
    pub id: &'static str,
    pub name: &'static str,
    /// Body color in light and dark themes (the middle of its gradient).
    pub body: u32,
    pub body_dark: u32,
    /// Buttons and highlights, with white text on them (both at least 4.5:1).
    pub accent: u32,
    pub accent_hover: u32,
    /// Links and accent-colored text on the light and dark card (at least 4.5:1).
    pub text: u32,
    pub text_dark: u32,
}

/// The choices, in the order Settings shows them. The first is the default.
pub const MASCOTS: [Mascot; 9] = [
    Mascot {
        id: "blue",
        name: "Classic",
        body: 0x9cc4ff,
        body_dark: 0x7aa9ff,
        accent: 0x0071e3,
        accent_hover: 0x0063c7,
        text: 0x0066cc,
        text_dark: 0x4da3ff,
    },
    Mascot {
        id: "pink",
        name: "Pink",
        body: 0xff8fc6,
        body_dark: 0xf772b0,
        accent: 0xd1307a,
        accent_hover: 0xb52867,
        text: 0xc2185b,
        text_dark: 0xff7eb6,
    },
    Mascot {
        id: "purple",
        name: "Purple",
        body: 0xb994ff,
        body_dark: 0x9d70f5,
        accent: 0x7a45d6,
        accent_hover: 0x6738bd,
        text: 0x6f3fd1,
        text_dark: 0xb99aff,
    },
    Mascot {
        id: "green",
        name: "Green",
        body: 0x7fd99c,
        body_dark: 0x52c27a,
        accent: 0x1a8048,
        accent_hover: 0x156b3c,
        text: 0x18794a,
        text_dark: 0x5fd98c,
    },
    Mascot {
        id: "teal",
        name: "Teal",
        body: 0x6fd4cd,
        body_dark: 0x3dbab2,
        accent: 0x0c7f79,
        accent_hover: 0x096a65,
        text: 0x0b7a74,
        text_dark: 0x4fd6cd,
    },
    Mascot {
        id: "gold",
        name: "Gold",
        body: 0xffd25c,
        body_dark: 0xf5bd30,
        accent: 0x9a6500,
        accent_hover: 0x825500,
        text: 0x8a5a00,
        text_dark: 0xffd34d,
    },
    Mascot {
        id: "orange",
        name: "Orange",
        body: 0xffab66,
        body_dark: 0xf78f3e,
        accent: 0xc2530a,
        accent_hover: 0xa54608,
        text: 0xb34700,
        text_dark: 0xffa65c,
    },
    Mascot {
        id: "red",
        name: "Red",
        body: 0xff8c85,
        body_dark: 0xf26a62,
        accent: 0xd12c26,
        accent_hover: 0xb3241f,
        text: 0xc4231c,
        text_dark: 0xff7d75,
    },
    Mascot {
        id: "graphite",
        name: "Graphite",
        body: 0xb8bdc6,
        body_dark: 0x8d939e,
        accent: 0x565b64,
        accent_hover: 0x474b53,
        text: 0x4a4f57,
        text_dark: 0xc4c8d0,
    },
];

/// Index of a saved id (unknown ids, e.g. from a newer version, fall back to the default).
pub fn index(id: &str) -> usize {
    MASCOTS.iter().position(|m| m.id == id).unwrap_or(0)
}

pub fn color(rgb: u32) -> Color {
    Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(rgb: u32) -> f64 {
        let channel = |shift: u32| {
            let c = ((rgb >> shift) & 0xff) as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn default_is_the_original_blue() {
        assert_eq!(MASCOTS[0].id, "blue");
        assert_eq!(index(""), 0);
        assert_eq!(index("from-the-future"), 0);
        assert_eq!(index("pink"), 1);
    }

    #[test]
    fn ids_are_unique() {
        for (i, m) in MASCOTS.iter().enumerate() {
            assert_eq!(index(m.id), i, "{}", m.id);
        }
    }

    /// WCAG AA (4.5:1) for white on the accent, and for accent text on every card
    /// background (Kompacter light and dark, Discord light, ash, dark and onyx).
    #[test]
    fn colors_stay_readable() {
        const WHITE: u32 = 0xffffff;
        for m in &MASCOTS {
            assert!(contrast(WHITE, m.accent) >= 4.5, "{} accent", m.id);
            assert!(contrast(WHITE, m.accent_hover) >= 4.5, "{} hover", m.id);
            for bg in [0xfafafc, 0xffffff] {
                assert!(contrast(m.text, bg) >= 4.5, "{} text on {bg:06x}", m.id);
            }
            for bg in [0x2c2c30, 0x323339, 0x1f2024, 0x0c0c0e] {
                assert!(
                    contrast(m.text_dark, bg) >= 4.5,
                    "{} dark text on {bg:06x}",
                    m.id
                );
            }
        }
    }
}
