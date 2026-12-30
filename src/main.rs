//! BackgroundImage —— Python 版（PyQt5 + pynput）的 Rust 原生重写。
//!
//! - 托盘常驻，启动时不显示窗口；
//! - 全局热键（默认 Alt+-）在鼠标位置弹出圆角背景图
//!   （无边框、置顶、鼠标穿透、不抢焦点）；
//! - 显示状态下左键点击隐藏；托盘右键菜单「设置 / 重启 / 退出」。
//! - 设置存 exe 同目录 config.ini，设置页保存后立即生效。

#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Instant, SystemTime};

use image::{imageops::FilterType, Rgba, RgbaImage};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW,
    MonitorFromPoint, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, COLOR_WINDOW, CreateFontW, DIB_RGB_COLORS, HBITMAP, HBRUSH, HDC,
    MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Controls::{BST_CHECKED, EM_SETREADONLY};
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, OFN_FILEMUSTEXIST,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAYICON: u32 = WM_USER + 1;
const ID_SETTINGS: usize = 1000;
const ID_RESTART: usize = 1001;
const ID_QUIT: usize = 1002;
const TIMER_FADE: usize = 1;
const TIMER_AUTOHIDE: usize = 2;
const TIMER_PANEL: usize = 3;

const MOD_ALT: u32 = 1;
const MOD_CTRL: u32 = 2;
const MOD_SHIFT: u32 = 4;
const MOD_WIN: u32 = 8;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

// ---------- 配置 ----------

#[derive(Clone, PartialEq)]
struct Config {
    image_path: String,
    width: i32,
    height: i32,
    radius: i32,
    opacity: i32, // 10..=100
    fit: i32,     // 0 拉伸 1 裁剪填满 2 完整显示
    hotkey_mods: u32,
    hotkey_vk: u32,
    offset_x: i32,
    offset_y: i32,
    click_hide: bool,
    autostart: bool,
    popup_mode: i32, // 0 跟随鼠标 1 上次位置 2 屏幕居中
    auto_hide_secs: i32,
    fade_ms: i32,
    border_width: i32,
    border_color: u32, // 0xRRGGBB
    shadow: bool,
    shadow_px: i32,
    hover_hide: bool,
    intercept: bool,
    tray_click: i32, // 0 切换显示 1 鼠标位置显示 2 打开设置
}

impl Default for Config {
    fn default() -> Self {
        Config {
            image_path: r"image\bg.jpg".into(),
            width: 458,
            height: 874,
            radius: 10,
            opacity: 100,
            fit: 0,
            hotkey_mods: MOD_ALT,
            hotkey_vk: 0xBD, // '-'
            offset_x: 0,
            offset_y: 38,
            click_hide: true,
            autostart: false,
            popup_mode: 0,
            auto_hide_secs: 0,
            fade_ms: 0,
            border_width: 0,
            border_color: 0xFFFFFF,
            shadow: false,
            shadow_px: 24,
            hover_hide: true,
            intercept: false,
            tray_click: 0,
        }
    }
}

