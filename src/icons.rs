//! Font Awesome Free 6.7.2 Solid. See assets/FontAwesome-LICENSE.txt.
use eframe::egui;
use crate::theme;

#[derive(Clone, Copy)]
pub enum Icon {
    Play = 0xf04b,
    Pause = 0xf04c,
    Replay = 0xf2f9,
    Volume = 0xf028,
    Mute = 0xf6a9,
    Chat = 0xf27a,
    Stats = 0xf080,
    Settings = 0xf013,
    Fullscreen = 0xf065,
    FullscreenExit = 0xf066,
    More = 0xf141,
    Expand = 0xf2d0,
    Stop = 0xf04d,
    Plus = 0x2b,
    Home = 0xf015,
}

pub fn paint(painter: &egui::Painter, rect: egui::Rect, icon: Icon, color: egui::Color32) {
    let font = egui::FontId::new(rect.height(), egui::FontFamily::Name("icons".into()));
    painter.text(rect.center(), egui::Align2::CENTER_CENTER,
        char::from_u32(icon as u32).unwrap(), font, color);
}

pub fn button(ui: &mut egui::Ui, icon: Icon, selected: bool, tooltip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(32.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tooltip));
    let active = response.hovered() || response.has_focus();
    let color = if active {
        ui.painter().rect_filled(rect, 8, theme::CONTROL_HOVER);
        theme::TEXT
    } else if selected {
        ui.painter().rect_filled(rect, 8, theme::ACCENT_SOFT);
        theme::ACCENT_LIGHT
    } else {
        theme::MUTED
    };
    paint(ui.painter(), rect.shrink(8.0), icon, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tooltip)
}


#[cfg(test)]
#[test]
fn bundled_icons_render() {
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx);
    let mut output = ctx.run_ui(Default::default(), |ui| {
        button(ui, Icon::Chat, false, "Chat");
    });
    output.textures_delta.clear();
}
