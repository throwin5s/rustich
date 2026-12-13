//! Shared colors, type and spacing. Graphite surfaces keep the video in focus;
//! purple marks primary actions, links and focus.

use eframe::egui;

pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(119, 65, 214);
pub const ACCENT_LIGHT: egui::Color32 = egui::Color32::from_rgb(190, 159, 255);
pub const ON_ACCENT: egui::Color32 = egui::Color32::WHITE;
pub const BACKGROUND: egui::Color32 = egui::Color32::from_rgb(16, 16, 19);
pub const CARD: egui::Color32 = egui::Color32::from_rgb(24, 24, 29);
const CONTROL: egui::Color32 = egui::Color32::from_rgb(36, 36, 44);
const CONTROL_HOVER: egui::Color32 = egui::Color32::from_rgb(51, 49, 62);
const CONTROL_BORDER: egui::Color32 = egui::Color32::from_rgb(77, 76, 90);
pub const HAIRLINE: egui::Color32 = egui::Color32::from_rgb(48, 48, 58);
pub const TEXT: egui::Color32 = egui::Color32::from_rgb(242, 241, 247);
pub const MUTED: egui::Color32 = egui::Color32::from_rgb(181, 180, 191);
pub const FAINT: egui::Color32 = egui::Color32::from_rgb(166, 164, 180);
pub const DANGER: egui::Color32 = egui::Color32::from_rgb(240, 118, 118);
pub const LIVE: egui::Color32 = egui::Color32::from_rgb(126, 224, 144);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(250, 200, 90);

/// The name at the top of the home screen.
pub const TITLE: f32 = 28.0;
/// Chart labels, below the smallest text style.
pub const CAPTION: f32 = 11.0;

/// One radius scale: controls, overlays, then cards and windows.
const SMALL: u8 = 6;
const MEDIUM: u8 = 8;
const LARGE: u8 = 10;

/// A rounded card, for a group of controls on the home screen.
pub fn card() -> egui::Frame {
    egui::Frame::NONE
        .fill(CARD)
        .corner_radius(egui::CornerRadius::same(LARGE))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::same(16))
}

/// A panel floating over the video: dark enough to read, hairline edge.
pub fn overlay() -> egui::Frame {
    egui::Frame::NONE
        .fill(egui::Color32::from_black_alpha(226))
        .corner_radius(egui::CornerRadius::same(MEDIUM))
        .stroke(egui::Stroke::new(1.0, HAIRLINE))
        .inner_margin(egui::Margin::same(8))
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

/// Stack the label over the control so the same form fits the player sidebar.
pub fn setting(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.push_id(label, |ui| {
        ui.label(egui::RichText::new(label).small().color(MUTED));
        add(ui);
    });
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
    visuals.extreme_bg_color = egui::Color32::from_rgb(12, 12, 15);
    visuals.faint_bg_color = egui::Color32::from_rgb(30, 29, 36);
    visuals.hyperlink_color = ACCENT_LIGHT;
    visuals.selection.bg_fill = egui::Color32::from_rgb(61, 44, 96);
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

    visuals.widgets.noninteractive.fg_stroke.color = TEXT;
    visuals.widgets.noninteractive.bg_stroke.color = HAIRLINE;

    let pressed = egui::Color32::from_rgb(58, 46, 81);
    for (widget, fill, stroke) in [
        (&mut visuals.widgets.inactive, CONTROL, CONTROL_BORDER),
        (&mut visuals.widgets.hovered, CONTROL_HOVER, ACCENT_LIGHT),
        (&mut visuals.widgets.active, pressed, ACCENT_LIGHT),
        (&mut visuals.widgets.open, pressed, ACCENT_LIGHT),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = egui::Stroke::new(1.0, stroke);
        widget.fg_stroke.color = TEXT;
        widget.corner_radius = egui::CornerRadius::same(SMALL);
        widget.expansion = 0.0;
    }

    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        // Room to hit: a control the height of the text it holds is a control
        // you miss.
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.slider_width = 140.0;
        style.spacing.interact_size.y = 28.0;
        style.text_styles = [
            (egui::TextStyle::Heading, egui::FontId::proportional(20.0)),
            (egui::TextStyle::Body, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Button, egui::FontId::proportional(14.0)),
            (egui::TextStyle::Small, egui::FontId::proportional(12.0)),
            (egui::TextStyle::Monospace, egui::FontId::monospace(13.0)),
        ]
        .into();
    });
}

#[cfg(test)]
#[test]
fn update_button_fits_narrow_sidebar() {
    let ctx = egui::Context::default();
    apply(&ctx);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(560.0, 420.0));
    for _ in 0..2 {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |root| {
                egui::Panel::right("test-sidebar")
                    .exact_size(260.0)
                    .frame(chat_column())
                    .show(root, |ui| {
                        setting(ui, "Updates", |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(&mut true, "Check for updates");
                                let button = ui.small_button("Check now");
                                assert_eq!(button.rect, button.interact_rect);
                                assert!(screen.contains_rect(button.rect));
                            });
                        });
                    });
            },
        );
        output.textures_delta.clear();
    }
}

fn shadow(blur: u8) -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 4],
        blur,
        spread: 0,
        color: egui::Color32::from_black_alpha(140),
    }
}
