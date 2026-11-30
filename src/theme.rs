//! The look: a dark, softly rounded window with Twitch purple for anything you
//! press, and a few named colours so the screens agree with each other.

use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(145, 70, 255);
pub const ACCENT_LIGHT: egui::Color32 = egui::Color32::from_rgb(184, 148, 255);
pub const BACKGROUND: egui::Color32 = egui::Color32::from_rgb(16, 16, 20);
pub const CARD: egui::Color32 = egui::Color32::from_rgb(26, 26, 33);
pub const CARD_HOVER: egui::Color32 = egui::Color32::from_rgb(39, 39, 48);
pub const HAIRLINE: egui::Color32 = egui::Color32::from_rgba_premultiplied(255, 255, 255, 16);
pub const TEXT: egui::Color32 = egui::Color32::from_gray(232);
pub const MUTED: egui::Color32 = egui::Color32::from_gray(158);
pub const FAINT: egui::Color32 = egui::Color32::from_gray(116);
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(240, 118, 118);
pub const LIVE: egui::Color32 = egui::Color32::from_rgb(126, 224, 144);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(250, 200, 90);

/// A rounded card, for a group of controls on the home screen.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .corner_radius(12)
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::symmetric(14, 12))
}

/// A panel floating over the video: dark enough to read, hairline edge.
pub fn overlay() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_black_alpha(216))
        .corner_radius(10)
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(22)))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// A small heading above a group of settings.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(egui::RichText::new(title).small().color(FAINT));
    ui.add_space(2.0);
}

/// Applies the visuals and the spacing once, at startup.
pub fn apply(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();

    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = CARD;
    visuals.extreme_bg_color = egui::Color32::from_rgb(11, 11, 14);
    visuals.faint_bg_color = egui::Color32::from_rgb(31, 31, 39);
    visuals.override_text_color = Some(TEXT);
    visuals.hyperlink_color = ACCENT_LIGHT;
    visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(145, 70, 255, 110);
    visuals.selection.stroke = egui::Stroke::new(1.0, ACCENT_LIGHT);
    visuals.window_corner_radius = egui::CornerRadius::same(12);
    visuals.menu_corner_radius = egui::CornerRadius::same(8);
    visuals.window_stroke = egui::Stroke::new(1.0, HAIRLINE);
    visuals.window_shadow = shadow(10);
    visuals.popup_shadow = shadow(8);

    let radius = egui::CornerRadius::same(7);
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
        &mut visuals.widgets.noninteractive,
    ] {
        widget.corner_radius = radius;
    }

    visuals.widgets.inactive.bg_fill = CARD;
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.hovered.bg_fill = CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.weak_bg_fill = ACCENT;

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.slider_width = 120.0;
        style.spacing.interact_size.y = 20.0;
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(21.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(13.5)),
            (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(13.0)),
        ]
        .into();
    });
}

fn shadow(blur: u8) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 4],
        blur,
        spread: 0,
        color: egui::Color32::from_black_alpha(140),
    }
}
