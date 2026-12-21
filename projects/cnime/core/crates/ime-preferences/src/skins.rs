//! The built-in skins (docs/154): the colours and the shape that the candidate window (TIP) and
//! the toolbar (host) share. Every skin carries a light and a dark tone; `Appearance::theme` picks
//! between them. Colours are `[red, green, blue]`.

pub type Color = [u8; 3];

/// 奶油宇宙: the cream paper, night-sky selection and planet mark (docs/109).
pub const SKIN_COSMIC: u8 = 0;
/// 素色: plain white or dark grey, what 统一工具条与候选主题 used to select.
pub const SKIN_PLAIN: u8 = 1;
/// 霜蓝: cold white and sapphire, small corners, hairlines between rows.
pub const SKIN_FROST: u8 = 2;
/// 墨白: paper white and ink black, square corners, an ink block as the selection.
pub const SKIN_INK: u8 = 3;
pub const SKINS: u8 = 4;
/// Names in settings order.
pub const SKIN_NAMES: [&str; SKINS as usize] = ["奶油宇宙", "素色", "霜蓝", "墨白"];

/// How the window manager rounds a window of this skin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowCorner {
    Round,
    RoundSmall,
    Square,
}

/// Logical (96-DPI) sizes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shape {
    pub window: WindowCorner,
    /// Corner radius of the selected candidate's highlight and its distance from the window edge.
    pub selection_radius: u8,
    pub selection_inset: u8,
    /// Corner radius of a drawn 中/英 badge and of the toolbar speed panel.
    pub badge_radius: u8,
    pub panel_radius: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolbarColors {
    pub surface: Color,
    pub border: Color,
    /// A one-pixel highlight under the top border.
    pub gloss: Option<Color>,
    pub text: Color,
    pub tools: Color,
    pub separator: Color,
    pub hover: Color,
    pub pressed: Color,
    /// 中文态矢量圆角徽章 `(fill, text)`；4 款皮肤全部为 `Some((fill, text))`。
    pub badge: Option<(Color, Color)>,
    /// 英文态 `EN` 矢量圆角徽章 `(fill, text)`：浅色 `Some(([0x3F, 0x3F, 0x46], [0xFF, 0xFF, 0xFF]))`，
    /// 深色 `Some(([0xCB, 0xD5, 0xE1], [0x11, 0x18, 0x27]))`。
    pub badge_en: Option<(Color, Color)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateColors {
    pub surface: Color,
    pub header_top: Color,
    pub header_bottom: Color,
    pub border: Color,
    /// The hairline under the header.
    pub separator: Color,
    /// Hairlines between candidate rows, when the skin has them.
    pub row_separator: Option<Color>,
    pub gloss: Option<Color>,
    pub text: Color,
    pub muted: Color,
    pub preedit: Color,
    pub selected: Color,
    pub selected_text: Color,
    /// 选中行左侧 3pt × 16pt 内嵌垂直指示微条颜色（与 `selected` 对比度 >= 3.0）。
    pub selection_indicator: Color,
    /// 选中行序号独立配色（与 `selected` 对比度 >= 4.5）。
    pub selection_index: Color,
}

/// The speed panel's 跟随皮肤 style: one colour per speed tier, slowest first, and how strongly the
/// panel, its border and the unlit parts take that colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedRamp {
    pub tiers: [Color; 5],
    pub panel_tint: f32,
    pub border_tint: f32,
    pub ghost: f32,
    pub bar_unlit: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub toolbar: ToolbarColors,
    /// Candidate window palette for this skin and tone (`Some` for all built-in skins).
    pub candidate: Option<CandidateColors>,
    pub speed: SpeedRamp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skin {
    pub shape: Shape,
    pub light: Tone,
    pub dark: Tone,
}

impl Skin {
    pub const fn tone(&self, dark: bool) -> &Tone {
        if dark { &self.dark } else { &self.light }
    }
}

/// An unknown id falls back to the cosmic skin.
pub fn skin(id: u8) -> &'static Skin {
    ALL.get(usize::from(id)).unwrap_or(&COSMIC)
}

