//! `user32` и `shell32` загружаем сами и только ради значка. Программе, в которой есть `user32`, Windows не
//! сообщает через `SetConsoleCtrlHandler` о выключении компьютера: с обычной связью сервер без значка перестал бы
//! сохраняться при выключении.

use super::View;
use crate::os::{is_service, tell, wide};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io::{self, IsTerminal};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
use windows_sys::Win32::System::Console::{
    FreeConsole, GetConsoleMode, GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::{BOOL, PCWSTR};

pub const HAS: bool = true;

const CLASS: &str = "TorrServerBoostIcon";
const FROM_ICON: u32 = WM_APP + 1;
/// Вторая копия программы просит открыть страницу.
const KNOCK: u32 = WM_APP + 2;
const REFRESH: u32 = WM_APP + 3;
const CLOSE: u32 = WM_APP + 4;
/// При входе в Windows панели задач может ещё не быть.
const AGAIN_MS: u32 = 3000;
/// Двойной щелчок — это два щелчка, а страница нужна одна.
const CLICK: Duration = Duration::from_secs(1);
/// Длиннее команду из `Run` Windows не запускает.
const RUN_MAX: usize = 260;
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Здесь диспетчер задач помечает выключенное: первый байт нечётный.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

macro_rules! late {
    ($($dll:literal { $(fn $name:ident($($t:ty),*) -> $r:ty;)* })*) => {
        #[allow(non_snake_case)]
        struct Ui { $($($name: unsafe extern "system" fn($($t),*) -> $r,)*)* }

        impl Ui {
            fn load() -> Option<Ui> {
                // Типы — из описания Windows выше, имя — то же, что у поля.
                Some(Ui { $($($name: unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn($($t),*) -> $r>(
                        find($dll, concat!(stringify!($name), "\0"))?
                    )
                },)*)* })
            }
        }
    };
}

late! {
    "user32.dll" {
        fn RegisterClassW(*const WNDCLASSW) -> u16;
        fn CreateWindowExW(u32, PCWSTR, PCWSTR, u32, i32, i32, i32, i32, HWND, HMENU, *mut c_void, *const c_void) -> HWND;
        fn DestroyWindow(HWND) -> BOOL;
        fn DefWindowProcW(HWND, u32, WPARAM, LPARAM) -> LRESULT;
        fn GetMessageW(*mut MSG, HWND, u32, u32) -> BOOL;
        fn DispatchMessageW(*const MSG) -> LRESULT;
        fn PostMessageW(HWND, u32, WPARAM, LPARAM) -> BOOL;
        fn PostQuitMessage(i32) -> ();
        fn RegisterWindowMessageW(PCWSTR) -> u32;
        fn FindWindowW(PCWSTR, PCWSTR) -> HWND;
        fn SetTimer(HWND, usize, u32, TIMERPROC) -> usize;
        fn KillTimer(HWND, usize) -> BOOL;
        fn SetProcessDPIAware() -> BOOL;
        fn GetSystemMetrics(i32) -> i32;
        fn LoadImageW(*mut c_void, PCWSTR, u32, i32, i32, u32) -> *mut c_void;
        fn LoadIconW(*mut c_void, PCWSTR) -> HICON;
        fn CreatePopupMenu() -> HMENU;
        fn AppendMenuW(HMENU, u32, usize, PCWSTR) -> BOOL;
        fn SetMenuDefaultItem(HMENU, u32, u32) -> BOOL;
        fn TrackPopupMenu(HMENU, u32, i32, i32, i32, HWND, *const c_void) -> BOOL;
        fn DestroyMenu(HMENU) -> BOOL;
        fn GetCursorPos(*mut POINT) -> BOOL;
        fn SetForegroundWindow(HWND) -> BOOL;
        fn AllowSetForegroundWindow(u32) -> BOOL;
        fn MessageBoxW(HWND, PCWSTR, PCWSTR, u32) -> i32;
    }
    "shell32.dll" {
        fn Shell_NotifyIconW(u32, *const NOTIFYICONDATAW) -> BOOL;
    }
}

/// Только из папки Windows: рядом с сервером могла бы лежать чужая библиотека с тем же именем.
fn find(dll: &str, name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let m = LoadLibraryExW(wide(dll).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if m.is_null() { None } else { GetProcAddress(m, name.as_ptr()) }
    }
}

