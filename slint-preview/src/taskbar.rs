//! Device batteries on the Windows taskbar: a small strip next to the clock (icon and percentage for each
//! device), or one icon per device in the notification area. Runs on a thread of its own and draws with
//! Direct2D, like the overlay; it costs nothing while it's off or no device has a battery.

use crate::devices::{Device, Shared};
use crate::settings::TaskbarConf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

/// What the strip or a tray icon asks Revka to do.
pub enum Action {
    OpenDevices,
    Refresh,
    /// The options changed from the strip's menu: save them and update the Devices page.
    Saved,
}

/// The "low" level from the Devices page, for the red colour.
static LOW: AtomicI32 = AtomicI32::new(20);

pub fn set_low(percent: i32) {
    LOW.store(percent, Ordering::Relaxed);
}

/// The devices that show: those with a battery level, minus the ones the user hid.
fn shown(conf: &TaskbarConf, devices: &[Device]) -> Vec<Device> {
    devices.iter().filter(|d| d.battery.percent.is_some() && !conf.hidden.contains(&d.key)).cloned().collect()
}

fn tip_line(d: &Device) -> String {
    let b = d.battery;
    let level = match b.percent {
        Some(p) if b.charging => format!("{p}% · charging"),
        Some(p) if b.asleep => format!("{p}% · asleep"),
        Some(p) => format!("{p}%"),
        None => "battery not reported".into(),
    };
    format!("{}: {level}", d.name)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::devices::Kind;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicIsize;
    use std::time::{Duration, Instant};
    use windows::core::{w, BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::*;
    use windows::Win32::UI::HiDpi::*;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const TIMER: usize = 1;
    const WAKE: u32 = WM_APP + 10;
    const TRAY: u32 = WM_APP + 11;
    const REMOVE: u32 = WM_APP + 12;

    static HOST: AtomicIsize = AtomicIsize::new(0);
    /// Brand colours on (copied from the options each tick, for the tray icons).
    static BRAND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn with_conf_brand() -> bool {
        BRAND.load(Ordering::Relaxed)
    }

    #[derive(Clone)]
    struct Mon {
        id: String,
        name: String,
        primary: bool,
        bounds: RECT,
        bar: Option<RECT>,
        tray_left: Option<i32>,
        scale: f32,
    }

    struct Strip {
        hwnd: HWND,
        tip: HWND,
        sig: String,
        width: i32,
        visible: bool,
        tip_text: Vec<u16>,
    }

    struct Tray {
        key: String,
        uid: u32,
        sig: String,
        icon: HICON,
    }

    struct Ctx {
        conf: Arc<Mutex<TaskbarConf>>,
        devices: Arc<Mutex<Shared>>,
        on: Box<dyn Fn(Action) + Send>,
        d2d: ID2D1Factory,
        dw: IDWriteFactory,
        glyphs: PCWSTR,
        strips: HashMap<String, Strip>,
        trays: Vec<Tray>,
        next_uid: u32,
        monitors: Vec<Mon>,
        monitors_at: Option<Instant>,
        interval: u32,
        taskbar_created: u32,
    }

    thread_local! {
        static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
    }

    fn host() -> HWND {
        HWND(HOST.load(Ordering::Relaxed) as *mut _)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn fixed<const N: usize>(s: &str) -> [u16; N] {
        let mut out = [0u16; N];
        for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
            out[i] = c;
        }
        out
    }

    fn rgb(c: u32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: ((c >> 16) & 255) as f32 / 255.0, g: ((c >> 8) & 255) as f32 / 255.0, b: (c & 255) as f32 / 255.0, a }
    }

    fn light_taskbar() -> bool {
        use crate::tweaks::reg::{read, Hive};
        read(Hive::CurrentUser, r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme").and_then(|v| v.as_number()) == Some(1)
    }

    /// Colours that suit the taskbar's own theme (the same reds and greens as Revka's).
    struct Palette {
        text: u32,
        low: u32,
        charging: u32,
    }

    fn palette(light: bool) -> Palette {
        if light {
            Palette { text: 0x1a1a1a, low: 0xc42b1c, charging: 0x0f7b0f }
        } else {
            Palette { text: 0xffffff, low: 0xff99a4, charging: 0x6ccb5f }
        }
    }

    /// The maker's colour, from the device's name (a little darker on a light taskbar).
    fn brand(d: &Device, light: bool) -> Option<u32> {
        let n = format!("{} {}", d.name, d.connection).to_lowercase();
        let c = [
            ("logitech", 0x00b8fc),
            ("hyperx", 0xe6323c),
            ("wooting", 0xff6e28),
            ("razer", 0x44d62c),
            ("steelseries", 0xff781e),
            ("corsair", 0xffd600),
            ("xbox", 0x10c810),
            ("dualsense", 0x4682ff),
            ("dualshock", 0x4682ff),
            ("playstation", 0x4682ff),
        ]
        .iter()
        .find(|(k, _)| n.contains(k))?
        .1;
        if !light {
            return Some(c);
        }
        let dark = |v: u32| (v * 62 / 100) & 255;
        Some(dark(c >> 16) << 16 | dark(c >> 8) << 8 | dark(c))
    }

    fn is_low(d: &Device) -> bool {
        !d.battery.charging && d.battery.percent.is_some_and(|p| (p as i32) <= LOW.load(Ordering::Relaxed))
    }

    /// The device's symbol in Windows' own icon font (the one the taskbar uses).
    fn glyph(d: &Device) -> u16 {
        match d.kind {
            Kind::Mouse => 0xE962,
            Kind::Keyboard => 0xE765,
            Kind::Headset => 0xE7F6,
            Kind::Controller => 0xE7FC,
            Kind::Other => match d.battery.percent {
                Some(p) if p >= 95 => 0xE83F,
                Some(p) => 0xE850 + (p as u16 / 10),
                None => 0xE83F,
            },
        }
    }
    const BOLT: u16 = 0xE945;

    // ------------------------------------------------------------------ monitors and taskbars

    unsafe extern "system" fn monitor_cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        (*(lp.0 as *mut Vec<HMONITOR>)).push(h);
        true.into()
    }

    unsafe extern "system" fn window_cb(h: HWND, lp: LPARAM) -> BOOL {
        let mut buf = [0u16; 64];
        let n = GetClassNameW(h, &mut buf).max(0) as usize;
        if String::from_utf16_lossy(&buf[..n]) == "Shell_SecondaryTrayWnd" {
            (*(lp.0 as *mut Vec<HWND>)).push(h);
        }
        true.into()
    }

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }

    /// A name for the monitor that stays the same after restarts: its model and instance ("GSM5B7F:5&2a1b&0&UID4352").
    unsafe fn identity(device: &[u16; 32]) -> String {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        let name = String::from_utf16_lossy(&device[..device.iter().position(|c| *c == 0).unwrap_or(32)]);
        // EDD_GET_DEVICE_INTERFACE_NAME: \\?\DISPLAY#GSM5B7F#5&2a1b&0&UID4352#{guid}
        if EnumDisplayDevicesW(PCWSTR(device.as_ptr()), 0, &mut dd, 1).as_bool() {
            let id = String::from_utf16_lossy(&dd.DeviceID[..dd.DeviceID.iter().position(|c| *c == 0).unwrap_or(128)]);
            let parts: Vec<&str> = id.split('#').collect();
            if parts.len() >= 3 {
                return format!("{}:{}", parts[1], parts[2]);
            }
        }
        name
    }

    unsafe fn list_monitors() -> Vec<Mon> {
        let mut handles: Vec<HMONITOR> = Vec::new();
        let _ = EnumDisplayMonitors(None, None, Some(monitor_cb), LPARAM(&mut handles as *mut _ as isize));
        let mut bars: Vec<HWND> = Vec::new();
        let main = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok();
        if let Some(m) = main {
            bars.push(m);
        }
        let _ = EnumWindows(Some(window_cb), LPARAM(&mut bars as *mut _ as isize));
        let mut out: Vec<Mon> = Vec::new();
        for h in handles {
            let mut mi = MONITORINFOEXW { monitorInfo: MONITORINFO { cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32, ..Default::default() }, ..Default::default() };
            if !GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
                continue;
            }
            let bounds = mi.monitorInfo.rcMonitor;
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let mut bar = None;
            let mut tray_left = None;
            for b in &bars {
                if MonitorFromWindow(*b, MONITOR_DEFAULTTONEAREST) != h || !IsWindowVisible(*b).as_bool() {
                    continue;
                }
                let mut r = RECT::default();
                if GetWindowRect(*b, &mut r).is_err() {
                    continue;
                }
                // Auto-hidden (almost off the screen), or on the side of the screen.
                let visible = r.bottom.min(bounds.bottom) - r.top.max(bounds.top);
                if visible < 8 || (r.right - r.left) < (r.bottom - r.top) {
                    continue;
                }
                bar = Some(r);
                let child = if Some(*b) == main { w!("TrayNotifyWnd") } else { w!("ClockButton") };
                if let Ok(t) = FindWindowExW(Some(*b), None, child, PCWSTR::null()) {
                    let mut tr = RECT::default();
                    // Only if it sits in the right half of the taskbar (Windows 11 keeps some old pieces around).
                    if GetWindowRect(t, &mut tr).is_ok() && tr.right > tr.left && tr.left > (r.left + r.right) / 2 && tr.left < r.right {
                        tray_left = Some(tr.left);
                    }
                }
            }
            out.push(Mon { id: identity(&mi.szDevice), name: String::new(), primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0, bounds, bar, tray_left, scale: dx.max(96) as f32 / 96.0 });
        }
        // Numbered left to right; named by where they are next to the main one.
        let mut order: Vec<usize> = (0..out.len()).collect();
        order.sort_by_key(|i| (out[*i].bounds.left, out[*i].bounds.top));
        let primary = out.iter().find(|m| m.primary).map(|m| m.bounds).unwrap_or_default();
        for (n, i) in order.iter().enumerate() {
            let m = &out[*i];
            let side = if m.primary {
                "main"
            } else if m.bounds.left >= primary.right {
                "right"
            } else if m.bounds.right <= primary.left {
                "left"
            } else if m.bounds.top >= primary.bottom {
                "below"
            } else {
                "above"
            };
            out[*i].name = format!("Display {} ({side})", n + 1);
        }
        out.sort_by_key(|m| (m.bounds.left, m.bounds.top));
        out
    }

    pub fn monitors() -> Vec<(String, String)> {
        unsafe { list_monitors() }.into_iter().map(|m| (m.id, m.name)).collect()
    }

    /// A full-screen program (a game) covers this monitor, so the strip steps aside.
    unsafe fn full_screen_on(m: &RECT) -> bool {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if matches!(class_of(fg).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        // See-through, click-through windows (screen recorders, overlays) and tool windows don't count.
        let ex = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        let mut r = RECT::default();
        GetWindowRect(fg, &mut r).is_ok() && r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }

    // ------------------------------------------------------------------ drawing

    unsafe fn format(dw: &IDWriteFactory, family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32) -> Option<IDWriteTextFormat> {
        let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us")).ok()?;
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        Some(f)
    }

    unsafe fn width(dw: &IDWriteFactory, fmt: &IDWriteTextFormat, s: &[u16]) -> f32 {
        let Ok(layout) = dw.CreateTextLayout(s, fmt, 10000.0, 1000.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        m.widthIncludingTrailingWhitespace.ceil()
    }

    /// Draws into a fresh 32-bit bitmap; `paint` gets the render target. Returns the DC and bitmap to use and free.
    unsafe fn canvas(d2d: &ID2D1Factory, w: i32, h: i32, paint: impl FnOnce(&ID2D1DCRenderTarget)) -> Option<(HDC, HBITMAP, HGDIOBJ, *mut u8)> {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bitmap) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap.into());
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        if let Ok(rt) = d2d.CreateDCRenderTarget(&props) {
            if rt.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h }).is_ok() {
                rt.BeginDraw();
                rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                paint(&rt);
                let _ = rt.EndDraw(None, None);
            }
        }
        Some((dc, bitmap, old, bits as *mut u8))
    }

    unsafe fn free(dc: HDC, bitmap: HBITMAP, old: HGDIOBJ) {
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
    }

    /// Draws the strip for one taskbar and returns its width.
    unsafe fn draw_strip(c: &Ctx, hwnd: HWND, list: &[Device], conf: &TaskbarConf, light: bool, height: i32, k: f32, x: i32, y: i32) -> i32 {
        let px = |v: f32| (v * k).round();
        let pal = palette(light);
        let (glyph_size, text_size) = if conf.compact { (px(13.0), px(10.5)) } else { (px(15.0), px(12.0)) };
        let (Some(gf), Some(tf)) = (format(&c.dw, c.glyphs, DWRITE_FONT_WEIGHT_NORMAL, glyph_size), format(&c.dw, w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD, text_size)) else { return 0 };
        let bolt_f = format(&c.dw, c.glyphs, DWRITE_FONT_WEIGHT_NORMAL, text_size);
        let (pad_x, gap, outer) = (px(if conf.compact { 6.0 } else { 7.0 }), px(4.0), px(4.0));
        struct Item {
            glyph: [u16; 1],
            text: Vec<u16>,
            gw: f32,
            tw: f32,
            bw: f32,
            w: f32,
            color: u32,
            icon: u32,
            dim: bool,
            charging: bool,
        }
        let items: Vec<Item> = list
            .iter()
            .map(|d| {
                let g = [glyph(d)];
                let text = wide(&format!("{}%", d.battery.percent.unwrap_or(0)));
                let gw = width(&c.dw, &gf, &g);
                let tw = width(&c.dw, &tf, &text);
                let bw = if d.battery.charging { bolt_f.as_ref().map_or(0.0, |f| width(&c.dw, f, &[BOLT])) } else { 0.0 };
                let w = if conf.compact { gw.max(bw + tw) + pad_x * 2.0 } else { pad_x + gw + px(5.0) + bw + tw + pad_x };
                let color = if is_low(d) { pal.low } else { pal.text };
                // Brand colours tint the device's icon only; the percentage keeps the taskbar's text colour.
                let icon = if is_low(d) { pal.low } else if conf.brand { brand(d, light).unwrap_or(pal.text) } else { pal.text };
                Item { glyph: g, text, gw, tw, bw, w: w.ceil(), color, icon, dim: d.battery.asleep, charging: d.battery.charging }
            })
            .collect();
        let total = (outer * 2.0 + items.iter().map(|i| i.w).sum::<f32>() + gap * (items.len().max(1) - 1) as f32).ceil() as i32;
        let (gh, th) = ((glyph_size * 1.3).round(), (text_size * 1.35).round());
        let item_h = if conf.compact { gh + th + px(2.0) } else { gh.max(th) + px(8.0) }.min(height as f32 - px(4.0));
        let top = ((height as f32 - item_h) / 2.0).round();
        let Some((dc, bitmap, old, _)) = canvas(&c.d2d, total, height, |rt| {
            // Almost see-through rather than clear, so the whole strip takes clicks.
            rt.Clear(Some(&rgb(0, 1.0 / 255.0)));
            let brush = |col: u32, a: f32| rt.CreateSolidColorBrush(&rgb(col, a), None).ok();
            let bg = if conf.background { brush(if light { 0x000000 } else { 0xffffff }, if light { 0.10 } else { 0.14 }) } else { None };
            let mut x0 = outer;
            for it in &items {
                if let Some(bg) = &bg {
                    let r = px(5.0);
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x0, top, right: x0 + it.w, bottom: top + item_h }, radiusX: r, radiusY: r }, bg);
                }
                let a = if it.dim { 0.6 } else { 1.0 };
                let (Some(fg), Some(ic), Some(bolt)) = (brush(it.color, a), brush(it.icon, a), brush(if it.color == pal.low { pal.low } else { pal.charging }, a)) else { continue };
                let draw = |s: &[u16], f: &IDWriteTextFormat, l: f32, t: f32, w: f32, h: f32, b: &ID2D1SolidColorBrush| {
                    rt.DrawText(s, f, &D2D_RECT_F { left: l, top: t, right: l + w + 2.0, bottom: t + h }, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                };
                if conf.compact {
                    let gx = x0 + (it.w - it.gw) / 2.0;
                    draw(&it.glyph, &gf, gx, top + px(1.0), it.gw, gh, &ic);
                    let mut tx = x0 + (it.w - it.bw - it.tw) / 2.0;
                    let ty = top + px(1.0) + gh;
                    if it.charging {
                        if let Some(f) = &bolt_f {
                            draw(&[BOLT], f, tx, ty, it.bw, th, &bolt);
                        }
                        tx += it.bw;
                    }
                    draw(&it.text, &tf, tx, ty, it.tw, th, &fg);
                } else {
                    let mut tx = x0 + pad_x;
                    draw(&it.glyph, &gf, tx, top, it.gw, item_h, &ic);
                    tx += it.gw + px(5.0);
                    if it.charging {
                        if let Some(f) = &bolt_f {
                            draw(&[BOLT], f, tx, top, it.bw, item_h, &bolt);
                        }
                        tx += it.bw;
                    }
                    draw(&it.text, &tf, tx, top, it.tw, item_h, &fg);
                }
                x0 += it.w + gap;
            }
        }) else {
            return 0;
        };
        let screen = GetDC(None);
        let pos = POINT { x, y };
        let size = SIZE { cx: total, cy: height };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = UpdateLayeredWindow(hwnd, Some(screen), Some(&pos), Some(&size), Some(dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        ReleaseDC(None, screen);
        free(dc, bitmap, old);
        total
    }

    /// What the strip shows; it's drawn again only when this changes.
    fn strip_sig(list: &[Device], conf: &TaskbarConf, light: bool, height: i32, k: f32) -> String {
        let mut s = format!("{light}|{height}|{k}|{}|{}|{}|{}", conf.background, conf.compact, conf.brand, LOW.load(Ordering::Relaxed));
        for d in list {
            s.push_str(&format!("|{}:{:?}:{:?}:{}:{}", d.key, d.kind, d.battery.percent, d.battery.charging, d.battery.asleep));
        }
        s
    }

    // ------------------------------------------------------------------ the strips

    unsafe fn new_strip() -> Option<Strip> {
        let inst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RevkaBatteryStrip"),
            w!("Revka batteries"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(inst),
            None,
        )
        .ok()?;
        let tip = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(hwnd),
            None,
            Some(inst),
            None,
        )
        .unwrap_or_default();
        let mut s = Strip { hwnd, tip, sig: String::new(), width: 0, visible: false, tip_text: wide_z("Revka") };
        if !tip.0.is_null() {
            let mut ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_IDISHWND | TTF_SUBCLASS, hwnd, uId: hwnd.0 as usize, lpszText: PWSTR(s.tip_text.as_mut_ptr()), ..Default::default() };
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&mut ti as *mut _ as isize)));
            SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(600)));
        }
        Some(s)
    }

    unsafe fn set_tip(s: &mut Strip, text: &str) {
        if s.tip.0.is_null() {
            return;
        }
        s.tip_text = wide_z(text);
        let mut ti = TTTOOLINFOW { cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_IDISHWND | TTF_SUBCLASS, hwnd: s.hwnd, uId: s.hwnd.0 as usize, lpszText: PWSTR(s.tip_text.as_mut_ptr()), ..Default::default() };
        SendMessageW(s.tip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&mut ti as *mut _ as isize)));
    }

    unsafe fn hide(s: &mut Strip) {
        if s.visible {
            let _ = ShowWindow(s.hwnd, SW_HIDE);
            s.visible = false;
        }
    }

    unsafe fn place(c: &mut Ctx, conf: &TaskbarConf, list: &[Device], light: bool) {
        if c.monitors_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            c.monitors = list_monitors();
            c.monitors_at = Some(Instant::now());
        }
        let choice = conf.monitors.as_str();
        let mut targets: Vec<Mon> = c.monitors.iter().filter(|m| m.bar.is_some() && (choice == "all" || (choice == "main" && m.primary) || choice == m.id)).cloned().collect();
        if targets.is_empty() && choice != "all" && choice != "main" {
            // The chosen monitor is unplugged: use the main one.
            targets = c.monitors.iter().filter(|m| m.bar.is_some() && m.primary).cloned().collect();
        }
        let gone: Vec<String> = c.strips.keys().filter(|k| !targets.iter().any(|t| &t.id == *k)).cloned().collect();
        for g in gone {
            if let Some(s) = c.strips.remove(&g) {
                let _ = DestroyWindow(s.hwnd);
            }
        }
        let tip = list.iter().map(tip_line).collect::<Vec<_>>().join("\r\n") + "\r\nClick for options";
        for m in targets {
            let Some(bar) = m.bar else { continue };
            if !c.strips.contains_key(&m.id) {
                let Some(s) = new_strip() else { continue };
                c.strips.insert(m.id.clone(), s);
            }
            if full_screen_on(&m.bounds) {
                if let Some(s) = c.strips.get_mut(&m.id) {
                    hide(s);
                }
                continue;
            }
            let height = bar.bottom - bar.top;
            let k = m.scale;
            let sig = strip_sig(list, conf, light, height, k);
            // Left of the notification area and the clock.
            let anchor = m.tray_left.unwrap_or(bar.right - ((if m.primary { 300.0 } else { 130.0 }) * k) as i32);
            let s = c.strips.get(&m.id).map(|s| (s.hwnd, s.width, s.sig == sig));
            let Some((hwnd, mut w, same)) = s else { continue };
            let at = |w: i32| (anchor - w - (6.0 * k) as i32 - (conf.offset as f32 * k) as i32).max(bar.left);
            if !same {
                // Drawn once to learn the width, then put in place.
                w = draw_strip(c, hwnd, list, conf, light, height, k, at(w.max(1)), bar.top);
                if w == 0 {
                    continue;
                }
            }
            let x = at(w);
            let Some(s) = c.strips.get_mut(&m.id) else { continue };
            if !same {
                s.sig = sig;
                s.width = w;
                set_tip(s, &tip);
            }
            let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), x, bar.top, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            if !s.visible {
                let _ = ShowWindow(s.hwnd, SW_SHOWNOACTIVATE);
                s.visible = true;
            }
        }
    }

    // ------------------------------------------------------------------ tray icons

    /// The percentage drawn as an icon of the notification area's size.
    unsafe fn tray_icon(c: &Ctx, d: &Device, light: bool) -> Option<HICON> {
        let size = (16 * GetDpiForSystem().max(96) / 96) as i32;
        let pal = palette(light);
        let brand_on = with_conf_brand();
        let color = if is_low(d) { pal.low } else if d.battery.charging { pal.charging } else if brand_on { brand(d, light).unwrap_or(pal.text) } else { pal.text };
        let p = d.battery.percent.unwrap_or(0);
        let (text, family, font) = if p >= 100 { (vec![0xE83F], c.glyphs, size as f32 * 0.9) } else { (wide(&p.to_string()), w!("Segoe UI"), size as f32 * if p >= 10 { 0.72 } else { 0.85 }) };
        let f = format(&c.dw, family, DWRITE_FONT_WEIGHT_BOLD, font)?;
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let (dc, bitmap, old, bits) = canvas(&c.d2d, size, size, |rt| {
            rt.Clear(Some(&rgb(0, 0.0)));
            if let Ok(b) = rt.CreateSolidColorBrush(&rgb(color, if d.battery.asleep { 0.6 } else { 1.0 }), None) {
                rt.DrawText(&text, &f, &D2D_RECT_F { left: -2.0, top: 0.0, right: size as f32 + 2.0, bottom: size as f32 }, &b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            }
        })?;
        let _ = GdiFlush();
        // Icons want straight (not premultiplied) alpha.
        let px = std::slice::from_raw_parts_mut(bits, (size * size * 4) as usize);
        for q in px.chunks_exact_mut(4) {
            let a = q[3] as u32;
            if a > 0 && a < 255 {
                for v in &mut q[..3] {
                    *v = ((*v as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        SelectObject(dc, old);
        let mask = CreateBitmap(size, size, 1, 1, None);
        let ii = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: bitmap };
        let icon = CreateIconIndirect(&ii).ok();
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        icon
    }

    fn tray_data(uid: u32) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: host(), uID: uid, ..Default::default() }
    }

    unsafe fn remove_tray(t: Tray) {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(t.uid));
        let _ = DestroyIcon(t.icon);
    }

    unsafe fn sync_trays(c: &mut Ctx, want: &[Device], light: bool) {
        let (keep, drop): (Vec<Tray>, Vec<Tray>) = std::mem::take(&mut c.trays).into_iter().partition(|t| want.iter().any(|d| d.key == t.key));
        c.trays = keep;
        for t in drop {
            remove_tray(t);
        }
        for d in want {
            let sig = format!("{light}|{}|{:?}|{}|{}|{}|{}", BRAND.load(Ordering::Relaxed), d.battery.percent, d.battery.charging, d.battery.asleep, is_low(d), d.name);
            let existing = c.trays.iter().position(|t| t.key == d.key);
            if existing.is_some_and(|i| c.trays[i].sig == sig) {
                continue;
            }
            let Some(icon) = tray_icon(c, d, light) else { continue };
            let mut data = tray_data(0);
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
            data.uCallbackMessage = TRAY;
            data.hIcon = icon;
            data.szTip = fixed(&tip_line(d));
            match existing {
                Some(i) => {
                    data.uID = c.trays[i].uid;
                    let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
                    let _ = DestroyIcon(c.trays[i].icon);
                    c.trays[i].icon = icon;
                    c.trays[i].sig = sig;
                }
                None => {
                    c.next_uid += 1;
                    data.uID = c.next_uid;
                    let _ = Shell_NotifyIconW(NIM_ADD, &data);
                    c.trays.push(Tray { key: d.key.clone(), uid: c.next_uid, sig, icon });
                }
            }
        }
    }

    // ------------------------------------------------------------------ each tick

    unsafe fn tick(c: &mut Ctx) {
        let conf = c.conf.lock().unwrap().clone();
        let devices = c.devices.lock().unwrap().devices.clone();
        let list = shown(&conf, &devices);
        BRAND.store(conf.brand, Ordering::Relaxed);
        let light = light_taskbar();
        if conf.style == 0 && !list.is_empty() {
            place(c, &conf, &list, light);
        } else {
            for s in c.strips.values_mut() {
                hide(s);
            }
        }
        let want = if conf.style == 1 { list } else { Vec::new() };
        sync_trays(c, &want, light);
        // Follows the taskbar closely only while it's on it; otherwise checks every 3 s.
        let interval = if c.strips.values().any(|s| s.visible) { 700 } else { 3000 };
        if interval != c.interval {
            c.interval = interval;
            SetTimer(Some(host()), TIMER, interval, None);
        }
    }

    fn with<R>(f: impl FnOnce(&mut Ctx) -> R) -> Option<R> {
        CTX.with(|x| x.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
    }

    fn tick_now() {
        with(|c| unsafe { tick(c) });
    }

    // ------------------------------------------------------------------ menus

    unsafe fn popup(m: HMENU) -> usize {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Without this the menu doesn't close when clicking elsewhere.
        let _ = SetForegroundWindow(host());
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, host(), None).0 as usize;
        let _ = DestroyMenu(m);
        id
    }

    fn item(on: bool) -> MENU_ITEM_FLAGS {
        MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED }
    }

    unsafe fn strip_menu() {
        let Some((conf, devices, monitors)) = with(|c| (c.conf.lock().unwrap().clone(), c.devices.lock().unwrap().devices.clone(), c.monitors.clone())) else { return };
        let devices: Vec<Device> = devices.into_iter().filter(|d| d.battery.percent.is_some()).collect();
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING | MF_GRAYED, 0, w!("Devices on the taskbar"));
        for (i, d) in devices.iter().enumerate() {
            let text = wide_z(&format!("{}  ·  {}%", d.name, d.battery.percent.unwrap_or(0)));
            let _ = AppendMenuW(m, item(!conf.hidden.contains(&d.key)), 100 + i, PCWSTR(text.as_ptr()));
        }
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        if let Ok(show) = CreatePopupMenu() {
            let _ = AppendMenuW(show, item(conf.style == 0), 10, w!("On the taskbar"));
            let _ = AppendMenuW(show, item(conf.style == 1), 11, w!("As tray icons"));
            let _ = AppendMenuW(m, MF_POPUP, show.0 as usize, w!("Show as"));
        }
        let _ = AppendMenuW(m, item(conf.background), 12, w!("Background behind each device"));
        let _ = AppendMenuW(m, item(conf.compact), 13, w!("Icon above the percentage"));
        let _ = AppendMenuW(m, item(conf.brand), 14, w!("Brand colours"));
        if let Ok(on) = CreatePopupMenu() {
            let _ = AppendMenuW(on, item(conf.monitors == "all"), 20, w!("All monitors"));
            let _ = AppendMenuW(on, item(conf.monitors == "main"), 21, w!("Main monitor only"));
            let names: Vec<Vec<u16>> = monitors.iter().map(|x| wide_z(&format!("{} only", x.name))).collect();
            if monitors.len() > 1 {
                for (i, x) in monitors.iter().enumerate() {
                    let _ = AppendMenuW(on, item(conf.monitors == x.id), 200 + i, PCWSTR(names[i].as_ptr()));
                }
            }
            let _ = AppendMenuW(m, MF_POPUP, on.0 as usize, w!("Show on"));
        }
        if let Ok(pos) = CreatePopupMenu() {
            let _ = AppendMenuW(pos, MF_STRING, 30, w!("Move left"));
            let _ = AppendMenuW(pos, MF_STRING | if conf.offset <= 0 { MF_GRAYED } else { MF_ENABLED }, 31, w!("Move right"));
            let _ = AppendMenuW(pos, MF_STRING | if conf.offset == 0 { MF_GRAYED } else { MF_ENABLED }, 32, w!("Next to the clock"));
            let _ = AppendMenuW(m, MF_POPUP, pos.0 as usize, w!("Position"));
        }
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(m, MF_STRING, 40, w!("Read batteries now"));
        let _ = AppendMenuW(m, MF_STRING, 41, w!("Open Devices in Revka"));
        let _ = AppendMenuW(m, MF_STRING, 42, w!("Hide from the taskbar"));
        let id = popup(m);
        apply(id, &devices, &monitors);
    }

    unsafe fn tray_menu() {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING | MF_DEFAULT, 41, w!("Open Devices in Revka"));
        let _ = AppendMenuW(m, MF_STRING, 40, w!("Read batteries now"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        let brand_on = with_conf_brand();
        let _ = AppendMenuW(m, item(brand_on), 14, w!("Brand colours"));
        let _ = AppendMenuW(m, MF_STRING, 10, w!("Show on the taskbar instead"));
        let _ = AppendMenuW(m, MF_STRING, 42, w!("Hide batteries"));
        let id = popup(m);
        apply(id, &[], &[]);
    }

    unsafe fn apply(id: usize, devices: &[Device], monitors: &[Mon]) {
        if id == 0 {
            return;
        }
        let changed = with(|c| {
            let mut conf = c.conf.lock().unwrap();
            match id {
                10 => conf.style = 0,
                11 => conf.style = 1,
                12 => conf.background = !conf.background,
                13 => conf.compact = !conf.compact,
                14 => conf.brand = !conf.brand,
                20 => conf.monitors = "all".into(),
                21 => conf.monitors = "main".into(),
                30 => conf.offset += 20,
                31 => conf.offset = (conf.offset - 20).max(0),
                32 => conf.offset = 0,
                40 => {
                    drop(conf);
                    (c.on)(Action::Refresh);
                    return false;
                }
                41 => {
                    drop(conf);
                    (c.on)(Action::OpenDevices);
                    return false;
                }
                42 => conf.style = 2,
                100..200 => {
                    let Some(d) = devices.get(id - 100) else { return false };
                    if let Some(i) = conf.hidden.iter().position(|k| k == &d.key) {
                        conf.hidden.remove(i);
                    } else {
                        conf.hidden.push(d.key.clone());
                    }
                }
                200.. => {
                    let Some(x) = monitors.get(id - 200) else { return false };
                    conf.monitors = x.id.clone();
                }
                _ => return false,
            }
            drop(conf);
            for s in c.strips.values_mut() {
                s.sig.clear();
            }
            (c.on)(Action::Saved);
            true
        });
        if changed == Some(true) {
            tick_now();
        }
    }

    // ------------------------------------------------------------------ windows

    unsafe extern "system" fn strip_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP | WM_RBUTTONUP => {
                // After the click is over, so the menu isn't opened from inside the mouse message.
                let _ = PostMessageW(Some(host()), WM_APP + 13, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    unsafe extern "system" fn host_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let created = with(|c| c.taskbar_created).unwrap_or(0);
        if created != 0 && msg == created {
            // Explorer restarted: the tray icons are gone, and the taskbars moved.
            with(|c| {
                for t in std::mem::take(&mut c.trays) {
                    let _ = DestroyIcon(t.icon);
                }
                c.monitors_at = None;
                for s in c.strips.values_mut() {
                    s.sig.clear();
                }
            });
            tick_now();
            return LRESULT(0);
        }
        match msg {
            WM_TIMER | WAKE => {
                tick_now();
                LRESULT(0)
            }
            m if m == WM_APP + 13 => {
                strip_menu();
                LRESULT(0)
            }
            TRAY => {
                match (lp.0 & 0xFFFF) as u32 {
                    WM_LBUTTONUP => {
                        with(|c| (c.on)(Action::OpenDevices));
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(),
                    _ => {}
                }
                LRESULT(0)
            }
            REMOVE => {
                with(|c| {
                    for t in std::mem::take(&mut c.trays) {
                        remove_tray(t);
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }

    pub fn start(conf: Arc<Mutex<TaskbarConf>>, devices: Arc<Mutex<Shared>>, on: Box<dyn Fn(Action) + Send>) {
        std::thread::spawn(move || unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_WIN95_CLASSES };
            let _ = InitCommonControlsEx(&icc);
            let Ok(module) = GetModuleHandleW(None) else { return };
            let inst: HINSTANCE = module.into();
            let class = WNDCLASSW { lpfnWndProc: Some(strip_proc), hInstance: inst, lpszClassName: w!("RevkaBatteryStrip"), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
            RegisterClassW(&class);
            let class = WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: inst, lpszClassName: w!("RevkaBatteryHost"), ..Default::default() };
            RegisterClassW(&class);
            let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RevkaBatteryHost"), w!("Revka batteries"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None) else { return };
            HOST.store(h.0 as isize, Ordering::Relaxed);
            let d2d: Result<ID2D1Factory, _> = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None);
            let dw: Result<IDWriteFactory, _> = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED);
            let (Ok(d2d), Ok(dw)) = (d2d, dw) else { return };
            // Windows 11's icon font, else Windows 10's.
            let mut glyphs = w!("Segoe MDL2 Assets");
            let mut coll: Option<IDWriteFontCollection> = None;
            if dw.GetSystemFontCollection(&mut coll, false).is_ok() {
                if let Some(coll) = coll {
                    let (mut index, mut exists) = (0u32, BOOL(0));
                    if coll.FindFamilyName(w!("Segoe Fluent Icons"), &mut index, &mut exists).is_ok() && exists.as_bool() {
                        glyphs = w!("Segoe Fluent Icons");
                    }
                }
            }
            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            CTX.with(|x| {
                *x.borrow_mut() = Some(Ctx { conf, devices, on, d2d, dw, glyphs, strips: HashMap::new(), trays: Vec::new(), next_uid: 0, monitors: Vec::new(), monitors_at: None, interval: 0, taskbar_created })
            });
            tick_now();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        });
    }

    /// Redraws now (the options or the devices changed).
    pub fn wake() {
        let h = host();
        if !h.0.is_null() {
            unsafe {
                let _ = PostMessageW(Some(h), WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Takes the tray icons away (Revka is closing).
    pub fn remove() {
        let h = host();
        if !h.0.is_null() {
            unsafe {
                let mut r = 0usize;
                let _ = SendMessageTimeoutW(h, REMOVE, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, Some(&mut r));
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn start(_conf: Arc<Mutex<TaskbarConf>>, _devices: Arc<Mutex<Shared>>, _on: Box<dyn Fn(Action) + Send>) {
        let _ = (shown, tip_line);
    }
    pub fn monitors() -> Vec<(String, String)> {
        if std::env::var_os("GAMEKIT_DEMO_DEVICES").is_some() {
            return vec![("m1".into(), "Display 1 (main)".into()), ("m2".into(), "Display 2 (right)".into())];
        }
        Vec::new()
    }
    pub fn wake() {}
    pub fn remove() {}
}

pub use imp::{monitors, remove, start, wake};
