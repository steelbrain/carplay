//! Colours, type and sizes (`docs/design/ui.md` 1). One font (IBM Plex Sans, regular and
//! semibold; Noto Sans CJK for Chinese and Japanese), one accent colour, dark by default. Sizes are in egui points;
//! [`pixels_per_point`] maps an 800 x 480 screen to one pixel per point and scales larger
//! screens up, so every layout has 480 points of height in landscape.

use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle, Vec2, vec2};

use crate::i18n::Language;

/// IBM Plex Sans Regular (SIL Open Font License 1.1, `assets/IBMPlexSans-OFL.txt`).
static PLEX_REGULAR: &[u8] = include_bytes!("../assets/IBMPlexSans-Regular.ttf");
/// IBM Plex Sans SemiBold (same license).
static PLEX_SEMIBOLD: &[u8] = include_bytes!("../assets/IBMPlexSans-SemiBold.ttf");
/// Noto Sans CJK SC and JP, Regular and Bold (SIL Open Font License 1.1,
/// `assets/NotoSansCJK-OFL.txt`), cut down to the characters of the Chinese and Japanese
/// catalogs by `assets/subset-fonts.sh`. Plex has no Han, kana or CJK punctuation; it has
/// Latin and Cyrillic.
static NOTO_SC_REGULAR: &[u8] = include_bytes!("../assets/NotoSansSC-Regular.otf");
static NOTO_SC_BOLD: &[u8] = include_bytes!("../assets/NotoSansSC-Bold.otf");
static NOTO_JP_REGULAR: &[u8] = include_bytes!("../assets/NotoSansJP-Regular.otf");
static NOTO_JP_BOLD: &[u8] = include_bytes!("../assets/NotoSansJP-Bold.otf");

/// The embedded fonts, by the names the font set gives them.
const FONTS: [(&str, &[u8]); 6] = [
    ("plex", PLEX_REGULAR),
    ("plex-semibold", PLEX_SEMIBOLD),
    ("noto-sc", NOTO_SC_REGULAR),
    ("noto-sc-bold", NOTO_SC_BOLD),
    ("noto-jp", NOTO_JP_REGULAR),
    ("noto-jp-bold", NOTO_JP_BOLD),
];

/// The smallest screen the layout is designed for, in points.
pub const DESIGN_WIDTH: f32 = 800.0;
/// See [`DESIGN_WIDTH`].
pub const DESIGN_HEIGHT: f32 = 480.0;

/// Scale for a screen of this many pixels: 1.0 at 800 x 480, so a 1280 x 720 or 1920 x 720
/// screen gets 1.5 and a 56-point button is 84 pixels there. The shorter side decides, so
/// the layout always has at least 800 x 480 points (480 x 800 in portrait).
pub fn pixels_per_point(width_px: u32, height_px: u32) -> f32 {
    #[allow(clippy::cast_precision_loss)] // Screen sizes are far below 2^24.
    let (w, h) = (width_px.max(1) as f32, height_px.max(1) as f32);
    let scale = if w >= h {
        (w / DESIGN_WIDTH).min(h / DESIGN_HEIGHT)
    } else {
        (w / DESIGN_HEIGHT).min(h / DESIGN_WIDTH)
    };
    scale.clamp(0.5, 6.0)
}

/// Space kept free around the screen's content: 5 % of each side (inside a TV's overscan),
/// at least 24 points.
pub(crate) fn insets(screen: Vec2) -> Vec2 {
    vec2(
        (screen.x * 0.05).ceil().max(24.0),
        (screen.y * 0.05).ceil().max(24.0),
    )
}

/// Font family for headings and buttons.
pub(crate) fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Type sizes and the spacing grid, in points.
pub(crate) mod size {
    /// The main status line of the home page.
    pub const DISPLAY: f32 = 30.0;
    /// Page titles in the top bar.
    pub const TITLE: f32 = 24.0;
    /// Headings, row titles, button labels.
    pub const HEADING: f32 = 20.0;
    /// Running text.
    pub const BODY: f32 = 20.0;
    /// Explanations, hints and problem text: the smallest text a driver needs.
    pub const SMALL: f32 = 18.0;
    /// Technical details and addresses.
    pub const FINE: f32 = 17.0;
    /// Button labels.
    pub const BUTTON: f32 = 20.0;
    /// The pairing code.
    pub const CODE: f32 = 56.0;
    /// Height of buttons and list rows.
    pub const TARGET: f32 = 64.0;
    /// The smallest touch target (keyboard keys, Restart, Quit, Fix, Details).
    pub const MIN_TARGET: f32 = 56.0;
    /// Space between related items.
    pub const GAP: f32 = 8.0;
    /// Space between groups.
    pub const SPACE: f32 = 16.0;
    /// Space between sections, and between columns.
    pub const GUTTER: f32 = 32.0;
    /// Rounding of buttons and rows.
    pub const RADIUS: u8 = 12;
    /// Rounding of cards.
    pub const CARD_RADIUS: u8 = 16;
    /// Padding inside rows and cards.
    pub const PAD: f32 = 20.0;
    /// Widest column for every page but the home page.
    pub const COLUMN: f32 = 760.0;
    /// Widest column for the home page.
    pub const HOME_COLUMN: f32 = 1000.0;
}

