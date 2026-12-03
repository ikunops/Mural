//! 设置窗口：egui (eframe/glow) + mpv 实时预览 + 拖拽裁剪选区
//!
//! 预览：预览 mpv 实例通过 render API 渲染到 egui 的 PaintCallback（共享 glow GL 上下文），
//! 选区为归一化矩形，实时应用到壁纸 mpv（video-zoom/pan）。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::config::{Config, Crop};

/// UI 与壁纸播放器之间共享的状态
pub struct SharedState {
    pub cfg: Config,
    /// 视频分辨率（预览角标）；None = 未知
    pub video_res: Option<(u32, u32)>,
    /// 截图版本号（每次新截图 +1，UI 据此重载纹理）
    pub snapshot_version: u64,
    /// 用户点了「选择视频/应用」→ 主循环执行 loadfile
    pub load_requested: Arc<std::sync::atomic::AtomicBool>,
    /// 用户改了选区/适配模式 → 主循环执行 set_crop / set_fit_mode
    pub crop_dirty: Arc<std::sync::atomic::AtomicBool>,
    pub display_dirty: Arc<std::sync::atomic::AtomicBool>,
}

/// 选区把手尺寸（像素）
const HANDLE: f32 = 5.0;

/// 托盘/请求轮询的环境（由 main 注入）
pub struct PollEnv {
    pub cmd_tx: std::sync::mpsc::Sender<crate::Cmd>,
    pub egui_ctx: egui::Context,
    pub autostart_checked: bool,
    pub last_pause: bool,
}

pub struct SettingsApp {
    pub shared: Arc<Mutex<SharedState>>,
    /// 拖拽状态
    drag: Option<DragTarget>,
    /// 拖拽起点（Move 模式计算增量用）
    drag_origin: Option<egui::Pos2>,
    /// 拖角时的锚点（对角位置，归一化）
    drag_anchor: Option<(f64, f64)>,
    /// 预览加载失败提示
    pub error: Option<String>,
    /// main.rs 注入的轮询环境
    pub env: Option<PollEnv>,
    /// 静态预览图（选视频后截首帧加载）
    preview_tex: Option<egui::TextureHandle>,
    /// 预览纹理对应的截图版本（版本变了才重新读文件）
    preview_tex_version: u64,
    /// 截图重试计数
    retry: std::cell::Cell<usize>,
    /// 当前标签页
    tab: Tab,
}

/// 设置窗口的标签页
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Wallpaper,
    Playlist,
    Beautify,
}

impl Tab {
    fn label(&self) -> &'static str {
        match self {
            Tab::Wallpaper => "壁纸",
            Tab::Playlist => "播放列表",
            Tab::Beautify => "美化",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum DragTarget {
    Move,
    Corner(usize), // 0=左上 1=右上 2=左下 3=右下
}

impl SettingsApp {
    pub fn new(shared: Arc<Mutex<SharedState>>) -> Self {
        Self {
            shared,
            drag: None,
            drag_origin: None,
            drag_anchor: None,
            error: None,
            env: None,
            preview_tex: None,
            preview_tex_version: 0,
            retry: std::cell::Cell::new(0),
            tab: Tab::Wallpaper,
        }
    }

    /// 从截图文件刷新预览纹理（版本变化就重读，包括归零后的重新加载）
    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let ver = self.shared.lock().unwrap().snapshot_version;
        if ver == self.preview_tex_version {
            return; // 版本没变，不重读
        }
        if let Some(data) = crate::mpv_gl::load_snapshot() {
            if let Some(image) = image_from_bytes(&data) {
                let name = format!("preview_v{ver}");
                let handle = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
                self.preview_tex = Some(handle);
                self.preview_tex_version = ver;
            }
        }
    }

    /// main.rs 注入轮询环境
    pub fn set_poll_env(&mut self, cmd_tx: std::sync::mpsc::Sender<crate::Cmd>, egui_ctx: egui::Context) {
        self.env = Some(PollEnv {
            cmd_tx,
            egui_ctx,
            autostart_checked: crate::autostart::is_enabled(),
            last_pause: false,
        });
    }

    /// 选视频后：重置预览并请求截图（壁纸 mpv 加载新文件需要一点时间，
    /// 失败会由 ui 循环里的 retry 逻辑兜底重试）
    pub fn preview_load(&mut self, path: &str) {
        let _ = path;
        self.preview_tex = None;
        crate::mpv_gl::request_snapshot();
    }

    /// 每帧轮询：托盘菜单、暂停状态、UI 请求 → 壁纸线程命令
    fn poll(&mut self) {
        let Some(env) = &mut self.env else { return };

        // 托盘菜单事件
        while let Ok(menu_event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
            crate::tray::handle_menu_event(&menu_event);
        }

        // 打开设置窗口请求
        if crate::tray::SETTINGS_REQUESTED.swap(false, Ordering::Relaxed) {
            // Win32 直接恢复（egui 的 Minimized(false) 对已最小化窗口不可靠）
            restore_main_window();
            env.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // 面板刚打开：若还没有截图，立刻要一张
            if !crate::mpv_gl::has_snapshot() {
                let _ = crate::mpv_gl::request_snapshot();
            }
        }

        // 壁纸暂停：手动优先，其次全屏/电池（状态变化才发命令）
        let want_pause = crate::tray::MANUAL_PAUSED.load(Ordering::Relaxed)
            || crate::power::SHOULD_PAUSE.load(Ordering::Relaxed);
        if want_pause != env.last_pause {
            env.last_pause = want_pause;
            let _ = env.cmd_tx.send(crate::Cmd::Pause(want_pause));
        }

        // UI 请求
        let (load, crop_dirty, display_dirty, cfg_now) = {
            let st = self.shared.lock().unwrap();
            (
                st.load_requested.swap(false, Ordering::Relaxed),
                st.crop_dirty.swap(false, Ordering::Relaxed),
                st.display_dirty.swap(false, Ordering::Relaxed),
                st.cfg.clone(),
            )
        };
        if load {
            if let Some(p) = &cfg_now.video_path {
                let _ = env.cmd_tx.send(crate::Cmd::Load(p.clone()));
                let _ = env.cmd_tx.send(crate::Cmd::Fit(cfg_now.fit_mode.clone()));
                let c = cfg_now.crop;
                let _ = env.cmd_tx.send(crate::Cmd::Crop(c.x, c.y, c.w, c.h));
                let _ = cfg_now.save();
            }
        }
        if crop_dirty {
            let c = cfg_now.crop;
            let _ = env.cmd_tx.send(crate::Cmd::Crop(c.x, c.y, c.w, c.h));
            let _ = cfg_now.save();
        }
        if display_dirty {
            let _ = env.cmd_tx.send(crate::Cmd::Fit(cfg_now.fit_mode.clone()));
            let _ = cfg_now.save();
        }

        // 自启开关
        if crate::tray::AUTOSTART_TOGGLED.swap(false, Ordering::Relaxed) {
            env.autostart_checked = !env.autostart_checked;
            let r = if env.autostart_checked {
                crate::autostart::enable()
            } else {
                crate::autostart::disable()
            };
            if let Err(e) = r {
                eprintln!("自启设置失败: {e}");
            }
            let mut c2 = cfg_now.clone();
            c2.autostart = env.autostart_checked;
            let _ = c2.save();
        }
    }
}

impl eframe::App for SettingsApp {
    /// 窗口隐藏时 eframe 不调用 ui()，只有 logic() —— 托盘事件必须在这里轮询
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        // 隐藏状态下也要保持重绘驱动（否则恢复后不刷新）
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // 首帧：加载中文字体 + 应用视觉样式
        init_fonts(&ctx);
        init_visuals(&ctx);
        // 每帧主动请求重绘（预览图更新后需要立即显示）
        ctx.request_repaint();
        // 注：托盘轮询在 logic() 里（窗口隐藏时也要能收到托盘事件）

