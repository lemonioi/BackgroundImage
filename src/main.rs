//! BackgroundImage —— Python 版（PyQt5 + pynput）的 Rust 原生重写。
//!
//! 行为与原版一致：
//! - 托盘常驻，启动时不显示窗口；
//! - 全局热键 Alt+- ：在鼠标位置弹出 458x874 圆角背景图
//!   （无边框、置顶、鼠标穿透、不抢焦点）；
//! - 显示状态下任意左键点击隐藏；
//! - 托盘左键切换显示/隐藏，右键菜单「重启 / 退出」。
//!
//! 背景图查找顺序：命令行参数 > exe 同目录 image\bg.jpg >
//! 当前目录 image\bg.jpg > exe 同目录 bg.jpg（png 同理）>
//! D:\A s\images\bg\bg.jpg。每次弹出前检查文件是否变化，
//! 换图后不用重启，下一次弹出即生效。

#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Instant, SystemTime};

use image::{imageops::FilterType, Rgba, RgbaImage};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW,
    MonitorFromPoint, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WIN_W: i32 = 458;
const WIN_H: i32 = 874;
const RADIUS: f32 = 10.0;
const WM_TRAYICON: u32 = WM_USER + 1;
const ID_RESTART: usize = 1001;
const ID_QUIT: usize = 1002;
const VK_OEM_MINUS_CODE: u32 = 0xBD; // 主键盘 '-'
const VK_SUBTRACT_CODE: u32 = 0x6D; // 小键盘 '-'
const LLKHF_ALTDOWN_FLAG: u32 = 0x20;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct State {
    hwnd: HWND,
    icon: HICON,
    visible: bool,
    last_pos: Option<(i32, i32)>,
    mem_dc: HDC,
    dib: HBITMAP,
    bits: *mut u8,
    loaded: Option<(PathBuf, Option<SystemTime>, u64)>,
    warned_missing: bool,
    minus_down: bool,
    last_click_hide: Option<Instant>,
    arg_image: Option<PathBuf>,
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

// ---------- 背景图 ----------

fn image_candidates(arg: &Option<PathBuf>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = arg {
        v.push(p.clone());
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let cwd = std::env::current_dir().ok();
    for base in [exe_dir.clone(), cwd] {
        if let Some(b) = base {
            v.push(b.join("image").join("bg.jpg"));
            v.push(b.join("image").join("bg.png"));
        }
    }
    if let Some(b) = exe_dir {
        v.push(b.join("bg.jpg"));
        v.push(b.join("bg.png"));
    }
    v.push(PathBuf::from(r"D:\A s\images\bg\bg.jpg"));
    v
}

fn find_image(arg: &Option<PathBuf>) -> Option<(PathBuf, Option<SystemTime>, u64)> {
    for p in image_candidates(arg) {
        if let Ok(md) = std::fs::metadata(&p) {
            if md.is_file() {
                return Some((p, md.modified().ok(), md.len()));
            }
        }
    }
    None
}

fn placeholder() -> RgbaImage {
    let mut img = RgbaImage::from_pixel(WIN_W as u32, WIN_H as u32, Rgba([34, 34, 34, 255]));
    if let Ok(lemon) = image::load_from_memory(include_bytes!("../assets/lemon.png")) {
        let lemon = lemon.resize_exact(220, 220, FilterType::Lanczos3).to_rgba8();
        let x = (WIN_W as u32 - 220) / 2;
        image::imageops::overlay(&mut img, &lemon, x as i64, 300);
    }
    img
}

/// 把 RGBA 图按圆角裁剪、预乘 alpha 后写进 DIB（BGRA）。
fn fill_bits(bits: *mut u8, img: &RgbaImage) {
    let (w, h) = (WIN_W as usize, WIN_H as usize);
    let (cx, cy) = (WIN_W as f32 / 2.0, WIN_H as f32 / 2.0);
    for y in 0..h {
        for x in 0..w {
            // 圆角矩形 SDF，边缘 1px 抗锯齿
            let px = (x as f32 + 0.5 - cx).abs() - (cx - RADIUS);
            let py = (y as f32 + 0.5 - cy).abs() - (cy - RADIUS);
            let ax = px.max(0.0);
            let ay = py.max(0.0);
            let d = (ax * ax + ay * ay).sqrt() + px.max(py).min(0.0) - RADIUS;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let p = img.get_pixel(x as u32, y as u32).0;
            let a = (p[3] as f32 / 255.0) * cover;
            let i = (y * w + x) * 4;
            unsafe {
                *bits.add(i) = (p[2] as f32 * a) as u8; // B
                *bits.add(i + 1) = (p[1] as f32 * a) as u8; // G
                *bits.add(i + 2) = (p[0] as f32 * a) as u8; // R
                *bits.add(i + 3) = (a * 255.0) as u8; // A
            }
        }
    }
}

/// 弹出前确认图片是最新的；文件变了就重新加载。
fn ensure_image(st: &mut State) {
    match find_image(&st.arg_image) {
        Some(found) => {
            st.warned_missing = false;
            if st.loaded.as_ref() == Some(&found) {
                return;
            }
            match image::open(&found.0) {
                Ok(img) => {
                    let img = img
                        .resize_exact(WIN_W as u32, WIN_H as u32, FilterType::Lanczos3)
                        .to_rgba8();
                    fill_bits(st.bits, &img);
                    st.loaded = Some(found);
                }
                Err(_) => {
                    // 文件损坏/格式不对时退回占位图，避免显示旧图误导
                    fill_bits(st.bits, &placeholder());
                    st.loaded = Some(found);
                    balloon(st, "背景图", "image\\bg.jpg 读取失败，请确认图片完好");
                }
            }
        }
        None => {
            if st.loaded.is_some() || !st.warned_missing {
                fill_bits(st.bits, &placeholder());
                st.loaded = None;
            }
            if !st.warned_missing {
                st.warned_missing = true;
                balloon(
                    st,
                    "未找到背景图",
                    "请把 bg.jpg 放到 exe 同目录的 image 文件夹里",
                );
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

fn show_at(st: &mut State, x: i32, y: i32) {
    ensure_image(st);
    st.last_pos = Some((x, y));
    let dst = POINT { x, y };
    let size = SIZE {
        cx: WIN_W,
        cy: WIN_H,
    };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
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
        let _ = SetWindowPos(
            st.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    st.visible = true;
}

/// Alt+- ：以鼠标为中心（y 偏移 +38，与原版一致），钳制在鼠标所在屏工作区内。
fn show_at_cursor(st: &mut State) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let work = work_area_at(pt);
    let x = (pt.x - WIN_W / 2).clamp(work.left, (work.right - WIN_W).max(work.left));
    let y = (pt.y + 38 - WIN_H / 2).clamp(work.top, (work.bottom - WIN_H).max(work.top));
    show_at(st, x, y);
}

fn hide(st: &mut State) {
    unsafe {
        let _ = ShowWindow(st.hwnd, SW_HIDE);
    }
    st.visible = false;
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
    copy_wide(&mut nid.szTip, "BackgroundImage（Alt+- 显示背景图）");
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

// ---------- 全局钩子（与 pynput 一样只监听、不拦截按键/点击） ----------

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kb.vkCode == VK_OEM_MINUS_CODE || kb.vkCode == VK_SUBTRACT_CODE {
            match wparam.0 as u32 {
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    let alt = kb.flags.0 & LLKHF_ALTDOWN_FLAG != 0
                        || GetAsyncKeyState(VK_MENU.0 as i32) < 0;
                    if alt {
                        with_state(|st| {
                            if !st.minus_down {
                                st.minus_down = true;
                                show_at_cursor(st);
                            }
                        });
                    }
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    with_state(|st| st.minus_down = false);
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wparam.0 as u32 == WM_LBUTTONDOWN {
        with_state(|st| {
            if st.visible {
                hide(st);
                st.last_click_hide = Some(Instant::now());
            }
        });
    }
    CallNextHookEx(None, code, wparam, lparam)
}

// ---------- 窗口过程 ----------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            match lparam.0 as u32 {
                WM_LBUTTONUP => with_state(|st| {
                    if st.visible {
                        hide(st);
                    } else if st
                        .last_click_hide
                        .map(|t| t.elapsed().as_millis() < 400)
                        .unwrap_or(false)
                    {
                        // 这次托盘点击的按下动作刚把窗口藏掉，别又弹回来
                        st.last_click_hide = None;
                    } else if let Some((x, y)) = st.last_pos {
                        show_at(st, x, y);
                    } else {
                        show_at_cursor(st);
                    }
                }),
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    show_tray_menu(hwnd);
                    None
                }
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
            // 资源管理器重启后重新挂托盘图标
            with_state(|st| { tray_add(st); });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------- 入口 ----------

fn acquire_single_instance() -> Option<HANDLE> {
    // 重启时新进程要等旧进程退出释放互斥量，最多等约 3 秒；
    // 手动重复启动则等完直接退出，不出现两个托盘图标。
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

    unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_else(|_| fatal("GetModuleHandleW"));
        let hinstance = HINSTANCE(hmodule.0);
        // 图标资源 ID 1（build.rs 把 lemon.ico 编进 exe），失败则用系统默认图标
        let icon = LoadIconW(hinstance, PCWSTR(1usize as *const u16))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_else(|_| fatal("LoadIconW")));

        let class_name = w!("BackgroundImageRustWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_else(|_| fatal("LoadCursorW")),
            lpszClassName: class_name,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 { fatal("RegisterClassW"); }

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("image window"),
            WS_POPUP,
            0,
            0,
            WIN_W,
            WIN_H,
            None,
            None,
            hinstance,
            None,
        )
        .unwrap_or_else(|_| fatal("CreateWindowExW"));

        // 分层窗口的像素缓冲：32 位 BGRA，top-down
        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: WIN_W,
                biHeight: -WIN_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .unwrap_or_else(|_| fatal("CreateDIBSection"));
        SelectObject(mem_dc, dib);

        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Relaxed,
        );

        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                icon,
                visible: false,
                last_pos: None,
                mem_dc,
                dib,
                bits: bits as *mut u8,
                loaded: None,
                warned_missing: false,
                minus_down: false,
                last_click_hide: None,
                arg_image,
            });
        });

        with_state(|st| {
            fill_bits(st.bits, &placeholder());
            // 托盘图标添加失败时重试几次（资源管理器刚启动时常见）
            let mut ok = tray_add(st);
            for _ in 0..5 {
                if ok { break; }
                std::thread::sleep(std::time::Duration::from_millis(500));
                ok = tray_add(st);
            }
            log(&format!("托盘图标添加: {ok}"));
            if !ok {
                fatal("Shell_NotifyIcon NIM_ADD");
            }
            // 启动气泡：确认程序已跑起来（图标可能被收进托盘溢出区）
            if find_image(&st.arg_image).is_none() {
                st.warned_missing = true;
                balloon(
                    st,
                    "未找到背景图",
                    "请把 bg.jpg 放到 exe 同目录的 image 文件夹里",
                );
            } else {
                balloon(st, "BackgroundImage", "已启动，按 Alt+- 显示背景图");
            }
        });

        // 低级钩子回调在本进程内，hMod 按文档传 NULL
        let kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0)
            .unwrap_or_else(|_| fatal("SetWindowsHookExW keyboard"));
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0)
            .unwrap_or_else(|_| fatal("SetWindowsHookExW mouse"));
        log("钩子安装完成，进入消息循环");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // 消息循环正常运转
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnhookWindowsHookEx(kb_hook);
        let _ = UnhookWindowsHookEx(mouse_hook);
        with_state(|st| {
            tray_remove(st);
            let _ = DeleteObject(st.dib);
            let _ = DeleteDC(st.mem_dc);
        });
    }
}
