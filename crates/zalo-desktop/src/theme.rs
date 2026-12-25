//! Modern Zalo PC-inspired multi-theme palette (eye-care soft tones + night themes),
//! typography, and reusable UI widgets.

use egui::epaint::Shadow;
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect,
    Sense, Stroke, Style, TextStyle, TextureHandle, Ui, Vec2, Visuals,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentChoice {
    Auto,
    TealBT,
    Indigo,
    Amber,
    Rose,
    Cobalt,
    Emerald,
}

impl AccentChoice {
    pub const ALL: &'static [AccentChoice] = &[
        Self::Auto,
        Self::TealBT,
        Self::Indigo,
        Self::Amber,
        Self::Rose,
        Self::Cobalt,
        Self::Emerald,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Auto => "",
            Self::TealBT => "teal_bt",
            Self::Indigo => "indigo",
            Self::Amber => "amber",
            Self::Rose => "rose",
            Self::Cobalt => "cobalt",
            Self::Emerald => "emerald",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Theo giao diện",
            Self::TealBT => "Ngọc lục bảo BT",
            Self::Indigo => "Tím chàm",
            Self::Amber => "Hổ phách ấm",
            Self::Rose => "Hồng san hô",
            Self::Cobalt => "Xanh lam",
            Self::Emerald => "Xanh rêu",
        }
    }

    pub fn color(self) -> Option<Color32> {
        match self {
            Self::Auto => None,
            Self::TealBT => Some(Color32::from_rgb(13, 148, 136)),
            Self::Indigo => Some(Color32::from_rgb(99, 102, 241)),
            Self::Amber => Some(Color32::from_rgb(217, 119, 6)),
            Self::Rose => Some(Color32::from_rgb(225, 29, 72)),
            Self::Cobalt => Some(Color32::from_rgb(37, 99, 235)),
            Self::Emerald => Some(Color32::from_rgb(21, 128, 61)),
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim() {
            "teal_bt" => Self::TealBT,
            "indigo" => Self::Indigo,
            "amber" => Self::Amber,
            "rose" => Self::Rose,
            "cobalt" => Self::Cobalt,
            "emerald" => Self::Emerald,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    ZaloBTSignature,
    ZaloBTNight,
    BookSepia,
    KindleStone,
    BookTea,
    CoffeeDark,
    WarmPaper,
    SageMatcha,
    NordMist,
    ForestNight,
    LavenderDusk,
    Light,
    Dark,
}

impl ThemePreset {
    pub const ALL: &'static [ThemePreset] = &[
        Self::ZaloBTSignature,
        Self::ZaloBTNight,
        Self::BookSepia,
        Self::KindleStone,
        Self::BookTea,
        Self::CoffeeDark,
        Self::WarmPaper,
        Self::SageMatcha,
        Self::NordMist,
        Self::ForestNight,
        Self::LavenderDusk,
        Self::Light,
        Self::Dark,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ZaloBTSignature => "zalobt_signature",
            Self::ZaloBTNight => "zalobt_night",
            Self::BookSepia => "book_sepia",
            Self::KindleStone => "kindle_stone",
            Self::BookTea => "book_tea",
            Self::CoffeeDark => "coffee_dark",
            Self::Light => "light",
            Self::WarmPaper => "warm_paper",
            Self::SageMatcha => "sage_matcha",
            Self::NordMist => "nord_mist",
            Self::Dark => "dark",
            Self::ForestNight => "forest_night",
            Self::LavenderDusk => "lavender_dusk",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ZaloBTSignature => "✨ ZaloBT Signature",
            Self::ZaloBTNight => "🌙 ZaloBT Đêm Mực",
            Self::BookSepia => "📖 Đọc sách Sepia",
            Self::KindleStone => "📖 Giấy Kindle (E-Ink)",
            Self::BookTea => "📖 Trà xanh hộ nhãn",
            Self::CoffeeDark => "📖 Đọc sách Đêm (Cà phê)",
            Self::WarmPaper => "Giấy ấm nhẹ",
            Self::SageMatcha => "Xanh Matcha",
            Self::NordMist => "Sương xanh Nord",
            Self::ForestNight => "Rừng đêm (Everforest)",
            Self::LavenderDusk => "Hoàng hôn tím (Dusk)",
            Self::Light => "Sáng cổ điển",
            Self::Dark => "Tối Slate",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(
            self,
            Self::ZaloBTNight
                | Self::Dark
                | Self::ForestNight
                | Self::LavenderDusk
                | Self::CoffeeDark
        )
    }

    pub fn from_config(theme_id: &str, legacy_dark_mode: bool) -> Self {
        match theme_id.trim() {
            "zalobt_signature" => Self::ZaloBTSignature,
            "zalobt_night" => Self::ZaloBTNight,
            "book_sepia" => Self::BookSepia,
            "kindle_stone" => Self::KindleStone,
            "book_tea" => Self::BookTea,
            "coffee_dark" => Self::CoffeeDark,
            "light" => Self::Light,
            "warm_paper" => Self::WarmPaper,
            "sage_matcha" => Self::SageMatcha,
            "nord_mist" => Self::NordMist,
            "dark" => Self::Dark,
            "forest_night" => Self::ForestNight,
            "lavender_dusk" => Self::LavenderDusk,
            _ => {
                if legacy_dark_mode {
                    Self::ZaloBTNight
                } else {
                    Self::ZaloBTSignature
                }
            }
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&t| t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    /// Two preview colors `(background_swatch, accent_swatch)` for the Settings palette selector.
    pub fn swatches(self) -> (Color32, Color32) {
        let p = Palette::for_preset(self);
        (p.chat_bg, p.accent)
    }
}

/// Color tokens for ZaloRust themes.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub nav_bg: Color32,
    pub nav_active_bg: Color32,
    pub nav_hover_bg: Color32,
    pub sidebar_bg: Color32,
    pub sidebar_selected: Color32,
    pub sidebar_hover: Color32,
    pub chat_bg: Color32,
    pub surface_bg: Color32,
    pub input_bg: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub bubble_self_bg: Color32,
    pub bubble_self_border: Color32,
    pub bubble_self_text: Color32,
    pub bubble_other_bg: Color32,
    pub bubble_other_border: Color32,
    pub bubble_other_text: Color32,
    pub date_pill_bg: Color32,
    pub date_pill_text: Color32,
    pub badge_red: Color32,
    pub online_green: Color32,
    pub warn_amber: Color32,
}

impl Palette {
    pub fn for_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::ZaloBTSignature => Self {
                dark: false,
                nav_bg: Color32::from_rgb(20, 62, 74),
                nav_active_bg: Color32::from_rgb(13, 122, 114),
                nav_hover_bg: Color32::from_rgb(28, 82, 96),
                sidebar_bg: Color32::from_rgb(220, 226, 224),
                sidebar_selected: Color32::from_rgb(196, 214, 210),
                sidebar_hover: Color32::from_rgb(210, 219, 216),
                chat_bg: Color32::from_rgb(211, 218, 216),
                surface_bg: Color32::from_rgb(226, 231, 229),
                input_bg: Color32::from_rgb(216, 223, 220),
                border: Color32::from_rgb(184, 196, 192),
                text_primary: Color32::from_rgb(24, 38, 42),
                text_secondary: Color32::from_rgb(66, 86, 90),
                text_muted: Color32::from_rgb(100, 118, 122),
                accent: Color32::from_rgb(13, 148, 136),
                bubble_self_bg: Color32::from_rgb(190, 219, 214),
                bubble_self_border: Color32::from_rgb(154, 196, 190),
                bubble_self_text: Color32::from_rgb(18, 38, 38),
                bubble_other_bg: Color32::from_rgb(230, 235, 233),
                bubble_other_border: Color32::from_rgb(192, 204, 200),
                bubble_other_text: Color32::from_rgb(24, 38, 42),
                date_pill_bg: Color32::from_rgb(132, 150, 148),
                date_pill_text: Color32::from_rgb(244, 248, 247),
                badge_red: Color32::from_rgb(212, 68, 72),
                online_green: Color32::from_rgb(24, 156, 108),
                warn_amber: Color32::from_rgb(202, 126, 24),
            },
            ThemePreset::ZaloBTNight => Self {
                dark: true,
                nav_bg: Color32::from_rgb(14, 24, 32),
                nav_active_bg: Color32::from_rgb(15, 118, 110),
                nav_hover_bg: Color32::from_rgb(24, 42, 54),
                sidebar_bg: Color32::from_rgb(21, 28, 36),
                sidebar_selected: Color32::from_rgb(30, 48, 58),
                sidebar_hover: Color32::from_rgb(27, 36, 46),
                chat_bg: Color32::from_rgb(16, 22, 29),
                surface_bg: Color32::from_rgb(24, 32, 41),
                input_bg: Color32::from_rgb(30, 40, 51),
                border: Color32::from_rgb(44, 58, 72),
                text_primary: Color32::from_rgb(230, 238, 242),
                text_secondary: Color32::from_rgb(164, 182, 194),
                text_muted: Color32::from_rgb(116, 136, 150),
                accent: Color32::from_rgb(20, 184, 166),
                bubble_self_bg: Color32::from_rgb(22, 78, 86),
                bubble_self_border: Color32::from_rgb(32, 112, 120),
                bubble_self_text: Color32::from_rgb(236, 248, 248),
                bubble_other_bg: Color32::from_rgb(29, 39, 50),
                bubble_other_border: Color32::from_rgb(48, 62, 78),
                bubble_other_text: Color32::from_rgb(228, 236, 242),
                date_pill_bg: Color32::from_rgb(40, 54, 68),
                date_pill_text: Color32::from_rgb(194, 210, 220),
                badge_red: Color32::from_rgb(236, 86, 92),
                online_green: Color32::from_rgb(52, 211, 153),
                warn_amber: Color32::from_rgb(251, 191, 36),
            },
            ThemePreset::BookSepia => Self {
                dark: false,
                nav_bg: Color32::from_rgb(92, 71, 56),
                nav_active_bg: Color32::from_rgb(70, 52, 40),
                nav_hover_bg: Color32::from_rgb(110, 86, 68),
                sidebar_bg: Color32::from_rgb(218, 206, 186),
                sidebar_selected: Color32::from_rgb(200, 184, 159),
                sidebar_hover: Color32::from_rgb(210, 196, 175),
                chat_bg: Color32::from_rgb(209, 196, 174),
                surface_bg: Color32::from_rgb(222, 211, 192),
                input_bg: Color32::from_rgb(213, 200, 179),
                border: Color32::from_rgb(185, 171, 149),
                text_primary: Color32::from_rgb(45, 34, 24),
                text_secondary: Color32::from_rgb(92, 76, 61),
                text_muted: Color32::from_rgb(122, 105, 88),
                accent: Color32::from_rgb(146, 86, 48),
                bubble_self_bg: Color32::from_rgb(197, 180, 155),
                bubble_self_border: Color32::from_rgb(175, 157, 131),
                bubble_self_text: Color32::from_rgb(40, 30, 21),
                bubble_other_bg: Color32::from_rgb(225, 214, 196),
                bubble_other_border: Color32::from_rgb(190, 176, 154),
                bubble_other_text: Color32::from_rgb(45, 34, 24),
                date_pill_bg: Color32::from_rgb(152, 137, 118),
                date_pill_text: Color32::from_rgb(245, 238, 226),
                badge_red: Color32::from_rgb(186, 62, 52),
                online_green: Color32::from_rgb(56, 134, 82),
                warn_amber: Color32::from_rgb(174, 104, 24),
            },
            ThemePreset::KindleStone => Self {
                dark: false,
                nav_bg: Color32::from_rgb(68, 72, 74),
                nav_active_bg: Color32::from_rgb(50, 54, 56),
                nav_hover_bg: Color32::from_rgb(84, 89, 91),
                sidebar_bg: Color32::from_rgb(212, 210, 202),
                sidebar_selected: Color32::from_rgb(193, 191, 182),
                sidebar_hover: Color32::from_rgb(203, 201, 192),
                chat_bg: Color32::from_rgb(202, 200, 191),
                surface_bg: Color32::from_rgb(216, 214, 206),
                input_bg: Color32::from_rgb(207, 205, 196),
                border: Color32::from_rgb(175, 173, 164),
                text_primary: Color32::from_rgb(34, 36, 36),
                text_secondary: Color32::from_rgb(80, 83, 82),
                text_muted: Color32::from_rgb(110, 113, 111),
                accent: Color32::from_rgb(68, 104, 136),
                bubble_self_bg: Color32::from_rgb(188, 196, 201),
                bubble_self_border: Color32::from_rgb(165, 175, 181),
                bubble_self_text: Color32::from_rgb(28, 32, 34),
                bubble_other_bg: Color32::from_rgb(220, 218, 210),
                bubble_other_border: Color32::from_rgb(180, 178, 169),
                bubble_other_text: Color32::from_rgb(34, 36, 36),
                date_pill_bg: Color32::from_rgb(138, 137, 131),
                date_pill_text: Color32::from_rgb(242, 241, 236),
                badge_red: Color32::from_rgb(188, 66, 62),
                online_green: Color32::from_rgb(56, 138, 86),
                warn_amber: Color32::from_rgb(176, 110, 26),
            },
            ThemePreset::BookTea => Self {
                dark: false,
                nav_bg: Color32::from_rgb(54, 78, 64),
                nav_active_bg: Color32::from_rgb(39, 60, 48),
                nav_hover_bg: Color32::from_rgb(68, 95, 79),
                sidebar_bg: Color32::from_rgb(203, 214, 200),
                sidebar_selected: Color32::from_rgb(182, 198, 179),
                sidebar_hover: Color32::from_rgb(193, 206, 190),
                chat_bg: Color32::from_rgb(193, 206, 190),
                surface_bg: Color32::from_rgb(208, 218, 205),
                input_bg: Color32::from_rgb(198, 210, 195),
                border: Color32::from_rgb(166, 182, 163),
                text_primary: Color32::from_rgb(28, 42, 32),
                text_secondary: Color32::from_rgb(70, 88, 74),
                text_muted: Color32::from_rgb(98, 117, 102),
                accent: Color32::from_rgb(52, 112, 82),
                bubble_self_bg: Color32::from_rgb(178, 198, 177),
                bubble_self_border: Color32::from_rgb(152, 176, 152),
                bubble_self_text: Color32::from_rgb(24, 38, 28),
                bubble_other_bg: Color32::from_rgb(212, 222, 209),
                bubble_other_border: Color32::from_rgb(171, 187, 168),
                bubble_other_text: Color32::from_rgb(28, 42, 32),
                date_pill_bg: Color32::from_rgb(126, 145, 124),
                date_pill_text: Color32::from_rgb(240, 247, 239),
                badge_red: Color32::from_rgb(190, 66, 60),
                online_green: Color32::from_rgb(46, 136, 78),
                warn_amber: Color32::from_rgb(176, 110, 26),
            },
            ThemePreset::CoffeeDark => Self {
                dark: true,
                nav_bg: Color32::from_rgb(38, 31, 27),
                nav_active_bg: Color32::from_rgb(112, 76, 52),
                nav_hover_bg: Color32::from_rgb(52, 43, 37),
                sidebar_bg: Color32::from_rgb(46, 38, 33),
                sidebar_selected: Color32::from_rgb(66, 53, 44),
                sidebar_hover: Color32::from_rgb(55, 46, 40),
                chat_bg: Color32::from_rgb(36, 30, 26),
                surface_bg: Color32::from_rgb(49, 41, 35),
                input_bg: Color32::from_rgb(58, 48, 41),
                border: Color32::from_rgb(76, 63, 54),
                text_primary: Color32::from_rgb(219, 206, 189),
                text_secondary: Color32::from_rgb(168, 152, 134),
                text_muted: Color32::from_rgb(132, 117, 101),
                accent: Color32::from_rgb(196, 136, 86),
                bubble_self_bg: Color32::from_rgb(82, 62, 46),
                bubble_self_border: Color32::from_rgb(108, 82, 62),
                bubble_self_text: Color32::from_rgb(232, 220, 204),
                bubble_other_bg: Color32::from_rgb(54, 45, 39),
                bubble_other_border: Color32::from_rgb(76, 63, 54),
                bubble_other_text: Color32::from_rgb(219, 206, 189),
                date_pill_bg: Color32::from_rgb(60, 50, 43),
                date_pill_text: Color32::from_rgb(178, 162, 144),
                badge_red: Color32::from_rgb(218, 92, 82),
                online_green: Color32::from_rgb(102, 178, 114),
                warn_amber: Color32::from_rgb(220, 160, 74),
            },
            ThemePreset::Dark => Self {
                dark: true,
                nav_bg: Color32::from_rgb(15, 23, 42),
                nav_active_bg: Color32::from_rgb(0, 104, 255),
                nav_hover_bg: Color32::from_rgb(30, 41, 59),
                sidebar_bg: Color32::from_rgb(20, 25, 34),
                sidebar_selected: Color32::from_rgb(28, 45, 72),
                sidebar_hover: Color32::from_rgb(28, 34, 46),
                chat_bg: Color32::from_rgb(13, 17, 23),
                surface_bg: Color32::from_rgb(22, 27, 36),
                input_bg: Color32::from_rgb(30, 37, 48),
                border: Color32::from_rgb(42, 50, 64),
                text_primary: Color32::from_rgb(238, 242, 248),
                text_secondary: Color32::from_rgb(160, 174, 192),
                text_muted: Color32::from_rgb(113, 128, 150),
                accent: Color32::from_rgb(26, 130, 255),
                bubble_self_bg: Color32::from_rgb(0, 104, 255),
                bubble_self_border: Color32::from_rgb(24, 120, 255),
                bubble_self_text: Color32::WHITE,
                bubble_other_bg: Color32::from_rgb(30, 38, 50),
                bubble_other_border: Color32::from_rgb(45, 55, 72),
                bubble_other_text: Color32::from_rgb(238, 242, 248),
                date_pill_bg: Color32::from_rgb(30, 37, 48),
                date_pill_text: Color32::from_rgb(160, 174, 192),
                badge_red: Color32::from_rgb(239, 68, 68),
                online_green: Color32::from_rgb(34, 197, 94),
                warn_amber: Color32::from_rgb(245, 158, 11),
            },
            ThemePreset::Light => Self {
                dark: false,
                nav_bg: Color32::from_rgb(0, 104, 255),
                nav_active_bg: Color32::from_rgb(0, 82, 204),
                nav_hover_bg: Color32::from_rgb(28, 122, 255),
                sidebar_bg: Color32::WHITE,
                sidebar_selected: Color32::from_rgb(229, 239, 255),
                sidebar_hover: Color32::from_rgb(243, 245, 248),
                chat_bg: Color32::from_rgb(235, 237, 240),
                surface_bg: Color32::WHITE,
                input_bg: Color32::from_rgb(244, 246, 249),
                border: Color32::from_rgb(226, 232, 240),
                text_primary: Color32::from_rgb(17, 24, 39),
                text_secondary: Color32::from_rgb(82, 96, 114),
                text_muted: Color32::from_rgb(122, 134, 154),
                accent: Color32::from_rgb(0, 104, 255),
                bubble_self_bg: Color32::from_rgb(219, 235, 255),
                bubble_self_border: Color32::from_rgb(191, 219, 254),
                bubble_self_text: Color32::from_rgb(15, 23, 42),
                bubble_other_bg: Color32::WHITE,
                bubble_other_border: Color32::from_rgb(226, 232, 240),
                bubble_other_text: Color32::from_rgb(17, 24, 39),
                date_pill_bg: Color32::from_rgba_unmultiplied(15, 23, 42, 42),
                date_pill_text: Color32::WHITE,
                badge_red: Color32::from_rgb(229, 57, 53),
                online_green: Color32::from_rgb(34, 197, 94),
                warn_amber: Color32::from_rgb(217, 119, 6),
            },
            ThemePreset::WarmPaper => Self {
                dark: false,
                nav_bg: Color32::from_rgb(112, 80, 60),
                nav_active_bg: Color32::from_rgb(86, 60, 44),
                nav_hover_bg: Color32::from_rgb(132, 96, 74),
                sidebar_bg: Color32::from_rgb(246, 241, 233),
                sidebar_selected: Color32::from_rgb(233, 221, 204),
                sidebar_hover: Color32::from_rgb(239, 232, 221),
                chat_bg: Color32::from_rgb(234, 227, 215),
                surface_bg: Color32::from_rgb(247, 242, 234),
                input_bg: Color32::from_rgb(238, 231, 219),
                border: Color32::from_rgb(215, 203, 187),
                text_primary: Color32::from_rgb(46, 36, 28),
                text_secondary: Color32::from_rgb(102, 86, 72),
                text_muted: Color32::from_rgb(138, 121, 105),
                accent: Color32::from_rgb(174, 100, 56),
                bubble_self_bg: Color32::from_rgb(232, 215, 194),
                bubble_self_border: Color32::from_rgb(214, 192, 166),
                bubble_self_text: Color32::from_rgb(42, 32, 24),
                bubble_other_bg: Color32::from_rgb(248, 244, 237),
                bubble_other_border: Color32::from_rgb(217, 206, 190),
                bubble_other_text: Color32::from_rgb(46, 36, 28),
                date_pill_bg: Color32::from_rgb(176, 161, 144),
                date_pill_text: Color32::from_rgb(252, 248, 242),
                badge_red: Color32::from_rgb(204, 68, 58),
                online_green: Color32::from_rgb(56, 152, 92),
                warn_amber: Color32::from_rgb(196, 118, 24),
            },
            ThemePreset::SageMatcha => Self {
                dark: false,
                nav_bg: Color32::from_rgb(45, 92, 74),
                nav_active_bg: Color32::from_rgb(33, 72, 57),
                nav_hover_bg: Color32::from_rgb(59, 110, 90),
                sidebar_bg: Color32::from_rgb(237, 244, 239),
                sidebar_selected: Color32::from_rgb(210, 229, 217),
                sidebar_hover: Color32::from_rgb(225, 237, 229),
                chat_bg: Color32::from_rgb(224, 234, 227),
                surface_bg: Color32::from_rgb(239, 246, 241),
                input_bg: Color32::from_rgb(228, 238, 231),
                border: Color32::from_rgb(197, 214, 203),
                text_primary: Color32::from_rgb(26, 44, 36),
                text_secondary: Color32::from_rgb(73, 98, 87),
                text_muted: Color32::from_rgb(108, 133, 121),
                accent: Color32::from_rgb(46, 125, 92),
                bubble_self_bg: Color32::from_rgb(204, 231, 215),
                bubble_self_border: Color32::from_rgb(176, 213, 191),
                bubble_self_text: Color32::from_rgb(22, 42, 34),
                bubble_other_bg: Color32::from_rgb(242, 247, 243),
                bubble_other_border: Color32::from_rgb(199, 216, 205),
                bubble_other_text: Color32::from_rgb(26, 44, 36),
                date_pill_bg: Color32::from_rgb(138, 165, 149),
                date_pill_text: Color32::from_rgb(248, 252, 249),
                badge_red: Color32::from_rgb(212, 66, 62),
                online_green: Color32::from_rgb(38, 158, 92),
                warn_amber: Color32::from_rgb(202, 124, 22),
            },
            ThemePreset::NordMist => Self {
                dark: false,
                nav_bg: Color32::from_rgb(54, 79, 107),
                nav_active_bg: Color32::from_rgb(40, 61, 84),
                nav_hover_bg: Color32::from_rgb(69, 97, 128),
                sidebar_bg: Color32::from_rgb(235, 240, 245),
                sidebar_selected: Color32::from_rgb(211, 224, 237),
                sidebar_hover: Color32::from_rgb(224, 232, 240),
                chat_bg: Color32::from_rgb(221, 229, 238),
                surface_bg: Color32::from_rgb(238, 243, 248),
                input_bg: Color32::from_rgb(226, 233, 241),
                border: Color32::from_rgb(197, 210, 223),
                text_primary: Color32::from_rgb(30, 42, 56),
                text_secondary: Color32::from_rgb(78, 95, 114),
                text_muted: Color32::from_rgb(112, 129, 148),
                accent: Color32::from_rgb(68, 114, 166),
                bubble_self_bg: Color32::from_rgb(204, 222, 241),
                bubble_self_border: Color32::from_rgb(177, 202, 229),
                bubble_self_text: Color32::from_rgb(24, 36, 50),
                bubble_other_bg: Color32::from_rgb(242, 246, 250),
                bubble_other_border: Color32::from_rgb(199, 212, 225),
                bubble_other_text: Color32::from_rgb(30, 42, 56),
                date_pill_bg: Color32::from_rgb(136, 156, 178),
                date_pill_text: Color32::from_rgb(248, 251, 255),
                badge_red: Color32::from_rgb(214, 68, 68),
                online_green: Color32::from_rgb(46, 164, 102),
                warn_amber: Color32::from_rgb(206, 124, 24),
            },
            ThemePreset::ForestNight => Self {
                dark: true,
                nav_bg: Color32::from_rgb(28, 38, 34),
                nav_active_bg: Color32::from_rgb(56, 108, 82),
                nav_hover_bg: Color32::from_rgb(39, 52, 46),
                sidebar_bg: Color32::from_rgb(34, 43, 39),
                sidebar_selected: Color32::from_rgb(46, 66, 56),
                sidebar_hover: Color32::from_rgb(41, 52, 47),
                chat_bg: Color32::from_rgb(26, 34, 31),
                surface_bg: Color32::from_rgb(36, 46, 41),
                input_bg: Color32::from_rgb(44, 56, 50),
                border: Color32::from_rgb(58, 72, 65),
                text_primary: Color32::from_rgb(226, 234, 228),
                text_secondary: Color32::from_rgb(162, 178, 168),
                text_muted: Color32::from_rgb(122, 138, 128),
                accent: Color32::from_rgb(94, 168, 124),
                bubble_self_bg: Color32::from_rgb(45, 86, 66),
                bubble_self_border: Color32::from_rgb(64, 114, 89),
                bubble_self_text: Color32::from_rgb(236, 244, 238),
                bubble_other_bg: Color32::from_rgb(42, 53, 48),
                bubble_other_border: Color32::from_rgb(58, 72, 65),
                bubble_other_text: Color32::from_rgb(226, 234, 228),
                date_pill_bg: Color32::from_rgb(44, 56, 50),
                date_pill_text: Color32::from_rgb(172, 188, 178),
                badge_red: Color32::from_rgb(230, 96, 92),
                online_green: Color32::from_rgb(98, 196, 128),
                warn_amber: Color32::from_rgb(228, 172, 76),
            },
            ThemePreset::LavenderDusk => Self {
                dark: true,
                nav_bg: Color32::from_rgb(32, 29, 49),
                nav_active_bg: Color32::from_rgb(108, 92, 178),
                nav_hover_bg: Color32::from_rgb(46, 42, 70),
                sidebar_bg: Color32::from_rgb(39, 36, 58),
                sidebar_selected: Color32::from_rgb(58, 52, 88),
                sidebar_hover: Color32::from_rgb(48, 44, 71),
                chat_bg: Color32::from_rgb(30, 28, 45),
                surface_bg: Color32::from_rgb(41, 38, 61),
                input_bg: Color32::from_rgb(50, 46, 74),
                border: Color32::from_rgb(66, 61, 94),
                text_primary: Color32::from_rgb(234, 230, 246),
                text_secondary: Color32::from_rgb(176, 168, 204),
                text_muted: Color32::from_rgb(134, 126, 162),
                accent: Color32::from_rgb(146, 128, 224),
                bubble_self_bg: Color32::from_rgb(74, 62, 124),
                bubble_self_border: Color32::from_rgb(98, 84, 156),
                bubble_self_text: Color32::from_rgb(242, 239, 252),
                bubble_other_bg: Color32::from_rgb(48, 44, 71),
                bubble_other_border: Color32::from_rgb(66, 61, 94),
                bubble_other_text: Color32::from_rgb(234, 230, 246),
                date_pill_bg: Color32::from_rgb(50, 46, 74),
                date_pill_text: Color32::from_rgb(184, 176, 212),
                badge_red: Color32::from_rgb(235, 102, 122),
                online_green: Color32::from_rgb(92, 198, 146),
                warn_amber: Color32::from_rgb(236, 180, 96),
            },
        }
    }
    /// Harmonize accent color & sent-message bubble when user selects a custom personal accent.
    pub fn with_accent(mut self, choice: AccentChoice) -> Self {
        let Some(c) = choice.color() else {
            return self;
        };
        let blend = |base: Color32, tint: Color32, alpha: f32| -> Color32 {
            let inv = 1.0 - alpha;
            Color32::from_rgb(
                (f32::from(base.r()) * inv + f32::from(tint.r()) * alpha).round() as u8,
                (f32::from(base.g()) * inv + f32::from(tint.g()) * alpha).round() as u8,
                (f32::from(base.b()) * inv + f32::from(tint.b()) * alpha).round() as u8,
            )
        };
        self.accent = c;
        if self.dark {
            self.bubble_self_bg = blend(self.surface_bg, c, 0.34);
            self.bubble_self_border = blend(self.border, c, 0.50);
            self.nav_active_bg = blend(self.nav_bg, c, 0.65);
        } else {
            self.bubble_self_bg = blend(self.chat_bg, c, 0.22);
            self.bubble_self_border = blend(self.border, c, 0.38);
            self.nav_active_bg = blend(self.nav_bg, c, 0.45);
        }
        self
    }
}