        // 拦截窗口关闭：隐藏到托盘而不是退出应用
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // Win32 直接隐藏（比 egui Minimized 更彻底，恢复也更可靠）
            hide_main_window();
        }

        // 截图版本变化 → 重载纹理；还没有截图 → 每秒重试请求
        {
            let ver = self.shared.lock().unwrap().snapshot_version;
            if ver != self.preview_tex_version && crate::mpv_gl::has_snapshot() {
                self.refresh_preview(&ctx);
            } else if self.preview_tex.is_none() {
                let t = self.retry.get() + 1;
                self.retry.set(t);
                if t % 60 == 0 {
                    crate::mpv_gl::request_snapshot();
                }
            }
        }

        // ===== 顶栏：选择视频 + 重新应用 =====
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Mural")
                    .size(20.0)
                    .strong()
                    .color(egui::Color32::from_rgb(235, 237, 245)),
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("动态壁纸")
                    .size(13.0)
                    .color(egui::Color32::from_rgb(110, 114, 135)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("选择视频").size(13.0),
                        )
                        .fill(egui::Color32::from_rgb(99, 102, 241)),
                    )
                    .clicked()
                {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter(
                            "视频文件",
                            &["mp4", "mkv", "webm", "avi", "mov", "flv", "wmv"],
                        )
                        .set_title("选择动态壁纸视频")
                        .pick_file()
                    {
                        let p = path.display().to_string();
                        let mut st = self.shared.lock().unwrap();
                        st.cfg.video_path = Some(p);
                        st.load_requested.store(true, Ordering::Relaxed);
                        st.snapshot_version = 0; // 壁纸线程截图后会 +1
                        drop(st);
                        self.preview_tex = None; // 立即清空旧图
                        self.preview_tex_version = u64::MAX; // 哨兵：任何版本(含0)都触发刷新
                        self.retry.set(0);
                        self.preview_load("");
                    }
                }
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("重新应用").size(13.0))
                            .fill(egui::Color32::from_rgb(44, 46, 56)),
                    )
                    .clicked()
                {
                    self.shared
                        .lock()
                        .unwrap()
                        .load_requested
                        .store(true, Ordering::Relaxed);
                }
            });
        });
        ui.separator();

        // ===== 标签页导航 =====
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for tab in [Tab::Wallpaper, Tab::Playlist, Tab::Beautify] {
                let selected = self.tab == tab;
                let (bg, fg) = if selected {
                    (
                        egui::Color32::from_rgb(99, 102, 241),
                        egui::Color32::WHITE,
                    )
                } else {
                    (
                        egui::Color32::TRANSPARENT,
                        egui::Color32::from_rgb(150, 154, 172),
                    )
                };
                let btn = egui::Button::new(
                    egui::RichText::new(tab.label()).size(14.0).color(fg),
                )
                .fill(bg)
                .corner_radius(egui::CornerRadius::same(6))
                .min_size(egui::vec2(92.0, 30.0));
                if ui.add(btn).clicked() {
                    self.tab = tab;
                }
            }
        });
        ui.add_space(8.0);

        // ===== 按标签分派（内容区限制高度，给底部状态栏留空间）=====
        // 状态栏占 ~38px（含间距），内容区严格扣减
        let content_h = (ui.available_height() - 38.0).max(120.0);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), content_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_max_height(content_h);
                // 内容超出时裁剪，不挤压底部状态栏
                ui.set_clip_rect(ui.max_rect());
                match self.tab {
                    Tab::Wallpaper => self.page_wallpaper(ui),
                    Tab::Playlist => self.page_playlist(ui),
                    Tab::Beautify => self.page_beautify(ui),
                }
            },
        );

        // ===== 底部状态栏 =====
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("关闭窗口会隐藏到托盘，壁纸继续播放")
                    .size(11.5)
                    .color(egui::Color32::from_rgb(100, 104, 120)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new("Mural v0.1.1")
                        .size(11.5)
                        .color(egui::Color32::from_rgb(85, 89, 105)),
                );
            });
        });
    }
}

