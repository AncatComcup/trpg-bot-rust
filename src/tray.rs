//! TRPG 托盘宿主（Rust / 零依赖）
//!
//! 已合并进 trpg-bot.exe：无参数启动即为托盘宿主，内部再以参数拉起服务进程。
//!   - 托盘菜单：打开面板 / 打开数据目录 / 打开日志 / 开机启动 / 退出
//!   - 服务跑在同一进程的后台线程里（单进程）
//!
//! 由 main.rs 根据参数分派：无参数 / --tray / --autostart-* 走这里；其余走 HTTP 服务。

use std::ffi::{c_void, OsStr};
use std::path::{Path, PathBuf};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type Hmenu = *mut c_void;
type Hicon = *mut c_void;
type Hinstance = *mut c_void;
type Bool = i32;
type Lresult = isize;
type Wparam = usize;
type Lparam = isize;

const WM_APP: u32 = 0x8000;
const WM_TRAY: u32 = WM_APP + 1;
const WM_DESTROY: u32 = 0x0002;
const WM_NULL: u32 = 0;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;

const NIM_ADD: u32 = 0;
const NIM_DELETE: u32 = 2;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;

const MF_STRING: u32 = 0;
const MF_SEPARATOR: u32 = 0x800;
const MF_CHECKED: u32 = 8;
const TPM_RIGHTBUTTON: u32 = 0x2;
const TPM_RETURNCMD: u32 = 0x100;

const KEY_READ: u32 = 0x20019;
const REG_SZ: u32 = 1;
const HKEY_CURRENT_USER: isize = 0x80000001;


const ERROR_ALREADY_EXISTS: u32 = 183;
const SW_SHOWNORMAL: i32 = 1;
const IDI_APPLICATION: usize = 32512;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    w_param: Wparam,
    l_param: Lparam,
    time: u32,
    pt: Point,
    l_private: u32,
}

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Hinstance,
    h_icon: Hicon,
    h_cursor: Handle,
    hbr_background: Handle,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: Hwnd,
    uid: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: Hicon,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: Guid,
    h_balloon_icon: Hicon,
}

// 只在主线程里使用，配合互斥锁保存，跨线程是安全的
unsafe impl Send for NotifyIconDataW {}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hmenu,
        instance: Hinstance,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
    fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> Bool;
    fn DispatchMessageW(msg: *const Msg) -> Lresult;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Bool;
    fn DestroyWindow(hwnd: Hwnd) -> Bool;
    fn CreatePopupMenu() -> Hmenu;
    fn AppendMenuW(menu: Hmenu, flags: u32, item: usize, text: *const u16) -> Bool;
    fn TrackPopupMenu(
        menu: Hmenu,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        hwnd: Hwnd,
        rect: *const c_void,
    ) -> Bool;
    fn DestroyMenu(menu: Hmenu) -> Bool;
    fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
    fn GetCursorPos(point: *mut Point) -> Bool;
    fn LoadIconW(instance: Hinstance, icon: *const u16) -> Hicon;
    fn MessageBoxW(hwnd: Hwnd, text: *const u16, caption: *const u16, flags: u32) -> i32;
    fn CreateIconFromResourceEx(presbits: *const u8, size: u32, ficon: i32, ver: u32, cx: i32, cy: i32, flags: u32) -> Hicon;
    fn GetSystemMetrics(index: i32) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> Bool;
    fn ShellExecuteW(
        hwnd: Hwnd,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
    ) -> Handle;
    fn ExtractIconExW(
        file: *const u16,
        index: i32,
        large: *mut Hicon,
        small: *mut Hicon,
        count: u32,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Hinstance;
    fn GetLastError() -> u32;
    fn CreateMutexW(attributes: *const c_void, owner: Bool, name: *const u16) -> Handle;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(key: isize, sub: *const u16, options: u32, access: u32, result: *mut Handle) -> i32;
    fn RegQueryValueExW(
        key: Handle,
        value: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        size: *mut u32,
    ) -> i32;
    fn RegSetValueExW(key: Handle, value: *const u16, reserved: u32, kind: u32, data: *const u8, size: u32) -> i32;
    fn RegDeleteValueW(key: Handle, value: *const u16) -> i32;
    fn RegCloseKey(key: Handle) -> i32;
}

static APP_DIR: OnceLock<String> = OnceLock::new();
static PORT: OnceLock<u16> = OnceLock::new();
static TRAY: Mutex<Option<NotifyIconDataW>> = Mutex::new(None);
static WINDOW: Mutex<isize> = Mutex::new(0);

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
}

fn app_dir() -> &'static str {
    APP_DIR.get().map(|s| s.as_str()).unwrap_or(".")
}

fn port() -> u16 {
    *PORT.get().unwrap_or(&8788)
}

fn panel_url() -> String {
    format!("http://127.0.0.1:{}/", port())
}

