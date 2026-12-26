use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, RichText, Stroke, StrokeKind,
    pos2, vec2,
};
use std::{path::PathBuf, sync::Arc};

pub const INK: Color32 = Color32::from_rgb(23, 22, 21);
pub const PAPER: Color32 = Color32::from_rgb(255, 252, 245);
pub const CANVAS: Color32 = Color32::from_rgb(245, 239, 228);
pub const YELLOW: Color32 = Color32::from_rgb(255, 211, 44);
pub const LIME: Color32 = Color32::from_rgb(215, 237, 121);
pub const PURPLE: Color32 = Color32::from_rgb(182, 161, 251);
pub const PINK: Color32 = Color32::from_rgb(255, 151, 182);
const MUTED: Color32 = Color32::from_rgb(91, 83, 75);
const FOCUS: Color32 = Color32::from_rgb(99, 60, 178);
const PRESS_SECONDS: f32 = 0.08;

pub fn apply(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut bold = fonts.families[&FontFamily::Proportional].clone();
    if let Some(windows) = std::env::var_os("WINDIR").map(PathBuf::from) {
        let directory = windows.join("Fonts");
        if let Ok(bytes) = std::fs::read(directory.join("segoeui.ttf")) {
            fonts
                .font_data
                .insert("segoe".into(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "segoe".into());
        }
        if let Ok(bytes) = std::fs::read(directory.join("segoeuib.ttf")) {
            fonts.font_data.insert(
                "segoe-bold".into(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            bold.insert(0, "segoe-bold".into());
        }
    }
    fonts.families.insert(bold_family(), bold);
    ctx.set_fonts(fonts);

    ctx.style_mut(|style| {
        let mut visuals = egui::Visuals::light();
        visuals.panel_fill = CANVAS;
        visuals.window_fill = PAPER;
        visuals.extreme_bg_color = Color32::from_rgb(255, 254, 250);
        visuals.override_text_color = Some(INK);
        visuals.selection.bg_fill = PURPLE;
        visuals.selection.stroke = Stroke::new(1.0_f32, FOCUS);
        for (widget, fill) in [
            (&mut visuals.widgets.inactive, PAPER),
            (&mut visuals.widgets.hovered, CANVAS),
            (&mut visuals.widgets.active, LIME),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::new(1.4_f32, INK);
            widget.corner_radius = CornerRadius::same(6);
        }
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(220, 213, 200);
        style.visuals = visuals;
        style.spacing.interact_size.y = 31.0;
        style.spacing.item_spacing = vec2(9.0, 7.0);
        style.spacing.button_padding = vec2(9.0, 5.0);
        style.animation_time = if animate_windows() {
            PRESS_SECONDS
        } else {
            0.0
        };
    });
}

fn animate_windows() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut animated: i32 = 1;
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut animated as *mut i32).cast(),
            0,
        )
    };
    read != 0 && animated != 0
}

fn bold_family() -> FontFamily {
    FontFamily::Name("LanScreenRust bold".into())
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(bold_family()).size(size)
}

pub fn panel(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .inner_margin(17)
        .outer_margin(3)
        .corner_radius(15)
        .stroke(Stroke::new(2.0_f32, INK))
        .shadow(egui::Shadow {
            offset: [6, 6],
            blur: 0,
            spread: 0,
            color: INK,
        })
}

pub fn folder(ui: &mut egui::Ui, accent: Color32, content: impl FnOnce(&mut egui::Ui)) {
    let left = ui.next_widget_position() + vec2(15.0, 1.0);
    let tab = Rect::from_min_size(left, vec2(104.0, 25.0));
    ui.painter()
        .rect_filled(tab.translate(vec2(5.0, 3.0)), 9, INK);
    ui.painter().rect(
        tab,
        9,
        accent,
        Stroke::new(2.0_f32, INK),
        StrokeKind::Inside,
    );
    ui.add_space(12.0);
    let margin = if ui.available_width() < 430.0 { 12 } else { 17 };
    panel(PAPER).inner_margin(margin).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        content(ui);
    });
}