/// У службы ничего не загружаем: значка ей не видать, а о выключении компьютера она узнавать должна.
fn ui() -> io::Result<&'static Ui> {
    if is_service() {
        return Err(io::Error::other("у службы Windows нет рабочего стола"));
    }
    static UI: OnceLock<Option<Ui>> = OnceLock::new();
    UI.get_or_init(Ui::load).as_ref().ok_or_else(|| io::Error::other("в этой Windows нет рабочего стола"))
}

struct State {
    ui: &'static Ui,
    view: Box<dyn Fn() -> View + Send>,
    act: Box<dyn Fn(u16) + Send>,
    /// Этим сообщением Windows говорит, что панель задач появилась заново.
    taskbar: u32,
    icon: HICON,
    clicked: Cell<Option<Instant>>,
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

pub struct Tray {
    window: usize,
    closed: Receiver<()>,
}

impl Tray {
    pub fn new(key: &str, view: Box<dyn Fn() -> View + Send>, act: Box<dyn Fn(u16) + Send>) -> io::Result<Tray> {
        let ui = ui()?;
        let key = wide(key);
        let ((tx, rx), (end, closed)) = (sync_channel(1), sync_channel(1));
        let run = move || {
            let made = open(ui, &key, view, act);
            let ok = made.is_ok();
            let _ = tx.send(made);
            if ok {
                let mut m = MSG::default();
                while unsafe { (ui.GetMessageW)(&mut m, null_mut(), 0, 0) } > 0 {
                    unsafe { (ui.DispatchMessageW)(&m) };
                }
            }
            let _ = end.send(());
        };
        std::thread::Builder::new().name("tray".into()).spawn(run)?;
        let window = rx.recv().map_err(io::Error::other)??;
        Ok(Tray { window, closed })
    }

    pub fn refresh(&self) {
        self.post(REFRESH);
    }

    fn post(&self, message: u32) {
        if let Ok(ui) = ui() {
            unsafe { (ui.PostMessageW)(self.window as HWND, message, 0, 0) };
        }
    }
}

impl Drop for Tray {
    /// Долго не ждём: при выключении компьютера поток значка нарочно стоит, а время на выход идёт.
    fn drop(&mut self) {
        self.post(CLOSE);
        let _ = self.closed.recv_timeout(Duration::from_millis(300));
    }
}

/// Окна не видно, но оно обычное, а не «только для сообщений»: иначе Windows не сказала бы ему о выключении
/// компьютера и о новой панели задач.
fn open(ui: &'static Ui, key: &[u16], view: Box<dyn Fn() -> View + Send>, act: Box<dyn Fn(u16) + Send>) -> io::Result<usize> {
    let class = wide(CLASS);
    unsafe {
        (ui.SetProcessDPIAware)(); // иначе на крупном экране меню и значок размыты
        let me = GetModuleHandleW(null());
        let side = |m| (ui.GetSystemMetrics)(m);
        // Номер 1 даёт значку `build.rs` сервера.
        let mut icon = (ui.LoadImageW)(me, 1 as PCWSTR, IMAGE_ICON, side(SM_CXSMICON), side(SM_CYSMICON), 0);
        if icon.is_null() {
            icon = (ui.LoadIconW)(null_mut(), IDI_APPLICATION);
        }
        let c = WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: me, lpszClassName: class.as_ptr(), ..Default::default() };
        (ui.RegisterClassW)(&c); // не вышло — не создастся и окно
        let taskbar = (ui.RegisterWindowMessageW)(wide("TaskbarCreated").as_ptr());
        let state = Rc::new(State { ui, view, act, taskbar, icon, clicked: Cell::new(None) });
        let window = (ui.CreateWindowExW)(0, class.as_ptr(), key.as_ptr(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), me, null());
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        STATE.set(Some(state.clone()));
        state.show(window);
        Ok(window as usize)
    }
}

