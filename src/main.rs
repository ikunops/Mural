//! Mural — Rust 动态视频壁纸（嵌入桌面层，支持裁剪与播放列表）
//!
//! 架构：
//!   壁纸 mpv —— 壁纸线程（WorkerW 嵌入窗口，wid 渲染，命令经通道下发）
//!   设置窗口 —— eframe/egui 主线程（glow GL 上下文 + mpv render API 预览）
//!               App::update 每帧顺带轮询托盘事件与 UI 请求
//!   节能    —— 独立轮询线程（全屏/电池 → SHOULD_PAUSE 原子量）

// 发布构建为 GUI 子系统：双击或开机自启都不再附带控制台窗口；
// 调试构建保留控制台，方便 cargo run 直接看日志
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod mpv_gl;
mod player;
mod power;
mod settings;
mod tray;
mod visuals;
mod wallpaper;

use anyhow::{Context, Result};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::OpenGL::wglGetProcAddress as wgl_get_proc_raw;

/// 壁纸播放器的控制命令（UI 线程 → 壁纸线程）
#[derive(Debug, Clone)]
pub enum Cmd {
    Load(String),
    Screenshot(String),
    Pause(bool),
    Volume(i64),
    Speed(f64),
    Fit(String),
    Crop(f64, f64, f64, f64),
    Quit,
}

