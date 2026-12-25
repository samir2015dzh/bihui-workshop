//! 窗口改大小时不闪、不错位。
//!
//! 原来的顺序是：系统先把窗口变大，程序过一会儿才重画；画布又比界面晚一帧才知道新尺寸。
//! 中间露出来的是黑的，接着是一帧位置不对的画面。这里在同一条 `WM_SIZE` 消息里做完：
//! 新露出来的地方先涂上底色，界面和画布都按新尺寸排好，当场画完再返回。

use std::cell::Cell;
use windows::core::s;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, RedrawWindow, ReleaseDC, RDW_INTERNALPAINT, RDW_UPDATENOW};
use windows::Win32::Graphics::OpenGL::wglGetProcAddress;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, PostMessageW, SC_MAXIMIZE, SC_RESTORE, SIZE_MINIMIZED, WM_ERASEBKGND, WM_SIZE, WM_SYSCOMMAND, WM_WINDOWPOSCHANGED};

thread_local! {
    /// 这条 `WM_SIZE` 里界面已经收到了新尺寸。没收到说明正在处理别的事件（尺寸要排队），那就照常晚点画。
    static TOLD: Cell<bool> = const { Cell::new(false) };
    /// 上次画过的窗口大小（像素）。
    static LAST: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

/// 界面收到了窗口的新尺寸。
pub fn told() {
    TOLD.set(true);
}

pub fn install(hwnd: isize) {
    // SAFETY: 主窗口的句柄，在建它的线程上调用；回调一直有效
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as _), Some(hook), 1, 0);
    }
}

/// 最大化或还原。发给系统去做，不在按钮的回调里直接改：回调里改的话新尺寸要排队，当场画不了。
pub fn toggle_max(hwnd: isize, maximized: bool) {
    let c = if maximized { SC_RESTORE } else { SC_MAXIMIZE };
    // SAFETY: 只是往自己的窗口投一条消息
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as _)), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0));
    }
}

unsafe extern "system" fn hook(h: HWND, msg: u32, w: WPARAM, l: LPARAM, _: usize, _: usize) -> LRESULT {
    match msg {
        // 画面每次都整个重画，不用先擦；擦了反而把刚画好的盖掉，闪一下
        WM_ERASEBKGND => return LRESULT(1),
        WM_WINDOWPOSCHANGED => fill_new(h),
        _ => {}
    }
    if msg != WM_SIZE || w.0 == SIZE_MINIMIZED as usize {
        // SAFETY: 原样交给下一个处理函数
        return unsafe { DefSubclassProc(h, msg, w, l) };
    }
    let size = ((l.0 & 0xffff) as i32, (l.0 >> 16 & 0xffff) as i32);
    let old = LAST.replace(size);
    TOLD.set(false);
    let t = std::time::Instant::now();
    // SAFETY: 同上
    let r = unsafe { DefSubclassProc(h, msg, w, l) };
    if TOLD.take() && size != old && size.0 > 0 && size.1 > 0 {
        let a = t.elapsed();
        // 画布从尺寸变化的通知里得知新大小，通知平时要到下一轮才发
        slint::platform::update_timers_and_animations();
        let b = t.elapsed();
        crate::app::app().paint_now();
        let c = t.elapsed();
        vsync(0);
        // SAFETY: 让系统立刻发 WM_PAINT，画完才返回
        unsafe {
            let _ = RedrawWindow(Some(h), None, None, RDW_INTERNALPAINT | RDW_UPDATENOW);
        }
        vsync(1);
        if cfg!(debug_assertions) && std::env::var_os("BH_PROBE").is_some() {
            println!("  改大小 {size:?} 通知{a:?} 排版{b:?} 画布{c:?} 画完{:?}", t.elapsed());
        }
    }
    r
}

/// 新露出来的右边、下边先涂底色，画好之前不露黑底。
fn fill_new(h: HWND) {
    let mut r = RECT::default();
    // SAFETY: 只读自己窗口的大小
    if unsafe { GetClientRect(h, &mut r) }.is_err() {
        return;
    }
    let (new, old) = ((r.right, r.bottom), LAST.get());
    let strips = [
        RECT { left: old.0, top: 0, right: new.0, bottom: new.1 },
        RECT { left: 0, top: old.1, right: new.0, bottom: new.1 },
    ];
    if new.0 <= old.0 && new.1 <= old.1 {
        return;
    }
    let c = crate::app::back_color();
    let rgb = u32::from(c.red()) | u32::from(c.green()) << 8 | u32::from(c.blue()) << 16;
    // SAFETY: 设备句柄和画刷都是这里取、这里还
    unsafe {
        let dc = GetDC(Some(h));
        let b = CreateSolidBrush(COLORREF(rgb));
        for r in strips.iter().filter(|r| r.right > r.left && r.bottom > r.top) {
            FillRect(dc, r, b);
        }
        let _ = DeleteObject(b.into());
        ReleaseDC(Some(h), dc);
    }
}

/// 出图时等不等显示器刷新（0 不等，1 等）。改大小时不等，跟手一些。
fn vsync(n: i32) {
    // SAFETY: 界面库的绘图环境一直绑在这个线程上；没绑定时取不到函数，什么都不做
    unsafe {
        if let Some(f) = wglGetProcAddress(s!("wglSwapIntervalEXT")) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(n);
        }
    }
}