impl Config {
    fn clamp(&mut self) {
        self.width = self.width.clamp(50, 4000);
        self.height = self.height.clamp(50, 4000);
        self.radius = self.radius.clamp(0, self.width.min(self.height) / 2);
        self.opacity = self.opacity.clamp(10, 100);
        self.fit = self.fit.clamp(0, 2);
        self.offset_x = self.offset_x.clamp(-2000, 2000);
        self.offset_y = self.offset_y.clamp(-2000, 2000);
        self.popup_mode = self.popup_mode.clamp(0, 2);
        self.auto_hide_secs = self.auto_hide_secs.clamp(0, 3600);
        self.fade_ms = self.fade_ms.clamp(0, 2000);
        self.border_width = self.border_width.clamp(0, 20);
        self.shadow_px = self.shadow_px.clamp(1, 64);
        self.tray_click = self.tray_click.clamp(0, 2);
        if self.hotkey_vk == 0 {
            self.hotkey_vk = 0xBD;
            self.hotkey_mods = MOD_ALT;
        }
    }
    fn pad(&self) -> i32 {
        if self.shadow {
            self.shadow_px + 6
        } else {
            0
        }
    }
    fn render_sig(&self) -> String {
        format!(
            "{}x{} r{} o{} f{} bw{} bc{:06X} sh{} spx{}",
            self.width,
            self.height,
            self.radius,
            self.opacity,
            self.fit,
            self.border_width,
            self.border_color,
            self.shadow,
            self.shadow_px
        )
    }
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

fn config_path() -> PathBuf {
    exe_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("config.ini")
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")
}

fn load_config() -> Config {
    let mut cfg = Config::default();
    let Ok(text) = std::fs::read_to_string(config_path()) else {
        return cfg;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[')
        {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        // 去掉行尾注释（图片路径里一般不会有分号）
        let v = if k == "path" {
            v
        } else {
            v.split(';').next().unwrap_or(v).trim()
        };
        let num = |d: i32| v.parse::<i32>().unwrap_or(d);
        match k {
            "path" => cfg.image_path = v.to_string(),
            "width" => cfg.width = num(cfg.width),
            "height" => cfg.height = num(cfg.height),
            "radius" => cfg.radius = num(cfg.radius),
            "opacity" => cfg.opacity = num(cfg.opacity),
            "fit" => {
                cfg.fit = match v {
                    "fill" => 1,
                    "contain" => 2,
                    _ => v.parse().unwrap_or(0),
                }
            }
            "hotkey" => {
                let (mods, vk) = parse_hotkey(v);
                if vk != 0 {
                    cfg.hotkey_mods = mods;
                    cfg.hotkey_vk = vk;
                }
            }
            "hotkey_vk" => cfg.hotkey_vk = v.parse().unwrap_or(cfg.hotkey_vk),
            "offset_x" => cfg.offset_x = num(cfg.offset_x),
            "offset_y" => cfg.offset_y = num(cfg.offset_y),
            "click_hide" => cfg.click_hide = parse_bool(v),
            "autostart" => cfg.autostart = parse_bool(v),
            "popup_mode" => cfg.popup_mode = num(cfg.popup_mode),
            "auto_hide_secs" => cfg.auto_hide_secs = num(cfg.auto_hide_secs),
            "fade_ms" => cfg.fade_ms = num(cfg.fade_ms),
            "border_width" => cfg.border_width = num(cfg.border_width),
            "border_color" => {
                cfg.border_color =
                    u32::from_str_radix(v.trim_start_matches('#'), 16).unwrap_or(cfg.border_color)
            }
            "shadow" => cfg.shadow = parse_bool(v),
            "shadow_px" => cfg.shadow_px = num(cfg.shadow_px),
            "hover_hide" => cfg.hover_hide = parse_bool(v),
            "intercept" => cfg.intercept = parse_bool(v),
            "tray_click" => cfg.tray_click = num(cfg.tray_click),
            _ => {}
        }
    }
    cfg.clamp();
    cfg
}

fn save_config(cfg: &Config) -> bool {
    let fit = ["stretch", "fill", "contain"][cfg.fit as usize];
    let text = format!(
        "; BackgroundImage 配置（设置页保存时自动生成，也可手动修改，改后重启生效）\r\n\
         [image]\r\n\
         path = {}\r\n\r\n\
         [window]\r\n\
         width = {}\r\nheight = {}\r\nradius = {}\r\nopacity = {}\r\n\
         fit = {} ; stretch=拉伸 fill=裁剪填满 contain=完整显示\r\n\r\n\
         [hotkey]\r\n\
         hotkey = {}\r\nhotkey_vk = {}\r\nintercept = {}\r\n\r\n\
         [behavior]\r\n\
         offset_x = {}\r\noffset_y = {}\r\nclick_hide = {}\r\nautostart = {}\r\n\
         popup_mode = {} ; 0=跟随鼠标 1=上次位置 2=屏幕居中\r\n\
         auto_hide_secs = {} ; 0=不自动隐藏\r\nfade_ms = {}\r\n\
         tray_click = {} ; 0=切换显示 1=鼠标位置显示 2=打开设置\r\n\r\n\
         [style]\r\n\
         border_width = {}\r\nborder_color = #{:06X}\r\nshadow = {}\r\nshadow_px = {} ; 阴影强弱（像素）\r\nhover_hide = {} ; 鼠标移入窗口时隐藏\r\n",
        cfg.image_path,
        cfg.width,
        cfg.height,
        cfg.radius,
        cfg.opacity,
        fit,
        hotkey_display(cfg.hotkey_mods, cfg.hotkey_vk),
        cfg.hotkey_vk,
        cfg.intercept,
        cfg.offset_x,
        cfg.offset_y,
        cfg.click_hide,
        cfg.autostart,
        cfg.popup_mode,
        cfg.auto_hide_secs,
        cfg.fade_ms,
        cfg.tray_click,
        cfg.border_width,
        cfg.border_color,
        cfg.shadow,
        cfg.shadow_px,
        cfg.hover_hide,
    );
    std::fs::write(config_path(), text).is_ok()
}

// ---------- 热键 ----------

fn vk_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0xBD => "-".into(),
        0xBB => "=".into(),
        0xDB => "[".into(),
        0xDD => "]".into(),
        0xDC => "\\".into(),
        0xBA => ";".into(),
        0xDE => "'".into(),
        0xBC => ",".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0x20 => "Space".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x08 => "Backspace".into(),
        0x6D => "Num-".into(),
        0x6B => "Num+".into(),
        0x6A => "Num*".into(),
        0x6F => "Num/".into(),
        _ => format!("VK{vk}"),
    }
}

fn hotkey_display(mods: u32, vk: u32) -> String {
    let mut s = String::new();
    if mods & MOD_CTRL != 0 {
        s.push_str("Ctrl+");
    }
    if mods & MOD_ALT != 0 {
        s.push_str("Alt+");
    }
    if mods & MOD_SHIFT != 0 {
        s.push_str("Shift+");
    }
    if mods & MOD_WIN != 0 {
        s.push_str("Win+");
    }
    s.push_str(&vk_name(vk));
    s
}

fn parse_hotkey(s: &str) -> (u32, u32) {
    let mut mods = 0;
    let mut vk = 0;
    for part in s.split('+') {
        let p = part.trim();
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CTRL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" => mods |= MOD_WIN,
            _ => {
                // 反查常见键名
                for cand in (0x08..=0xFEu32).filter(|&c| vk_name(c).eq_ignore_ascii_case(p)) {
                    vk = cand;
                    break;
                }
            }
        }
    }
    (mods, vk)
}

fn current_mods() -> u32 {
    unsafe {
        let mut m = 0;
        if GetAsyncKeyState(VK_MENU.0 as i32) < 0 {
            m |= MOD_ALT;
        }
        if GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 {
            m |= MOD_CTRL;
        }
        if GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 {
            m |= MOD_SHIFT;
        }
        if GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0 {
            m |= MOD_WIN;
        }
        m
    }
}

// ---------- 状态 ----------

struct State {
    hwnd: HWND,
    icon: HICON,
    cfg: Config,
    visible: bool,
    last_pos: Option<(i32, i32)>, // 图片左上角
    cur_pos: (i32, i32),          // 窗口左上角（含阴影边距）
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut u8,
    canvas_w: i32,
    canvas_h: i32,
    loaded_sig: String,
    warned_missing: bool,
    hotkey_down: bool,
    suppressed_down: bool,
    last_click_hide: Option<Instant>,
    arg_image: Option<PathBuf>,
    mouse_hook: Option<HHOOK>,
    alpha: u8,
    fading_out: bool,
    hover_armed: bool,
    panel_hwnd: Option<HWND>,
    checked_hwnd: HWND,
    checked_is_quicker: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("BackgroundImage.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let t = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{t}] {msg}");
    }
}

fn fatal(what: &str) -> ! {
    let err = unsafe { GetLastError() };
    let text = format!("{what} 失败，错误码 {}", err.0);
    log(&text);
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide.as_ptr()),
            w!("BackgroundImage 启动失败"),
            MB_OK | MB_ICONERROR,
        );
    }
    std::process::exit(1);
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    for (d, c) in dst.iter_mut().zip(s.encode_utf16().take(N - 1)) {
        *d = c;
    }
}

