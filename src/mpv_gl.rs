//! 预览：静态首帧截图方案
//!
//! 不再跑第二个 mpv 实例（省 200MB+ 内存）：壁纸 mpv 播放后，
//! 用 `screenshot-to-file` 导出一帧到缓存文件，设置面板加载显示。
//! 用户换视频/换选区时重新截图。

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
static THUMB_MPV: Mutex<Option<Thumb>> = Mutex::new(None);

struct Thumb {
    mpv: Mpv,
}

/// 用独立 mpv 为指定视频截首帧缩略图（异步，路径写入后返回）
///
/// 冷启动约 200-400ms（解码首帧），但比壁纸 vo 污染问题可靠。
pub fn thumb_from_video(video: &str, out_path: &str, target_w: i64) -> Result<(), String> {
    let mut guard = THUMB_MPV.lock().unwrap();
    if guard.is_none() {
        let m = Mpv::new().map_err(|e| format!("thumb mpv: {e}"))?;
        let _ = m.set_property("vo", "null");
        let _ = m.set_property("ao", "null");
        let _ = m.set_property("audio", "no");
        let _ = m.set_property("osd-level", 0i64);
        let _ = m.set_property("screenshot-format", "jpg");
        let _ = m.set_property("screenshot-jpeg-quality", 85i64);
        let _ = m.set_property("hwdec", "auto");
        let _ = m.set_property("cache", "no");
        let _ = m.set_property("demuxer-max-bytes", "16MiB");
        *guard = Some(Thumb { mpv: m });
    }
    let t = guard.as_ref().unwrap();

    t.mpv.command("loadfile", &[video, "replace"]).map_err(|e| e.to_string())?;
    // 等首帧解码（time-pos > 0 且 width > 0）
    let mut waited = 0u32;
    loop {
        let w = t.mpv.get_property::<i64>("width").unwrap_or(0);
        let pos = t.mpv.get_property::<f64>("time-pos").unwrap_or(0.0);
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
    let vw = t.mpv.get_property::<i64>("width").unwrap_or(0);
    if vw > target_w {
        let _ = t.mpv.set_property("vf", format!("scale={target_w}:-2"));
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    t.mpv
        .command("screenshot-to-file", &[out_path, "video"])
        .map_err(|e| e.to_string())?;
    let _ = t.mpv.command("stop", &[]);
    Ok(())
}