/// Apply clean modern spacing, corner radii, scaled typography, and colors to `egui::Context`.
pub fn apply_theme(
    ctx: &egui::Context,
    preset: ThemePreset,
    accent: AccentChoice,
    font_scale: f32,
) -> Palette {
    let p = Palette::for_preset(preset).with_accent(accent);
    let dark = p.dark;
    let scale = font_scale.clamp(0.85, 1.3);
    let mut visuals = if dark { Visuals::dark() } else { Visuals::light() };

    visuals.panel_fill = p.surface_bg;
    visuals.window_fill = p.surface_bg;
    visuals.extreme_bg_color = p.input_bg;
    visuals.faint_bg_color = p.sidebar_hover;
    visuals.override_text_color = Some(p.text_primary);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    visuals.widgets.noninteractive.bg_fill = p.surface_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = p.input_bg;
    visuals.widgets.inactive.weak_bg_fill = p.input_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = p.sidebar_hover;
    visuals.widgets.hovered.weak_bg_fill = p.sidebar_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = p.sidebar_selected;
    visuals.widgets.active.weak_bg_fill = p.sidebar_selected;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.window_shadow = Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 120 } else { 40 }),
    };

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(14);
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(18.0 * scale, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(14.0 * scale, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(13.5 * scale, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.5 * scale, FontFamily::Proportional),
    );

    ctx.set_style(style);
    p
}

