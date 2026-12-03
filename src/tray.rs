//! 托盘菜单：设置 / 暂停 / 自启 / 退出
//!
//! 图标为程序内绘制的「圆角渐变方块 + 播放三角」，超采样抗锯齿，无外部资源。

use anyhow::Result;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

// 菜单 ID
const ID_SETTINGS: &str = "settings";
const ID_PAUSE: &str = "pause";
const ID_QUIT: &str = "quit";
const ID_AUTOSTART: &str = "autostart";

/// 用户手动暂停标志（优先级高于自动暂停）
pub static MANUAL_PAUSED: AtomicBool = AtomicBool::new(false);
/// 打开设置窗口请求
pub static SETTINGS_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 退出信号
pub static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// 自启开关变化
pub static AUTOSTART_TOGGLED: AtomicBool = AtomicBool::new(false);
/// 暂停按钮文字是否应显示为"播放"（当前处于暂停态）
pub static PAUSE_LABEL_FLIP: AtomicBool = AtomicBool::new(false);

/// 应用图标：egui 官方 logo（白底网格 + 橙色块），托盘与窗口共用。
///
/// 内嵌 PNG 解码为 RGBA，避免运行时读取外部文件。
pub fn build_icon_rgba(size: usize) -> (Vec<u8>, u32, u32) {
    // 内嵌的 egui 官方图标（assets/egui_icon.png）
    const ICON_PNG: &[u8] = include_bytes!("../assets/egui_icon.png");
    let fallback = || (vec![0u8, 0, 0, 0], 1u32, 1u32);
    let Ok(img) = image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png) else {
        return fallback();
    };
    // 缩放到目标尺寸（托盘 32px、窗口 64px）
    let scaled = img.resize_exact(
        size as u32,
        size as u32,
        image::imageops::FilterType::Lanczos3,
    );
    let rgba = scaled.to_rgba8();
    (rgba.into_raw(), size as u32, size as u32)
}

/// 三角形符号距离（>0 内部）；`round` 为圆角量
#[allow(dead_code)]
fn tri_sdf(px: f32, py: f32, tri: &[(f32, f32); 3], round: f32) -> f32 {
    // 点到三条边内侧的最小距离
    let mut d = f32::INFINITY;
    for i in 0..3 {
        let (ax, ay) = tri[i];
        let (bx, by) = tri[(i + 1) % 3];
        // 边向量的法线（指向内部）
        let ex = bx - ax;
        let ey = by - ay;
        let len = (ex * ex + ey * ey).sqrt();
        let nx_ = -ey / len;
        let ny_ = ex / len;
        // 三角顶点逆时针为正法向朝内（此顶点序是顺时针，取反）
        let side = (px - ax) * nx_ + (py - ay) * ny_;
        d = d.min(-side);
    }
    // 圆化：距离场减圆角
    d + round
}

fn build_icon() -> Result<tray_icon::Icon> {
    let (rgba, w, h) = build_icon_rgba(32);
    Ok(tray_icon::Icon::from_rgba(rgba, w, h)?)
}

pub fn create_tray() -> Result<TrayIcon> {
    let icon = build_icon()?;

    let settings = MenuItem::with_id(ID_SETTINGS, "设置...", true, None);
    let pause = MenuItem::with_id(ID_PAUSE, "暂停播放", true, None);
    // 初始勾选状态从注册表读取
    let autostart_enabled = crate::autostart::is_enabled();
    let autostart =
        CheckMenuItem::with_id(ID_AUTOSTART, "开机自启", true, autostart_enabled, None);
    let quit = MenuItem::with_id(ID_QUIT, "退出", true, None);

    let menu = Menu::new();
    let _ = menu.append(&settings);
    let _ = menu.append(&pause);
    let _ = menu.append(&autostart);
    let _ = menu.append(&quit);

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Mural 动态壁纸")
        .with_icon(icon)
        .build()?;

    Ok(tray)
}

/// 处理一条菜单事件
pub fn handle_menu_event(event: &MenuEvent) {
    match event.id().as_ref() {
        ID_SETTINGS => {
            SETTINGS_REQUESTED.store(true, Ordering::Relaxed);
        }
        ID_PAUSE => {
            let cur = MANUAL_PAUSED.load(Ordering::Relaxed);
            MANUAL_PAUSED.store(!cur, Ordering::Relaxed);
        }
        ID_AUTOSTART => {
            AUTOSTART_TOGGLED.store(true, Ordering::Relaxed);
        }
        ID_QUIT => {
            QUIT_REQUESTED.store(true, Ordering::Relaxed);
        }
        _ => {}
    }
}