const fn hex(value: u32) -> Color {
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

const BADGE_EN_LIGHT: (Color, Color) = (hex(0x3F3F46), hex(0xFFFFFF));
const BADGE_EN_DARK: (Color, Color) = (hex(0xCBD5E1), hex(0x111827));

const COSMIC: Skin = Skin {
    shape: Shape {
        window: WindowCorner::Round,
        selection_radius: 8,
        selection_inset: 6,
        badge_radius: 6,
        panel_radius: 5,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xFDFAF2),
            border: hex(0xE2D8C5),
            gloss: None,
            text: hex(0x231D16),
            tools: hex(0x5F503F),
            separator: hex(0xEDE4D3),
            hover: hex(0xF5EFE0),
            pressed: hex(0xEDE2CC),
            badge: Some((hex(0xB94420), hex(0xFFFFFF))),
            badge_en: Some(BADGE_EN_LIGHT),
        },
        candidate: Some(CandidateColors {
            surface: hex(0xFDFAF2),
            header_top: hex(0xFDF8EC),
            header_bottom: hex(0xFDFAF2),
            border: hex(0xE2D8C5),
            separator: hex(0xEDE4D3),
            row_separator: None,
            gloss: None,
            text: hex(0x231D16),
            muted: hex(0x7A6D5D),
            preedit: hex(0x5F503F),
            selected: hex(0xE9EFF9),
            selected_text: hex(0x16243D),
            selection_indicator: hex(0x2B5B9E),
            selection_index: hex(0x2B5B9E),
        }),
        // The selection's night-sky blue, turning to the ring's gold at the top tier.
        speed: SpeedRamp {
            tiers: [
                hex(0x4F78B0),
                hex(0x3F6FAE),
                hex(0x3565A6),
                hex(0x2A5591),
                hex(0xA86A08),
            ],
            panel_tint: 0.06,
            border_tint: 0.3,
            ghost: 0.09,
            bar_unlit: 0.14,
        },
    },
    dark: Tone {
        toolbar: ToolbarColors {
            surface: hex(0x181D2B),
            border: hex(0x2D354B),
            gloss: None,
            text: hex(0xF3EFE6),
            tools: hex(0xCFC7B8),
            separator: hex(0x262E42),
            hover: hex(0x22293C),
            pressed: hex(0x2E3750),
            badge: Some((hex(0xC84E28), hex(0xFFFFFF))),
            badge_en: Some(BADGE_EN_DARK),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x181D2B),
            header_top: hex(0x1D2334),
            header_bottom: hex(0x181D2B),
            border: hex(0x2D354B),
            separator: hex(0x262E42),
            row_separator: None,
            gloss: None,
            text: hex(0xF3EFE6),
            muted: hex(0x8D98B0),
            preedit: hex(0xE6C682),
            selected: hex(0x262F44),
            selected_text: hex(0xF8F4EB),
            selection_indicator: hex(0xF2CE86),
            selection_index: hex(0xF2CE86),
        }),
        speed: SpeedRamp {
            tiers: [
                hex(0x8A92A8),
                hex(0xB5B3AC),
                hex(0xDCCFAE),
                hex(0xF7E0A6),
                hex(0xF1B43C),
            ],
            panel_tint: 0.08,
            border_tint: 0.35,
            ghost: 0.1,
            bar_unlit: 0.16,
        },
    },
};