impl State {
    fn data(&self, window: HWND) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: FROM_ICON,
            hIcon: self.icon,
            ..Default::default()
        };
        // Последним остаётся ноль.
        let room = d.szTip.len() - 1;
        d.szTip.iter_mut().zip((self.view)().tip.encode_utf16().take(room)).for_each(|(to, c)| *to = c);
        d
    }

    /// Ставит значок или меняет подсказку. Не вышло — пробуем снова: панель задач бывает занята.
    fn show(&self, window: HWND) {
        // Занятая панель может ответить отказом, а значок добавить, поэтому сами не помним, есть ли он.
        let d = self.data(window);
        let done = [NIM_MODIFY, NIM_ADD].into_iter().any(|how| unsafe { (self.ui.Shell_NotifyIconW)(how, &d) } != 0);
        unsafe {
            match done {
                true => (self.ui.KillTimer)(window, 1) as usize,
                false => (self.ui.SetTimer)(window, 1, AGAIN_MS, None),
            };
        }
    }

    fn click(&self) {
        if self.clicked.replace(Some(Instant::now())).is_some_and(|t| t.elapsed() < CLICK) {
            return;
        }
        if let Some(i) = (self.view)().items.first().filter(|i| i.enabled) {
            (self.act)(i.id);
        }
    }

    fn menu(&self, window: HWND) {
        let (ui, items) = (self.ui, (self.view)().items);
        let id = unsafe {
            let menu = (ui.CreatePopupMenu)();
            for i in &items {
                let on = |yes, flag| if yes { flag } else { 0 };
                let flags = on(i.text.is_empty(), MF_SEPARATOR) | on(!i.enabled, MF_GRAYED) | on(i.checked, MF_CHECKED);
                (ui.AppendMenuW)(menu, flags, i.id as usize, wide(&i.text).as_ptr());
            }
            (ui.SetMenuDefaultItem)(menu, 0, 1);
            let mut at = POINT::default();
            (ui.GetCursorPos)(&mut at);
            (ui.SetForegroundWindow)(window); // иначе меню не закроется щелчком мимо него
            let id = (ui.TrackPopupMenu)(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, 0, window, null());
            (ui.PostMessageW)(window, WM_NULL, 0, 0);
            (ui.DestroyMenu)(menu);
            id
        };
        if id > 0 {
            (self.act)(id as u16);
        }
    }
}

unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Меню крутит свой цикл сообщений и зовёт нас изнутри, поэтому держим копию, а не заём.
    let Some(s) = STATE.with_borrow(|s| s.clone()) else {
        return ui().map_or(0, |ui| unsafe { (ui.DefWindowProcW)(window, message, w, l) });
    };
    match message {
        FROM_ICON => match l as u32 {
            WM_LBUTTONUP => s.click(),
            WM_RBUTTONUP => s.menu(window),
            _ => {}
        },
        KNOCK => (s.act)(super::KNOCK),
        REFRESH | WM_TIMER => s.show(window),
        // Так просит закончить `taskkill` без `/F`.
        WM_CLOSE => tell(false),
        // Компьютер выключают или человек выходит. Вернёмся — процесс снимут, поэтому ждём, пока сервер
        // остановится и выйдет сам; не успеет — его снимет Windows.
        WM_ENDSESSION if w != 0 => {
            tell(true);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        CLOSE => unsafe {
            (s.ui.Shell_NotifyIconW)(NIM_DELETE, &s.data(window));
            (s.ui.DestroyWindow)(window);
            (s.ui.PostQuitMessage)(0);
        },
        m if m == s.taskbar && m != 0 => s.show(window),
        _ => return unsafe { (s.ui.DefWindowProcW)(window, message, w, l) },
    }
    0
}

pub fn knock(key: &str) -> bool {
    let Ok(ui) = ui() else { return false };
    unsafe {
        let window = (ui.FindWindowW)(wide(CLASS).as_ptr(), wide(key).as_ptr());
        // Окно браузера откроет та копия, а право выйти вперёд сейчас у нас.
        !window.is_null() && {
            (ui.AllowSetForegroundWindow)(ASFW_ANY);
            (ui.PostMessageW)(window, KNOCK, 0, 0) != 0
        }
    }
}

pub fn clicked() -> bool {
    let mut list = [0; 2];
    let alone = unsafe { GetConsoleProcessList(list.as_mut_ptr(), list.len() as u32) } == 1;
    alone && io::stdout().is_terminal() && io::stderr().is_terminal() && !is_service()
}