impl SettingsApp {
    /// 壁纸页：预览 + 画面适配 + 展示区域 + 当前视频
    fn page_wallpaper(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_size_before_wrap();
        let control_w = 228.0;
        // 预留：右面板 + 分隔 + 两侧间隙
        let preview_w = (avail.x - control_w - 28.0).max(200.0);
        let preview_size = egui::vec2(preview_w, (avail.y - 6.0).max(160.0));

        ui.horizontal(|ui| {
            // 左侧：预览（严格限定宽度）
            ui.allocate_ui_with_layout(
                preview_size,
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    draw_preview(ui, self, preview_size);
                },
            );

            ui.add_space(6.0);

            // 右侧：控制面板（严格限定宽度，超出裁剪）
            let ctrl_size = egui::vec2(control_w, (avail.y - 6.0).max(160.0));
            ui.allocate_ui_with_layout(
                ctrl_size,
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                ui.set_width(control_w);
                ui.set_max_width(control_w);
                ui.set_clip_rect(ui.max_rect());
                let (crop, video_path, fit_mode) = {
                    let st = self.shared.lock().unwrap();
                    (st.cfg.crop, st.cfg.video_path.clone(), st.cfg.fit_mode.clone())
                };

                ui.label(
                    egui::RichText::new("画面适配")
                        .size(13.0)
                        .strong()
                        .color(egui::Color32::from_rgb(180, 184, 200)),
                );
                ui.add_space(4.0);
                for (mode, label, hint) in [
                    ("fill", "裁剪铺满", "填满屏幕，可能裁掉边缘"),
                    ("fit", "完整显示", "保持比例，上下留黑边"),
                    ("stretch", "拉伸", "忽略比例，强行铺满"),
                ] {
                    let selected = fit_mode == mode;
                    if ui
                        .add(
                            egui::Button::new(label).min_size(egui::vec2(control_w - 20.0, 26.0)),
                        )
                        .clicked()
                    {
                        let mut st = self.shared.lock().unwrap();
                        st.cfg.fit_mode = mode.into();
                        // fill 需要可拖选框：默认落成屏幕比例居中框；其他模式清空
                        st.cfg.crop = Crop::default();
                        st.display_dirty.store(true, Ordering::Relaxed);
                        st.crop_dirty.store(true, Ordering::Relaxed);
                    }
                    if selected {
                        ui.add(
                            egui::Label::new(egui::RichText::new(hint).small())
                                .wrap_mode(egui::TextWrapMode::Wrap),
                        );
                    }
                }

                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("展示区域")
                        .size(13.0)
                        .strong()
                        .color(egui::Color32::from_rgb(180, 184, 200)),
                );
                ui.add_space(2.0);
                let c = crop;
                ui.monospace(format!("x {:.2}  y {:.2}", c.x, c.y));
                ui.monospace(format!("w {:.2}  h {:.2}", c.w, c.h));
                if ui.button("重置选区（全画面）").clicked() {
                    let mut st = self.shared.lock().unwrap();
                    st.cfg.crop = Crop::default();
                    st.crop_dirty.store(true, Ordering::Relaxed);
                }
                if !c.is_full() {
                    ui.add(
                        egui::Label::new(egui::RichText::new("拖动预览中的亮框调整显示区域").small())
                            .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                }

                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("当前视频")
                        .size(13.0)
                        .strong()
                        .color(egui::Color32::from_rgb(180, 184, 200)),
                );
                ui.add_space(2.0);
                match &video_path {
                    Some(p) => {
                        let path = std::path::Path::new(p);
                        let name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| p.clone());
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&name)
                                    .strong()
                                    .color(egui::Color32::from_rgb(235, 235, 240)),
                            )
                            .truncate()
                            .wrap_mode(egui::TextWrapMode::Truncate),
                        );
                        // 目录部分：中灰（不用 weak，深色主题下太暗看不见）
                        let dir = path
                            .parent()
                            .map(|d| d.to_string_lossy().to_string())
                            .unwrap_or_default();
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(dir)
                                    .small()
                                    .color(egui::Color32::from_rgb(140, 142, 150)),
                            )
                            .truncate()
                            .wrap_mode(egui::TextWrapMode::Truncate),
                        );
                    }
                    None => {
                        ui.label(
                            egui::RichText::new("未选择视频")
                                .color(egui::Color32::from_rgb(160, 162, 170)),
                        );
                    }
                }

                if let Some(e) = &self.error {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(e).color(egui::Color32::from_rgb(255, 99, 99)),
                        )
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                }
                },
            );
        });
    }

    /// 播放列表页：多视频管理 + 定时轮播
    fn page_playlist(&mut self, ui: &mut egui::Ui) {
        let (mut playlist, mut rotate_minutes, current_path) = {
            let st = self.shared.lock().unwrap();
            (
                st.cfg.playlist.clone(),
                st.cfg.rotate_minutes,
                st.cfg.video_path.clone(),
            )
        };

        let mut changed = false;
        let mut switch_to: Option<String> = None;

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("播放列表")
                    .size(16.0)
                    .strong()
                    .color(egui::Color32::from_rgb(235, 237, 245)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("添加视频...").clicked() {
                    if let Some(paths) = rfd::FileDialog::new()
                        .add_filter(
                            "视频文件",
                            &["mp4", "mkv", "webm", "avi", "mov", "flv", "wmv"],
                        )
                        .set_title("添加到播放列表")
                        .pick_files()
                    {
                        for p in paths {
                            let ps = p.display().to_string();
                            if !playlist.iter().any(|i| i.path == ps) {
                                playlist.push(crate::config::PlaylistItem {
                                    path: ps,
                                    enabled: true,
                                });
                            }
                        }
                        changed = true;
                    }
                }
            });
        });
        ui.add_space(6.0);

        if playlist.is_empty() {
            ui.label(
                egui::RichText::new("还没有添加视频。点右上角「添加视频...」开始。")
                    .color(egui::Color32::from_rgb(150, 152, 160)),
            );
        } else {
            // 列表区
            egui::ScrollArea::vertical()
                .max_height((ui.available_height() - 100.0).max(80.0))
                .show(ui, |ui| {
                    let mut remove_idx: Option<usize> = None;
                    let count = playlist.len();
                    for idx in 0..count {
                        let is_current =
                            current_path.as_deref() == Some(playlist[idx].path.as_str());
                        let missing = !playlist[idx].exists();

                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                // 启用开关
                                let mut en = playlist[idx].enabled;
                                if ui.checkbox(&mut en, "").changed() {
                                    playlist[idx].enabled = en;
                                    changed = true;
                                }

                                // 文件名 + 状态
                                ui.vertical(|ui| {
                                    let name_color = if missing {
                                        egui::Color32::from_rgb(120, 120, 130)
                                    } else {
                                        egui::Color32::from_rgb(230, 232, 238)
                                    };
                                    let mut name = egui::RichText::new(playlist[idx].name())
                                        .color(name_color);
                                    if is_current {
                                        name = name.strong();
                                    }
                                    ui.label(name);

                                    let mut tags: Vec<&str> = Vec::new();
                                    if is_current {
                                        tags.push("正在播放");
                                    }
                                    if missing {
                                        tags.push("文件不存在");
                                    }
                                    if !playlist[idx].enabled {
                                        tags.push("已停用");
                                    }
                                    if !tags.is_empty() {
                                        let c = if missing {
                                            egui::Color32::from_rgb(200, 120, 120)
                                        } else if is_current {
                                            egui::Color32::from_rgb(120, 200, 140)
                                        } else {
                                            egui::Color32::from_rgb(140, 142, 150)
                                        };
                                        ui.small(egui::RichText::new(tags.join(" · ")).color(c));
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("移除").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                        if !is_current && !missing && ui.button("播放").clicked()
                                        {
                                            switch_to = Some(playlist[idx].path.clone());
                                        }
                                    },
                                );
                            });
                        });
                        ui.add_space(2.0);
                    }
                    if let Some(i) = remove_idx {
                        playlist.remove(i);
                        changed = true;
                    }
                });

            // 轮播设置
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("定时轮播：每");
                let mut minutes = rotate_minutes as i32;
                if ui
                    .add(
                        egui::DragValue::new(&mut minutes)
                            .range(0..=1440)
                            .speed(1.0)
                            .suffix(" 分钟"),
                    )
                    .changed()
                {
                    rotate_minutes = minutes.max(0) as u64;
                    changed = true;
                }
                if rotate_minutes == 0 {
                    ui.label(
                        egui::RichText::new("（0 = 关闭）")
                            .color(egui::Color32::from_rgb(150, 152, 160)),
                    );
                } else {
                    let n = playlist.iter().filter(|i| i.enabled && i.exists()).count();
                    if n < 2 {
                        ui.label(
                            egui::RichText::new("（需至少 2 个启用的视频）")
                                .color(egui::Color32::from_rgb(220, 180, 100)),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(format!("（{n} 个视频循环）"))
                                .color(egui::Color32::from_rgb(120, 200, 140)),
                        );
                    }
                }
            });
        }

        // 写回
        if changed || switch_to.is_some() {
            let mut st = self.shared.lock().unwrap();
            st.cfg.playlist = playlist;
            st.cfg.rotate_minutes = rotate_minutes;
            if let Some(p) = &switch_to {
                st.cfg.video_path = Some(p.clone());
                st.load_requested.store(true, Ordering::Relaxed);
                st.snapshot_version = 0;
            }
            let cfg = st.cfg.clone();
            drop(st);
            let _ = cfg.save();

            if let Some(p) = switch_to {
                self.preview_tex = None;
                self.preview_tex_version = u64::MAX;
                self.retry.set(0);
                self.preview_load(&p);
            }
        }
    }

    /// 美化页：系统集成 + 外观增强
    fn page_beautify(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("系统设置")
                    .size(16.0)
                    .strong()
                    .color(egui::Color32::from_rgb(235, 237, 245)),
            );
        });
        ui.add_space(10.0);

        // ---- 开机自启 ----
        ui.group(|ui| {
            ui.set_min_width(ui.available_width() - 20.0);
            let mut enabled = crate::autostart::is_enabled();
            if ui
                .checkbox(&mut enabled, "开机自动启动壁纸")
                .changed()
            {
                let r = if enabled {
                    crate::autostart::enable()
                } else {
                    crate::autostart::disable()
                };
                match r {
                    Ok(()) => {
                        let mut st = self.shared.lock().unwrap();
                        st.cfg.autostart = enabled;
                        let cfg = st.cfg.clone();
                        drop(st);
                        let _ = cfg.save();
                    }
                    Err(e) => {
                        self.error = Some(format!("设置开机自启失败: {e}"));
                    }
                }
            }
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("启动后自动恢复上次的壁纸视频，无需手动打开")
                    .size(11.5)
                    .color(egui::Color32::from_rgb(120, 124, 140)),
            );
        });

        ui.add_space(12.0);
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("调整 Windows 外观相关的增强功能。")
                .color(egui::Color32::from_rgb(160, 162, 170)),
        );
        ui.group(|ui| {
            ui.set_min_width(ui.available_width() - 20.0);
            ui.label(
                egui::RichText::new("功能开发中")
                    .size(14.0)
                    .color(egui::Color32::from_rgb(120, 124, 140)),
            );
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("透明/模糊任务栏、桌面组件（时钟/天气）、桌面收纳")
                    .size(11.5)
                    .color(egui::Color32::from_rgb(100, 104, 120)),
            );
        });
    }
}