fn wide_vec(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------- 背景图 ----------

fn image_candidates(st: &State) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = &st.arg_image {
        v.push(p.clone());
    }
    if !st.cfg.image_path.trim().is_empty() {
        let p = PathBuf::from(st.cfg.image_path.trim());
        if p.is_absolute() {
            v.push(p);
        } else if let Some(d) = exe_dir() {
            v.push(d.join(&p));
            v.push(p);
        } else {
            v.push(p);
        }
    }
    if let Some(b) = exe_dir() {
        v.push(b.join("image").join("bg.jpg"));
        v.push(b.join("image").join("bg.png"));
        v.push(b.join("bg.jpg"));
        v.push(b.join("bg.png"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        v.push(cwd.join("image").join("bg.jpg"));
        v.push(cwd.join("image").join("bg.png"));
    }
    v.push(PathBuf::from(r"D:\A s\images\bg\bg.jpg"));
    v
}

fn find_image(st: &State) -> Option<(PathBuf, Option<SystemTime>, u64)> {
    for p in image_candidates(st) {
        if let Ok(md) = std::fs::metadata(&p) {
            if md.is_file() {
                return Some((p, md.modified().ok(), md.len()));
            }
        }
    }
    None
}

fn placeholder(cfg: &Config) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(
        cfg.width as u32,
        cfg.height as u32,
        Rgba([34, 34, 34, 255]),
    );
    if let Ok(lemon) = image::load_from_memory(include_bytes!("../assets/lemon.png")) {
        let size = (cfg.width as f32 * 0.5).min(220.0).max(40.0) as u32;
        let lemon = lemon.resize_exact(size, size, FilterType::Lanczos3).to_rgba8();
        let x = (cfg.width as u32).saturating_sub(size) / 2;
        let y = (cfg.height as u32).saturating_sub(size) / 2;
        image::imageops::overlay(&mut img, &lemon, x as i64, y as i64);
    }
    img
}

fn render_fit(img: image::DynamicImage, cfg: &Config) -> RgbaImage {
    let (w, h) = (cfg.width as u32, cfg.height as u32);
    match cfg.fit {
        1 => img.resize_to_fill(w, h, FilterType::Lanczos3).to_rgba8(),
        2 => {
            let inner = img.resize(w, h, FilterType::Lanczos3).to_rgba8();
            let mut canvas = RgbaImage::new(w, h);
            let x = (w - inner.width()) / 2;
            let y = (h - inner.height()) / 2;
            image::imageops::overlay(&mut canvas, &inner, x as i64, y as i64);
            canvas
        }
        _ => img.resize_exact(w, h, FilterType::Lanczos3).to_rgba8(),
    }
}

/// 把图片按圆角/边框/阴影/不透明度渲染进 DIB（预乘 BGRA）。
fn fill_bits(st: &State, img: &RgbaImage) {
    let cfg = &st.cfg;
    let pad = cfg.pad();
    let (cw, ch) = (st.canvas_w as usize, st.canvas_h as usize);
    let (cx, cy) = (cfg.width as f32 / 2.0, cfg.height as f32 / 2.0);
    let radius = cfg.radius as f32;
    let opacity = cfg.opacity as f32 / 100.0;
    let bc = [
        ((cfg.border_color >> 16) & 0xFF) as f32,
        ((cfg.border_color >> 8) & 0xFF) as f32,
        (cfg.border_color & 0xFF) as f32,
    ];
    for y in 0..ch {
        for x in 0..cw {
            let ix = x as i32 - pad;
            let iy = y as i32 - pad;
            // 圆角矩形 SDF（图片坐标系）
            let px = (ix as f32 + 0.5 - cx).abs() - (cx - radius);
            let py = (iy as f32 + 0.5 - cy).abs() - (cy - radius);
            let ax = px.max(0.0);
            let ay = py.max(0.0);
            let d = (ax * ax + ay * ay).sqrt() + px.max(py).min(0.0) - radius;
            let cover = (0.5 - d).clamp(0.0, 1.0);

            let mut rgb = [0f32; 3];
            let mut a = 0f32;
            if ix >= 0 && iy >= 0 && ix < cfg.width && iy < cfg.height && cover > 0.0 {
                let p = img.get_pixel(ix as u32, iy as u32).0;
                rgb = [p[0] as f32, p[1] as f32, p[2] as f32];
                a = (p[3] as f32 / 255.0) * cover;
                if cfg.border_width > 0 && d >= -(cfg.border_width as f32) {
                    rgb = bc;
                    a = cover;
                }
                a *= opacity;
            }
            // 阴影：图片外侧按距离衰减的黑色
            let mut shadow_a = 0f32;
            if cfg.shadow && d > 0.0 {
                let t = (1.0 - d / (cfg.shadow_px as f32 + 2.0)).clamp(0.0, 1.0);
                shadow_a = t * t * 0.35 * opacity;
            }
            let out_a = a + shadow_a * (1.0 - a);
            let i = (y * cw + x) * 4;
            unsafe {
                *st.bits.add(i) = (rgb[2] * a) as u8;
                *st.bits.add(i + 1) = (rgb[1] * a) as u8;
                *st.bits.add(i + 2) = (rgb[0] * a) as u8;
                *st.bits.add(i + 3) = (out_a * 255.0) as u8;
            }
        }
    }
}

fn create_canvas(st: &mut State) {
    let pad = st.cfg.pad();
    st.canvas_w = st.cfg.width + pad * 2;
    st.canvas_h = st.cfg.height + pad * 2;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: st.canvas_w,
            biHeight: -st.canvas_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let dib = unsafe {
        CreateDIBSection(st.mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_else(|_| fatal("CreateDIBSection"))
    };
    unsafe {
        SelectObject(st.mem_dc, dib);
        if !st.dib.is_invalid() {
            let _ = DeleteObject(st.dib);
        }
    }
    st.dib = dib;
    st.bits = bits as *mut u8;
    st.loaded_sig.clear();
}

/// 弹出前确认图片与渲染参数是最新的。
fn ensure_image(st: &mut State) {
    match find_image(st) {
        Some(found) => {
            st.warned_missing = false;
            let sig = format!("{:?}|{:?}|{}|{}", found.0, found.1, found.2, st.cfg.render_sig());
            if st.loaded_sig == sig {
                return;
            }
            match image::open(&found.0) {
                Ok(img) => {
                    let img = render_fit(img, &st.cfg);
                    fill_bits(st, &img);
                }
                Err(_) => {
                    let img = placeholder(&st.cfg);
                    fill_bits(st, &img);
                    balloon(st, "背景图", "图片读取失败，请在设置里确认路径");
                }
            }
            st.loaded_sig = sig;
        }
        None => {
            let sig = format!("missing|{}", st.cfg.render_sig());
            if st.loaded_sig != sig {
                let img = placeholder(&st.cfg);
                fill_bits(st, &img);
                st.loaded_sig = sig;
            }
            if !st.warned_missing {
                st.warned_missing = true;
                balloon(st, "未找到背景图", "请在托盘设置里选择背景图");
            }
        }
    }
}

// ---------- 窗口显示/隐藏 ----------

fn work_area_at(pt: POINT) -> RECT {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

fn update_layered(st: &State) {
    let dst = POINT {
        x: st.cur_pos.0,
        y: st.cur_pos.1,
    };
    let size = SIZE {
        cx: st.canvas_w,
        cy: st.canvas_h,
    };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: st.alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        let _ = UpdateLayeredWindow(
            st.hwnd,
            None,
            Some(&dst),
            Some(&size),
            st.mem_dc,
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

fn point_in_image(st: &State, pt: POINT) -> bool {
    match st.last_pos {
        Some((x, y)) => {
            pt.x >= x && pt.x < x + st.cfg.width && pt.y >= y && pt.y < y + st.cfg.height
        }
        None => false,
    }
}

/// 在图片左上角 (ix, iy) 处显示（自动钳制到所在屏工作区）。
fn show_at(st: &mut State, ix: i32, iy: i32) {
    ensure_image(st);
    let center = POINT {
        x: ix + st.cfg.width / 2,
        y: iy + st.cfg.height / 2,
    };
    let work = work_area_at(center);
    let ix = ix.clamp(work.left, (work.right - st.cfg.width).max(work.left));
    let iy = iy.clamp(work.top, (work.bottom - st.cfg.height).max(work.top));
    st.last_pos = Some((ix, iy));
    st.cur_pos = (ix - st.cfg.pad(), iy - st.cfg.pad());
    st.fading_out = false;
    if st.cfg.fade_ms > 0 && !st.visible {
        st.alpha = 0;
    } else {
        st.alpha = 255;
    }
    update_layered(st);
    unsafe {
        let _ = SetWindowPos(
            st.hwnd,
            HWND_TOPMOST,
            st.cur_pos.0,
            st.cur_pos.1,
            st.canvas_w,
            st.canvas_h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        if st.alpha < 255 {
            SetTimer(st.hwnd, TIMER_FADE, 16, None);
        }
        if st.cfg.auto_hide_secs > 0 {
            SetTimer(
                st.hwnd,
                TIMER_AUTOHIDE,
                (st.cfg.auto_hide_secs * 1000) as u32,
                None,
            );
        } else {
            let _ = KillTimer(st.hwnd, TIMER_AUTOHIDE);
        }
    }
    st.visible = true;
    // 悬停隐藏：光标已在窗口内时不立即触发，移出后再移入才隐藏
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    st.hover_armed = !point_in_image(st, pt);
    st.panel_hwnd = None;
    if st.cfg.hover_hide {
        unsafe {
            SetTimer(st.hwnd, TIMER_PANEL, 80, None);
        }
        check_panel_close(st);
    }
    if (st.cfg.click_hide || st.cfg.hover_hide) && st.mouse_hook.is_none() {
        st.mouse_hook =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0) }.ok();
    }
}

fn show_follow_cursor(st: &mut State) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let ix = pt.x - st.cfg.width / 2 + st.cfg.offset_x;
    let iy = pt.y + st.cfg.offset_y - st.cfg.height / 2;
    show_at(st, ix, iy);
}

/// 按设置里的弹出方式显示。
fn show_popup(st: &mut State) {
    match st.cfg.popup_mode {
        1 => {
            if let Some((x, y)) = st.last_pos {
                show_at(st, x, y);
            } else {
                show_follow_cursor(st);
            }
        }
        2 => {
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let work = work_area_at(pt);
            let ix = work.left + (work.right - work.left - st.cfg.width) / 2;
            let iy = work.top + (work.bottom - work.top - st.cfg.height) / 2;
            show_at(st, ix, iy);
        }
        _ => show_follow_cursor(st),
    }
}

/// 窗口是否属于 Quicker（进程名/类名/标题含 Quicker）。
fn is_quicker_window(st: &mut State, hwnd: HWND) -> bool {
    if hwnd == st.checked_hwnd {
        return st.checked_is_quicker;
    }
    let mut result = false;
    let mut name = String::new();
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(
                    proc,
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut len,
                )
                .is_ok()
                {
                    name = String::from_utf16_lossy(&buf[..len as usize]);
                }
                let _ = CloseHandle(proc);
            }
        }
        if name.to_ascii_lowercase().contains("quicker") {
            result = true;
        } else {
            let mut cls = [0u16; 256];
            let n = GetClassNameW(hwnd, &mut cls);
            let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
            let mut title = [0u16; 256];
            let n = GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
            if cls.to_ascii_lowercase().contains("quicker")
                || title.to_ascii_lowercase().contains("quicker")
            {
                result = true;
                name = format!("{cls}/{title}");
            }
        }
    }
    if result {
        log(&format!("检测到 Quicker 面板窗口: {name}"));
    }
    st.checked_hwnd = hwnd;
    st.checked_is_quicker = result;
    result
}

