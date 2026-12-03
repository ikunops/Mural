/// 应用自定义视觉样式（深色、圆角、舒适间距）
use eframe::egui;

pub fn apply_visuals(ctx: &egui::Context) {
    use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

    // 强制暗色主题（不跟随系统）
    ctx.set_theme(egui::Theme::Dark);

    // ---- 配色：深蓝灰底 + indigo 强调色 ----
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(Color32::from_rgb(225, 227, 235));
    v.panel_fill = Color32::from_rgb(24, 25, 31);
    v.window_fill = Color32::from_rgb(28, 29, 36);
    v.extreme_bg_color = Color32::from_rgb(18, 19, 24);
    v.faint_bg_color = Color32::from_rgb(33, 35, 43);
    v.code_bg_color = Color32::from_rgb(22, 23, 29);

    // 控件圆角
    let cr = CornerRadius::same(6);
    v.widgets.noninteractive.corner_radius = cr;
    v.widgets.inactive.corner_radius = cr;
    v.widgets.hovered.corner_radius = cr;
    v.widgets.active.corner_radius = cr;
    v.widgets.open.corner_radius = cr;

    // 控件背景
    v.widgets.noninteractive.bg_fill = Color32::from_rgb(32, 34, 42);
    v.widgets.inactive.bg_fill = Color32::from_rgb(44, 46, 56);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(40, 42, 51);
    v.widgets.hovered.bg_fill = Color32::from_rgb(56, 58, 70);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(52, 54, 66);
    v.widgets.active.bg_fill = Color32::from_rgb(99, 102, 241); // indigo
    v.widgets.active.weak_bg_fill = Color32::from_rgb(85, 88, 210);

    // 描边
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(45, 47, 57));
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(52, 55, 66));
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(99, 102, 241));
    v.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(130, 133, 255));

    // 选中高亮（标签页用）
    v.selection.bg_fill = Color32::from_rgb(99, 102, 241);
    v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(180, 182, 255));

    // 窗口/菜单
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 4],
        blur: 16,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };

    // 应用到所有主题
    ctx.all_styles_mut(|style| {
        style.visuals = v.clone();

        // ---- 间距：更舒展 ----
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.menu_margin = egui::Margin::same(8);
        style.spacing.window_margin = egui::Margin { left: 18, right: 18, top: 14, bottom: 14 };
        style.spacing.interact_size.y = 26.0;
        style.spacing.indent = 18.0;

        // ---- 字号：标题层级更明显 ----
        style.text_styles = [
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(12.5, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
        ]
        .into();
    });
}
