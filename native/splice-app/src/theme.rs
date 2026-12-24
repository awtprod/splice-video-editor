//! The look: the reference application's dark green-grey palette (`studio.css`) on egui.

use egui::{Color32, CornerRadius, FontId, Stroke, TextStyle, Visuals};

/// Window background (`--bg`).
pub const BG: Color32 = Color32::from_rgb(0x10, 0x13, 0x10);
/// Panel background (`--panel`).
pub const PANEL: Color32 = Color32::from_rgb(0x19, 0x1d, 0x19);
/// Raised panel, headers (`--panel2`).
pub const PANEL2: Color32 = Color32::from_rgb(0x20, 0x25, 0x20);
/// Lines and borders (`--line`).
pub const LINE: Color32 = Color32::from_rgb(0x30, 0x37, 0x2f);
/// Secondary text (`--muted`).
pub const MUTED: Color32 = Color32::from_rgb(0x92, 0x9b, 0x90);
/// Text.
pub const TEXT: Color32 = Color32::from_rgb(0xe7, 0xe9, 0xe1);
/// The accent (`--accent`): playhead, selection, focus.
pub const ACCENT: Color32 = Color32::from_rgb(0xc3, 0xf4, 0x6a);
/// The accent's dark form (`--accent-dark`).
pub const ACCENT_DARK: Color32 = Color32::from_rgb(0x27, 0x3a, 0x1c);
/// Picture clips.
pub const CLIP_VIDEO: Color32 = Color32::from_rgb(0x3d, 0x5f, 0x8c);
/// Sound clips.
pub const CLIP_AUDIO: Color32 = Color32::from_rgb(0x3f, 0x7a, 0x55);
/// Titles.
pub const CLIP_TITLE: Color32 = Color32::from_rgb(0x8a, 0x5a, 0x9e);
/// Warnings and offline media.
pub const WARN: Color32 = Color32::from_rgb(0xf0, 0x8a, 0x5d);
/// Timeline In/Out range.
pub const MARK_RANGE: Color32 = Color32::from_rgba_premultiplied(0x30, 0x3c, 0x18, 0x60);

/// The reference's clip colour labels (`colorLabel`), by name.
pub fn label_color(name: &str) -> Option<Color32> {
    Some(match name {
        "violet" => Color32::from_rgb(0x8e, 0x6c, 0xd8),
        "iris" => Color32::from_rgb(0x6c, 0x7f, 0xd8),
        "caribbean" => Color32::from_rgb(0x2b, 0xa8, 0x9a),
        "lavender" => Color32::from_rgb(0xb4, 0x8e, 0xd8),
        "cerulean" => Color32::from_rgb(0x3d, 0x8f, 0xd1),
        "forest" => Color32::from_rgb(0x4d, 0x8a, 0x3c),
        "rose" => Color32::from_rgb(0xd8, 0x6c, 0x9a),
        "mango" => Color32::from_rgb(0xe0, 0x9a, 0x3a),
        "purple" => Color32::from_rgb(0x8a, 0x4c, 0xb0),
        "blue" => Color32::from_rgb(0x3a, 0x6c, 0xd0),
        "teal" => Color32::from_rgb(0x2f, 0x9c, 0x9c),
        "magenta" => Color32::from_rgb(0xc4, 0x3c, 0xb0),
        "tan" => Color32::from_rgb(0xb0, 0x92, 0x6a),
        "green" => Color32::from_rgb(0x4c, 0xa0, 0x4c),
        "brown" => Color32::from_rgb(0x8a, 0x5c, 0x3c),
        "yellow" => Color32::from_rgb(0xd8, 0xc0, 0x3c),
        "red" => Color32::from_rgb(0xc8, 0x46, 0x46),
        "orange" => Color32::from_rgb(0xe0, 0x7a, 0x30),
        _ => return None,
    })
}

/// The captions' typeface (`#monitor-caption`).
const CAPTION_FAMILY: &str = "DM Sans";

/// The captions' font at `size` points: DM Sans once the theme is applied (else the interface's).
pub fn caption_font(ctx: &egui::Context, size: f32) -> FontId {
    if ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(CAPTION_FAMILY))).unwrap_or(false) {
        FontId::new(size, egui::FontFamily::Name(CAPTION_FAMILY.into()))
    } else {
        FontId::proportional(size)
    }
}

/// Applies the theme to a context.
pub fn apply(ctx: &egui::Context) {
    crate::long_lines::install(ctx);
    let mut v = Visuals::dark();
    v.override_text_color = Some(TEXT);
    v.panel_fill = PANEL;
    // Dialogs and menus on the panel colour, so their buttons (`PANEL2`) stand out from them.
    v.window_fill = PANEL;
    v.extreme_bg_color = BG;
    v.faint_bg_color = PANEL2;
    v.window_stroke = Stroke::new(1.0, LINE);
    v.selection.bg_fill = ACCENT_DARK;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = WARN;
    let radius = CornerRadius::same(3);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
        w.corner_radius = radius;
    }
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.inactive.bg_fill = PANEL2;
    v.widgets.inactive.weak_bg_fill = PANEL2;
    // Buttons, check boxes and fields keep an outline wherever they sit.
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE);
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x2a, 0x31, 0x29);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2a, 0x31, 0x29);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, ACCENT);
    v.widgets.active.bg_fill = ACCENT_DARK;
    v.widgets.active.weak_bg_fill = ACCENT_DARK;
    v.widgets.active.fg_stroke = Stroke::new(1.0, ACCENT);
    // Splice is dark whatever the system's setting: egui follows the system theme by default
    // and keeps a style for each, so a light-mode system showed egui's stock light look (white
    // dialogs, blue selections) instead of this palette. Both get the palette, and dark is fixed.
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    // DM Sans (the bundled title face) for the monitor's captions, the interface's fonts behind
    // it for anything it lacks.
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        CAPTION_FAMILY.into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../../../assets/fonts/dm-sans.ttf"))),
    );
    let mut family = vec![CAPTION_FAMILY.to_string()];
    family.extend(fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default());
    fonts.families.insert(egui::FontFamily::Name(CAPTION_FAMILY.into()), family);
    ctx.set_fonts(fonts);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(CAPTION_FAMILY), true));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(6.0, 4.0);
        s.spacing.button_padding = egui::vec2(6.0, 2.0);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(13.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(13.0));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
    });
}

/// Text from another library's report in characters the interface font has (arrows and ticks
/// spelled out), so nothing shows as a box.
pub fn shown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '→' | '⟶' => out.push_str("->"),
            '←' | '⟵' => out.push_str("<-"),
            '⇒' => out.push_str("=>"),
            '↔' => out.push_str("<->"),
            '✓' | '✔' => out.push_str("ok"),
            '✗' | '✘' => out.push('x'),
            '≤' => out.push_str("<="),
            '≥' => out.push_str(">="),
            _ => out.push(c),
        }
    }
    out
}
