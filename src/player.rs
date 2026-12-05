//! libmpv 播放封装：窗口嵌入渲染 + 属性控制
//!
//! mpv 的 `wid` 选项让它在指定 HWND 内自建渲染 surface（内部 D3D11），
//! 我们不需要自己处理交换链和纹理，这是资源占用最低、代码量最小的方案。

use anyhow::{Context, Result};
use libmpv2::Mpv;
use windows::Win32::Foundation::HWND;

pub struct Player {
    mpv: Mpv,
}

impl Player {
    /// 在指定 HWND 内初始化 mpv 播放器。
    pub fn new(hwnd: HWND) -> Result<Self> {
        let mpv = Mpv::new().context("初始化 mpv 失败（检查 mpv-2.dll 是否在 exe 旁）")?;

        // 逐项设置，失败只记日志不中断（定位 PROPERTY_FORMAT 类错误用）
        macro_rules! opt {
            ($name:literal, $val:expr) => {
                if let Err(e) = mpv.set_property($name, $val) {
                    eprintln!("mpv option '{}' failed: {}", $name, e);
                }
            };
        }
        // wid 嵌入：让 mpv 渲染到我们的窗口
        opt!("wid", hwnd.0 as i64);
        // 硬件解码：优先 d3d11va（Windows 全 GPU 通路），失败回退软解
        opt!("hwdec", "auto-safe");
        // 无限循环
        opt!("loop-file", "inf");
        // 壁纸默认静音
        opt!("volume", 0i64);
        // 禁用 OSD、字幕等壁纸用不到的东西
        opt!("osd-level", 0i64);
        opt!("sub-visibility", false);
        opt!("keep-open", "always");
        // 壁纸无声音输出（音量 0 + no audio 双保险）
        opt!("audio", "no");
        // demuxer 缓存上限：默认 512MiB，高码率 4K 片源会预读进上百 MB 内存。
        // 64MiB 在 268Mbps 码率下仍留有 2 秒预读，循环播放绰绰有余
        //（实测压到 1MiB / 0.25 秒预读也不掉帧）。普通片源预读本来就不到这个数，不受影响。
        opt!("demuxer-max-bytes", "64MiB");
        // 预览截图用 JPEG（编码比 PNG 快约 5 倍，体积小 20 倍）
        opt!("screenshot-format", "jpg");
        opt!("screenshot-jpeg-quality", 85i64);

        Ok(Self { mpv })
    }