const PLAIN: Skin = Skin {
    shape: Shape {
        window: WindowCorner::Round,
        selection_radius: 7,
        selection_inset: 6,
        badge_radius: 6,
        panel_radius: 5,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xFFFFFF),
            border: hex(0xDFDDD7),
            gloss: None,
            text: hex(0x18181B),
            tools: hex(0x3F3F46),
            separator: hex(0xECEAE5),
            hover: hex(0xF4F3EF),
            pressed: hex(0xEAE8E2),
            badge: Some((hex(0x18181B), hex(0xFFFFFF))),
            badge_en: Some(BADGE_EN_LIGHT),
        },
        // A quiet neutral tint as the selection: the plain skin takes no brand colour.
        candidate: Some(CandidateColors {
            surface: hex(0xFFFFFF),
            header_top: hex(0xFFFFFF),
            header_bottom: hex(0xFFFFFF),
            border: hex(0xDFDDD7),
            separator: hex(0xECEAE5),
            row_separator: None,
            gloss: None,
            text: hex(0x18181B),
            muted: hex(0x71717A),
            preedit: hex(0x3F3F46),
            selected: hex(0xF1F0EC),
            selected_text: hex(0x18181B),
            selection_indicator: hex(0x18181B),
            selection_index: hex(0x18181B),
        }),
        speed: SpeedRamp {
            tiers: [
                hex(0x7A7874),
                hex(0x62605D),
                hex(0x4A4947),
                hex(0x333231),
                hex(0x282827),
            ],
            panel_tint: 0.0,
            border_tint: 0.3,
            ghost: 0.09,
            bar_unlit: 0.15,
        },
    },
    dark: Tone {
        toolbar: ToolbarColors {
            surface: hex(0x1A1C21),
            border: hex(0x2E323B),
            gloss: None,
            text: hex(0xF2F4F8),
            tools: hex(0xD1D5DF),
            separator: hex(0x282B33),
            hover: hex(0x252830),
            pressed: hex(0x303540),
            badge: Some((hex(0xE5E7EB), hex(0x18181B))),
            badge_en: Some(BADGE_EN_DARK),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x1A1C21),
            header_top: hex(0x1A1C21),
            header_bottom: hex(0x1A1C21),
            border: hex(0x2E323B),
            separator: hex(0x282B33),
            row_separator: None,
            gloss: None,
            text: hex(0xF2F4F8),
            muted: hex(0x8E96A4),
            preedit: hex(0xD1D5DF),
            selected: hex(0x282C36),
            selected_text: hex(0xFFFFFF),
            selection_indicator: hex(0xE5E7EB),
            selection_index: hex(0xFFFFFF),
        }),
        speed: SpeedRamp {
            tiers: [
                hex(0x8E8C88),
                hex(0xACAAA5),
                hex(0xC9C6C1),
                hex(0xE2DFDA),
                hex(0xF2EFEA),
            ],
            panel_tint: 0.0,
            border_tint: 0.3,
            ghost: 0.1,
            bar_unlit: 0.16,
        },
    },
};

const FROST: Skin = Skin {
    shape: Shape {
        window: WindowCorner::RoundSmall,
        selection_radius: 6,
        selection_inset: 5,
        badge_radius: 5,
        panel_radius: 4,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xF5F9FF),
            border: hex(0xCFE0F7),
            gloss: Some(hex(0xFFFFFF)),
            text: hex(0x101C2E),
            tools: hex(0x3B4B62),
            separator: hex(0xDDE8F8),
            hover: hex(0xE8F1FD),
            pressed: hex(0xD6E5FB),
            badge: Some((hex(0x1D5FD6), hex(0xFFFFFF))),
            badge_en: Some(BADGE_EN_LIGHT),
        },
        candidate: Some(CandidateColors {
            surface: hex(0xF5F9FF),
            header_top: hex(0xEFF5FE),
            header_bottom: hex(0xF5F9FF),
            border: hex(0xCFE0F7),
            separator: hex(0xDDE8F8),
            row_separator: Some(hex(0xE3ECF8)),
            gloss: Some(hex(0xFFFFFF)),
            text: hex(0x101C2E),
            muted: hex(0x5F728C),
            preedit: hex(0x1D4FBF),
            selected: hex(0xE5EFFD),
            selected_text: hex(0x0F254A),
            selection_indicator: hex(0x1D5FD6),
            selection_index: hex(0x1D5FD6),
        }),
        // Blue only: deeper with speed, violet from 180 units a minute.
        speed: SpeedRamp {
            tiers: [
                hex(0x4674BE),
                hex(0x2F66CF),
                hex(0x1D4FBF),
                hex(0x183F9E),
                hex(0x6A3FD0),
            ],
            panel_tint: 0.06,
            border_tint: 0.3,
            ghost: 0.09,
            bar_unlit: 0.14,
        },
    },
    dark: Tone {
        toolbar: ToolbarColors {
            surface: hex(0x111827),
            border: hex(0x233759),
            gloss: Some(hex(0x203252)),
            text: hex(0xE8F0FA),
            tools: hex(0xB7C5D9),
            separator: hex(0x1D2F4D),
            hover: hex(0x1A263D),
            pressed: hex(0x22355C),
            badge: Some((hex(0x1D5FD6), hex(0xFFFFFF))),
            badge_en: Some(BADGE_EN_DARK),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x111827),
            header_top: hex(0x152036),
            header_bottom: hex(0x111827),
            border: hex(0x233759),
            separator: hex(0x1D2F4D),
            row_separator: Some(hex(0x1A263C)),
            gloss: Some(hex(0x203252)),
            text: hex(0xE8F0FA),
            muted: hex(0x8395B0),
            preedit: hex(0x7AB3FF),
            selected: hex(0x1E355E),
            selected_text: hex(0xFFFFFF),
            selection_indicator: hex(0x60A5FA),
            selection_index: hex(0x93C5FD),
        }),
        speed: SpeedRamp {
            tiers: [
                hex(0x5F86CC),
                hex(0x6FA0F0),
                hex(0x8DB8FF),
                hex(0xB4D0FF),
                hex(0xB79CFF),
            ],
            panel_tint: 0.1,
            border_tint: 0.4,
            ghost: 0.1,
            bar_unlit: 0.16,
        },
    },
};