/// The palette for one appearance (`docs/design/ui.md` 1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Palette {
    pub dark: bool,
    /// The sky, from the top of the screen to the horizon.
    pub sky: [Color32; 4],
    /// The horizon line.
    pub horizon: Color32,
    /// The ground, from the horizon to the bottom of the screen.
    pub ground: [Color32; 2],
    /// The road's surface and its markings.
    pub road: Color32,
    pub road_line: Color32,
    /// Stars (transparent in daylight).
    pub star: Color32,
    /// Rows, cards and secondary buttons.
    pub surface: Color32,
    /// Hovered or focused.
    pub surface_hover: Color32,
    pub surface_pressed: Color32,
    /// Insets inside cards (technical details).
    pub inset: Color32,
    /// Outline of rows and cards; the countdown ring's track.
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    /// The one accent: primary buttons, the current step, check marks, the countdown.
    pub accent: Color32,
    /// Text on the accent.
    pub on_accent: Color32,
    /// Problems.
    pub warning: Color32,
    pub on_warning: Color32,
    /// The confirm button of Forget.
    pub danger: Color32,
    pub on_danger: Color32,
    /// The keyboard focus ring.
    pub focus: Color32,
}

impl Palette {
    pub const DARK: Self = Self {
        dark: true,
        sky: [
            Color32::from_rgb(0x07, 0x0c, 0x18),
            Color32::from_rgb(0x0c, 0x14, 0x26),
            Color32::from_rgb(0x15, 0x20, 0x3a),
            Color32::from_rgb(0x25, 0x32, 0x50),
        ],
        horizon: Color32::from_rgb(0x33, 0x41, 0x6a),
        ground: [
            Color32::from_rgb(0x0e, 0x14, 0x24),
            Color32::from_rgb(0x07, 0x0a, 0x12),
        ],
        road: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x0a),
        road_line: Color32::from_rgba_unmultiplied_const(0xff, 0xff, 0xff, 0x16),
        star: Color32::from_rgba_unmultiplied_const(0xdc, 0xe6, 0xf8, 0xa0),
        surface: Color32::from_rgb(0x18, 0x21, 0x3a),
        surface_hover: Color32::from_rgb(0x21, 0x2c, 0x4a),
        surface_pressed: Color32::from_rgb(0x2a, 0x37, 0x58),
        inset: Color32::from_rgb(0x10, 0x17, 0x2b),
        border: Color32::from_rgb(0x2c, 0x38, 0x58),
        text: Color32::from_rgb(0xee, 0xf2, 0xf8),
        text_dim: Color32::from_rgb(0xa9, 0xb4, 0xc8),
        accent: Color32::from_rgb(0x6c, 0xb6, 0xff),
        on_accent: Color32::from_rgb(0x06, 0x11, 0x1f),
        warning: Color32::from_rgb(0xf5, 0xb5, 0x44),
        on_warning: Color32::from_rgb(0x24, 0x16, 0x00),
        danger: Color32::from_rgb(0xff, 0x7a, 0x7a),
        on_danger: Color32::from_rgb(0x25, 0x07, 0x07),
        focus: Color32::from_rgb(0xff, 0xff, 0xff),
    };

    pub const LIGHT: Self = Self {
        dark: false,
        sky: [
            Color32::from_rgb(0xbf, 0xd4, 0xea),
            Color32::from_rgb(0xd3, 0xe1, 0xf0),
            Color32::from_rgb(0xe4, 0xec, 0xf5),
            Color32::from_rgb(0xf2, 0xf5, 0xf9),
        ],
        horizon: Color32::from_rgb(0xff, 0xff, 0xff),
        ground: [
            Color32::from_rgb(0xe3, 0xe7, 0xec),
            Color32::from_rgb(0xd5, 0xdb, 0xe2),
        ],
        road: Color32::from_rgba_unmultiplied_const(0x1c, 0x2a, 0x3e, 0x0d),
        road_line: Color32::from_rgba_unmultiplied_const(0x1c, 0x2a, 0x3e, 0x17),
        star: Color32::TRANSPARENT,
        surface: Color32::from_rgb(0xff, 0xff, 0xff),
        surface_hover: Color32::from_rgb(0xee, 0xf2, 0xf7),
        surface_pressed: Color32::from_rgb(0xe1, 0xe7, 0xef),
        inset: Color32::from_rgb(0xf1, 0xf4, 0xf8),
        border: Color32::from_rgb(0xd3, 0xdb, 0xe5),
        text: Color32::from_rgb(0x10, 0x18, 0x26),
        text_dim: Color32::from_rgb(0x4a, 0x55, 0x67),
        accent: Color32::from_rgb(0x0b, 0x5f, 0xcc),
        on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
        warning: Color32::from_rgb(0xa8, 0x5f, 0x00),
        on_warning: Color32::from_rgb(0xff, 0xff, 0xff),
        danger: Color32::from_rgb(0xc6, 0x28, 0x28),
        on_danger: Color32::from_rgb(0xff, 0xff, 0xff),
        focus: Color32::from_rgb(0x0b, 0x1a, 0x2e),
    };

    pub fn for_dark(dark: bool) -> Self {
        if dark { Self::DARK } else { Self::LIGHT }
    }
}