/// 从 PNG/JPEG 字节解码 egui 纹理图像
fn image_from_bytes(data: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(data).ok()?;
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

/// 绘制预览区：
///   上区 = 屏幕效果（所见即所得）
///   下区 = 原始静态帧 + 可拖的裁剪框（宽高比锁定屏幕比例）
///
/// 布局约束：两个区块都严格裁剪在自己的 rect 内，绝不溢出到相邻区域。
fn draw_preview(ui: &mut egui::Ui, app: &mut SettingsApp, size: egui::Vec2) {
    ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(size.x);
        ui.set_height(size.y);

        let tex = app.preview_tex.clone();
        let (video_res, mut crop, fit_mode) = {
            let st = app.shared.lock().unwrap();
            (st.video_res, st.cfg.crop, st.cfg.fit_mode.clone())
        };
        let (scr_w_px, scr_h_px) = crate::primary_screen_size_pub();
        let screen_ratio = scr_w_px as f32 / scr_h_px as f32;

        let gap = 4.0;
        let top_h = (size.y * 0.46).max(60.0);
        let bot_h = (size.y - top_h - gap).max(60.0);

        // ===================== 上区 =====================
        let (top_rect, _r1) =
            ui.allocate_exact_size(egui::vec2(size.x, top_h), egui::Sense::hover());
        {
            let p1 = ui.painter().with_clip_rect(top_rect);
            p1.rect_filled(top_rect, 6.0, egui::Color32::from_rgb(14, 14, 18));

            let content = egui::Rect::from_min_max(
                top_rect.min + egui::vec2(6.0, 22.0),
                top_rect.max - egui::vec2(6.0, 6.0),
            );
            let (scr_w, scr_h) = fit_ratio(screen_ratio, content.width(), content.height());
            let screen_rect =
                egui::Rect::from_center_size(content.center(), egui::vec2(scr_w, scr_h));

            if let Some(tex) = &tex {
                let full_uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                let tex_size = tex.size_vec2();
                let tex_ratio = tex_size.x / tex_size.y;
                match fit_mode.as_str() {
                    "fit" => {
                        p1.rect_filled(screen_rect, 0.0, egui::Color32::BLACK);
                        let (dw, dh) =
                            fit_ratio(tex_ratio, screen_rect.width(), screen_rect.height());
                        let img =
                            egui::Rect::from_center_size(screen_rect.center(), egui::vec2(dw, dh));
                        p1.image(tex.id(), img, full_uv, egui::Color32::WHITE);
                    }
                    "stretch" => {
                        p1.image(tex.id(), screen_rect, full_uv, egui::Color32::WHITE);
                    }
                    _ => {
                        let uv = if crop.is_full() {
                            fill_uv(tex_ratio, screen_ratio)
                        } else {
                            egui::Rect::from_min_max(
                                egui::pos2(crop.x as f32, crop.y as f32),
                                egui::pos2((crop.x + crop.w) as f32, (crop.y + crop.h) as f32),
                            )
                        };
                        p1.image(tex.id(), screen_rect, uv, egui::Color32::WHITE);
                    }
                }
                p1.rect_stroke(
                    screen_rect,
                    0.0,
                    egui::Stroke::new(1.0, egui::Color32::from_rgb(70, 74, 105)),
                    egui::StrokeKind::Inside,
                );
            } else {
                p1.text(
                    screen_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "正在生成预览...",
                    egui::FontId::proportional(13.0),
                    egui::Color32::GRAY,
                );
            }

            let title = match fit_mode.as_str() {
                "fit" => "屏幕效果 · 完整显示",
                "stretch" => "屏幕效果 · 拉伸",
                _ => "屏幕效果 · 裁剪铺满",
            };
            p1.text(
                top_rect.left_top() + egui::vec2(10.0, 6.0),
                egui::Align2::LEFT_TOP,
                title,
                egui::FontId::proportional(12.0),
                egui::Color32::from_gray(175),
            );
            let info = match video_res {
                Some((w, h)) => format!("素材 {w}×{h} → 屏幕 {scr_w_px}×{scr_h_px}"),
                None => format!("屏幕 {scr_w_px}×{scr_h_px}"),
            };
            p1.text(
                top_rect.right_top() + egui::vec2(-10.0, 6.0),
                egui::Align2::RIGHT_TOP,
                info,
                egui::FontId::monospace(10.0),
                egui::Color32::from_gray(135),
            );
        }

        ui.add_space(gap);

        // ===================== 下区 =====================
        let (bot_rect, resp) = ui.allocate_exact_size(
            egui::vec2(size.x, bot_h),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );

        let p2 = ui.painter().with_clip_rect(bot_rect);
        p2.rect_filled(bot_rect, 6.0, egui::Color32::from_rgb(18, 18, 22));

        let Some(tex) = &tex else {
            p2.text(
                bot_rect.center(),
                egui::Align2::CENTER_CENTER,
                "正在生成预览...",
                egui::FontId::proportional(13.0),
                egui::Color32::GRAY,
            );
            return;
        };

        let tex_size = tex.size_vec2();
        let tex_ratio = tex_size.x / tex_size.y;

        let img_area = egui::Rect::from_min_max(
            bot_rect.min + egui::vec2(4.0, 4.0),
            bot_rect.max - egui::vec2(4.0, 18.0),
        );
        let (fw, fh) = fit_ratio(tex_ratio, img_area.width(), img_area.height());
        let frame_rect = egui::Rect::from_center_size(img_area.center(), egui::vec2(fw, fh));

        draw_checkerboard(&p2, frame_rect);
        p2.image(
            tex.id(),
            frame_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );

        if fit_mode == "fill" {
            let box_aspect = screen_ratio / tex_ratio;

            if crop.is_full() {
                crop = default_fill_crop(tex_ratio, screen_ratio);
                let mut st = app.shared.lock().unwrap();
                st.cfg.crop = crop;
                st.crop_dirty.store(true, Ordering::Relaxed);
            }

            let want_h = (crop.w as f32 / box_aspect) as f64;
            if (want_h - crop.h).abs() > 0.002 && want_h <= 1.0 {
                let cy = crop.y + crop.h / 2.0;
                crop.h = want_h;
                crop.y = (cy - crop.h / 2.0).clamp(0.0, 1.0 - crop.h);
                let mut st = app.shared.lock().unwrap();
                st.cfg.crop = crop;
                st.crop_dirty.store(true, Ordering::Relaxed);
            }

            let sel = screen_from_crop(frame_rect, crop);
            let handles = handle_points(sel);
            let hover = ui.input(|i| i.pointer.hover_pos());
            let hit_corner =
                hover.and_then(|pos| handles.iter().position(|h| pos.distance(*h) < HANDLE * 2.6));
            let in_box = hover.map(|pos| sel.contains(pos)).unwrap_or(false);

            if hit_corner.is_some() {
                ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::ResizeNwSe);
            } else if in_box {
                ui.output_mut(|o| o.cursor_icon = egui::CursorIcon::Move);
            }

            if resp.drag_started() {
                app.drag = match hit_corner {
                    Some(i) => Some(DragTarget::Corner(i)),
                    None if in_box => Some(DragTarget::Move),
                    None => None,
                };
                app.drag_origin = hover;
                if let Some(DragTarget::Corner(i)) = app.drag {
                    app.drag_anchor = Some(match i {
                        0 => (crop.x + crop.w, crop.y + crop.h),
                        1 => (crop.x, crop.y + crop.h),
                        2 => (crop.x + crop.w, crop.y),
                        _ => (crop.x, crop.y),
                    });
                }
            }

            if resp.dragged() {
                if let (Some(pos), Some(target)) = (hover, app.drag) {
                    let mut c = app.shared.lock().unwrap().cfg.crop;
                    match target {
                        DragTarget::Move => {
                            if let Some(origin) = app.drag_origin {
                                let d = egui::vec2(
                                    (pos.x - origin.x) / frame_rect.width(),
                                    (pos.y - origin.y) / frame_rect.height(),
                                );
                                c.x = (c.x + d.x as f64).clamp(0.0, 1.0 - c.w);
                                c.y = (c.y + d.y as f64).clamp(0.0, 1.0 - c.h);
                                app.drag_origin = Some(pos);
                            }
                        }
                        DragTarget::Corner(_) => {
                            let anchor = app.drag_anchor.unwrap_or((c.x, c.y));
                            let u = (((pos.x - frame_rect.left()) / frame_rect.width())
                                .clamp(0.0, 1.0)) as f64;
                            let v = (((pos.y - frame_rect.top()) / frame_rect.height())
                                .clamp(0.0, 1.0)) as f64;

                            let mut new_w = (u - anchor.0).abs().max(0.04);
                            let mut new_h = (new_w as f32 / box_aspect) as f64;
                            if new_h > 1.0 {
                                new_h = 1.0;
                                new_w = (1.0f32 * box_aspect) as f64;
                            }
                            if new_w > 1.0 {
                                new_w = 1.0;
                                new_h = (1.0f32 / box_aspect) as f64;
                            }

                            let nx = if u < anchor.0 { anchor.0 - new_w } else { anchor.0 };
                            let ny = if v < anchor.1 { anchor.1 - new_h } else { anchor.1 };

                            c.x = nx.clamp(0.0, 1.0 - new_w);
                            c.y = ny.clamp(0.0, 1.0 - new_h);
                            c.w = new_w;
                            c.h = new_h;
                        }
                    }
                    {
                        let mut st = app.shared.lock().unwrap();
                        st.cfg.crop = c;
                        st.crop_dirty.store(true, Ordering::Relaxed);
                    }
                }
            }
            if resp.drag_stopped() {
                app.drag = None;
                app.drag_origin = None;
                app.drag_anchor = None;
            }

            let sel_now = screen_from_crop(frame_rect, app.shared.lock().unwrap().cfg.crop);
            let pc = ui.painter().with_clip_rect(frame_rect);
            for r in mask_rects(frame_rect, sel_now) {
                pc.rect_filled(r, 0.0, egui::Color32::from_black_alpha(115));
            }
            draw_dashed_rect(&pc, sel_now, egui::Color32::from_rgb(255, 200, 80));
            for h in handle_points(sel_now) {
                pc.circle_filled(h, HANDLE, egui::Color32::WHITE);
                pc.circle_stroke(h, HANDLE, egui::Stroke::new(1.5, egui::Color32::from_gray(70)));
            }

            p2.text(
                bot_rect.left_bottom() + egui::vec2(8.0, -4.0),
                egui::Align2::LEFT_BOTTOM,
                "拖动框内平移 · 拖四角缩放",
                egui::FontId::proportional(10.5),
                egui::Color32::from_gray(150),
            );
        } else {
            let pc = ui.painter().with_clip_rect(frame_rect);
            draw_dashed_rect(&pc, frame_rect, egui::Color32::from_gray(110));
            p2.text(
                bot_rect.left_bottom() + egui::vec2(8.0, -4.0),
                egui::Align2::LEFT_BOTTOM,
                match fit_mode.as_str() {
                    "fit" => "完整显示：整个画面都在屏幕内",
                    _ => "拉伸：画面被强行铺满（注意变形）",
                },
                egui::FontId::proportional(10.5),
                egui::Color32::from_gray(150),
            );
        }
    });
}