pub fn hide_console() {
    unsafe {
        // Номера закрытых потоков Windows отдаст новым файлам: строка журнала попала бы в чужой файл.
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if GetConsoleMode(GetStdHandle(id), &mut 0) != 0 {
                SetStdHandle(id, null_mut());
            }
        }
        FreeConsole();
    }
}

pub fn alert(title: &str, text: &str) {
    if let Ok(ui) = ui() {
        unsafe { (ui.MessageBoxW)(null_mut(), wide(text).as_ptr(), wide(title).as_ptr(), MB_ICONWARNING | MB_SETFOREGROUND) };
    }
}

pub fn language() -> String {
    let mut b = [0u16; 85];
    let n = unsafe { LCIDToLocaleName(GetUserDefaultUILanguage().into(), b.as_mut_ptr(), b.len() as i32, 0) };
    // Вместе с нулём в конце.
    String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize])
}

/// Строка из реестра этого пользователя.
fn text(key: &str, name: &str) -> Option<String> {
    let mut b = [0u16; RUN_MAX * 4];
    let mut size = size_of_val(&b) as u32;
    let (key, name) = (wide(key), wide(name));
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), b.as_mut_ptr().cast(), &mut size)
    };
    (r == 0).then(|| String::from_utf16_lossy(&b).split('\0').next().unwrap_or_default().into())
}

fn turned_off(key: &str, name: &str) -> bool {
    let mut b = [0u8; 64];
    let mut size = b.len() as u32;
    let (key, name) = (wide(key), wide(name));
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_BINARY, null_mut(), b.as_mut_ptr().cast(), &mut size)
    };
    r == 0 && b[0] & 1 == 1
}

fn remove(key: &str, name: &str) -> io::Result<()> {
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) } {
        0 | ERROR_FILE_NOT_FOUND => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

pub fn autostart(name: &str, command: &str) -> bool {
    autostart_in(RUN, APPROVED, name, command)
}

pub fn set_autostart(name: &str, command: Option<&str>) -> io::Result<()> {
    set_autostart_in(RUN, APPROVED, name, command)
}

fn autostart_in(run: &str, approved: &str, name: &str, command: &str) -> bool {
    text(run, name).is_some_and(|c| c.to_lowercase() == command.to_lowercase()) && !turned_off(approved, name)
}

fn set_autostart_in(run: &str, approved: &str, name: &str, command: Option<&str>) -> io::Result<()> {
    let Some(c) = command else { return remove(run, name) };
    let c = wide(c);
    if c.len() > RUN_MAX {
        return Err(io::Error::other(format!("путь слишком длинный, Windows запускает команды до {RUN_MAX} знаков")));
    }
    remove(approved, name)?; // иначе включённое здесь осталось бы выключенным в диспетчере задач
    let size = size_of_val(&c[..]) as u32;
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(run).as_ptr(), wide(name).as_ptr(), REG_SZ, c.as_ptr().cast(), size) } {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Настоящий автозапуск не трогаем: этот же тест могут запустить на своём компьютере.
    #[test]
    fn autostart_on_and_off() {
        use windows_sys::Win32::System::Registry::{REG_BINARY, RegDeleteTreeW};
        let root = format!(r"Software\TorrServerBoostTest{}", std::process::id());
        let (run, off, name) = (format!(r"{root}\Run"), format!(r"{root}\Off"), "TorrServer Boost");
        let c = r#""C:\Мои программы\torrserver.exe" --tray --path "D:\Фильмы""#;
        let is = |c: &str| autostart_in(&run, &off, name, c);
        let set = |c: Option<&str>| set_autostart_in(&run, &off, name, c);
        set(None).unwrap(); // выключенное выключить можно
        assert!(!is(c));
        set(Some(c)).unwrap();
        assert!(is(c) && is(&c.to_uppercase()) && !is("другая"));
        // человек выключил в диспетчере задач, потом включил у нас
        let mark = [3u8; 12];
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(&off).as_ptr(), wide(name).as_ptr(), REG_BINARY, mark.as_ptr().cast(), 12) };
        assert!(!is(c));
        set(Some(c)).unwrap();
        assert!(is(c));
        assert!(set(Some(&"я".repeat(RUN_MAX))).is_err() && is(c), "длинная команда не портит прежнюю");
        set(None).unwrap();
        assert!(!is(c));
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&root).as_ptr()) };
    }
}