/// The fonts that draw text in `language`, in the order they are asked for a character:
/// IBM Plex Sans, then the Chinese and Japanese fonts, the language's own first. Han
/// characters are drawn differently in Chinese and Japanese, so each is drawn with its
/// language's font where both have it.
pub(crate) fn font_names(language: Language, bold: bool) -> [&'static str; 3] {
    match (language, bold) {
        (Language::Japanese, false) => ["plex", "noto-jp", "noto-sc"],
        (Language::Japanese, true) => ["plex-semibold", "noto-jp-bold", "noto-sc-bold"],
        (_, false) => ["plex", "noto-sc", "noto-jp"],
        (_, true) => ["plex-semibold", "noto-sc-bold", "noto-jp-bold"],
    }
}

/// The font family for text in `language`, whatever language the screens are in: each
/// language's own name on the Language page.
pub(crate) fn language_family(language: Language, bold: bool) -> FontFamily {
    FontFamily::Name(
        match (language == Language::Japanese, bold) {
            (true, false) => "lang-ja",
            (true, true) => "lang-ja-semibold",
            (false, false) => "lang-zh",
            (false, true) => "lang-zh-semibold",
        }
        .into(),
    )
}

/// The font family for the quotes, the ellipsis and the dashes in Chinese and Japanese text
/// ([`typeset`](crate::typeset)): the language's CJK font first on screens in Chinese or
/// Japanese, so they take their CJK shape; elsewhere the same fonts as the other text.
pub(crate) fn punctuation_family(bold: bool) -> FontFamily {
    FontFamily::Name(
        if bold {
            "cjk-punctuation-semibold"
        } else {
            "cjk-punctuation"
        }
        .into(),
    )
}

/// The fonts of [`punctuation_family`] on screens in `language`.
pub(crate) fn punctuation_font_names(language: Language, bold: bool) -> [&'static str; 3] {
    let [plex, own, other] = font_names(language, bold);
    match language {
        Language::ChineseSimplified | Language::Japanese => [own, other, plex],
        _ => [plex, own, other],
    }
}

/// The font set for screens in `language`: IBM Plex Sans, with Noto Sans CJK for the
/// characters it lacks ([`font_names`]), and the families of [`language_family`] and
/// [`punctuation_family`]. The system's fonts come after these for what none of them has
/// ([`SystemFonts`](crate::SystemFonts)).
pub(crate) fn fonts(language: Language) -> FontDefinitions {
    let mut fonts = FontDefinitions::empty();
    for (name, data) in FONTS {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(data).into());
    }
    let names = |language, bold| font_names(language, bold).map(str::to_owned).to_vec();
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.insert(family, names(language, false));
    }
    fonts.families.insert(semibold(), names(language, true));
    for bold in [false, true] {
        let punctuation = punctuation_font_names(language, bold).map(str::to_owned);
        fonts
            .families
            .insert(punctuation_family(bold), punctuation.to_vec());
    }
    for other in [Language::ChineseSimplified, Language::Japanese] {
        for bold in [false, true] {
            fonts
                .families
                .insert(language_family(other, bold), names(other, bold));
        }
    }
    fonts
}