    /// 加载视频文件并开始播放（循环）。
    pub fn load(&self, path: &str) -> Result<()> {
        self.mpv.command("loadfile", &[path, "replace"])?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn pause(&self) -> Result<()> {
        self.mpv.set_property("pause", true)?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn resume(&self) -> Result<()> {
        self.mpv.set_property("pause", false)?;
        Ok(())
    }

    /// 按目标状态设置暂停（状态未变化时 mpv 内部会忽略重复设置）
    pub fn mpv_pause(&self, want_pause: bool) -> Result<()> {
        self.mpv.set_property("pause", want_pause)?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn is_paused(&self) -> Result<bool> {
        Ok(self.mpv.get_property::<bool>("pause")?)
    }

    pub fn set_volume(&self, vol: i64) -> Result<()> {
        self.mpv.set_property("volume", vol)?;
        Ok(())
    }

    pub fn set_speed(&self, speed: f64) -> Result<()> {
        self.mpv.set_property("speed", speed)?;
        Ok(())
    }

    /// 显示模式：fill（裁剪铺满）/ fit（保持比例留边）/ stretch（拉伸）
    pub fn set_fit_mode(&self, mode: &str) -> Result<()> {
        // 清理几何残留
        let _ = self.mpv.set_property("video-zoom", 0.0);
        let _ = self.mpv.set_property("video-pan-x", 0.0);
        let _ = self.mpv.set_property("video-pan-y", 0.0);
        let _ = self.mpv.set_property("video-crop", "no");

        match mode {
            // 完整显示：强制用视频自身比例 → 窗口比例不同处留黑边
            "fit" => {
                let vw = self.mpv.get_property::<i64>("width").unwrap_or(0);
                let vh = self.mpv.get_property::<i64>("height").unwrap_or(0);
                if vw > 0 && vh > 0 {
                    // 显式写死视频比例（wid 模式下 mpv 会把 "no" 解释成窗口比例）
                    let _ = self
                        .mpv
                        .set_property("video-aspect-override", vw as f64 / vh as f64);
                }
                let _ = self.mpv.set_property("panscan", 0.0);
                let _ = self.mpv.set_property("video-unscaled", "no");
                let _ = self.mpv.set_property("video-align-x", 0.0);
                let _ = self.mpv.set_property("video-align-y", 0.0);
            }
            // 裁剪铺满：panscan=1 保持比例放大填满（裁边）
            "fill" => {
                let vw = self.mpv.get_property::<i64>("width").unwrap_or(0);
                let vh = self.mpv.get_property::<i64>("height").unwrap_or(0);
                if vw > 0 && vh > 0 {
                    let _ = self
                        .mpv
                        .set_property("video-aspect-override", vw as f64 / vh as f64);
                }
                let _ = self.mpv.set_property("panscan", 1.0);
                let _ = self.mpv.set_property("video-unscaled", "no");
            }
            // 拉伸：video-aspect-override 设为窗口比例 → 画面被拉伸到窗口
            "stretch" => {
                let _ = self.mpv.set_property("panscan", 0.0);
                // 16:9 显示在 21:9 窗口：设为窗口宽高比（像素）会让 vo 直接拉伸填充
                let (sw, sh) = screen_aspect();
                let _ = self.mpv.set_property(
                    "video-aspect-override",
                    format!("{:.6}", sw / sh),
                );
                let _ = self.mpv.set_property("video-unscaled", "no");
            }
            _ => {}
        }

        Ok(())
    }

    /// 应用裁剪选区（归一化 0..1）
    ///
    /// 用 mpv 的 `video-crop` 精确裁出选区（单位：视频像素），
    /// 再用 panscan=1 让裁出的画面铺满窗口 —— 这样比例永远正确、无变形。
    pub fn set_crop(&self, x: f64, y: f64, w: f64, h: f64) -> Result<()> {
        // 先清残留
        self.mpv.set_property("video-zoom", 0.0)?;
        self.mpv.set_property("video-pan-x", 0.0)?;
        self.mpv.set_property("video-pan-y", 0.0)?;

        // 全画面 → 取消裁剪，恢复"裁剪铺满"的默认行为
        if x.abs() < 1e-6 && y.abs() < 1e-6 && (w - 1.0).abs() < 1e-6 && (h - 1.0).abs() < 1e-6 {
            let _ = self.mpv.set_property("video-crop", "no");
            let vw = self.mpv.get_property::<i64>("width").unwrap_or(0);
            let vh = self.mpv.get_property::<i64>("height").unwrap_or(0);
            if vw > 0 && vh > 0 {
                let _ = self.mpv.set_property("video-aspect-override", vw as f64 / vh as f64);
            }
            let _ = self.mpv.set_property("panscan", 1.0);
            return Ok(());
        }

        // 取视频原始像素尺寸
        let vw = self.mpv.get_property::<i64>("width").unwrap_or(0).max(0);
        let vh = self.mpv.get_property::<i64>("height").unwrap_or(0).max(0);
        if vw == 0 || vh == 0 {
            return Ok(()); // 还没加载出视频尺寸
        }

        // 归一化 → 像素（video-crop 格式："WxH+X+Y"）
        let cw = ((w * vw as f64).round() as i64).clamp(2, vw);
        let ch = ((h * vh as f64).round() as i64).clamp(2, vh);
        let cx = ((x * vw as f64).round() as i64).clamp(0, vw - cw);
        let cy = ((y * vh as f64).round() as i64).clamp(0, vh - ch);

        let _ = self.mpv.set_property("video-crop", format!("{cw}x{ch}+{cx}+{cy}"));
        // 裁后比率 = 屏幕比例 → 用裁后比例填充窗口
        if ch > 0 {
            let _ = self.mpv.set_property("video-aspect-override", cw as f64 / ch as f64);
        }
        let _ = self.mpv.set_property("panscan", 1.0);
        Ok(())
    }

    /// mpv 是否仍在播放有效文件（加载失败/无文件时返回 false）
    #[allow(dead_code)]
    pub fn has_media(&self) -> bool {
        matches!(
            self.mpv.get_property::<String>("filename"),
            Ok(_)
        )
    }

    /// 重新绑定渲染窗口（壁纸窗口被重建后调用）
    ///
    /// mpv 的 wid 是初始化时绑定的，窗口销毁后需要重新指向新句柄，
    /// 否则画面不再输出。
    pub fn rebind_window(&self, hwnd: HWND) -> Result<()> {
        self.mpv.set_property("wid", hwnd.0 as i64)?;
        Ok(())
    }

    /// 是否已经开始出画面（time-pos > 0 且 width > 0）
    pub fn has_video_frame(&self) -> bool {
        let w = self.mpv.get_property::<i64>("width").unwrap_or(0);
        let pos = self.mpv.get_property::<f64>("time-pos").unwrap_or(0.0);
        w > 0 && pos > 0.01
    }

    /// 当前视频分辨率（预览角标用）
    pub fn video_dimensions(&self) -> (u32, u32) {
        let w = self.mpv.get_property::<i64>("width").unwrap_or(0);
        let h = self.mpv.get_property::<i64>("height").unwrap_or(0);
        (w.max(0) as u32, h.max(0) as u32)
    }

    /// 导出当前帧到文件（设置面板预览用，必须是**未裁剪的原帧**）
    /// 截图后缩放到 1280 宽再写回
    pub fn screenshot(&self, path: &str) -> Result<()> {
        // 关键：mpv 的 screenshot-to-file "video" 模式截的是解码后的**源帧**，
        // 理论上不受 vo 几何影响。实测受影响是因为 vo 在 wid 模式的状态污染。
        // 最可靠方案：临时暂停 → 清几何 → 等 → 截 → 恢复。
        let saved = self.capture_geometry();
        let _ = self.mpv.set_property("video-crop", "no");
        let _ = self.mpv.set_property("panscan", 0.0);
        let _ = self.mpv.set_property("video-zoom", 0.0);
        let _ = self.mpv.set_property("video-pan-x", 0.0);
        let _ = self.mpv.set_property("video-pan-y", 0.0);

        // 等 vo 落到干净的几何状态
        std::thread::sleep(std::time::Duration::from_millis(80));
        let r = self.mpv.command("screenshot-to-file", &[path, "video"]);

        self.restore_geometry(&saved);
        if r.is_ok() {
            resize_image_file(path, 1280);
        }
        r?;
        Ok(())
    }

    /// 记录当前几何设置
    fn capture_geometry(&self) -> (Option<String>, Option<f64>, Option<f64>) {
        (
            self.mpv.get_property::<String>("video-crop").ok(),
            self.mpv.get_property::<f64>("panscan").ok(),
            self.mpv.get_property::<f64>("video-aspect-override").ok(),
        )
    }

    /// 恢复几何设置
    fn restore_geometry(&self, g: &(Option<String>, Option<f64>, Option<f64>)) {
        if let Some(ref c) = g.0 {
            let _ = self.mpv.set_property("video-crop", c.as_str());
        }
        if let Some(p) = g.1 {
            let _ = self.mpv.set_property("panscan", p);
        }
        if let Some(a) = g.2 {
            let _ = self.mpv.set_property("video-aspect-override", a);
        }
    }

    pub fn shutdown(&self) {
        // 命令 mpv 停止并释放资源
        let _ = self.mpv.command("quit", &[]);
    }
}

/// 主屏宽高比（用于裁剪换算）
fn screen_aspect() -> (f64, f64) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1) as f64;
        let h = GetSystemMetrics(SM_CYSCREEN).max(1) as f64;
        (w, h)
    }
}


/// 把截图缩放到 max_w 宽、存成 JPEG（预览图不需要 PNG 无损）
fn resize_image_file(path: &str, max_w: u32) {
    let p = std::path::Path::new(path);
    let Ok(img) = image::open(p) else { return };
    if img.width() <= max_w {
        return;
    }
    // thumbnail: 内部用盒式采样，比 resize_exact+Nearest 快 2-3 倍
    let scaled = img.thumbnail(max_w, u32::MAX);
    let out = p.with_extension("jpg");
    // 质量 80：预览够清晰，编码更快
    let mut cursor = std::io::Cursor::new(Vec::new());
    if scaled
        .write_to(&mut cursor, image::ImageFormat::Jpeg)
        .is_err()
    {
        return;
    }
    let _ = std::fs::write(&out, cursor.into_inner());
}