/// Quicker 面板关闭后鼠标落在背景图上 -> 自动隐藏（原版 enterEvent 效果）。
/// 显示期间每 80ms 检查一次（面板可能在鼠标不动时关闭），鼠标移动时也检查。
fn check_panel_close(st: &mut State) {
    if !st.visible || st.fading_out || !st.cfg.hover_hide {
        return;
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    if !point_in_image(st, pt) {
        st.hover_armed = true;
        return;
    }
    let under = unsafe { WindowFromPoint(pt) };
    if under.is_invalid() {
        return;
    }
    let root = unsafe { GetAncestor(under, GA_ROOT) };
    if root.is_invalid() || root == st.hwnd {
        return;
    }
    if is_quicker_window(st, root) {
        st.panel_hwnd = Some(root);
        return;
    }
    if let Some(panel) = st.panel_hwnd {
        if root != panel {
            log("Quicker 面板已关闭，自动隐藏背景图");
            st.panel_hwnd = None;
            hide(st);
        }
    }
}

fn actual_hide(st: &mut State) {
    unsafe {
        let _ = KillTimer(st.hwnd, TIMER_FADE);
        let _ = KillTimer(st.hwnd, TIMER_AUTOHIDE);
        let _ = KillTimer(st.hwnd, TIMER_PANEL);
        let _ = ShowWindow(st.hwnd, SW_HIDE);
        if let Some(hook) = st.mouse_hook.take() {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    st.visible = false;
    st.fading_out = false;
    st.alpha = 255;
    st.panel_hwnd = None;
}

fn hide(st: &mut State) {
    if !st.visible || st.fading_out {
        return;
    }
    if st.cfg.fade_ms > 0 && st.alpha > 0 {
        st.fading_out = true;
        unsafe {
            SetTimer(st.hwnd, TIMER_FADE, 16, None);
        }
    } else {
        actual_hide(st);
    }
}

fn on_fade_timer(st: &mut State) {
    let step = (255 * 16 / st.cfg.fade_ms.max(16)).max(1);
    if st.fading_out {
        if (st.alpha as i32) <= step {
            st.alpha = 0;
            update_layered(st);
            actual_hide(st);
        } else {
            st.alpha -= step as u8;
            update_layered(st);
        }
    } else if (st.alpha as i32) + step >= 255 {
        st.alpha = 255;
        update_layered(st);
        unsafe {
            let _ = KillTimer(st.hwnd, TIMER_FADE);
        }
    } else {
        st.alpha += step as u8;
        update_layered(st);
    }
}

// ---------- 开机自启 ----------

fn apply_autostart(enabled: bool) {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return;
        }
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\"", exe.display());
                let bytes: Vec<u8> = cmd
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .flat_map(|c| c.to_le_bytes())
                    .collect();
                let _ = RegSetValueExW(hkey, w!("BackgroundImage"), 0, REG_SZ, Some(&bytes));
            }
        } else {
            let _ = RegDeleteValueW(hkey, w!("BackgroundImage"));
        }
        let _ = RegCloseKey(hkey);
    }
}