/// 屏幕比例的默认裁剪框（素材内最大居中框）
fn default_fill_crop(tex_ratio: f32, screen_ratio: f32) -> Crop {
    let k = screen_ratio / tex_ratio;
    if k >= 1.0 {
        Crop {
            x: 0.0,
            y: (1.0 - 1.0 / k as f64) / 2.0,
            w: 1.0,
            h: (1.0 / k) as f64,
        }
    } else {
        Crop {
            x: (1.0 - k as f64) / 2.0,
            y: 0.0,
            w: k as f64,
            h: 1.0,
        }
    }
}

/// fill 模式下：按屏幕比例从原帧居中裁出的 UV
fn fill_uv(tex_ratio: f32, screen_ratio: f32) -> egui::Rect {
    if tex_ratio > screen_ratio {
        let w = screen_ratio / tex_ratio;
        let x = (1.0 - w) / 2.0;
        egui::Rect::from_min_max(egui::pos2(x, 0.0), egui::pos2(x + w, 1.0))
    } else {
        let h = tex_ratio / screen_ratio;
        let y = (1.0 - h) / 2.0;
        egui::Rect::from_min_max(egui::pos2(0.0, y), egui::pos2(1.0, y + h))
    }
}

/// 画虚线矩形（限制在 clip 内）
fn draw_dashed_rect(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let dash = 5.0;
    let gap = 3.5;
    let stroke = egui::Stroke::new(1.5, color);
    let r = rect.intersect(painter.clip_rect());
    if r.width() < 1.0 || r.height() < 1.0 {
        return;
    }
    let mut x = r.left();
    while x < r.right() {
        let x2 = (x + dash).min(r.right());
        painter.line_segment([egui::pos2(x, r.top()), egui::pos2(x2, r.top())], stroke);
        painter.line_segment([egui::pos2(x, r.bottom()), egui::pos2(x2, r.bottom())], stroke);
        x += dash + gap;
    }
    let mut y = r.top();
    while y < r.bottom() {
        let y2 = (y + dash).min(r.bottom());
        painter.line_segment([egui::pos2(r.left(), y), egui::pos2(r.left(), y2)], stroke);
        painter.line_segment([egui::pos2(r.right(), y), egui::pos2(r.right(), y2)], stroke);
        y += dash + gap;
    }
}