pub fn pill(ui: &mut egui::Ui, label: &str, indicator: Color32) {
    egui::Frame::new()
        .fill(PAPER)
        .corner_radius(15)
        .inner_margin(egui::Margin::symmetric(10, 4))
        .stroke(Stroke::new(1.5_f32, INK))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (_, dot) = ui.allocate_space(vec2(10.0, 10.0));
                ui.painter()
                    .circle(dot.center(), 4.0, indicator, Stroke::new(1.0_f32, INK));
                ui.label(bold(label, 12.5));
            });
        });
}

#[derive(Clone, Copy)]
pub enum Icon {
    Screen,
    Play,
    Bolt,
    Sound,
    Network,
}

pub fn tile(ui: &mut egui::Ui, icon: Icon, accent: Color32) {
    let (_, rect) = ui.allocate_space(vec2(40.0, 39.0));
    ui.painter()
        .rect_filled(rect.translate(vec2(3.0, 3.0)), 9, INK);
    ui.painter().rect(
        rect,
        9,
        accent,
        Stroke::new(2.0_f32, INK),
        StrokeKind::Inside,
    );
    draw_icon(
        ui.painter(),
        Rect::from_center_size(rect.center(), vec2(22.0, 22.0)),
        icon,
        INK,
    );
}

pub fn title(ui: &mut egui::Ui, text: &str, caption: &str, color: Color32, icon: Icon) {
    if ui.available_width() < 310.0 {
        ui.label(bold(text, 20.0));
        ui.add_space(3.0);
        return;
    }
    ui.horizontal(|ui| {
        tile(ui, icon, color);
        ui.vertical(|ui| {
            ui.label(bold(text, 20.0));
            ui.label(RichText::new(caption).size(12.5).color(MUTED));
        });
    });
    ui.add_space(8.0);
}

pub fn button(ui: &mut egui::Ui, text: &str, fill: Color32, enabled: bool) -> bool {
    let color = if !enabled {
        MUTED
    } else if fill == INK {
        PAPER
    } else {
        INK
    };
    let label = ui
        .painter()
        .layout_no_wrap(text.into(), FontId::new(13.5, bold_family()), color);
    let compact_height = ui.ctx().content_rect().height() < 740.0;
    let height = if compact_height { 32.0 } else { 39.0 };
    let size = vec2(
        (label.size().x + 25.0)
            .max(ui.spacing().interact_size.x)
            .max(44.0),
        if fill == YELLOW { height + 5.0 } else { height },
    );
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, text));
    let press = ui.ctx().animate_bool_with_time(
        response.id,
        response.is_pointer_button_down_on(),
        ui.style().animation_time,
    );
    let hover = enabled && response.hovered();
    if hover {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    let shadow = if hover { 4.0 } else { 3.0 };
    painter.rect_filled(
        rect.translate(vec2(shadow, shadow)),
        8,
        INK.gamma_multiply(if enabled { 1.0 } else { 0.4 }),
    );
    let face = rect.translate(vec2(2.5 * press, 2.5 * press));
    let fill = if enabled { fill } else { CANVAS };
    painter.rect(face, 8, fill, Stroke::new(1.8_f32, INK), StrokeKind::Inside);
    if response.has_focus() {
        painter.rect_stroke(
            face.expand(2.0),
            9,
            Stroke::new(2.0_f32, FOCUS),
            StrokeKind::Outside,
        );
    }
    painter.galley(face.center() - label.size() * 0.5, label, color);
    response.clicked()
}