// ---------- 托盘 ----------

fn tray_data(st: &State) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: st.hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAYICON,
        hIcon: st.icon,
        ..Default::default()
    };
    let tip = format!(
        "BackgroundImage（{} 显示背景图）",
        hotkey_display(st.cfg.hotkey_mods, st.cfg.hotkey_vk)
    );
    copy_wide(&mut nid.szTip, &tip);
    nid
}

fn tray_add(st: &State) -> bool {
    unsafe { Shell_NotifyIconW(NIM_ADD, &tray_data(st)).as_bool() }
}

fn tray_remove(st: &State) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(st));
    }
}

fn balloon(st: &State, title: &str, text: &str) {
    let mut nid = tray_data(st);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut nid.szInfoTitle, title);
    copy_wide(&mut nid.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("设置"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_RESTART, w!("重启"));
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("退出"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_SETTINGS => open_settings(),
            ID_RESTART => restart(),
            ID_QUIT => quit(),
            _ => {}
        }
    }
}

fn restart() {
    with_state(|st| {
        tray_remove(st);
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
    });
    quit();
}

fn quit() {
    if let Some(hwnd) = with_state(|st| st.hwnd) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

// ---------- 全局钩子 ----------

fn settings_open() -> bool {
    SETTINGS.with(|s| s.try_borrow().map(|v| v.is_some()).unwrap_or(false))
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && !settings_open() {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode;
        let mut suppress = false;
        with_state(|st| {
            let key_match = vk == st.cfg.hotkey_vk
                || (st.cfg.hotkey_vk == 0xBD && vk == 0x6D)
                || (st.cfg.hotkey_vk == 0x6D && vk == 0xBD);
            if !key_match {
                return;
            }
            match wparam.0 as u32 {
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    if current_mods() == st.cfg.hotkey_mods {
                        if !st.hotkey_down {
                            st.hotkey_down = true;
                            st.suppressed_down = st.cfg.intercept;
                            show_popup(st);
                        }
                        suppress = st.cfg.intercept;
                    }
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    st.hotkey_down = false;
                    if st.suppressed_down {
                        st.suppressed_down = false;
                        suppress = true;
                    }
                }
                _ => {}
            }
        });
        if suppress {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        match wparam.0 as u32 {
            WM_LBUTTONDOWN => {
                with_state(|st| {
                    if st.visible && st.cfg.click_hide {
                        st.last_click_hide = Some(Instant::now());
                        hide(st);
                    }
                });
            }
            WM_MOUSEMOVE => {
                let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let pt = ms.pt;
                with_state(|st| {
                    if st.visible && st.cfg.hover_hide && !st.fading_out {
                        if point_in_image(st, pt) {
                            if st.hover_armed {
                                hide(st);
                            }
                        } else {
                            st.hover_armed = true;
                        }
                    }
                    check_panel_close(st);
                });
            }
            _ => {}
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

// ---------- 主窗口过程 ----------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            match lparam.0 as u32 {
                WM_LBUTTONUP => {
                    let action = with_state(|st| st.cfg.tray_click).unwrap_or(0);
                    match action {
                        2 => {
                            open_settings();
                        }
                        1 => {
                            with_state(|st| {
                            if st.visible {
                                hide(st);
                            } else {
                                show_follow_cursor(st);
                            }
                            });
                        }
                        _ => {
                            with_state(|st| {
                            if st.visible {
                                hide(st);
                            } else if st
                                .last_click_hide
                                .map(|t| t.elapsed().as_millis() < 400)
                                .unwrap_or(false)
                            {
                                st.last_click_hide = None;
                            } else if let Some((x, y)) = st.last_pos {
                                show_at(st, x, y);
                            } else {
                                show_popup(st);
                            }
                            });
                        }
                    };
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_FADE => with_state(|st| on_fade_timer(st)),
                TIMER_AUTOHIDE => with_state(|st| hide(st)),
                TIMER_PANEL => with_state(|st| check_panel_close(st)),
                _ => None,
            };
            LRESULT(0)
        }
        WM_CLOSE => {
            with_state(|st| {
                hide(st);
                balloon(st, "托盘", "程序在托盘中运行");
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            with_state(|st| tray_remove(st));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ if msg == TASKBAR_CREATED.load(Ordering::Relaxed) && msg != 0 => {
            with_state(|st| {
                tray_add(st);
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------- 设置窗口 ----------

const IDC_IMAGE: i32 = 2001;
const IDC_BROWSE: i32 = 2002;
const IDC_WIDTH: i32 = 2003;
const IDC_HEIGHT: i32 = 2004;
const IDC_RADIUS: i32 = 2005;
const IDC_OPACITY: i32 = 2006;
const IDC_FIT: i32 = 2007;
const IDC_HOTKEY: i32 = 2008;
const IDC_RECORD: i32 = 2009;
const IDC_INTERCEPT: i32 = 2010;
const IDC_OFFSET_X: i32 = 2011;
const IDC_OFFSET_Y: i32 = 2012;
const IDC_POPUP: i32 = 2013;
const IDC_TRAYCLICK: i32 = 2014;
const IDC_AUTOHIDE: i32 = 2015;
const IDC_FADE: i32 = 2016;
const IDC_BORDER_W: i32 = 2017;
const IDC_BORDER_COLOR: i32 = 2018;
const IDC_SHADOW: i32 = 2019;
const IDC_CLICKHIDE: i32 = 2020;
const IDC_AUTOSTART: i32 = 2021;
const IDC_DEFAULTS: i32 = 2022;
const IDC_SAVE: i32 = 2023;
const IDC_CANCEL: i32 = 2024;
const IDC_SHADOW_PX: i32 = 2025;
const IDC_HOVERHIDE: i32 = 2026;

struct SettingsUi {
    hwnd: HWND,
    hotkey_mods: u32,
    hotkey_vk: u32,
    border_color: u32,
    recording: bool,
}

thread_local! {
    static SETTINGS: RefCell<Option<SettingsUi>> = const { RefCell::new(None) };
}

fn set_text(hwnd: HWND, text: &str) {
    let v = wide_vec(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(v.as_ptr()));
    }
}

fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn dlg_item(parent: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(parent, id).unwrap_or_default() }
}

fn set_check(parent: HWND, id: i32, on: bool) {
    unsafe {
        SendMessageW(
            dlg_item(parent, id),
            BM_SETCHECK,
            WPARAM(if on { BST_CHECKED.0 as usize } else { 0 }),
            LPARAM(0),
        );
    }
}

fn get_check(parent: HWND, id: i32) -> bool {
    unsafe {
        SendMessageW(dlg_item(parent, id), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED.0 as isize
    }
}

fn set_combo(parent: HWND, id: i32, sel: i32) {
    unsafe {
        SendMessageW(
            dlg_item(parent, id),
            CB_SETCURSEL,
            WPARAM(sel as usize),
            LPARAM(0),
        );
    }
}

fn get_combo(parent: HWND, id: i32) -> i32 {
    unsafe { SendMessageW(dlg_item(parent, id), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as i32 }
}

fn fill_controls(hwnd: HWND, cfg: &Config) {
    set_text(dlg_item(hwnd, IDC_IMAGE), &cfg.image_path);
    set_text(dlg_item(hwnd, IDC_WIDTH), &cfg.width.to_string());
    set_text(dlg_item(hwnd, IDC_HEIGHT), &cfg.height.to_string());
    set_text(dlg_item(hwnd, IDC_RADIUS), &cfg.radius.to_string());
    set_text(dlg_item(hwnd, IDC_OPACITY), &cfg.opacity.to_string());
    set_combo(hwnd, IDC_FIT, cfg.fit);
    set_text(
        dlg_item(hwnd, IDC_HOTKEY),
        &hotkey_display(cfg.hotkey_mods, cfg.hotkey_vk),
    );
    set_check(hwnd, IDC_INTERCEPT, cfg.intercept);
    set_text(dlg_item(hwnd, IDC_OFFSET_X), &cfg.offset_x.to_string());
    set_text(dlg_item(hwnd, IDC_OFFSET_Y), &cfg.offset_y.to_string());
    set_combo(hwnd, IDC_POPUP, cfg.popup_mode);
    set_combo(hwnd, IDC_TRAYCLICK, cfg.tray_click);
    set_text(dlg_item(hwnd, IDC_AUTOHIDE), &cfg.auto_hide_secs.to_string());
    set_text(dlg_item(hwnd, IDC_FADE), &cfg.fade_ms.to_string());
    set_text(dlg_item(hwnd, IDC_BORDER_W), &cfg.border_width.to_string());
    set_text(
        dlg_item(hwnd, IDC_BORDER_COLOR),
        &format!("#{:06X}", cfg.border_color),
    );
    set_check(hwnd, IDC_SHADOW, cfg.shadow);
    set_text(dlg_item(hwnd, IDC_SHADOW_PX), &cfg.shadow_px.to_string());
    set_check(hwnd, IDC_HOVERHIDE, cfg.hover_hide);
    set_check(hwnd, IDC_CLICKHIDE, cfg.click_hide);
    set_check(hwnd, IDC_AUTOSTART, cfg.autostart);
    SETTINGS.with(|s| {
        if let Some(ui) = s.borrow_mut().as_mut() {
            ui.hotkey_mods = cfg.hotkey_mods;
            ui.hotkey_vk = cfg.hotkey_vk;
            ui.border_color = cfg.border_color;
            ui.recording = false;
        }
    });
}

fn read_controls(hwnd: HWND, base: &Config) -> Config {
    let mut cfg = base.clone();
    let num = |id: i32, d: i32| get_text(dlg_item(hwnd, id)).trim().parse().unwrap_or(d);
    cfg.image_path = get_text(dlg_item(hwnd, IDC_IMAGE)).trim().to_string();
    cfg.width = num(IDC_WIDTH, cfg.width);
    cfg.height = num(IDC_HEIGHT, cfg.height);
    cfg.radius = num(IDC_RADIUS, cfg.radius);
    cfg.opacity = num(IDC_OPACITY, cfg.opacity);
    cfg.fit = get_combo(hwnd, IDC_FIT);
    cfg.intercept = get_check(hwnd, IDC_INTERCEPT);
    cfg.offset_x = num(IDC_OFFSET_X, cfg.offset_x);
    cfg.offset_y = num(IDC_OFFSET_Y, cfg.offset_y);
    cfg.popup_mode = get_combo(hwnd, IDC_POPUP);
    cfg.tray_click = get_combo(hwnd, IDC_TRAYCLICK);
    cfg.auto_hide_secs = num(IDC_AUTOHIDE, cfg.auto_hide_secs);
    cfg.fade_ms = num(IDC_FADE, cfg.fade_ms);
    cfg.border_width = num(IDC_BORDER_W, cfg.border_width);
    cfg.shadow = get_check(hwnd, IDC_SHADOW);
    cfg.shadow_px = num(IDC_SHADOW_PX, cfg.shadow_px);
    cfg.hover_hide = get_check(hwnd, IDC_HOVERHIDE);
    cfg.click_hide = get_check(hwnd, IDC_CLICKHIDE);
    cfg.autostart = get_check(hwnd, IDC_AUTOSTART);
    SETTINGS.with(|s| {
        if let Some(ui) = s.borrow().as_ref() {
            cfg.hotkey_mods = ui.hotkey_mods;
            cfg.hotkey_vk = ui.hotkey_vk;
            cfg.border_color = ui.border_color;
        }
    });
    cfg.clamp();
    cfg
}

fn save_settings(hwnd: HWND) {
    let base = with_state(|st| st.cfg.clone()).unwrap_or_default();
    let cfg = read_controls(hwnd, &base);
    if !save_config(&cfg) {
        unsafe {
            MessageBoxW(
                hwnd,
                w!("保存失败：exe 所在目录不可写，无法写入 config.ini"),
                w!("BackgroundImage 设置"),
                MB_OK | MB_ICONERROR,
            );
        }
        return;
    }
    apply_autostart(cfg.autostart);
    with_state(|st| {
        let size_changed = st.cfg.width != cfg.width
            || st.cfg.height != cfg.height
            || st.cfg.shadow != cfg.shadow
            || st.cfg.shadow_px != cfg.shadow_px;
        st.cfg = cfg;
        st.warned_missing = false;
        if size_changed {
            create_canvas(st);
        } else {
            st.loaded_sig.clear();
        }
        if !st.cfg.click_hide && !st.cfg.hover_hide {
            if let Some(hook) = st.mouse_hook.take() {
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
        }
        ensure_image(st); // 保存后立即渲染好，下次弹出无加载延迟
        if st.visible {
            if let Some((x, y)) = st.last_pos {
                st.alpha = 255;
                st.fading_out = false;
                show_at(st, x, y);
            }
        }
    });
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

fn browse_image(hwnd: HWND) {
    let filter = wide_vec("图片文件\0*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.webp\0所有文件\0*.*\0");
    let mut file_buf = [0u16; 1024];
    let title = wide_vec("选择背景图");
    let init_dir = exe_dir().map(|d| wide_vec(&d.to_string_lossy()));
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if let Some(d) = &init_dir {
        ofn.lpstrInitialDir = PCWSTR(d.as_ptr());
    }
    unsafe {
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let path = String::from_utf16_lossy(
                &file_buf[..file_buf.iter().position(|&c| c == 0).unwrap_or(0)],
            );
            // exe 目录下的图片存相对路径，方便整个文件夹搬移
            let shown = exe_dir()
                .and_then(|d| {
                    PathBuf::from(&path)
                        .strip_prefix(&d)
                        .ok()
                        .map(|r| r.to_string_lossy().to_string())
                })
                .unwrap_or(path);
            set_text(dlg_item(hwnd, IDC_IMAGE), &shown);
        }
    }
}

fn pick_border_color(hwnd: HWND) {
    let cur = SETTINGS.with(|s| {
        s.borrow()
            .as_ref()
            .map(|ui| ui.border_color)
            .unwrap_or(0xFFFFFF)
    });
    let mut custom = [COLORREF(0x00FFFFFF); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        // COLORREF 是 0x00BBGGRR
        rgbResult: COLORREF(
            ((cur & 0xFF) << 16) | (cur & 0xFF00) | ((cur >> 16) & 0xFF),
        ),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    unsafe {
        if ChooseColorW(&mut cc).as_bool() {
            let c = cc.rgbResult.0;
            let rgb = ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF);
            SETTINGS.with(|s| {
                if let Some(ui) = s.borrow_mut().as_mut() {
                    ui.border_color = rgb;
                }
            });
            set_text(dlg_item(hwnd, IDC_BORDER_COLOR), &format!("#{rgb:06X}"));
        }
    }
}

fn open_settings() {
    // 已打开则置前
    let existing = SETTINGS.with(|s| s.borrow().as_ref().map(|ui| ui.hwnd));
    if let Some(hwnd) = existing {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    let cfg = with_state(|st| st.cfg.clone()).unwrap_or_default();
    unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let hinstance = HINSTANCE(hmodule.0);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let work = work_area_at(pt);
        // 先按 96 DPI 创建，再按窗口实际 DPI 缩放控件布局
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BackgroundImageSettings"),
            w!("BackgroundImage 设置"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            work.left + (work.right - work.left - 520) / 2,
            work.top + (work.bottom - work.top - 500) / 2,
            520,
            500,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap_or_else(|_| fatal("CreateWindowExW settings"));
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let s = |v: i32| v * dpi / 96;
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            work.left + (work.right - work.left - s(520)) / 2,
            work.top + (work.bottom - work.top - s(500)) / 2,
            s(520),
            s(500),
            SWP_NOZORDER,
        );
        let font = CreateFontW(
            -s(13),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0, // OUT_DEFAULT_PRECIS
            0, // CLIP_DEFAULT_PRECIS
            5, // CLEARTYPE_QUALITY
            0, // DEFAULT_PITCH | FF_DONTCARE
            w!("Microsoft YaHei UI"),
        );
        let ctrl = |class: PCWSTR,
                    text: &str,
                    style: WINDOW_STYLE,
                    x: i32,
                    y: i32,
                    wdt: i32,
                    hgt: i32,
                    id: i32|
         -> HWND {
            let t = wide_vec(text);
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                s(x),
                s(y),
                s(wdt),
                s(hgt),
                hwnd,
                HMENU(id as isize as *mut c_void),
                hinstance,
                None,
            )
            .unwrap_or_default();
            SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            h
        };
        let label = |text: &str, x: i32, y: i32, wdt: i32| {
            ctrl(w!("STATIC"), text, WINDOW_STYLE(0), x, y + 3, wdt, 20, -1);
        };
        let edit = |x: i32, y: i32, wdt: i32, id: i32| {
            ctrl(
                w!("EDIT"),
                "",
                WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                x,
                y,
                wdt,
                24,
                id,
            )
        };
        let combo = |x: i32, y: i32, wdt: i32, id: i32, items: &[&str]| {
            let h = ctrl(
                w!("COMBOBOX"),
                "",
                WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_VSCROLL,
                x,
                y,
                wdt,
                160,
                id,
            );
            for it in items {
                let t = wide_vec(it);
                SendMessageW(
                    h,
                    CB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(t.as_ptr() as isize),
                );
            }
        };
        let check = |text: &str, x: i32, y: i32, wdt: i32, id: i32| {
            ctrl(
                w!("BUTTON"),
                text,
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                x,
                y,
                wdt,
                24,
                id,
            );
        };
        let button = |text: &str, x: i32, y: i32, wdt: i32, id: i32| {
            ctrl(w!("BUTTON"), text, WINDOW_STYLE(0), x, y, wdt, 28, id);
        };

        label("背景图", 16, 16, 70);
        edit(90, 16, 330, IDC_IMAGE);
        button("浏览…", 428, 14, 72, IDC_BROWSE);

        label("宽", 16, 54, 30);
        edit(48, 54, 64, IDC_WIDTH);
        label("高", 124, 54, 30);
        edit(156, 54, 64, IDC_HEIGHT);
        label("圆角", 232, 54, 40);
        edit(276, 54, 56, IDC_RADIUS);
        label("不透明度", 344, 54, 64);
        edit(412, 54, 48, IDC_OPACITY);
        label("%", 464, 54, 20);

        label("填充方式", 16, 92, 70);
        combo(90, 92, 140, IDC_FIT, &["拉伸", "裁剪填满", "完整显示"]);
        label("弹出方式", 246, 92, 70);
        combo(
            320,
            92,
            180,
            IDC_POPUP,
            &["跟随鼠标", "上次位置", "屏幕居中"],
        );

        label("热键", 16, 130, 70);
        let hk = edit(90, 130, 140, IDC_HOTKEY);
        SendMessageW(hk, EM_SETREADONLY, WPARAM(1), LPARAM(0));
        button("录制", 238, 128, 64, IDC_RECORD);
        check("拦截热键（不传给当前程序）", 316, 130, 190, IDC_INTERCEPT);

        label("偏移 X", 16, 168, 56);
        edit(76, 168, 64, IDC_OFFSET_X);
        label("偏移 Y", 152, 168, 56);
        edit(212, 168, 64, IDC_OFFSET_Y);
        label("托盘左键", 292, 168, 70);
        combo(
            366,
            168,
            134,
            IDC_TRAYCLICK,
            &["切换显示", "鼠标位置显示", "打开设置"],
        );

        label("自动隐藏", 16, 206, 70);
        edit(90, 206, 64, IDC_AUTOHIDE);
        label("秒（0=不）", 160, 206, 80);
        label("淡入淡出", 252, 206, 70);
        edit(326, 206, 64, IDC_FADE);
        label("毫秒", 396, 206, 40);

        label("边框宽", 16, 244, 56);
        edit(76, 244, 56, IDC_BORDER_W);
        label("边框颜色", 144, 244, 70);
        button("#FFFFFF", 218, 242, 90, IDC_BORDER_COLOR);
        check("阴影", 324, 244, 56, IDC_SHADOW);
        label("强弱", 384, 244, 36);
        edit(422, 244, 40, IDC_SHADOW_PX);
        label("px", 466, 244, 24);

        check("左键点击隐藏", 16, 286, 130, IDC_CLICKHIDE);
        check("开机自启", 160, 286, 110, IDC_AUTOSTART);
        check("移入/面板关闭后隐藏", 286, 286, 200, IDC_HOVERHIDE);

        label("配置保存在 exe 同目录 config.ini，保存后立即生效。", 16, 330, 420);

        button("恢复默认", 16, 410, 96, IDC_DEFAULTS);
        button("保存", 316, 410, 88, IDC_SAVE);
        button("取消", 412, 410, 88, IDC_CANCEL);

        SETTINGS.with(|st| {
            *st.borrow_mut() = Some(SettingsUi {
                hwnd,
                hotkey_mods: cfg.hotkey_mods,
                hotkey_vk: cfg.hotkey_vk,
                border_color: cfg.border_color,
                recording: false,
            });
        });
        fill_controls(hwnd, &cfg);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

unsafe extern "system" fn settings_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            match (wparam.0 & 0xFFFF) as i32 {
                IDC_BROWSE => browse_image(hwnd),
                IDC_BORDER_COLOR => pick_border_color(hwnd),
                IDC_RECORD => {
                    SETTINGS.with(|s| {
                        if let Some(ui) = s.borrow_mut().as_mut() {
                            ui.recording = true;
                        }
                    });
                    set_text(dlg_item(hwnd, IDC_HOTKEY), "请按下组合键…");
                    let _ = SetFocus(hwnd);
                }
                IDC_DEFAULTS => fill_controls(hwnd, &Config::default()),
                IDC_SAVE => save_settings(hwnd),
                IDC_CANCEL => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let recording = SETTINGS.with(|s| {
                s.borrow().as_ref().map(|ui| ui.recording).unwrap_or(false)
            });
            if !recording {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let vk = wparam.0 as u32;
            if vk == 0x1B {
                // Esc 取消录制
                let (mods, key) = SETTINGS.with(|s| {
                    s.borrow()
                        .as_ref()
                        .map(|ui| (ui.hotkey_mods, ui.hotkey_vk))
                        .unwrap_or((MOD_ALT, 0xBD))
                });
                SETTINGS.with(|s| {
                    if let Some(ui) = s.borrow_mut().as_mut() {
                        ui.recording = false;
                    }
                });
                set_text(dlg_item(hwnd, IDC_HOTKEY), &hotkey_display(mods, key));
                return LRESULT(0);
            }
            // 纯修饰键不算，继续等主键
            if matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
                return LRESULT(0);
            }
            let mods = current_mods();
            if mods == 0 && !(0x70..=0x87).contains(&vk) {
                set_text(dlg_item(hwnd, IDC_HOTKEY), "请带修饰键（Ctrl/Alt/Shift/Win）…");
                return LRESULT(0);
            }
            SETTINGS.with(|s| {
                if let Some(ui) = s.borrow_mut().as_mut() {
                    ui.hotkey_mods = mods;
                    ui.hotkey_vk = vk;
                    ui.recording = false;
                }
            });
            set_text(dlg_item(hwnd, IDC_HOTKEY), &hotkey_display(mods, vk));
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            SETTINGS.with(|s| *s.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------- 入口 ----------

fn acquire_single_instance() -> Option<HANDLE> {
    for i in 0..15 {
        unsafe {
            if let Ok(h) = CreateMutexW(None, false, w!("Local\\BackgroundImageRustMutex")) {
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    return Some(h);
                }
                let _ = CloseHandle(h);
            }
        }
        if i < 14 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    None
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    log("启动");
    let Some(_mutex) = acquire_single_instance() else {
        log("已有实例在运行，本进程退出");
        return;
    };
    let arg_image = std::env::args_os().nth(1).map(PathBuf::from);
    let cfg = load_config();
    if cfg.autostart {
        apply_autostart(true); // 同步自启路径（exe 移动后自动修正）
    }

    unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_else(|_| fatal("GetModuleHandleW"));
        let hinstance = HINSTANCE(hmodule.0);
        let icon = LoadIconW(hinstance, PCWSTR(1usize as *const u16))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_else(|_| fatal("LoadIconW")));
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_else(|_| fatal("LoadCursorW"));

        let class_name = w!("BackgroundImageRustWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hIcon: icon,
            hCursor: cursor,
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            fatal("RegisterClassW");
        }
        let settings_class = WNDCLASSW {
            lpfnWndProc: Some(settings_proc),
            hInstance: hinstance,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut c_void),
            lpszClassName: w!("BackgroundImageSettings"),
            ..Default::default()
        };
        if RegisterClassW(&settings_class) == 0 {
            fatal("RegisterClassW settings");
        }

        let pad = cfg.pad();
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("image window"),
            WS_POPUP,
            0,
            0,
            cfg.width + pad * 2,
            cfg.height + pad * 2,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap_or_else(|_| fatal("CreateWindowExW"));

        let mem_dc = CreateCompatibleDC(None);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                icon,
                cfg,
                visible: false,
                last_pos: None,
                cur_pos: (0, 0),
                mem_dc,
                dib: HBITMAP::default(),
                bits: std::ptr::null_mut(),
                canvas_w: 0,
                canvas_h: 0,
                loaded_sig: String::new(),
                warned_missing: false,
                hotkey_down: false,
                suppressed_down: false,
                last_click_hide: None,
                arg_image,
                mouse_hook: None,
                alpha: 255,
                fading_out: false,
                hover_armed: false,
                panel_hwnd: None,
                checked_hwnd: HWND::default(),
                checked_is_quicker: false,
            });
        });

        with_state(|st| {
            create_canvas(st);
            // 启动时就把图片解码渲染好，首次弹出直接显示、无加载过程
            st.warned_missing = true; // 预加载阶段不弹气泡
            ensure_image(st);
            st.warned_missing = false;
            let mut ok = tray_add(st);
            for _ in 0..5 {
                if ok {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                ok = tray_add(st);
            }
            log(&format!("托盘图标添加: {ok}"));
            if !ok {
                fatal("Shell_NotifyIcon NIM_ADD");
            }
        });

        let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0)
            .unwrap_or_else(|_| fatal("SetWindowsHookExW keyboard"));
        log("键盘钩子安装完成，进入消息循环");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnhookWindowsHookEx(kb_hook);
        with_state(|st| {
            tray_remove(st);
            if let Some(hook) = st.mouse_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            let _ = DeleteObject(st.dib);
            let _ = DeleteDC(st.mem_dc);
        });
    }
}