/// 棋盘格（透明区域示意）
fn draw_checkerboard(painter: &egui::Painter, rect: egui::Rect) {
    let cell: f32 = 10.0;
    let mut y = rect.top();
    let mut row = 0usize;
    while y < rect.bottom() {
        let mut x = rect.left();
        let mut col = 0usize;
        while x < rect.right() {
            let w = cell.min(rect.right() - x);
            let h = cell.min(rect.bottom() - y);
            let dark = (row + col) % 2 == 0;
            let color = if dark {
                egui::Color32::from_gray(70)
            } else {
                egui::Color32::from_gray(52)
            };
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h)),
                0.0,
                color,
            );
            x += cell;
            col += 1;
        }
        y += cell;
        row += 1;
    }
}

/// 首帧应用视觉样式（只执行一次）
fn init_visuals(ctx: &egui::Context) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| crate::visuals::apply_visuals(ctx));
}

/// 用 Win32 API 隐藏主窗口（关闭按钮 → 托盘）
fn hide_main_window() {
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    let mut hwnds: Vec<windows::Win32::Foundation::HWND> = Vec::new();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(enum_own_window),
            windows::Win32::Foundation::LPARAM(&mut hwnds as *mut _ as isize),
        );
        for hwnd in hwnds {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 用 Win32 API 恢复主窗口（从最小化/隐藏状态）
fn restore_main_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNORMAL,
    };
    unsafe {
        // 找本进程的主窗口
        let pid = std::process::id();
        let mut hwnds: Vec<windows::Win32::Foundation::HWND> = Vec::new();
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(enum_own_window),
            windows::Win32::Foundation::LPARAM(&mut hwnds as *mut _ as isize),
        );
        let _ = pid;
        for hwnd in hwnds {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                // 隐藏的窗口用 SW_SHOWNORMAL 显示并激活
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// 枚举回调：收集属于本进程的可见窗口
unsafe extern "system" fn enum_own_window(
    hwnd: windows::Win32::Foundation::HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindowVisible};
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == std::process::id() && IsWindowVisible(hwnd).as_bool() {
        let vec = &mut *(lparam.0 as *mut Vec<windows::Win32::Foundation::HWND>);
        vec.push(hwnd);
    }
    windows::Win32::Foundation::BOOL(1)
}