/// Applies the palette and type sizes to every egui style, and turns off animation and
/// selectable labels (labels must not take keyboard focus).
pub(crate) fn apply_style(ctx: &egui::Context, palette: Palette, dark: bool) {
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = f32::INFINITY;
        style.text_styles = [
            (TextStyle::Heading, FontId::new(size::HEADING, semibold())),
            (
                TextStyle::Body,
                FontId::new(size::BODY, FontFamily::Proportional),
            ),
            (TextStyle::Button, FontId::new(size::BUTTON, semibold())),
            (
                TextStyle::Small,
                FontId::new(size::SMALL, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(size::BODY, FontFamily::Monospace),
            ),
        ]
        .into();
        style.spacing.item_spacing = vec2(size::GAP, size::GAP);
        style.spacing.scroll = egui::style::ScrollStyle::solid();
        style.spacing.scroll.bar_width = 6.0;
        let visuals = &mut style.visuals;
        visuals.dark_mode = dark;
        visuals.override_text_color = Some(palette.text);
        visuals.panel_fill = palette.ground[1];
        visuals.window_fill = palette.surface;
        visuals.extreme_bg_color = palette.surface;
        visuals.text_edit_bg_color = Some(palette.surface);
        visuals.selection.bg_fill = palette.accent.gamma_multiply(0.45);
        visuals.selection.stroke = egui::Stroke::new(2.0, palette.accent);
        visuals.text_cursor.stroke = egui::Stroke::new(3.0, palette.accent);
        visuals.text_cursor.blink = false;
        visuals.widgets.inactive.bg_fill = palette.border;
        visuals.widgets.inactive.fg_stroke.color = palette.text_dim;
        visuals.widgets.hovered.bg_fill = palette.surface_pressed;
        visuals.widgets.active.bg_fill = palette.text_dim;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_keeps_at_least_the_design_size() {
        assert!((pixels_per_point(800, 480) - 1.0).abs() < f32::EPSILON);
        assert!((pixels_per_point(1280, 720) - 1.5).abs() < f32::EPSILON);
        assert!((pixels_per_point(1920, 720) - 1.5).abs() < f32::EPSILON);
        assert!((pixels_per_point(1024, 600) - 1.25).abs() < f32::EPSILON);
        // Portrait: 480 points wide.
        assert!((pixels_per_point(720, 1280) - 1.5).abs() < f32::EPSILON);
        assert!((pixels_per_point(0, 0) - 0.5).abs() < f32::EPSILON);
    }

    /// Each catalog's text, and each language's own name, is drawn by the embedded fonts
    /// of its language: IBM Plex Sans, and Noto Sans CJK SC for Chinese or JP for
    /// Japanese, in both weights. `assets/subset-fonts.sh` adds what a catalog needs.
    #[test]
    fn the_embedded_fonts_draw_every_character_of_every_catalog() {
        let ctx = egui::Context::default();
        ctx.set_fonts(fonts(Language::English));
        ctx.run_pass(egui::RawInput::default(), |_| {})
            .drop_without_applying_deltas();
        let mut missing = Vec::new();
        ctx.fonts_mut(|fonts| {
            for bold in [false, true] {
                let family = if bold {
                    semibold()
                } else {
                    FontFamily::Proportional
                };
                let drawn_by = fonts.characters(&family).clone();
                for language in Language::ALL {
                    // Plex, and the language's own CJK font for Chinese and Japanese.
                    let own: &[&str] = match language {
                        Language::ChineseSimplified | Language::Japanese => {
                            &font_names(language, bold)[..2]
                        }
                        _ => &font_names(language, bold)[..1],
                    };
                    let catalog = crate::i18n::Catalog::parse(language.source()).unwrap();
                    let mut text: String = catalog
                        .messages
                        .values()
                        .flat_map(|entry| entry.patterns())
                        .map(crate::i18n::Pattern::source)
                        .collect();
                    text.push_str(language.name());
                    let mut absent: Vec<char> = text
                        .chars()
                        .filter(|c| {
                            !drawn_by
                                .get(c)
                                .is_some_and(|names| names.iter().any(|n| own.contains(&&**n)))
                        })
                        .collect();
                    absent.sort_unstable();
                    absent.dedup();
                    if !absent.is_empty() {
                        missing.push(format!(
                            "{} ({}): {}",
                            language.code(),
                            if bold { "bold" } else { "regular" },
                            absent.iter().collect::<String>()
                        ));
                    }
                }
            }
        });
        assert!(
            missing.is_empty(),
            "run crates/carplay-ui/assets/subset-fonts.sh; missing:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn insets_keep_content_inside_a_tvs_overscan() {
        // 1920 x 1080 is 853 x 480 points: 5 % of each side is at least 42.7 x 24 points.
        let ppp = pixels_per_point(1920, 1080);
        let inset = insets(vec2(1920.0 / ppp, 1080.0 / ppp));
        assert!(inset.x * ppp >= 96.0 - 0.01 && inset.y * ppp >= 54.0 - 0.01);
        assert_eq!(insets(vec2(800.0, 480.0)), vec2(40.0, 24.0));
    }
}