const INK: Skin = Skin {
    shape: Shape {
        window: WindowCorner::Square,
        selection_radius: 2,
        selection_inset: 5,
        badge_radius: 2,
        panel_radius: 2,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xFAF8F4),
            border: hex(0x181817),
            gloss: None,
            text: hex(0x181817),
            tools: hex(0x3A3835),
            separator: hex(0xD4D0C8),
            hover: hex(0xEEEBE3),
            pressed: hex(0xDFDBD1),
            badge: Some((hex(0x181817), hex(0xFAF8F4))),
            badge_en: Some(BADGE_EN_LIGHT),
        },
        candidate: Some(CandidateColors {
            surface: hex(0xFAF8F4),
            header_top: hex(0xFAF8F4),
            header_bottom: hex(0xFAF8F4),
            border: hex(0x181817),
            separator: hex(0xD4D0C8),
            row_separator: None,
            gloss: None,
            text: hex(0x181817),
            muted: hex(0x736F68),
            preedit: hex(0x3A3835),
            selected: hex(0x181817),
            selected_text: hex(0xFAF8F4),
            selection_indicator: hex(0xD4552B),
            selection_index: hex(0xF2CE86),
        }),
        // Ink that thickens with speed, cinnabar from 180 units a minute.
        speed: SpeedRamp {
            tiers: [
                hex(0x77736B),
                hex(0x5A5751),
                hex(0x3A3835),
                hex(0x1D1C1A),
                hex(0xC8421F),
            ],
            panel_tint: 0.0,
            border_tint: 0.32,
            ghost: 0.09,
            bar_unlit: 0.15,
        },
    },
    dark: Tone {
        toolbar: ToolbarColors {
            surface: hex(0x151514),
            border: hex(0x636058),
            gloss: None,
            text: hex(0xEFECE4),
            tools: hex(0xC9C5BB),
            separator: hex(0x2E2D2A),
            hover: hex(0x242321),
            pressed: hex(0x34322E),
            badge: Some((hex(0xFAF8F4), hex(0x151514))),
            badge_en: Some(BADGE_EN_DARK),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x151514),
            header_top: hex(0x151514),
            header_bottom: hex(0x151514),
            border: hex(0x636058),
            separator: hex(0x2E2D2A),
            row_separator: None,
            gloss: None,
            text: hex(0xEFECE4),
            muted: hex(0x918D84),
            preedit: hex(0xDCD8CE),
            selected: hex(0xFAF8F4),
            selected_text: hex(0x151514),
            selection_indicator: hex(0xB94420),
            selection_index: hex(0xB94420),
        }),
        speed: SpeedRamp {
            tiers: [
                hex(0x8F8B82),
                hex(0xB0ACA2),
                hex(0xCFCBC1),
                hex(0xECE9E1),
                hex(0xFF7A4D),
            ],
            panel_tint: 0.0,
            border_tint: 0.32,
            ghost: 0.1,
            bar_unlit: 0.16,
        },
    },
};

