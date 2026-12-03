//! 节能策略：全屏应用暂停 + 电池供电暂停
//!
//! SHQueryUserNotificationState 由系统判断"用户是否在全屏独占/D3D 全屏/
//! 演示模式"，这是 Wallpaper Engine / Lively 同款检测方式，比枚举窗口更准。
//! 2 秒轮询开销可忽略（一次 shell API + 一次 kernel32 API 调用）。

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::System::Power::GetSystemPowerStatus;
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    QUNS_APP,
};

/// 当前是否处于"应暂停"状态（由后台线程更新，UI/播放线程读取）
pub static SHOULD_PAUSE: AtomicBool = AtomicBool::new(false);

/// 轮询循环：每 2 秒检测一次全屏/电池状态
pub fn spawn_watcher(pause_fullscreen: bool, pause_on_battery: bool) {
    std::thread::spawn(move || loop {
        let pause = check(pause_fullscreen, pause_on_battery);
        SHOULD_PAUSE.store(pause, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

/// 一次性检测：是否应暂停
fn check(pause_fullscreen: bool, pause_on_battery: bool) -> bool {
    if pause_fullscreen && is_fullscreen_app() {
        return true;
    }
    if pause_on_battery && on_battery() {
        return true;
    }
    false
}

/// 系统报告的全屏状态（含 D3D 独占全屏、演示模式、专注模式下的全屏 app）
pub fn is_fullscreen_app() -> bool {
    match unsafe { SHQueryUserNotificationState() } {
        Ok(state) => matches!(
            state,
            QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE | QUNS_APP
        ),
        Err(_) => false,
    }
}

/// 笔记本是否在使用电池（台式机无电池时 ACLineStatus 为 255，视为插电）
pub fn on_battery() -> bool {
    unsafe {
        let mut ps = Default::default();
        if GetSystemPowerStatus(&mut ps).is_ok() {
            ps.ACLineStatus == 0 // 0 = 脱离外接电源
        } else {
            false
        }
    }
}