/// Load Windows `Segoe UI` (full Vietnamese glyphs) + `Segoe UI Emoji` fallback.
pub fn install_vietnamese_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let main_candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    ];
    for path in main_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("vn_system".into(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "vn_system".into());
            break;
        }
    }
    let symbol_candidates = [
        r"C:\Windows\Fonts\seguiemj.ttf",
        r"C:\Windows\Fonts\seguisym.ttf",
    ];
    for (idx, path) in symbol_candidates.iter().enumerate() {
        if let Ok(bytes) = std::fs::read(path) {
            let key = format!("win_sym_{idx}");
            fonts
                .font_data
                .insert(key.clone(), FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push(key);
        }
    }
    ctx.set_fonts(fonts);
}

/// Deterministic pleasant avatar color derived from thread/user ID.
pub fn avatar_color_for(seed: &str) -> Color32 {
    const COLORS: &[Color32] = &[
        Color32::from_rgb(37, 99, 235),  // Royal blue
        Color32::from_rgb(13, 148, 136), // Teal
        Color32::from_rgb(217, 119, 6),  // Amber
        Color32::from_rgb(124, 58, 237), // Violet
        Color32::from_rgb(219, 39, 119), // Pink
        Color32::from_rgb(5, 150, 105),  // Emerald
        Color32::from_rgb(234, 88, 12),  // Orange
        Color32::from_rgb(79, 70, 229),  // Indigo
    ];
    let hash = seed
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    COLORS[hash % COLORS.len()]
}

