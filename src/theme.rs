//! The look: a dark, softly rounded window with Twitch purple on the one button
//! a screen is for, and a few named colours so the screens agree with each other.
//!
//! Type sizes and radii live here too, so a heading or a corner is the same
//! everywhere instead of whatever each screen happened to pick.

use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(145, 70, 255);
pub const ACCENT_LIGHT: egui::Color32 = egui::Color32::from_rgb(184, 148, 255);
/// A button being held down: darker than the accent, so pressing something is
/// not mistaken for the one primary action of the screen.
pub const ACCENT_DARK: egui::Color32 = egui::Color32::from_rgb(108, 52, 194);
/// A label on top of the accent. White, because the body grey only came to
/// 3.8:1 there, under what small type needs.
pub const ON_ACCENT: egui::Color32 = egui::Color32::from_rgb(255, 255, 255);
pub const BACKGROUND: egui::Color32 = egui::Color32::from_rgb(16, 16, 20);
pub const CARD: egui::Color32 = egui::Color32::from_rgb(26, 26, 33);
pub const CARD_HOVER: egui::Color32 = egui::Color32::from_rgb(39, 39, 48);
pub const HAIRLINE: egui::Color32 = egui::Color32::from_rgba_premultiplied(255, 255, 255, 16);
pub const TEXT: egui::Color32 = egui::Color32::from_gray(232);
/// The second and third levels of text. Both clear 4.5:1 on a card and on an
/// overlay over a bright frame, which the old faint grey did not.
pub const MUTED: egui::Color32 = egui::Color32::from_gray(176);
pub const FAINT: egui::Color32 = egui::Color32::from_gray(148);
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(240, 118, 118);
pub const LIVE: egui::Color32 = egui::Color32::from_rgb(126, 224, 144);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(250, 200, 90);

/// The name at the top of the home screen.
pub const TITLE: f32 = 26.0;
/// Chart labels, below the smallest text style.
pub const CAPTION: f32 = 11.0;

/// One radius scale: controls, overlays, then cards and windows.
const SMALL: u8 = 8;
const MEDIUM: u8 = 10;
const LARGE: u8 = 12;

/// A rounded card, for a group of controls on the home screen.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .corner_radius(egui::CornerRadius::same(LARGE))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::symmetric(16, 14))
}

/// A panel floating over the video: dark enough to read, hairline edge.
pub fn overlay() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_black_alpha(216))
        .corner_radius(egui::CornerRadius::same(MEDIUM))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(22)))
        .inner_margin(egui::Margin::symmetric(12, 10))
}

/// The chat column down the right side: a card the height of the window, with
/// no rounding where it meets the window's own edge.
pub fn chat_column() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .inner_margin(egui::Margin::symmetric(12, 12))
}

/// A small heading above a group of settings.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(title).small().strong().color(FAINT));
    ui.add_space(2.0);
}

/// One row of a settings grid: a dim label in the left column and the control
/// in the right one, so every panel lines up the same way. The label column is
/// a fixed width, since each section is its own grid and grids size themselves.
pub fn setting(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(84.0, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(egui::RichText::new(label).color(MUTED));
        },
    );
    add(ui);
    ui.end_row();
}

/// The one filled button of a screen, for the action that screen is for.
pub fn primary(label: &str) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(label).strong().color(ON_ACCENT)).fill(ACCENT)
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
    visuals.window_corner_radius = egui::CornerRadius::same(LARGE);
    visuals.menu_corner_radius = egui::CornerRadius::same(SMALL);
    visuals.window_stroke = egui::Stroke::new(1.0, HAIRLINE);
    visuals.window_shadow = shadow(10);
    visuals.popup_shadow = shadow(8);
    // Everything that can be pressed gets the hand: tabs, buttons, the
    // picture, the checks. egui only asks for it on buttons, so the widgets
    // that are labels with a click sense ask for it themselves.
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
        &mut visuals.widgets.noninteractive,
    ] {
        widget.corner_radius = egui::CornerRadius::same(SMALL);
    }

    visuals.widgets.inactive.bg_fill = CARD;
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.hovered.bg_fill = CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;
    visuals.widgets.active.bg_fill = ACCENT_DARK;
    visuals.widgets.active.weak_bg_fill = ACCENT_DARK;

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        // Room to hit: a control the height of the text it holds is a control
        // you miss.
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.slider_width = 140.0;
        style.spacing.interact_size.y = 28.0;
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(21.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(14.5)),
            (egui::TextStyle::Button, egui::FontId::proportional(13.5)),
            (egui::TextStyle::Small, egui::FontId::proportional(12.5)),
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