fn main() -> Result<()> {
    // 单实例：命名互斥体
    let _mutex = single_instance();
    if _mutex.is_none() {
        eprintln!("Mural 已在运行");
        return Ok(());
    }

    let cfg = config::Config::load();

    // ---- 共享 UI 状态 ----
    let shared = Arc::new(Mutex::new(settings::SharedState {
        cfg: cfg.clone(),
        video_res: None,
        snapshot_version: 0,
        load_requested: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        crop_dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        display_dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }));

    // ---- 壁纸线程 ----
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Cmd>();
    // ready 信号：初始化（嵌入+播放器启动）完成后立即发，与线程生命周期解耦
    let (wall_ready_tx, wall_ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let wall_cfg = cfg.clone();
    let cmd_tx_snapshot = cmd_tx.clone();
    let shared_for_wall = shared.clone();
    let wall_thread = std::thread::spawn(move || {
        run_wallpaper(wall_cfg, cmd_rx, wall_ready_tx, cmd_tx_snapshot, shared_for_wall);
    });

    // 等壁纸初始化完成
    match wall_ready_rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => anyhow::bail!("壁纸线程失败: {e}"),
        Err(_) => anyhow::bail!("壁纸线程启动超时"),
    }

    // ---- 节能监控 ----
    power::spawn_watcher(cfg.pause_fullscreen, cfg.pause_on_battery);

    // ---- 托盘 ----
    let _tray = tray::create_tray()?;

    // ---- eframe 设置窗口（主事件循环；App::update 内轮询托盘与请求）----
    let shared_for_app = shared.clone();
    let cmd_tx_for_app = cmd_tx.clone();
    let native = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(settings::SETTINGS_TITLE)
            .with_inner_size([800.0, 560.0])
            // 再小的话顶栏按钮、标签页会挤在一起被裁掉
            .with_min_inner_size([680.0, 420.0])
            .with_icon(icon_data_from_rgba()),
        ..Default::default()
    };

    let app_result = eframe::run_native(
        "Mural",
        native,
        Box::new(move |cc| {
            // 有配置视频时先请求一张截图做预览（壁纸线程已就绪）
            let preview_path = shared_for_app.lock().unwrap().cfg.video_path.clone();
            let mut app = settings::SettingsApp::new(shared_for_app.clone());
            if preview_path.is_some() {
                app.preview_load("");
            }
            app.set_poll_env(cmd_tx_for_app, cc.egui_ctx.clone());
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = app_result {
        anyhow::bail!("eframe 启动失败: {e}");
    }

    // eframe 退出（设置窗口关闭 = 应用退出）
    println!("退出中...");
    let _ = cmd_tx.send(Cmd::Quit);
    let _ = wall_thread.join();
    Ok(())
}

/// 壁纸线程主体：嵌入桌面 + mpv wid 渲染 + 命令循环
fn run_wallpaper(
    cfg: config::Config,
    cmd_rx: std::sync::mpsc::Receiver<Cmd>,
    ready_tx: std::sync::mpsc::Sender<Result<(), String>>,
    cmd_tx_for_snapshot: std::sync::mpsc::Sender<Cmd>,
    shared: std::sync::Arc<std::sync::Mutex<settings::SharedState>>,
) {
    // ---- 初始化阶段（失败立即通知主线程并退出）----
    let init: Result<(wallpaper::WallpaperWindow, player::Player), String> =
        (|| -> Result<(wallpaper::WallpaperWindow, player::Player), String> {
            let (w, h) = primary_screen_size();
            let win = wallpaper::WallpaperWindow::create(w, h)
                .map_err(|e| format!("嵌入桌面失败: {e}"))?;
            println!("壁纸窗口已嵌入桌面 ({w}x{h})");
            let player = player::Player::new(HWND(win.hwnd.0))
                .map_err(|e| format!("mpv 初始化失败: {e}"))?;
            Ok((win, player))
        })();

    let (mut win, mut player) = match init {
        Ok(pair) => pair,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    // 应用配置：音量/速度随时可设；几何必须在 load 之后（mpv 需要视频尺寸）
    let _ = player.set_volume(cfg.volume);
    let _ = player.set_speed(cfg.speed);

    let had_video = if let Some(path) = &cfg.video_path {
        if std::path::Path::new(path).exists() {
            let _ = player.load(path);
            println!("正在播放: {path}");
            // 等视频尺寸就绪，再应用模式/裁剪（否则属性无效）
            let mut waited = 0u32;
            while player.video_dimensions().0 == 0 && waited < 60 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                waited += 1;
            }
            let _ = player.set_fit_mode(&cfg.fit_mode);
            let c = cfg.crop;
            if !c.is_full() {
                let _ = player.set_crop(c.x, c.y, c.w, c.h);
            }
            true
        } else {
            false
        }
    } else {
        false
    };

    // ---- 就绪信号：初始化完成，立即通知主线程（不等截图！）----
    let _ = ready_tx.send(Ok(()));

    // 启动截图：异步发给命令循环处理（不阻塞 UI 启动）
    if had_video {
        let snap = format!(
            "{}/Mural/preview.jpg",
            std::env::var("APPDATA").unwrap_or_default()
        );
        let _ = cmd_tx_for_snapshot.send(Cmd::Screenshot(snap));
    }

    // 截图执行器：设置面板请求截图 → 回调发 Screenshot 命令回本线程处理
    {
        crate::mpv_gl::register_wall_snapshot(Box::new(move |path: &str| {
            let _ = cmd_tx_for_snapshot.send(Cmd::Screenshot(path.to_string()));
        }));
    }

    // ---- 命令循环（阻塞接收；Quit 时退出）----
    // 轮播计时：记录上次切换时间
    let mut last_rotate = std::time::Instant::now();
    // 当前播放的视频（轮播切换时用）
    let mut current_video: Option<String> = cfg.video_path.clone();

    let mut quit = false;
    while !quit {
        match cmd_rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(Cmd::Load(p)) => {
                current_video = Some(p.clone());
                last_rotate = std::time::Instant::now(); // 手动换视频重置轮播计时
                crate::mpv_gl::delete_snapshot(); // 作废旧预览
                if let Ok(mut st) = shared.lock() {
                    st.snapshot_version = 0;
                    st.video_res = None;
                }
                if player.load(&p).is_err() {
                    eprintln!("壁纸加载视频失败: {p}");
                }
                // 轮询等画面真出来（最多 3 秒）
                let mut waited = 0u32;
                while !player.has_video_frame() && waited < 60 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    waited += 1;
                }
                // 新视频尺寸变了：重新应用当前模式与裁剪（否则亮属性丢失）
                let (mode, crop) = {
                    match shared.lock() {
                        Ok(st) => (st.cfg.fit_mode.clone(), st.cfg.crop),
                        Err(_) => ("fill".into(), config::Crop::default()),
                    }
                };
                let _ = player.set_fit_mode(&mode);
                if !crop.is_full() {
                    let _ = player.set_crop(crop.x, crop.y, crop.w, crop.h);
                }
                // 用独立 headless mpv 截图（不受壁纸 vo 状态污染，比例永远正确）
                let snap = format!("{}/Mural/preview.jpg", std::env::var("APPDATA").unwrap_or_default());
                let video_path = p.clone();
                if let Err(e) = crate::mpv_gl::thumb_from_video(&video_path, &snap, 1280) {
                    eprintln!("预览截图失败: {e}");
                }
                save_preview_meta(&player, &shared);
            }
            Ok(Cmd::Screenshot(p)) => {
                let video = {
                    match shared.lock() {
                        Ok(st) => st.cfg.video_path.clone(),
                        Err(_) => None,
                    }
                };
                if let Some(v) = video {
                    if let Err(e) = crate::mpv_gl::thumb_from_video(&v, &p, 1280) {
                        eprintln!("预览截图失败: {e}");
                    }
                    save_preview_meta(&player, &shared);
                }
            }
            Ok(Cmd::Pause(v)) => {
                let _ = player.mpv_pause(v);
            }
            Ok(Cmd::Volume(v)) => {
                let _ = player.set_volume(v);
            }
            Ok(Cmd::Speed(v)) => {
                let _ = player.set_speed(v);
            }
            Ok(Cmd::Fit(m)) => {
                let _ = player.set_fit_mode(&m);
            }
            Ok(Cmd::Crop(x, y, w2, h2)) => {
                let _ = player.set_crop(x, y, w2, h2);
            }
            Ok(Cmd::Quit) => quit = true,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // 检测壁纸窗口是否还挂在有效桌面上（虚拟桌面切换会导致脱离）
                if !win.is_attached() {
                    eprintln!("[wall] 检测到桌面切换，重建窗口+播放器");
                    let (w, h) = primary_screen_size();
                    match win.reattach(w, h) {
                        Ok(new_win) => {
                            win = new_win;
                            // wid 不是运行时选项：必须重建 mpv 实例
                            player.shutdown();
                            match crate::player::Player::new(HWND(win.hwnd.0)) {
                                Ok(mut new_player) => {
                                    // 恢复播放状态
                                    let (path, mode, crop, vol, spd) = {
                                        match shared.lock() {
                                            Ok(st) => (
                                                st.cfg.video_path.clone(),
                                                st.cfg.fit_mode.clone(),
                                                st.cfg.crop,
                                                st.cfg.volume,
                                                st.cfg.speed,
                                            ),
                                            Err(_) => (None, "fill".into(), crate::config::Crop::default(), 0, 1.0),
                                        }
                                    };
                                    let _ = new_player.set_volume(vol);
                                    let _ = new_player.set_speed(spd);
                                    if let Some(p) = path {
                                        let _ = new_player.load(&p);
                                        let mut waited = 0u32;
                                        while new_player.video_dimensions().0 == 0 && waited < 60 {
                                            std::thread::sleep(std::time::Duration::from_millis(50));
                                            waited += 1;
                                        }
                                        let _ = new_player.set_fit_mode(&mode);
                                        if !crop.is_full() {
                                            let _ = new_player.set_crop(crop.x, crop.y, crop.w, crop.h);
                                        }
                                    }
                                    player = new_player;
                                    eprintln!("[wall] 重建完成");
                                }
                                Err(e) => eprintln!("[wall] 播放器重建失败: {e}"),
                            }
                        }
                        Err(e) => eprintln!("[wall] 窗口重建失败: {e}"),
                    }
                }
                // 每 500ms 检查一次是否需要轮播
                let (rotate_min, playlist) = {
                    match shared.lock() {
                        Ok(st) => (st.cfg.rotate_minutes, st.cfg.playlist.clone()),
                        Err(_) => (0, Vec::new()),
                    }
                };
                if rotate_min > 0 {
                    let interval = std::time::Duration::from_secs(rotate_min * 60);
                    if last_rotate.elapsed() >= interval {
                        // 取下一个启用的视频
                        let active: Vec<&crate::config::PlaylistItem> = playlist
                            .iter()
                            .filter(|i| i.enabled && i.exists())
                            .collect();
                        if active.len() >= 2 {
                            let next = active
                                .iter()
                                .position(|i| Some(&i.path) == current_video.as_ref())
                                .map(|idx| (idx + 1) % active.len())
                                .unwrap_or(0);
                            let path = active[next].path.clone();
                            eprintln!("[rotate] 切换到: {path}");
                            if player.load(&path).is_ok() {
                                current_video = Some(path.clone());
                                last_rotate = std::time::Instant::now();
                                // 通知 UI 更新
                                if let Ok(mut st) = shared.lock() {
                                    st.cfg.video_path = Some(path.clone());
                                    st.snapshot_version = 0;
                                }
                                // 重新应用几何 + 截图
                                let mode = shared
                                    .lock()
                                    .map(|st| st.cfg.fit_mode.clone())
                                    .unwrap_or_else(|_| "fill".into());
                                let mut waited = 0u32;
                                while !player.has_video_frame() && waited < 60 {
                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                    waited += 1;
                                }
                                let _ = player.set_fit_mode(&mode);
                                let snap = format!(
                                    "{}/Mural/preview.jpg",
                                    std::env::var("APPDATA").unwrap_or_default()
                                );
                                if let Err(e) =
                                    crate::mpv_gl::thumb_from_video(&path, &snap, 1280)
                                {
                                    eprintln!("轮播预览截图失败: {e}");
                                }
                                save_preview_meta(&player, &shared);
                            }
                        } else {
                            // 不满足轮播条件，重置计时避免每秒重试
                            last_rotate = std::time::Instant::now();
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    player.shutdown();
    win.destroy();
}

/// wglGetProcAddress 包装（返回 *const c_void，空指针表示未找到）
fn wgl_get_proc(name: *const std::os::raw::c_char) -> *mut std::ffi::c_void {
    let p = unsafe { wgl_get_proc_raw(windows::core::PCSTR(name as *const u8)) };
    // wglGetProcAddress 需要 UTF-16？不——它接受 LPCSTR (ASCII)。
    // windows crate 的签名是 PCSTR，即 *const u8
    p.map_or(std::ptr::null_mut(), |f| f as *mut std::ffi::c_void)
}

/// opengl32.dll 1.1 函数回退加载（GetModuleHandle + GetProcAddress）
fn GetProcAddress_loader(name: *const std::os::raw::c_char) -> *mut std::ffi::c_void {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    unsafe {
        let h = GetModuleHandleA(windows::core::PCSTR::from_raw(
            "opengl32.dll ".as_ptr(),
        ))
        .unwrap_or_default();
        if h.is_invalid() {
            return std::ptr::null_mut();
        }
        GetProcAddress(
            h,
            windows::core::PCSTR(name as *const u8),
        )
        .map_or(std::ptr::null_mut(), |f| f as *mut std::ffi::c_void)
    }
}

/// 从托盘图标生成窗口图标数据
fn icon_data_from_rgba() -> eframe::egui::IconData {
    let (rgba, w, h) = tray::build_icon_rgba(64);
    eframe::egui::IconData {
        rgba,
        width: w,
        height: h,
    }
}

/// 把当前视频分辨率写到 meta 文件并递增截图版本（UI 感知新截图）
fn save_preview_meta(player: &player::Player, shared: &std::sync::Mutex<settings::SharedState>) {
    let (w, h) = player.video_dimensions();
    let meta = serde_json::json!({ "width": w, "height": h });
    let p = format!(
        "{}/Mural/preview_meta.json",
        std::env::var("APPDATA").unwrap_or_default()
    );
    let _ = std::fs::write(&p, meta.to_string());

    if let Ok(mut st) = shared.lock() {
        st.video_res = Some((w, h));
        st.snapshot_version += 1;
    }
    // 新预览图就绪：立即让设置窗口重载，不等 200ms 心跳
    crate::settings::wake_ui();
}

/// 主屏尺寸（供设置面板取屏幕宽高比）
pub fn primary_screen_size_pub() -> (i32, i32) {
    primary_screen_size()
}

/// 主屏尺寸（物理像素）
fn primary_screen_size() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// 命名互斥体单实例检查
fn single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::w;
    use windows::Win32::System::Threading::CreateMutexW;

    unsafe {
        let name = w!("Global\\MuralSingleInstance");
        let handle = CreateMutexW(None, false, name).ok()?;
        if std::io::Error::last_os_error().raw_os_error() == Some(183) {
            return None;
        }
        Some(handle)
    }
}