const ALL: [Skin; SKINS as usize] = [COSMIC, PLAIN, FROST, INK];

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance([red, green, blue]: Color) -> f32 {
        let linear = |channel: u8| {
            let value = f32::from(channel) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_skin_has_a_name_and_an_unknown_id_falls_back_to_cosmic() {
        assert_eq!(SKIN_NAMES.len(), usize::from(SKINS));
        assert_eq!(skin(SKIN_COSMIC).shape, Shape {
            window: WindowCorner::Round,
            selection_radius: 8,
            selection_inset: 6,
            badge_radius: 6,
            panel_radius: 5,
        });
        assert_eq!(skin(SKIN_PLAIN).shape, Shape {
            window: WindowCorner::Round,
            selection_radius: 7,
            selection_inset: 6,
            badge_radius: 6,
            panel_radius: 5,
        });
        assert_eq!(skin(SKIN_FROST).shape, Shape {
            window: WindowCorner::RoundSmall,
            selection_radius: 6,
            selection_inset: 5,
            badge_radius: 5,
            panel_radius: 4,
        });
        assert_eq!(skin(SKIN_INK).shape, Shape {
            window: WindowCorner::Square,
            selection_radius: 2,
            selection_inset: 5,
            badge_radius: 2,
            panel_radius: 2,
        });
        assert_eq!(skin(200), skin(SKIN_COSMIC));
        for id in 0..SKINS {
            for dark in [false, true] {
                let tone = skin(id).tone(dark);
                assert!(tone.toolbar.badge.is_some(), "{id} {dark}");
                assert!(tone.toolbar.badge_en.is_some(), "{id} {dark}");
                assert!(tone.candidate.is_some(), "{id} {dark}");
            }
        }
    }

    #[test]
    fn text_stays_readable_on_every_skin_in_both_tones() {
        for id in 0..SKINS {
            for dark in [false, true] {
                let tone = skin(id).tone(dark);
                let bar = &tone.toolbar;
                assert!(contrast(bar.text, bar.surface) >= 7.0, "{id} {dark} bar.text");
                assert!(contrast(bar.tools, bar.surface) >= 4.5, "{id} {dark} bar.tools");
                let (fill, text) = bar.badge.expect("all skins define toolbar.badge");
                assert!(contrast(text, fill) >= 4.5, "{id} {dark} badge text/fill");
                assert!(contrast(fill, bar.surface) >= 3.0, "{id} {dark} badge fill/surface");
                let (en_fill, en_text) = bar.badge_en.expect("all skins define toolbar.badge_en");
                assert!(contrast(en_text, en_fill) >= 4.5, "{id} {dark} badge_en text/fill");
                assert!(
                    contrast(en_fill, bar.surface) >= 3.0,
                    "{id} {dark} badge_en fill/surface"
                );
                let candidate = tone.candidate.expect("all skins define candidate colors");
                assert!(
                    contrast(candidate.text, candidate.surface) >= 7.0,
                    "{id} {dark} candidate.text"
                );
                assert!(
                    contrast(candidate.muted, candidate.surface) >= 3.0,
                    "{id} {dark} candidate.muted"
                );
                assert!(
                    contrast(candidate.preedit, candidate.surface) >= 4.5,
                    "{id} {dark} candidate.preedit"
                );
                assert!(
                    contrast(candidate.selected_text, candidate.selected) >= 4.5,
                    "{id} {dark} candidate.selected_text"
                );
                assert!(
                    contrast(candidate.selection_indicator, candidate.selected) >= 3.0,
                    "{id} {dark} candidate.selection_indicator"
                );
                assert!(
                    contrast(candidate.selection_index, candidate.selected) >= 4.5,
                    "{id} {dark} candidate.selection_index"
                );
                // Speed digits in every tier against the toolbar they sit on.
                for tier in tone.speed.tiers {
                    assert!(contrast(tier, bar.surface) >= 3.5, "{id} {dark} {tier:?}");
                }
            }
        }
    }
}
