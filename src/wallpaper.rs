//! 桌面嵌入：WorkerW 技巧
//!
//! 原理：向 Progman 发送 0x052C 消息后，Explorer 会把桌面拆成两层 WorkerW——
//! 一层持有 SHELLDLL_DefView（图标层），其后新生的兄弟 WorkerW 就是壁纸层。
//! 把我们的窗口 SetParent 到该 WorkerW，视频就渲染在图标之下。

use anyhow::{anyhow, Context, Result};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumChildWindows, EnumWindows, FindWindowW,
    GetClassNameW, IsWindowVisible, LoadCursorW, PostQuitMessage, RegisterClassExW,
    SendMessageTimeoutW, SetParent, SetWindowPos, ShowWindow, CW_USEDEFAULT, HWND_BOTTOM, IDC_ARROW, SMTO_NORMAL, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, WINDOW_EX_STYLE, WNDCLASSEXW, WS_POPUP,
};

/// 0x052C 消息：让 Progman 生成壁纸层 WorkerW（未公开 API，直接用原始值）
const PROGMAN_SPAWN_WORKERW: u32 = 0x052C;
const WM_DESTROY: u32 = 0x0002;

/// 主壁纸窗口（WS_POPUP 无边框，创建后被 SetParent 到 WorkerW）
pub struct WallpaperWindow {
    pub hwnd: HWND,
}

#[repr(C)]
struct FindDefViewCtx {
    def_view_host: isize,
}

unsafe extern "system" fn enum_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut class_buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut class_buf);
    let class = String::from_utf16_lossy(&class_buf[..n as usize]);
    if class == "SHELLDLL_DefView" {
        let ctx = &mut *(lparam.0 as *mut FindDefViewCtx);
        ctx.def_view_host = hwnd.0 as isize;
        return BOOL(0);
    }
    BOOL(1)
}

#[repr(C)]
struct FindWorkerCtx {
    def_view_host: isize, // 持有图标层的 WorkerW
    target: isize,        // 目标壁纸层 WorkerW
}

unsafe extern "system" fn enum_top_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut FindWorkerCtx);
    let mut class_buf = [0u16; 64];
    let n = GetClassNameW(hwnd, &mut class_buf);
    let class = String::from_utf16_lossy(&class_buf[..n as usize]);
    if class != "WorkerW" {
        return BOOL(1);
    }

    if ctx.def_view_host == 0 {
        // 还不知道图标层在哪：在这个 WorkerW 的子窗口里找 SHELLDLL_DefView
        let mut sub = FindDefViewCtx { def_view_host: 0 };
        let _ = EnumChildWindows(hwnd, Some(enum_child_proc), LPARAM(&mut sub as *mut _ as isize));
        if sub.def_view_host != 0 {
            ctx.def_view_host = sub.def_view_host;
        }
    } else if ctx.target == 0 {
        // 图标层已知：找另一个 WorkerW，但必须是可见的（排除其他虚拟桌面的）
        if IsWindowVisible(hwnd).as_bool() {
            ctx.target = hwnd.0 as isize;
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// 发送 0x052C（失败仅返回 None，由调用方决定是否重试）
unsafe fn spawn_workerw(progman: HWND) -> Option<()> {
    let r = SendMessageTimeoutW(
        progman,
        PROGMAN_SPAWN_WORKERW,
        WPARAM(0),
        LPARAM(0),
        SMTO_NORMAL,
        1000,
        None,
    );
    // SendMessageTimeoutW 返回 LRESULT，0 表示失败
    if r.0 != 0 { Some(()) } else { None }
}

impl WallpaperWindow {
    /// 创建壁纸窗口并嵌入桌面，铺满指定尺寸（物理像素）。
    pub fn create(width: i32, height: i32) -> Result<Self> {
        unsafe {
            // 1. 触发 Explorer 拆分 WorkerW
            let progman = FindWindowW(
                windows::core::PCWSTR::from_raw(w!("Progman").as_ptr()),
                windows::core::PCWSTR::null(),
            )
            .map_err(|_| anyhow!("找不到 Progman 窗口（Explorer 正在运行吗？）"))?;
            spawn_workerw(progman).context("发送 0x052C 失败")?;

            // 2. 定位壁纸层 WorkerW
            let mut ctx = FindWorkerCtx { def_view_host: 0, target: 0 };
            let _ = EnumWindows(Some(enum_top_proc), LPARAM(&mut ctx as *mut _ as isize));
            if ctx.target == 0 {
                // 个别情况下需要补发一次再枚举
                let _ = spawn_workerw(progman);
                let _ = EnumWindows(Some(enum_top_proc), LPARAM(&mut ctx as *mut _ as isize));
            }
            anyhow::ensure!(ctx.target != 0, "未找到壁纸层 WorkerW");

            // 3. 注册窗口类并创建 WS_POPUP 无边框窗口
            let class_name = w!("MuralHost");
            let hinstance: HINSTANCE = GetModuleHandleW(None)?.into();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_proc),
                hInstance: hinstance.into(),
                lpszClassName: class_name,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("Mural"),
                WS_POPUP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width,
                height,
                None,
                None,
                hinstance,
                None,
            )?;
            let _ = ShowWindow(hwnd, SW_HIDE);

            // 4. 嵌入壁纸层并铺满
            let worker = HWND(ctx.target as *mut _);
            SetParent(hwnd, worker).map_err(|e| anyhow!("SetParent 失败: {e}"))?;
            let _ = SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, width, height, SWP_NOACTIVATE | SWP_SHOWWINDOW);

            Ok(Self { hwnd })
        }
    }

    /// 重新嵌入桌面（虚拟桌面切换后调用）
    ///
    /// 切桌面时 Explorer 重建 WorkerW 层级，旧窗口已失效；
    /// 最可靠的做法是销毁旧窗口、重新走一遍 create 流程。
    pub fn reattach(&self, width: i32, height: i32) -> Result<Self> {
        // 销毁旧窗口（避免残留在其他桌面层级）
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        // 重建
        Self::create(width, height)
    }

    /// 壁纸窗口是否还正确显示在桌面上
    ///
    /// 判定：自身可见 且 窗口矩形在屏幕范围内（非最小化/不在其他桌面）。
    /// 不看父窗口——SetParent 到 WorkerW 后 GetParent 行为不完全可靠。
    pub fn is_attached(&self) -> bool {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
            if !IsWindowVisible(self.hwnd).as_bool() {
                eprintln!("[attach] 自身不可见");
                return false;
            }
            let mut rect = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(self.hwnd, &mut rect).is_err() {
                return false;
            }
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            // 最小化时坐标为 -32000，排除
            if rect.left <= -30000 || rect.top <= -30000 {
                eprintln!("[attach] 位置异常 {},{}", rect.left, rect.top);
                return false;
            }
            // 尺寸过小也视为异常
            if w < 100 || h < 100 {
                eprintln!("[attach] 尺寸异常 {w}x{h}");
                return false;
            }
            true
        }
    }

    /// 销毁壁纸窗口（退出时调用）
    pub fn destroy(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