fn log_file() -> String {
    format!("{}\\data\\server.log", app_dir())
}

fn trpg_exe() -> String {
    let rust = format!("{}\\trpg-bot.exe", app_dir());
    if Path::new(&rust).is_file() {
        rust
    } else {
        format!("{}\\trpg.exe", app_dir())
    }
}

fn resource_dir() -> Option<PathBuf> {
    for candidate in [
        format!("{}\\resources", app_dir()),
        format!("{}\\trpg\\resources", app_dir()),
    ] {
        if Path::new(&candidate).is_dir() {
            return Some(PathBuf::from(candidate));
        }
    }
    None
}

fn copy_dir(src: &Path, dst: &Path) {
    if !src.is_dir() {
        return;
    }
    let _ = std::fs::create_dir_all(dst);
    let Ok(entries) = std::fs::read_dir(src) else { return; };
    for entry in entries.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else if from.is_file() {
            let _ = std::fs::copy(&from, &to);
        }
    }
}

/// 首次启动把打包资源播种到 <exe>/data（便携模式）
fn seed_data() {
    let Some(resources) = resource_dir() else { return; };
    let data = PathBuf::from(format!("{}\\data", app_dir()));
    let _ = std::fs::create_dir_all(&data);

    let rulebook = data.join("rulebooks").join("coc7e").join("rulebook.db");
    if !rulebook.is_file() {
        copy_dir(&resources.join("rulebooks"), &data.join("rulebooks"));
        append_log("[tray] seeded rulebooks");
    }

    if !data.join("scenarios.db").is_file() {
        let source = resources.join("scenarios");
        if source.join("scenarios.db").is_file() {
            let _ = std::fs::copy(source.join("scenarios.db"), data.join("scenarios.db"));
        }
        copy_dir(&source, &data.join("scenarios"));
        append_log("[tray] seeded scenarios");
    }
}

fn append_log(line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_file()) {
        let _ = writeln!(file, "{} {}", timestamp(), line);
    }
}

fn timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // 只需可读的时间戳，不做时区换算
    format!("[{}]", secs)
}