/// 首帧加载中文字体（微软雅黑，Win10/11 自带）
fn init_fonts(ctx: &egui::Context) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut fonts = egui::FontDefinitions::default();
        // 优先思源黑体（NotoSansSC，单一 TTF，屏幕阅读清晰）；
        // 回退到等线/黑体/雅黑。TTC 字体集合在 egui 下渲染发虚，故避开。
        let candidates = [
            "C:/Windows/Fonts/NotoSansSC-VF.ttf",
            "C:/Windows/Fonts/Deng.ttf",
            "C:/Windows/Fonts/simhei.ttf",
        ];
        for (idx, path) in candidates.iter().enumerate() {
            if let Ok(data) = std::fs::read(path) {
                let name = if idx == 0 { "main_cjk" } else { "fallback_cjk" };
                fonts
                    .font_data
                    .insert(name.into(), egui::FontData::from_owned(data).into());
                let family = fonts
                    .families
                    .entry(egui::FontFamily::Proportional)
                    .or_default();
                if idx == 0 {
                    family.insert(0, name.into()); // 主字体
                } else {
                    family.push(name.into()); // 兜底
                }
                // 等宽也注入，避免中文方块
                fonts
                    .families
                    .entry(egui::FontFamily::Monospace)
                    .or_default()
                    .push(name.into());
                if idx == 0 {
                    break; // 主字体找到就够了
                }
            }
        }
        ctx.set_fonts(fonts);
    });
}

