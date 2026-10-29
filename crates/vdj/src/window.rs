//! The plugin's own window for VirtualDJ: a small top-level Win32 window that holds the full MINILOUD
//! editor, opened by the skin's "Full view" button. Closing it hides the window and unloads the editor.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use miniloud_ui::editor::EditorHost;
use miniloud_core::engine::Shared;
use miniloud_ui::gui::{self, Editor};
use winapi::shared::minwindef::{LPARAM, LRESULT, UINT, WPARAM};
use winapi::shared::windef::{HWND, RECT};
use winapi::um::libloaderapi::GetModuleHandleW;
use winapi::um::winuser::*;

const CLASS: &str = "MiniLoudVirtualDJ";
static REGISTERED: AtomicBool = AtomicBool::new(false);
const STYLE: DWORD = WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MINIMIZEBOX;
const EX_STYLE: DWORD = WS_EX_TOOLWINDOW;

type DWORD = u32;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Builds a fresh editor host for each time the editor opens.
pub type MakeHost = Box<dyn Fn(HWND, f32) -> Box<dyn EditorHost>>;

pub struct Window {
    hwnd: HWND,
    shared: Arc<Shared>,
    make_host: MakeHost,
    editor: Option<Editor>,
    scale: f32,
}

impl Window {
    /// Creates the (hidden) window. The result is boxed so the window procedure can keep a pointer to it.
    pub fn create(shared: Arc<Shared>, make_host: MakeHost) -> Option<Box<Window>> {
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let class = wide(CLASS);
            if !REGISTERED.swap(true, Ordering::Relaxed) {
                let wc = WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(window_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: instance,
                    hIcon: ptr::null_mut(),
                    hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
                    hbrBackground: ptr::null_mut(),
                    lpszMenuName: ptr::null(),
                    lpszClassName: class.as_ptr(),
                };
                RegisterClassW(&wc);
            }
            let title = wide("MINILOUD");
            let hwnd = CreateWindowExW(EX_STYLE, class.as_ptr(), title.as_ptr(), STYLE, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, ptr::null_mut(), ptr::null_mut(), instance, ptr::null_mut());
            if hwnd.is_null() {
                return None;
            }
            let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
            let scale = if scale > 0.0 { scale } else { 1.0 };
            let mut window = Box::new(Window { hwnd, shared, make_host, editor: None, scale });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *window as *mut Window as isize);
            window.fit_client(gui::physical(gui::constrain(window.shared.editor.size()), scale));
            Some(window)
        }
    }

    /// Shows the window in front (the editor loads when it becomes visible).
    pub fn show(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
    }

    /// Loads the editor into the window if it is not there yet.
    pub fn open_editor(&mut self) {
        if self.editor.is_none() {
            let host = (self.make_host)(self.hwnd, self.scale);
            self.editor = Some(Editor::open(self.hwnd as *mut c_void, self.shared.clone(), host, self.scale));
        }
    }

    /// Sizes the window so its client area is `physical` pixels (frame measured at the window's DPI).
    fn fit_client(&self, size: (u32, u32)) {
        unsafe { self.place(size, None) }
    }

    /// Sizes the window for a client area of `physical` pixels, and moves it to `at` when given.
    unsafe fn place(&self, (w, h): (u32, u32), at: Option<(i32, i32)>) {
        let mut rect = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        AdjustWindowRectExForDpi(&mut rect, STYLE, 0, EX_STYLE, GetDpiForWindow(self.hwnd));
        let (x, y, flags) = match at {
            Some((x, y)) => (x, y, SWP_NOZORDER | SWP_NOACTIVATE),
            None => (0, 0, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE),
        };
        SetWindowPos(self.hwnd, ptr::null_mut(), x, y, rect.right - rect.left, rect.bottom - rect.top, flags);
    }
}

/// Resizes a MiniLoud window to a logical editor size (the editor's resize corner).
pub fn resize(hwnd: HWND, logical: (u32, u32), scale: f32) -> bool {
    unsafe {
        let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
        if window.is_null() {
            return false;
        }
        (*window).fit_client(gui::physical(logical, scale));
    }
    true
}

impl Drop for Window {
    fn drop(&mut self) {
        self.editor = None;
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: UINT, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
    if !window.is_null() {
        let window = &mut *window;
        match msg {
            WM_CLOSE => {
                // Hide and unload the editor (the meters pause); the skin's logo shows it again.
                window.editor = None;
                ShowWindow(hwnd, SW_HIDE);
                // The editor may have left a hand cursor, and VirtualDJ does not set its own: restore the arrow.
                SetCursor(LoadCursorW(ptr::null_mut(), IDC_ARROW));
                return 0;
            }
            WM_SHOWWINDOW if wparam != 0 => window.open_editor(),
            WM_DPICHANGED => {
                // Moved to a monitor with another scale. The editor's scale is fixed when it opens, so
                // reopen it at the new scale, and keep the editor's logical size where Windows suggests.
                let dpi = (wparam & 0xFFFF) as f32;
                let reopen = window.editor.take().is_some();
                window.scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
                let suggested = &*(lparam as *const RECT);
                window.place(gui::physical(gui::constrain(window.shared.editor.size()), window.scale), Some((suggested.left, suggested.top)));
                if reopen {
                    window.open_editor();
                }
                return 0;
            }
            WM_SIZE => {
                let (w, h) = ((lparam & 0xFFFF) as u32, ((lparam >> 16) & 0xFFFF) as u32);
                if w > 0 && h > 0 {
                    match &window.editor {
                        Some(editor) => editor.set_size((w, h)),
                        None => window.shared.editor.set_size(gui::constrain(gui::logical((w, h), window.scale))),
                    }
                }
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
