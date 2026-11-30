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
    /// Fill and text of a drawn 中/英 badge; `None` keeps the orange and blue icons.
    pub badge: Option<(Color, Color)>,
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
    /// `None` for the cosmic skin, whose candidate colours come from the generation's skin file
    /// and its night palette.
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

const ROUND: Shape = Shape {
    window: WindowCorner::Round,
    selection_radius: 8,
    selection_inset: 6,
    badge_radius: 6,
    panel_radius: 5,
};

const COSMIC: Skin = Skin {
    shape: ROUND,
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xFFF9EF),
            border: hex(0xE9D6AF),
            gloss: None,
            text: hex(0x2B211A),
            tools: hex(0x5C4A3A),
            separator: hex(0xEBDDBD),
            hover: hex(0xFAF0DC),
            pressed: hex(0xFBE3D0),
            badge: None,
        },
        candidate: None,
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
            surface: hex(0x1B1F2C),
            border: hex(0x363D55),
            gloss: None,
            text: hex(0xF2E9DA),
            tools: hex(0xCFC7B8),
            separator: hex(0x2D3348),
            hover: hex(0x262B3B),
            pressed: hex(0x45302E),
            badge: None,
        },
        candidate: None,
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
    shape: ROUND,
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xFFFFFF),
            border: hex(0xDAD8D5),
            gloss: None,
            text: hex(0x282827),
            tools: hex(0x424241),
            separator: hex(0xE8E6E3),
            hover: hex(0xF7F3F0),
            pressed: hex(0xFCE8E0),
            badge: None,
        },
        // A quiet neutral tint as the selection: the plain skin takes no brand colour.
        candidate: Some(CandidateColors {
            surface: hex(0xFFFFFF),
            header_top: hex(0xFFFFFF),
            header_bottom: hex(0xFFFFFF),
            border: hex(0xDAD8D5),
            separator: hex(0xECEAE6),
            row_separator: None,
            gloss: None,
            text: hex(0x282827),
            muted: hex(0x7A7874),
            preedit: hex(0x282827),
            selected: hex(0xE7EDF7),
            selected_text: hex(0x282827),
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
            surface: hex(0x262626),
            border: hex(0x4D4D4C),
            gloss: None,
            text: hex(0xF2EFEA),
            tools: hex(0xD8D5D0),
            separator: hex(0x424241),
            hover: hex(0x353331),
            pressed: hex(0x4D332B),
            badge: None,
        },
        candidate: Some(CandidateColors {
            surface: hex(0x262626),
            header_top: hex(0x262626),
            header_bottom: hex(0x262626),
            border: hex(0x4D4D4C),
            separator: hex(0x383837),
            row_separator: None,
            gloss: None,
            text: hex(0xF2EFEA),
            muted: hex(0xACAAA5),
            preedit: hex(0xF2EFEA),
            selected: hex(0x373F4F),
            selected_text: hex(0xF2EFEA),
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
        selection_radius: 3,
        selection_inset: 4,
        badge_radius: 3,
        panel_radius: 3,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xF6F9FD),
            border: hex(0xBCCBE0),
            gloss: Some(hex(0xFFFFFF)),
            text: hex(0x101C2E),
            tools: hex(0x3B4B62),
            separator: hex(0xD2DDEC),
            hover: hex(0xE9F0FA),
            pressed: hex(0xD5E2F7),
            badge: Some((hex(0x1D4FBF), hex(0xFFFFFF))),
        },
        candidate: Some(CandidateColors {
            surface: hex(0xF6F9FD),
            header_top: hex(0xEAF1FA),
            header_bottom: hex(0xF6F9FD),
            border: hex(0xBCCBE0),
            separator: hex(0xD2DDEC),
            row_separator: Some(hex(0xE3EAF4)),
            gloss: Some(hex(0xFFFFFF)),
            text: hex(0x101C2E),
            muted: hex(0x6A7B93),
            preedit: hex(0x24467F),
            selected: hex(0x1D4FBF),
            selected_text: hex(0xFFFFFF),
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
            surface: hex(0x121A28),
            border: hex(0x2D3E5A),
            gloss: Some(hex(0x243352)),
            text: hex(0xE6EEF9),
            tools: hex(0xB7C5D9),
            separator: hex(0x233250),
            hover: hex(0x1B2638),
            pressed: hex(0x22355C),
            badge: Some((hex(0x2A62D6), hex(0xFFFFFF))),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x121A28),
            header_top: hex(0x1A2740),
            header_bottom: hex(0x121A28),
            border: hex(0x2D3E5A),
            separator: hex(0x233250),
            row_separator: Some(hex(0x1B2638)),
            gloss: Some(hex(0x243352)),
            text: hex(0xE6EEF9),
            muted: hex(0x7D8EA8),
            preedit: hex(0xA9C4F2),
            selected: hex(0x2A62D6),
            selected_text: hex(0xFFFFFF),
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
        selection_radius: 1,
        selection_inset: 5,
        badge_radius: 1,
        panel_radius: 1,
    },
    light: Tone {
        toolbar: ToolbarColors {
            surface: hex(0xF5F4F0),
            border: hex(0x1D1C1A),
            gloss: None,
            text: hex(0x1D1C1A),
            tools: hex(0x3A3835),
            separator: hex(0xD2CFC7),
            hover: hex(0xE9E7E0),
            pressed: hex(0xD9D6CD),
            badge: Some((hex(0x1D1C1A), hex(0xF5F4F0))),
        },
        candidate: Some(CandidateColors {
            surface: hex(0xF5F4F0),
            header_top: hex(0xF5F4F0),
            header_bottom: hex(0xF5F4F0),
            border: hex(0x1D1C1A),
            separator: hex(0xD2CFC7),
            row_separator: None,
            gloss: None,
            text: hex(0x1D1C1A),
            muted: hex(0x86827A),
            preedit: hex(0x4A4741),
            selected: hex(0x1D1C1A),
            selected_text: hex(0xF5F4F0),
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
            surface: hex(0x1A1917),
            border: hex(0x5A574F),
            gloss: None,
            text: hex(0xECE9E1),
            tools: hex(0xC9C5BB),
            separator: hex(0x34322E),
            hover: hex(0x2A2825),
            pressed: hex(0x3A3733),
            badge: Some((hex(0xECE9E1), hex(0x1A1917))),
        },
        candidate: Some(CandidateColors {
            surface: hex(0x1A1917),
            header_top: hex(0x1A1917),
            header_bottom: hex(0x1A1917),
            border: hex(0x5A574F),
            separator: hex(0x34322E),
            row_separator: None,
            gloss: None,
            text: hex(0xECE9E1),
            muted: hex(0x8F8B82),
            preedit: hex(0xC4C0B6),
            selected: hex(0xECE9E1),
            selected_text: hex(0x1A1917),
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
        assert_eq!(skin(SKIN_INK).shape.window, WindowCorner::Square);
        assert_eq!(skin(SKIN_FROST).shape.window, WindowCorner::RoundSmall);
        assert_eq!(skin(200), skin(SKIN_COSMIC));
        // The existing two keep the large corners and the icon badges.
        for id in [SKIN_COSMIC, SKIN_PLAIN] {
            assert_eq!(skin(id).shape, ROUND);
            assert!(skin(id).light.toolbar.badge.is_none());
            assert!(skin(id).dark.toolbar.badge.is_none());
        }
        assert!(skin(SKIN_COSMIC).light.candidate.is_none());
    }

    #[test]
    fn text_stays_readable_on_every_skin_in_both_tones() {
        for id in 0..SKINS {
            for dark in [false, true] {
                let tone = skin(id).tone(dark);
                let bar = &tone.toolbar;
                assert!(contrast(bar.text, bar.surface) >= 7.0, "{id} {dark}");
                assert!(contrast(bar.tools, bar.surface) >= 4.5, "{id} {dark}");
                if let Some((fill, text)) = bar.badge {
                    assert!(contrast(text, fill) >= 4.5, "{id} {dark}");
                    assert!(contrast(fill, bar.surface) >= 3.0, "{id} {dark}");
                }
                if let Some(candidate) = tone.candidate {
                    assert!(
                        contrast(candidate.text, candidate.surface) >= 7.0,
                        "{id} {dark}"
                    );
                    assert!(
                        contrast(candidate.selected_text, candidate.selected) >= 4.5,
                        "{id} {dark}"
                    );
                    assert!(
                        contrast(candidate.muted, candidate.surface) >= 3.0,
                        "{id} {dark}"
                    );
                }
                // Speed digits in every tier against the toolbar they sit on.
                for tier in tone.speed.tiers {
                    assert!(contrast(tier, bar.surface) >= 3.5, "{id} {dark} {tier:?}");
                }
            }
        }
    }
}