/// 在 max_w × max_h 内按 ratio 求最大内接矩形
fn fit_ratio(ratio: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    let mut w = max_w;
    let mut h = w / ratio;
    if h > max_h {
        h = max_h;
        w = h * ratio;
    }
    (w, h)
}

/// 选区四角把手坐标
fn handle_points(sel: egui::Rect) -> [egui::Pos2; 4] {
    [sel.left_top(), sel.right_top(), sel.left_bottom(), sel.right_bottom()]
}

/// 预览区减去选区 → 四片遮罩
fn mask_rects(outer: egui::Rect, sel: egui::Rect) -> Vec<egui::Rect> {
    let clamped = sel.intersect(outer);
    vec![
        egui::Rect::from_min_max(outer.left_top(), egui::pos2(outer.right(), clamped.top())),
        egui::Rect::from_min_max(egui::pos2(outer.left(), clamped.bottom()), outer.right_bottom()),
        egui::Rect::from_min_max(egui::pos2(outer.left(), clamped.top()), egui::pos2(clamped.left(), clamped.bottom())),
        egui::Rect::from_min_max(egui::pos2(clamped.right(), clamped.top()), egui::pos2(outer.right(), clamped.bottom())),
    ]
}

/// crop(0..1) → 预览区矩形
fn screen_from_crop(rect: egui::Rect, c: Crop) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(
            rect.left() + (c.x as f32) * rect.width(),
            rect.top() + (c.y as f32) * rect.height(),
        ),
        egui::pos2(
            rect.left() + ((c.x + c.w) as f32) * rect.width(),
            rect.top() + ((c.y + c.h) as f32) * rect.height(),
        ),
    )
}
