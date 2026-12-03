//! 配置持久化：%APPDATA%\Mural\config.json

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// 上次选择的视频路径
    #[serde(default)]
    pub video_path: Option<String>,
    /// 音量 0-100（默认静音，壁纸通常不需要声音）
    #[serde(default = "default_volume")]
    pub volume: i64,
    /// 播放速度 0.25-4.0
    #[serde(default = "default_speed")]
    pub speed: f64,
    /// 显示适配模式："fill"（裁剪铺满）/"fit"（保持比例留黑边）/"stretch"（拉伸）
    #[serde(default = "default_fit")]
    pub fit_mode: String,
    /// 裁剪选区（归一化 0..1）：壁纸只显示视频的这个区域
    #[serde(default)]
    pub crop: Crop,
    /// 全屏应用时暂停
    #[serde(default = "default_true")]
    pub pause_fullscreen: bool,
    /// 电池供电时暂停
    #[serde(default = "default_true")]
    pub pause_on_battery: bool,
    /// 开机自启
    #[serde(default)]
    pub autostart: bool,
    /// 播放列表（定时轮播用）；为空时只用 video_path
    #[serde(default)]
    pub playlist: Vec<PlaylistItem>,
    /// 轮播间隔（分钟）；0 = 不轮播
    #[serde(default)]
    pub rotate_minutes: u64,
}

/// 播放列表条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistItem {
    /// 视频文件路径
    pub path: String,
    /// 是否参与轮播
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl PlaylistItem {
    /// 显示用的文件名
    pub fn name(&self) -> String {
        std::path::Path::new(&self.path)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.clone())
    }

    /// 文件是否还存在
    pub fn exists(&self) -> bool {
        std::path::Path::new(&self.path).exists()
    }
}

/// 归一化裁剪矩形：x/y 为左上角，w/h 为宽高，全部 0..1
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Crop {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default = "default_one")]
    pub w: f64,
    #[serde(default = "default_one")]
    pub h: f64,
}

impl Default for Crop {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }
    }
}

impl Crop {
    pub fn is_full(&self) -> bool {
        (self.x.abs() < 1e-6)
            && (self.y.abs() < 1e-6)
            && ((self.w - 1.0).abs() < 1e-6)
            && ((self.h - 1.0).abs() < 1e-6)
    }
}

fn default_volume() -> i64 { 0 }
fn default_speed() -> f64 { 1.0 }
fn default_fit() -> String { "fill".into() }
fn default_true() -> bool { true }
fn default_one() -> f64 { 1.0 }

impl Default for Config {
    fn default() -> Self {
        Self {
            video_path: None,
            volume: default_volume(),
            speed: default_speed(),
            fit_mode: default_fit(),
            crop: Crop::default(),
            pause_fullscreen: true,
            pause_on_battery: true,
            autostart: false,
            playlist: Vec::new(),
            rotate_minutes: 0,
        }
    }
}

impl Config {
    fn config_dir() -> PathBuf {
        let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
        let new = PathBuf::from(&appdata).join("Mural");
        // 一次性迁移：旧版 rustpaper 目录 → Mural
        if !new.exists() {
            let old = PathBuf::from(&appdata).join("rustpaper");
            if old.exists() {
                let _ = std::fs::create_dir_all(&new);
                if let Ok(entries) = std::fs::read_dir(&old) {
                    for e in entries.flatten() {
                        let _ = std::fs::copy(e.path(), new.join(e.file_name()));
                    }
                }
            }
        }
        new
    }

    pub fn path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    /// 参与轮播的条目（启用且文件存在）
    pub fn active_playlist(&self) -> Vec<&PlaylistItem> {
        self.playlist
            .iter()
            .filter(|i| i.enabled && i.exists())
            .collect()
    }

    /// 当前视频在播放列表中的索引
    pub fn current_index(&self) -> Option<usize> {
        let cur = self.video_path.as_ref()?;
        self.playlist.iter().position(|i| &i.path == cur)
    }

    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let dir = Self::config_dir();
        std::fs::create_dir_all(&dir)?;
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(Self::path(), json)?;
        Ok(())
    }
}
