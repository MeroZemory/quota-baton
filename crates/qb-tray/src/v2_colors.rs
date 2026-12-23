//! SPEC-v2 section 3. One palette for HWND, WIC, menus and shell semantics.
use super::v2::Tone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);
pub(crate) const PACE_EDGE: Rgb = Rgb::hex(0x3d4148);
pub(crate) const GOAL_TICK: Rgb = Rgb::hex(0x30e5d1);
pub(crate) const CREDIT_TICK: Rgb = Rgb::hex(0xff80ce);
pub(crate) const PACE_TICK: Rgb = Rgb::hex(0xffffff);
impl Rgb {
    pub const fn hex(rgb: u32) -> Self {
        Self((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub surface: Rgb,
    pub footer: Rgb,
    pub popup: Rgb,
    pub border: Rgb,
    pub popup_border: Rgb,
    pub text: Rgb,
    pub secondary: Rgb,
    pub disabled: Rgb,
    pub divider: Rgb,
    pub track: Rgb,
    pub bars: [Rgb; 4],
    pub dots: [Rgb; 4],
    pub chips: [(Rgb, Rgb); 5],
    pub warning: Rgb,
    pub bad: Rgb,
    pub accent: Rgb,
    pub on_accent: Rgb,
    pub button: Rgb,
    pub button_border: Rgb,
    pub check_border: Rgb,
    pub focus_outer: Rgb,
    pub focus_inner: Rgb,
    pub dark: bool,
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        let c = Rgb::hex;
        if dark {
            Self {
                surface: c(0x172928),
                footer: c(0x10201e),
                popup: c(0x1d3331),
                border: c(0x354b5f),
                popup_border: c(0x4b6276),
                text: c(0xf0f5fa),
                secondary: c(0xb2c6d8),
                disabled: c(0x8096aa),
                divider: c(0x304459),
                track: c(0x354b5f),
                bars: [c(0x4ac7b4), c(0xefb655), c(0xff8076), c(0x8096aa)],
                dots: [c(0x52d6bd), c(0xefb655), c(0xff8076), c(0x8b9eaf)],
                chips: [
                    (c(0x20463d), c(0x88dfc2)),
                    (c(0x493719), c(0xf7c16a)),
                    (c(0x532c33), c(0xffada6)),
                    (c(0x2a3b4d), c(0xc3d1df)),
                    (c(0xd3dfec), c(0x142e29)),
                ],
                warning: c(0xf7c16a),
                bad: c(0xffada6),
                accent: c(0x88dfc2),
                on_accent: c(0),
                button: c(0x24384a),
                button_border: c(0x4a6279),
                check_border: c(0xa4b9cd),
                focus_outer: c(0xffffff),
                focus_inner: c(0),
                dark,
            }
        } else {
            Self {
                surface: c(0xffffff),
                footer: c(0xf3f6f5),
                popup: c(0xffffff),
                border: c(0xcbd7e2),
                popup_border: c(0xbdcddd),
                text: c(0x142e29),
                secondary: c(0x526b65),
                disabled: c(0x8496a7),
                divider: c(0xe1e9f0),
                track: c(0xdfe8ef),
                bars: [c(0x08786e), c(0xa96509), c(0xc03832), c(0x8496a7)],
                dots: [c(0x08786e), c(0xa96509), c(0xc03832), c(0x6c8296)],
                chips: [
                    (c(0xdcece5), c(0x00684f)),
                    (c(0xfff0d2), c(0x86500a)),
                    (c(0xffebe9), c(0xae2c26)),
                    (c(0xedf2f7), c(0x44596e)),
                    (c(0x34495e), c(0xffffff)),
                ],
                warning: c(0x86500a),
                bad: c(0xae2c26),
                accent: c(0x00684f),
                on_accent: c(0xffffff),
                button: c(0xf8fafd),
                button_border: c(0xc4d1dd),
                check_border: c(0x8b9eaf),
                focus_outer: c(0),
                focus_inner: c(0xffffff),
                dark,
            }
        }
    }
    /// Fill and edge of a provider's heading band, mixed like `.ghead` in the app window's style sheet.
    pub fn group(self, provider: &str) -> (Rgb, Rgb) {
        let tint = match (provider, self.dark) {
            ("claude", false) => Rgb::hex(0xc15f3c),
            ("claude", true) => Rgb::hex(0xe07a52),
            ("codex", false) => Rgb::hex(0x3f6fd8),
            ("codex", true) => Rgb::hex(0x5b8def),
            _ => self.disabled,
        };
        let mix = |percent: u32| {
            let one =
                |a: u8, b: u8| ((a as u32 * percent + b as u32 * (100 - percent)) / 100) as u8;
            Rgb(
                one(tint.0, self.surface.0),
                one(tint.1, self.surface.1),
                one(tint.2, self.surface.2),
            )
        };
        (mix(15), mix(38))
    }
    pub fn chip(self, tone: Tone) -> (Rgb, Rgb) {
        self.chips[match tone {
            Tone::Use => 0,
            Tone::Warn => 1,
            Tone::Bad => 2,
            Tone::Limit => 4,
            _ => 3,
        }]
    }
    pub fn tone(self, tone: Tone) -> Rgb {
        match tone {
            Tone::Use => self.accent,
            Tone::Warn => self.warning,
            Tone::Bad => self.bad,
            Tone::Limit => self.chip(Tone::Limit).1,
            Tone::Off | Tone::Secondary => self.secondary,
            Tone::Ok => self.dots[0],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_opt_in_dark_and_single_meaning_chip_tokens() {
        let light = Palette::new(false);
        let dark = Palette::new(true);
        assert_eq!(light.surface, Rgb::hex(0xffffff));
        assert_eq!(dark.surface, Rgb::hex(0x172928));
        assert_eq!(light.bars[0], Rgb::hex(0x08786e));
        assert_eq!(dark.bars[0], Rgb::hex(0x4ac7b4));
        assert_eq!(
            light.chip(Tone::Limit),
            (Rgb::hex(0x34495e), Rgb::hex(0xffffff))
        );
        assert_eq!(
            dark.chip(Tone::Limit),
            (Rgb::hex(0xd3dfec), Rgb::hex(0x142e29))
        );
        for p in [light, dark] {
            assert_eq!(p.chip(Tone::Use).1, p.accent);
            assert_eq!(p.chip(Tone::Warn).1, p.warning);
            assert_eq!(p.chip(Tone::Bad).1, p.bad);
            assert_ne!(p.chip(Tone::Off), p.chip(Tone::Bad));
        }
    }
}