/// Extract 1–2 crisp initials from a display name (e.g. "Nguyễn Văn An" -> "NA").
pub fn initials_for(name: &str) -> String {
    let words: Vec<&str> = name
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .collect();
    match words.len() {
        0 => "?".into(),
        1 => words[0]
            .chars()
            .take(2)
            .collect::<String>()
            .to_uppercase(),
        _ => {
            let first = words[0].chars().next().unwrap_or('?');
            let last = words[words.len() - 1].chars().next().unwrap_or('?');
            format!("{first}{last}").to_uppercase()
        }
    }
}

/// Draw a circular avatar (real decoded image if available, else colored initial circle),
/// with optional subtle group indicator badge at bottom-right.
#[allow(clippy::too_many_arguments)]
pub fn draw_avatar(
    ui: &mut Ui,
    center: Pos2,
    radius: f32,
    id: &str,
    name: &str,
    is_group: bool,
    texture: Option<&TextureHandle>,
    ring_bg: Color32,
) {
    let painter = ui.painter();
    let rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));

    if let Some(tex) = texture {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        // Smooth circular mask ring using stroke
        painter.circle_stroke(center, radius, Stroke::new(1.5_f32, ring_bg));
    } else {
        painter.circle_filled(center, radius, avatar_color_for(id));
        let initials = initials_for(name);
        painter.text(
            center,
            Align2::CENTER_CENTER,
            initials,
            FontId::proportional((radius * 0.78).max(11.0)),
            Color32::WHITE,
        );
    }

    if is_group {
        let badge_r = (radius * 0.34).clamp(6.0, 8.5);
        let badge_pos = Pos2::new(center.x + radius * 0.68, center.y + radius * 0.68);
        painter.circle_filled(badge_pos, badge_r + 1.4, ring_bg);
        painter.circle_filled(badge_pos, badge_r, Color32::from_rgb(0, 104, 255));
        painter.text(
            badge_pos,
            Align2::CENTER_CENTER,
            "G",
            FontId::proportional(badge_r * 1.25),
            Color32::WHITE,
        );
    }
}

