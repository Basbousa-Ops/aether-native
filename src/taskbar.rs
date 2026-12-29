//! Windows Taskbar Thumbnail Toolbar playback controls (Previous / Play-Pause / Next)
//! using `ITaskbarList3::ThumbBarAddButtons` / `ThumbBarUpdateButtons` + `SetWindowSubclass`.
//!
//! Zero-overhead, pure Win32, no background polling after attach.

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
#[cfg(target_os = "windows")]
use std::sync::OnceLock;

#[cfg(target_os = "windows")]
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarAction {
    Previous,
    TogglePlayPause,
    Next,
}

#[cfg(target_os = "windows")]
const BTN_PREV: u32 = 1001;
#[cfg(target_os = "windows")]
const BTN_PLAY_PAUSE: u32 = 1002;
#[cfg(target_os = "windows")]
const BTN_NEXT: u32 = 1003;
#[cfg(target_os = "windows")]
const SUBCLASS_ID: usize = 0xAE74_0001;

#[cfg(target_os = "windows")]
static ACTION_TX: OnceLock<UnboundedSender<TaskbarAction>> = OnceLock::new();
#[cfg(target_os = "windows")]
static ATTACHED_HWND: AtomicIsize = AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static IS_PLAYING_STATE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "windows")]
pub fn install_taskbar_controls(tx: UnboundedSender<TaskbarAction>) {
    let _ = ACTION_TX.set(tx);

    // Spawn a lightweight one-shot thread that waits briefly for iced's main HWND to appear,
    // attaches the subclass & taskbar thumbnail buttons, and exits immediately.
    std::thread::Builder::new()
        .name("aether-taskbar-init".to_string())
        .spawn(|| {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::System::Com::{
                CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
            };
            use windows::Win32::UI::Shell::{
                ITaskbarList3, SetWindowSubclass, TaskbarList,
            };

            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

            let mut target_hwnd = HWND(std::ptr::null_mut());
            for _ in 0..40 {
                if let Some(h) = find_main_window_for_current_process() {
                    target_hwnd = h;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }

            if target_hwnd.0.is_null() {
                tracing::warn!("[Taskbar] Could not locate main HWND for thumbnail toolbar");
                return;
            }

            unsafe {
                apply_dwm_dark_and_backdrop(target_hwnd);

                let taskbar: Result<ITaskbarList3, _> =
                    CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER);
                if let Ok(tb) = taskbar {
                    if tb.HrInit().is_ok() {
                        let buttons = build_thumb_buttons(false);
                        if tb.ThumbBarAddButtons(target_hwnd, &buttons).is_ok() {
                            ATTACHED_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
                            let _ = SetWindowSubclass(
                                target_hwnd,
                                Some(taskbar_subclass_proc),
                                SUBCLASS_ID,
                                0,
                            );
                            tracing::info!(
                                "[Taskbar] Installed Windows Taskbar Thumbnail Toolbar (Prev / Play-Pause / Next)"
                            );
                        }
                    }
                }
            }
        })
        .ok();
}

#[cfg(target_os = "windows")]
pub fn update_taskbar_playing(is_playing: bool) {
    let prev = IS_PLAYING_STATE.swap(is_playing, Ordering::SeqCst);
    if prev == is_playing {
        return;
    }
    let raw = ATTACHED_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    std::thread::spawn(move || unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};

        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(tb) = CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        {
            if tb.HrInit().is_ok() {
                let buttons = build_thumb_buttons(is_playing);
                let _ = tb.ThumbBarUpdateButtons(HWND(raw as *mut _), &buttons);
            }
        }
    });
}

#[cfg(target_os = "windows")]
unsafe fn apply_dwm_dark_and_backdrop(hwnd: windows::Win32::Foundation::HWND) {
    use std::ffi::c_void;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
    };

    let dark: i32 = 1;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    );

    // Best-effort Windows 11 Mica backdrop (safely ignored on Windows 10)
    let backdrop: i32 = DWMSBT_MAINWINDOW.0;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const i32 as *const c_void,
        std::mem::size_of::<i32>() as u32,
    );
}

#[cfg(target_os = "windows")]
fn encode_tooltip(text: &str) -> [u16; 260] {
    let mut buf = [0u16; 260];
    for (i, ch) in text.encode_utf16().take(259).enumerate() {
        buf[i] = ch;
    }
    buf
}

#[cfg(target_os = "windows")]
fn build_thumb_buttons(is_playing: bool) -> [windows::Win32::UI::Shell::THUMBBUTTON; 3] {
    use windows::Win32::UI::Shell::{THBF_ENABLED, THB_FLAGS, THB_TOOLTIP, THUMBBUTTON};

    [
        THUMBBUTTON {
            dwMask: THB_TOOLTIP | THB_FLAGS,
            iId: BTN_PREV,
            iBitmap: 0,
            hIcon: Default::default(),
            szTip: encode_tooltip("Previous Track"),
            dwFlags: THBF_ENABLED,
        },
        THUMBBUTTON {
            dwMask: THB_TOOLTIP | THB_FLAGS,
            iId: BTN_PLAY_PAUSE,
            iBitmap: 0,
            hIcon: Default::default(),
            szTip: encode_tooltip(if is_playing { "Pause" } else { "Play" }),
            dwFlags: THBF_ENABLED,
        },
        THUMBBUTTON {
            dwMask: THB_TOOLTIP | THB_FLAGS,
            iId: BTN_NEXT,
            iBitmap: 0,
            hIcon: Default::default(),
            szTip: encode_tooltip("Next Track"),
            dwFlags: THBF_ENABLED,
        },
    ]
}

#[cfg(target_os = "windows")]
unsafe extern "system" fn taskbar_subclass_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
    _uidsubclass: usize,
    _dwrefdata: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::Shell::{DefSubclassProc, THBN_CLICKED};
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;

    if msg == WM_COMMAND {
        let hi = ((wparam.0 >> 16) & 0xFFFF) as u32;
        let lo = (wparam.0 & 0xFFFF) as u32;
        if hi == THBN_CLICKED {
            let action = match lo {
                BTN_PREV => Some(TaskbarAction::Previous),
                BTN_PLAY_PAUSE => Some(TaskbarAction::TogglePlayPause),
                BTN_NEXT => Some(TaskbarAction::Next),
                _ => None,
            };
            if let (Some(act), Some(tx)) = (action, ACTION_TX.get()) {
                let _ = tx.send(act);
                return LRESULT(0);
            }
        }
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(target_os = "windows")]
fn find_main_window_for_current_process() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };

    struct SearchCtx {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        let mut win_pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
        if win_pid == ctx.pid && IsWindowVisible(hwnd).as_bool() {
            ctx.found = hwnd;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut ctx = SearchCtx {
        pid: std::process::id(),
        found: HWND(std::ptr::null_mut()),
    };

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }

    if ctx.found.0.is_null() {
        None
    } else {
        Some(ctx.found)
    }
}

#[cfg(not(target_os = "windows"))]
pub fn install_taskbar_controls(_tx: tokio::sync::mpsc::UnboundedSender<TaskbarAction>) {}

#[cfg(not(target_os = "windows"))]
pub fn update_taskbar_playing(_is_playing: bool) {}