fn draw_icon(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let pt = |x: f32, y: f32| {
        pos2(
            rect.left() + x * rect.width() / 24.0,
            rect.top() + y * rect.height() / 24.0,
        )
    };
    let stroke = Stroke::new(1.9_f32, color);
    let line = |points: Vec<Pos2>| {
        painter.add(egui::Shape::line(points, stroke));
    };
    match icon {
        Icon::Screen => {
            painter.rect_stroke(
                Rect::from_min_max(pt(2.0, 4.0), pt(22.0, 17.0)),
                2,
                stroke,
                StrokeKind::Inside,
            );
            line(vec![pt(12.0, 17.0), pt(12.0, 21.0)]);
            line(vec![pt(7.0, 21.0), pt(17.0, 21.0)]);
        }
        Icon::Play => line(vec![
            pt(7.0, 3.0),
            pt(22.0, 12.0),
            pt(7.0, 21.0),
            pt(7.0, 3.0),
        ]),
        Icon::Bolt => line(vec![
            pt(14.0, 2.0),
            pt(5.0, 14.0),
            pt(11.0, 14.0),
            pt(10.0, 22.0),
            pt(20.0, 9.0),
            pt(13.0, 9.0),
            pt(14.0, 2.0),
        ]),
        Icon::Sound => {
            line(vec![
                pt(3.0, 9.0),
                pt(7.0, 9.0),
                pt(12.0, 5.0),
                pt(12.0, 19.0),
                pt(7.0, 15.0),
                pt(3.0, 15.0),
                pt(3.0, 9.0),
            ]);
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [pt(16.0, 7.0), pt(22.0, 9.0), pt(22.0, 15.0), pt(16.0, 17.0)],
                false,
                Color32::TRANSPARENT,
                stroke,
            ));
        }
        Icon::Network => {
            for (x, y) in [(9.0, 2.0), (1.0, 15.0), (17.0, 15.0)] {
                painter.rect_stroke(
                    Rect::from_min_max(pt(x, y), pt(x + 6.0, y + 6.0)),
                    1,
                    stroke,
                    StrokeKind::Inside,
                );
            }
            line(vec![pt(12.0, 8.0), pt(12.0, 11.0)]);
            line(vec![
                pt(4.0, 15.0),
                pt(4.0, 11.0),
                pt(20.0, 11.0),
                pt(20.0, 15.0),
            ]);
        }
    }
}

pub fn monitor_illustration(ui: &mut egui::Ui) {
    let (_, bounds) = ui.allocate_space(vec2(224.0, 150.0));
    let painter = ui.painter();
    let center = bounds.center();
    let outline = Stroke::new(3.0_f32, INK);
    let draw = |offset: egui::Vec2, size: egui::Vec2, angle: f32, color| {
        let rotate = egui::emath::Rot2::from_angle(angle);
        let half = size / 2.0;
        let corners = [
            vec2(-half.x, -half.y),
            vec2(half.x, -half.y),
            vec2(half.x, half.y),
            vec2(-half.x, half.y),
        ]
        .map(|point| center + offset + rotate * point);
        painter.add(egui::Shape::convex_polygon(
            corners.map(|point| point + vec2(5.0, 5.0)).to_vec(),
            INK,
            Stroke::NONE,
        ));
        painter.add(egui::Shape::convex_polygon(
            corners.to_vec(),
            color,
            outline,
        ));
    };
    draw(vec2(18.0, -12.0), vec2(151.0, 94.0), 0.17, PURPLE);
    draw(vec2(-16.0, 48.0), vec2(60.0, 15.0), -0.13, PAPER);
    draw(vec2(-15.0, -4.0), vec2(156.0, 99.0), -0.13, PAPER);
    draw(vec2(-15.0, -4.0), vec2(136.0, 80.0), -0.13, INK);
    draw_icon(
        painter,
        Rect::from_center_size(center + vec2(-16.0, -4.0), vec2(35.0, 35.0)),
        Icon::Play,
        LIME,
    );
    for (offset, size) in [(vec2(-97.0, -52.0), 12.0), (vec2(95.0, 39.0), 9.0)] {
        let p = center + offset;
        let points = [
            p + vec2(0.0, -size),
            p + vec2(size, 0.0),
            p + vec2(0.0, size),
            p + vec2(-size, 0.0),
        ];
        painter.add(egui::Shape::convex_polygon(points.to_vec(), PINK, outline));
    }
}