/// Draw a sleek vertical Nav Rail icon button.
pub fn nav_rail_button(
    ui: &mut Ui,
    symbol: &str,
    tooltip: &str,
    active: bool,
    badge_count: i64,
    p: &Palette,
) -> egui::Response {
    let size = Vec2::new(42.0, 42.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if active {
        p.nav_active_bg
    } else if resp.hovered() {
        p.nav_hover_bg
    } else {
        Color32::TRANSPARENT
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), bg);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        symbol,
        FontId::proportional(19.0),
        Color32::WHITE,
    );

    if badge_count > 0 {
        let label = if badge_count > 99 {
            "99+".into()
        } else {
            badge_count.to_string()
        };
        let b_pos = Pos2::new(rect.max.x - 6.0, rect.min.y + 7.0);
        let b_rect = Rect::from_center_size(
            b_pos,
            Vec2::new((label.len() as f32 * 6.5 + 8.0).max(16.0), 16.0),
        );
        painter.rect_filled(b_rect, CornerRadius::same(8), p.badge_red);
        painter.text(
            b_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    }

    resp.on_hover_text(tooltip)
}

/// Color-coded extension badge for file cards (`PDF`, `DOCX`, `XLSX`, `ZIP`, etc.).
pub fn file_ext_badge(filename: &str) -> (&'static str, Color32) {
    match filename
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("pdf") => ("PDF", Color32::from_rgb(220, 38, 38)),
        Some("doc" | "docx") => ("DOC", Color32::from_rgb(37, 99, 235)),
        Some("xls" | "xlsx" | "csv") => ("XLS", Color32::from_rgb(22, 163, 74)),
        Some("ppt" | "pptx") => ("PPT", Color32::from_rgb(234, 88, 12)),
        Some("zip" | "rar" | "7z" | "tar" | "gz") => ("ZIP", Color32::from_rgb(180, 83, 9)),
        Some("mp4" | "mov" | "mkv") => ("VID", Color32::from_rgb(124, 58, 237)),
        Some("mp3" | "wav" | "m4a" | "aac") => ("AUD", Color32::from_rgb(13, 148, 136)),
        _ => ("FILE", Color32::from_rgb(100, 116, 139)),
    }
}

