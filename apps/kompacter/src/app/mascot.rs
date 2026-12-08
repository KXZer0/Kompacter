//! The mascot's color, and the app colors that follow it.
//!
//! Each style has its own mascot, pre-drawn: Kompacter's blue ("Classic") and Discord's
//! blurple (frontend/blob-*.png). With its own mascot a style keeps its hand-picked accents;
//! any other choice brings its accents along. The other colors tint the blob at run time:
//! frontend/blob-mask.png colorized, with frontend/blob-tone.png over it (see tools/art.py).
//! Every tint shares those two images, and they are loaded only while a tinted blob shows,
//! so a color costs nothing but its row below.

use slint::Color;

/// How the blob is drawn: `Theme.mascot-look` in frontend/theme.slint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// Kompacter's pre-drawn blue blob.
    Kompacter = 0,
    /// Discord's pre-drawn blurple blob.
    Discord = 1,
    /// The shared mask and tone images, the mask in the body color.
    Tinted = 2,
}

pub struct Mascot {
    /// Saved in settings.json; never rename one.
    pub id: &'static str,
    pub name: &'static str,
    pub look: Look,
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

/// Kompacter style's own mascot, and Discord style's.
pub const CLASSIC: usize = 0;
pub const DISCORD: usize = 1;

/// The choices, in the order Settings shows them.
pub const MASCOTS: [Mascot; 9] = [
    Mascot {
        id: "blue",
        name: "Classic",
        look: Look::Kompacter,
        body: 0x9cc4ff,
        body_dark: 0x7aa9ff,
        accent: 0x0071e3,
        accent_hover: 0x0063c7,
        text: 0x0066cc,
        text_dark: 0x4da3ff,
    },
    // Discord style's own colors (frontend/theme.slint), its blob from tools/art.py.
    Mascot {
        id: "discord",
        name: "Discord",
        look: Look::Discord,
        body: 0x9aa4ff,
        body_dark: 0x8891f2,
        accent: 0x4752c4,
        accent_hover: 0x3c45a8,
        text: 0x4752c4,
        text_dark: 0xa5acff,
    },
    Mascot {
        id: "pink",
        name: "Pink",
        look: Look::Tinted,
        body: 0xff8fc6,
        body_dark: 0xf772b0,
        accent: 0xd1307a,
        accent_hover: 0xb52867,
        text: 0xc2185b,
        text_dark: 0xff7eb6,
    },
    Mascot {
        id: "green",
        name: "Green",
        look: Look::Tinted,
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
        look: Look::Tinted,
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
        look: Look::Tinted,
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
        look: Look::Tinted,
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
        look: Look::Tinted,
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
        look: Look::Tinted,
        body: 0xb8bdc6,
        body_dark: 0x8d939e,
        accent: 0x565b64,
        accent_hover: 0x474b53,
        text: 0x4a4f57,
        text_dark: 0xc4c8d0,
    },
];

/// The mascot shown: the saved id, or the style's own when none is saved (or the id is
/// unknown, e.g. from a newer version).
pub fn resolve(id: &str, discord: bool) -> usize {
    MASCOTS
        .iter()
        .position(|m| !id.is_empty() && m.id == id)
        .unwrap_or(own(discord))
}

pub fn own(discord: bool) -> usize {
    if discord {
        DISCORD
    } else {
        CLASSIC
    }
}

/// What Settings saves when `i` is picked: nothing for the style's own, so that one keeps
/// following the style.
pub fn saved_id(i: usize, discord: bool) -> &'static str {
    if i == own(discord) {
        ""
    } else {
        MASCOTS[i].id
    }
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
    fn each_style_defaults_to_its_own() {
        assert_eq!(MASCOTS[CLASSIC].look, Look::Kompacter);
        assert_eq!(MASCOTS[DISCORD].look, Look::Discord);
        assert_eq!(resolve("", false), CLASSIC);
        assert_eq!(resolve("", true), DISCORD);
        assert_eq!(resolve("from-the-future", true), DISCORD);
        // A choice stays whatever the style.
        assert_eq!(resolve("blue", true), CLASSIC);
        assert_eq!(resolve("discord", false), DISCORD);
        assert_eq!(MASCOTS[resolve("pink", false)].id, "pink");
    }

    #[test]
    fn picking_the_style_s_own_saves_nothing() {
        assert_eq!(saved_id(CLASSIC, false), "");
        assert_eq!(saved_id(DISCORD, true), "");
        assert_eq!(saved_id(CLASSIC, true), "blue");
        assert_eq!(saved_id(DISCORD, false), "discord");
        assert_eq!(saved_id(2, true), MASCOTS[2].id);
    }

    #[test]
    fn ids_are_unique_and_only_the_others_are_tinted() {
        for (i, m) in MASCOTS.iter().enumerate() {
            assert_eq!(resolve(m.id, false), i, "{}", m.id);
            assert_eq!(
                m.look == Look::Tinted,
                i != CLASSIC && i != DISCORD,
                "{}",
                m.id
            );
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
