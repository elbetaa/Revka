//! Blocks the screen snip shortcut (Win+Shift+S) while the app runs, by catching it before Windows
//! does. Only that key: Win+S, Print Screen and the Snipping Tool app still work. Nothing is
//! written to Windows; turning it off (or closing the app) gives the shortcut back at once.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static ON: AtomicBool = AtomicBool::new(false);
/// The hook thread's id while it runs (0: not running).
static THREAD: AtomicU32 = AtomicU32::new(0);

pub fn blocked() -> bool {
    ON.load(Ordering::Relaxed)
}

const KEY: &str = r"Software\Revka";
const NAME: &str = "BlockSnipKey";

/// Saves the choice, so it comes back with the app.
pub fn remember() {
    use crate::tweaks::reg::{self, Hive, Value};
    if blocked() {
        let _ = reg::write(Hive::CurrentUser, KEY, NAME, &Value::Dword(1));
    } else {
        reg::delete(Hive::CurrentUser, KEY, NAME);
    }
}

/// The choice made under the app's old name (FrameCraft) comes over once.
pub fn migrate_old_name() {
    use crate::tweaks::reg::{self, Hive, Value};
    const OLD: &str = r"Software\FrameCraft";
    if let Some(n) = reg::read(Hive::CurrentUser, OLD, NAME).and_then(|v| v.as_number()) {
        if reg::read(Hive::CurrentUser, KEY, NAME).is_none() {
            let _ = reg::write(Hive::CurrentUser, KEY, NAME, &Value::Dword(n as u32));
        }
        reg::delete(Hive::CurrentUser, OLD, NAME);
    }
}

/// At start: blocks the key again if the user had chosen that.
pub fn restore() {
    use crate::tweaks::reg::{self, Hive};
    if reg::read(Hive::CurrentUser, KEY, NAME).and_then(|v| v.as_number()).is_some_and(|n| n != 0) {
        set(true);
    }
}

/// Turns the block on or off.
pub fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
    #[cfg(windows)]
    win::apply(on);
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub fn apply(on: bool) {
        let running = THREAD.load(Ordering::Relaxed);
        if on && running == 0 {
            std::thread::Builder::new().name("snip-key".into()).spawn(run).ok();
        } else if !on && running != 0 {
            unsafe {
                let _ = PostThreadMessageW(running, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    // Win and Shift as this hook saw them: asking Windows for the key state from here can be
    // wrong while a game has the keyboard.
    static WIN: AtomicBool = AtomicBool::new(false);
    static SHIFT: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe {
            if code == HC_ACTION as i32 {
                let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
                let msg = w.0 as u32;
                let pressed = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let vk = VIRTUAL_KEY(k.vkCode as u16);
                if vk == VK_LWIN || vk == VK_RWIN {
                    WIN.store(pressed, Ordering::Relaxed);
                } else if vk == VK_SHIFT || vk == VK_LSHIFT || vk == VK_RSHIFT {
                    SHIFT.store(pressed, Ordering::Relaxed);
                } else if vk.0 == 0x53 && pressed && ON.load(Ordering::Relaxed) && WIN.load(Ordering::Relaxed) && SHIFT.load(Ordering::Relaxed) {
                    // A harmless key in between, so letting go of Win doesn't open Start.
                    let mut i = [INPUT::default(), INPUT::default()];
                    for (n, flags) in [(0, KEYBD_EVENT_FLAGS(0)), (1, KEYEVENTF_KEYUP)] {
                        i[n].r#type = INPUT_KEYBOARD;
                        i[n].Anonymous.ki = KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: flags, ..Default::default() };
                    }
                    SendInput(&i, std::mem::size_of::<INPUT>() as i32);
                    crate::devlog::log("snip key", "Win+Shift+S caught");
                    return LRESULT(1);
                }
            }
            CallNextHookEx(None, code, w, l)
        }
    }

    fn run() {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
        unsafe {
            THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
            // Windows drops a keyboard hook that answers too slowly, without telling the app: this
            // thread does nothing else, runs first, and puts the hook back every 30 seconds.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            // A hook for every program needs this program's module handle: without it Windows can
            // refuse the hook (ERROR_HOOK_NEEDS_HMOD) and nothing is caught.
            let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
            let mut h = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module, 0) {
                Ok(h) => h,
                Err(e) => {
                    crate::devlog::log("snip key", &format!("couldn't catch Win+Shift+S ({e})"));
                    THREAD.store(0, Ordering::Relaxed);
                    return;
                }
            };
            crate::devlog::log("snip key", "catching Win+Shift+S");
            let timer = SetTimer(None, 0, 30_000, None);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_TIMER {
                    if let Ok(fresh) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), module, 0) {
                        let _ = UnhookWindowsHookEx(h);
                        h = fresh;
                    }
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            crate::devlog::log("snip key", "stopped");
            let _ = KillTimer(None, timer);
            let _ = UnhookWindowsHookEx(h);
            THREAD.store(0, Ordering::Relaxed);
            // Turned back on while this was stopping.
            if ON.load(Ordering::Relaxed) {
                apply(true);
            }
        }
    }
}