/// Draw a crisp translucent circular ▶ Play overlay in the center of a video thumbnail rect.
pub fn draw_play_overlay(ui: &mut Ui, rect: Rect) {
    let center = rect.center();
    let r = (rect.width().min(rect.height()) * 0.22).clamp(18.0, 28.0);
    let painter = ui.painter();
    painter.circle_filled(center, r, Color32::from_black_alpha(150));
    painter.circle_stroke(center, r, Stroke::new(1.5_f32, Color32::from_white_alpha(220)));

    let tri_r = r * 0.44;
    let pts = vec![
        Pos2::new(center.x - tri_r * 0.65, center.y - tri_r * 0.9),
        Pos2::new(center.x - tri_r * 0.65, center.y + tri_r * 0.9),
        Pos2::new(center.x + tri_r * 1.05, center.y),
    ];
    painter.add(egui::Shape::convex_polygon(pts, Color32::WHITE, Stroke::NONE));
}

/// Color & compact glyph for each Zalo reaction key.
pub fn reaction_style(key: &str) -> (&'static str, Color32) {
    match key {
        "heart" => ("♥", Color32::from_rgb(239, 68, 68)),
        "like" => ("👍", Color32::from_rgb(37, 99, 235)),
        "haha" => ("😆", Color32::from_rgb(234, 179, 8)),
        "wow" => ("😮", Color32::from_rgb(245, 158, 11)),
        "sad" => ("😢", Color32::from_rgb(14, 165, 233)),
        "angry" => ("😠", Color32::from_rgb(234, 88, 12)),
        _ => ("★", Color32::from_rgb(100, 116, 139)),
    }
}

