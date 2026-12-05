//! 预览：静态首帧截图方案
//!
//! 设置面板不跑第二个常驻播放器：换视频/轮播时，用一个短命的无窗口 mpv
//! 解出首帧、缩放后写到缓存文件，面板直接加载这张图显示。

use std::path::PathBuf;
use std::sync::Mutex;

use libmpv2::Mpv;

static SNAPSHOT_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 截图缓存文件路径（%APPDATA%/Mural/preview.jpg）
fn snapshot_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(appdata).join("Mural").join("preview.jpg")
}

/// 让壁纸 mpv 导出当前帧（异步，稍后由 load_snapshot 读取）
pub fn request_snapshot() -> bool {
    let path = snapshot_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    crate::mpv_gl::wall_snapshot(&path.to_string_lossy())
}

/// 由 player.rs（壁纸 mpv）注册的截图执行器
static WALL_SNAPSHOT: Mutex<Option<Box<dyn Fn(&str) + Send>>> = Mutex::new(None);

pub fn register_wall_snapshot(f: Box<dyn Fn(&str) + Send>) {
    *WALL_SNAPSHOT.lock().unwrap() = Some(f);
}

fn wall_snapshot(path: &str) -> bool {
    match WALL_SNAPSHOT.lock().unwrap().as_ref() {
        Some(f) => {
            f(path);
            true
        }
        None => false,
    }
}

/// 读取截图文件（存在且非空才返回 Some）
pub fn load_snapshot() -> Option<Vec<u8>> {
    let p = snapshot_path();
    std::fs::read(&p).ok().filter(|d| !d.is_empty() && d.len() > 100)
}

/// 无 mpv 可截（还没播放）时返回占位提示
pub fn has_snapshot() -> bool {
    snapshot_path().exists()
}

/// 作废旧截图（换视频时调用，防止预览显示旧帧）
pub fn delete_snapshot() {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    let _ = std::fs::remove_file(format!("{}/Mural/preview.jpg", appdata));
    let _ = std::fs::remove_file(format!("{}/Mural/preview_meta.json", appdata));
}


// ===================== 独立截图器 =====================
// 用 headless mpv（vo=null）截原帧：几何完全可控，不受壁纸 vo 状态污染。
//
// 实例不常驻：每次截图新建、用完即销毁。实测新建只要 ~1ms（DLL 已加载），
// 而常驻会一直占着 ~11MB 内存和 10 个线程。

/// 用独立 mpv 为指定视频截首帧缩略图（同步，返回时文件已写好）
pub fn thumb_from_video(video: &str, out_path: &str, target_w: i64) -> Result<(), String> {
    let mpv = Mpv::new().map_err(|e| format!("thumb mpv: {e}"))?;
    let _ = mpv.set_property("vo", "null");
    let _ = mpv.set_property("ao", "null");
    let _ = mpv.set_property("audio", "no");
    let _ = mpv.set_property("osd-level", 0i64);
    let _ = mpv.set_property("screenshot-format", "jpg");
    let _ = mpv.set_property("screenshot-jpeg-quality", 85i64);
    let _ = mpv.set_property("hwdec", "auto");
    let _ = mpv.set_property("cache", "no");
    let _ = mpv.set_property("demuxer-max-bytes", "16MiB");

    let r = capture_thumb(&mpv, video, out_path, target_w);
    let _ = mpv.command("stop", &[]);
    // 销毁要 ~30ms：丢给后台线程，预览图不用等它
    std::thread::spawn(move || drop(mpv));
    r
}

/// 解码首帧 → 缩放到 target_w 宽 → 截图写出
fn capture_thumb(mpv: &Mpv, video: &str, out_path: &str, target_w: i64) -> Result<(), String> {
    mpv.command("loadfile", &[video, "replace"])
        .map_err(|e| e.to_string())?;
    // 等首帧解码（time-pos > 0 且 width > 0）
    let mut waited = 0u32;
    loop {
        let w = mpv.get_property::<i64>("width").unwrap_or(0);
        let pos = mpv.get_property::<f64>("time-pos").unwrap_or(0.0);
        if w > 0 && pos > 0.0 {
            break;
        }
        if waited > 120 {
            return Err("thumb: 首帧超时".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        waited += 1;
    }
    // 缩放到目标宽度（用 vf，独立实例无副作用）
    let vw = mpv.get_property::<i64>("width").unwrap_or(0);
    if vw > target_w {
        let _ = mpv.set_property("vf", format!("scale={target_w}:-2"));
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    mpv.command("screenshot-to-file", &[out_path, "video"])
        .map_err(|e| e.to_string())
}