fn port_open() -> bool {
    let address = format!("127.0.0.1:{}", port());
    let Ok(mut addrs) = address.to_socket_addrs() else { return false; };
    let Some(addr) = addrs.next() else { return false; };
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

fn start_server() {
    if port_open() {
        append_log("[tray] server already running");
        return;
    }
    let _ = std::fs::create_dir_all(format!("{}\\data", app_dir()));
    seed_data();
    append_log(&format!("[tray] starting in-process server on {}", port()));
    crate::spawn_server_thread(port());
    let mut ready = false;
    for _ in 0..80 {
        if port_open() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if ready {
        append_log(&format!("[tray] server ready on port {}", port()));
    } else {
        append_log("[tray] server failed to start");
        unsafe {
            MessageBoxW(
                null_mut(),
                wide("服务启动失败，请查看 data\\server.log").as_ptr(),
                wide("TRPG").as_ptr(),
                0x10,
            );
        }
    }
}

fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

fn open_explorer(path: &str) {
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("open").as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

fn autostart_key() -> Vec<u16> {
    wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run")
}

fn autostart_name() -> Vec<u16> {
    wide("TrpgTray")
}

fn is_autostart() -> bool {
    unsafe {
        let mut key: Handle = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, autostart_key().as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return false;
        }
        let mut buffer = [0u16; 512];
        let mut size = (buffer.len() * 2) as u32;
        let mut kind: u32 = 0;
        let result = RegQueryValueExW(
            key,
            autostart_name().as_ptr(),
            null_mut(),
            &mut kind,
            buffer.as_mut_ptr() as *mut u8,
            &mut size,
        );
        RegCloseKey(key);
        result == 0 && size > 2
    }
}

fn set_autostart(enable: bool) {
    unsafe {
        let mut key: Handle = null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            autostart_key().as_ptr(),
            0,
            KEY_READ | 0x2, // KEY_SET_VALUE
            &mut key,
        ) != 0
        {
            return;
        }
        if enable {
            if let Ok(exe) = std::env::current_exe() {
                let value = wide(&format!("\"{}\"", exe.display()));
                let bytes = value.len() * 2;
                RegSetValueExW(
                    key,
                    autostart_name().as_ptr(),
                    0,
                    REG_SZ,
                    value.as_ptr() as *const u8,
                    bytes as u32,
                );
            }
        } else {
            RegDeleteValueW(key, autostart_name().as_ptr());
        }
        RegCloseKey(key);
    }
}

fn show_menu(hwnd: Hwnd) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, 1, wide("打开面板").as_ptr());
        AppendMenuW(menu, MF_STRING, 2, wide("打开数据目录").as_ptr());
        AppendMenuW(menu, MF_STRING, 3, wide("打开日志").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let flags = if is_autostart() { MF_STRING | MF_CHECKED } else { MF_STRING };
        AppendMenuW(menu, flags, 4, wide("开机启动").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 5, wide("退出").as_ptr());

        let mut point = Point { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);

        match command {
            1 => open_url(&panel_url()),
            2 => open_explorer(app_dir()),
            3 => open_explorer(&log_file()),
            4 => set_autostart(!is_autostart()),
            5 => {
                if let Some(data) = TRAY.lock().unwrap().take() {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                }
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult {
    match msg {
        WM_TRAY => {
            let event = (lparam as u32) & 0xffff;
            match event {
                WM_LBUTTONDBLCLK => open_url(&panel_url()),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn embedded_icon() -> Hicon {
    const ICO: &[u8] = include_bytes!("../resources/trpg.ico");
    if ICO.len() < 22 {
        return null_mut();
    }
    let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
    let target = unsafe { GetSystemMetrics(49) };
    let target = if target > 0 { target } else { 32 };
    let mut best = usize::MAX;
    let mut chosen: Option<(u32, u32)> = None;
    for index in 0..count {
        let entry = 6 + index * 16;
        if entry + 16 > ICO.len() {
            break;
        }
        let width = if ICO[entry] == 0 { 256 } else { ICO[entry] as i32 };
        let size = u32::from_le_bytes([ICO[entry + 8], ICO[entry + 9], ICO[entry + 10], ICO[entry + 11]]);
        let offset = u32::from_le_bytes([ICO[entry + 12], ICO[entry + 13], ICO[entry + 14], ICO[entry + 15]]);
        let end = offset as usize + size as usize;
        if end > ICO.len() {
            continue;
        }
        let rank = (width - target).unsigned_abs() as usize;
        if rank < best {
            best = rank;
            chosen = Some((size, offset));
        }
    }
    let Some((size, offset)) = chosen else { return null_mut(); };
    unsafe {
        CreateIconFromResourceEx(
            ICO[offset as usize..].as_ptr(),
            size,
            1,
            0x0003_0000,
            0,
            0,
            0,
        )
    }
}

fn add_tray(hwnd: Hwnd) {
    unsafe {
        let mut icon = embedded_icon();
        if icon.is_null() {
            let icon_path = wide(&trpg_exe());
            let mut large: Hicon = null_mut();
            let mut small: Hicon = null_mut();
            let count = ExtractIconExW(icon_path.as_ptr(), 0, &mut large, &mut small, 1);
            icon = if count > 0 && !large.is_null() {
                large
            } else {
                LoadIconW(null_mut(), IDI_APPLICATION as *const u16)
            };
        }
        if icon.is_null() {
            icon = LoadIconW(null_mut(), IDI_APPLICATION as *const u16);
        }

        let mut data = NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            hwnd,
            uid: 1,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAY,
            h_icon: icon,
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_timeout_or_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: Guid { data1: 0, data2: 0, data3: 0, data4: [0; 8] },
            h_balloon_icon: null_mut(),
        };
        for (index, unit) in wide("TRPG 跑团面板").iter().take(127).enumerate() {
            data.sz_tip[index] = *unit;
        }
        Shell_NotifyIconW(NIM_ADD, &data);
        *TRAY.lock().unwrap() = Some(data);
    }
}

fn already_running() -> bool {
    unsafe {
        let name = wide("Global\\TrpgTrayRust");
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return true;
        }
        // 故意不关闭：进程存活期间保持单实例
        false
    }
}

pub fn run(args: Vec<String>) {

    // 供脚本/安装器使用：直接改开机启动项后退出，不启动托盘
    if args.iter().any(|arg| arg == "--autostart-on") {
        let _ = APP_DIR.set(
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(|parent| parent.to_string_lossy().to_string()))
                .unwrap_or_else(|| ".".to_string()),
        );
        set_autostart(true);
        return;
    }
    if args.iter().any(|arg| arg == "--autostart-off") {
        let _ = APP_DIR.set(
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(|parent| parent.to_string_lossy().to_string()))
                .unwrap_or_else(|| ".".to_string()),
        );
        set_autostart(false);
        return;
    }

    let mut chosen: u16 = 8788;
    for arg in &args {
        if let Ok(value) = arg.parse::<u16>() {
            if value > 0 {
                chosen = value;
            }
        }
    }
    let _ = PORT.set(chosen);

    if already_running() {
        open_url(&panel_url());
        return;
    }

    let dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.to_string_lossy().to_string()))
        .unwrap_or_else(|| ".".to_string());
    let _ = APP_DIR.set(dir);
    let _ = std::fs::create_dir_all(format!("{}\\data", app_dir()));

    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name = wide("TrpgTrayRustWindow");
        let class = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(window_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        RegisterClassW(&class);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("TRPG").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            return;
        }
        *WINDOW.lock().unwrap() = hwnd as isize;

        add_tray(hwnd);
        start_server();

        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