/// Human-readable Vietnamese label for each Zalo reaction key.
pub fn reaction_label(key: &str) -> &'static str {
    match key {
        "heart" => "Tim",
        "like" => "Thích",
        "haha" => "Haha",
        "wow" => "Wow",
        "sad" => "Buồn",
        "angry" => "Phẫn nộ",
        _ => "Cảm xúc",
    }
}

/// Convert native Zalo emoticon shortcodes (`/-strong`, `/-heart`, etc.) to readable glyphs.
pub fn format_zalo_emoticons(input: &str) -> String {
    if !input.contains("/-") {
        return input.to_string();
    }
    const MAP: &[(&str, &str)] = &[
        ("/-strong", "👍"),
        ("/-heart", "❤️"),
        ("/-thanks", "🙏"),
        ("/-ok", "👌"),
        ("/-rose", "🌹"),
        ("/-coffee", "☕"),
        ("/-beer", "🍺"),
        ("/-cake", "🎂"),
        ("/-kiss", "😘"),
        ("/-share", "🤝"),
        ("/-no", "👎"),
        ("/-bye", "👋"),
        ("/-sun", "☀️"),
        ("/-moon", "🌙"),
        ("/-flag", "🇻🇳"),
        ("/-weak", "👎"),
        ("/-punch", "👊"),
        ("/-hug", "🤗"),
        ("/-cry", "😭"),
        ("/-laugh", "😂"),
        ("/-shy", "😊"),
        ("/-angry", "😡"),
    ];
    let mut out = input.to_string();
    for (code, glyph) in MAP {
        if out.contains(code) {
            out = out.replace(code, glyph);
        }
    }
    out
}
