//! Picking a file, and picking a colour from the screen.
use crate::jobs::{Link, Msg};
use smooth_core::color::rgb;
use smooth_core::i18n::tr;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering::SeqCst};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Blocks, so call it on its own thread.
pub fn file() -> Option<String> {
    unsafe {
        CoUninitialize();
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let name = HSTRING::from(tr("Picture"));
        d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: w!("*.png;*.ico;*.jpg;*.jpeg;*.webp;*.bmp") }]).ok()?;
        d.Show(None).ok()?;
        d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok().map(smooth_platform::util::take)
    }
}

/// Where the pointer is while a colour is being picked: x above, y below.
static AT: AtomicI64 = AtomicI64::new(0);
static STATE: AtomicU8 = AtomicU8::new(IDLE);
const IDLE: u8 = 0;
const LOOKING: u8 = 1;
const TAKEN: u8 = 2;
const DROPPED: u8 = 3;

fn under(x: i32, y: i32) -> u32 {
    unsafe {
        let dc = GetDC(None);
        let c = GetPixel(dc, x, y).0;
        ReleaseDC(None, dc);
        (c & 0xff) << 16 | (c & 0xff00) | (c >> 16 & 0xff)
    }
}
fn finish(state: u8) -> LRESULT {
    STATE.store(state, SeqCst);
    unsafe { PostQuitMessage(0) };
    LRESULT(1)
}
// Reading a pixel can take a whole frame, and every movement of the mouse waits for this
// function. So it only writes down where the pointer is.
unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && STATE.load(SeqCst) == LOOKING {
            let p = (*(l.0 as *const MSLLHOOKSTRUCT)).pt;
            AT.store((p.x as i64) << 32 | p.y as u32 as i64, SeqCst);
            match w.0 as u32 {
                // Both the press and the release are ours, so nothing under the pointer is clicked.
                WM_LBUTTONDOWN | WM_RBUTTONDOWN => return LRESULT(1),
                WM_LBUTTONUP => return finish(TAKEN),
                WM_RBUTTONUP => return finish(DROPPED),
                _ => {}
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
unsafe extern "system" fn keys(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode == VK_ESCAPE.0 as u32 {
            return finish(DROPPED);
        }
        CallNextHookEx(None, code, w, l)
    }
}

// The cursor itself is absent from GetPixel, even when the pointer moves quickly.
// Put the sample opposite the tip, with a white and black rim for contrast.
fn swatch(p: &mut smooth_platform::image::Pixels, colour: u32) {
    let [b, g, r, _] = colour.to_le_bytes();
    for (i, pixel) in p.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i as u32 % p.w) as f32 + 0.5;
        let y = (i as u32 / p.w) as f32 + 0.5;
        let d = (x * 32.0 / p.w as f32 - 24.0).hypot(y * 32.0 / p.h as f32 - 24.0);
        if d <= 8.0 {
            *pixel = if d < 6.0 {
                [b, g, r, 255]
            } else if d < 7.0 {
                [255; 4]
            } else {
                [0, 0, 0, 255]
            };
        }
    }
}

fn tinted(base: HCURSOR, colour: u32) -> Option<HCURSOR> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(HICON(base.0), &mut info).ok()?;
        // GetIconInfo gives us private copies. Preserve the original size and hotspot.
        let result = smooth_platform::image::from_hbitmap(info.hbmColor).and_then(|mut p| {
            swatch(&mut p, colour);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: p.w as i32, biHeight: -(p.h as i32), biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let dc = GetDC(None);
            let rows = SetDIBits(Some(dc), info.hbmColor, 0, p.h, p.bgra.as_ptr().cast(), &bi, DIB_RGB_COLORS);
            ReleaseDC(None, dc);
            if rows != p.h as i32 {
                return None;
            }
            CreateIconIndirect(&info).ok().map(|icon| HCURSOR(icon.0))
        });
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        result
    }
}

// Other applications set their own cursor on mouse movement. Cover the virtual desktop
// with a window that receives WM_SETCURSOR but has no surface to affect GetPixel.
fn eyedropper() -> Result<(HWND, HCURSOR)> {
    unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(h, msg, w, l) }
    }
    unsafe {
        let hi = GetModuleHandleW(None)?;
        let name = w!("Smooth.Eyedropper");
        let cursor = LoadCursorW(Some(hi.into()), w!("EYEDROPPER")).or_else(|_| LoadCursorW(None, IDC_CROSS))?;
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hi.into(), lpszClassName: name, hCursor: cursor, ..Default::default() };
        RegisterClassW(&wc);
        let window = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            name,
            None,
            WS_POPUP | WS_VISIBLE,
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            None,
            None,
            Some(hi.into()),
            None,
        )?;
        SetCursor(Some(cursor));
        Ok((window, cursor))
    }
}

/// Follow the pointer until a click, Esc or the right button.
pub fn colour(link: &Link) {
    if STATE.compare_exchange(IDLE, LOOKING, SeqCst, SeqCst).is_err() {
        return;
    }
    let (x, y) = smooth_platform::util::cursor();
    AT.store((x as i64) << 32 | y as u32 as i64, SeqCst);
    let (tx, rx) = std::sync::mpsc::channel();
    smooth_platform::util::thread("colour hook", move || unsafe {
        let hooks = [SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0), SetWindowsHookExW(WH_KEYBOARD_LL, Some(keys), None, 0)];
        if hooks.iter().all(|h| h.is_ok()) {
            let window = eyedropper().ok();
            let _ = tx.send(window.map(|(h, _)| h.0 as isize));
            let mut active = None;
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                if m.message == WM_APP {
                    if let Some((h, base)) = window {
                        if let Some(cursor) = tinted(base, m.wParam.0 as u32) {
                            SetClassLongPtrW(h, GCLP_HCURSOR, cursor.0 as isize);
                            SetCursor(Some(cursor));
                            if let Some(old) = active.replace(cursor) {
                                let _ = DestroyCursor(old);
                            }
                        }
                    }
                } else {
                    DispatchMessageW(&m);
                }
            }
            if let Some((h, base)) = window {
                SetClassLongPtrW(h, GCLP_HCURSOR, base.0 as isize);
                SetCursor(Some(base));
                let _ = DestroyWindow(h);
                if let Some(old) = active {
                    let _ = DestroyCursor(old);
                }
            }
        } else {
            STATE.store(DROPPED, SeqCst);
        }
        for h in hooks.into_iter().flatten() {
            let _ = UnhookWindowsHookEx(h);
        }
    });
    let link = link.clone();
    smooth_platform::util::thread("colour", move || {
        let window = rx.recv().ok().flatten().map(smooth_platform::util::hwnd);
        let mut last = None;
        let mut preview = None;
        loop {
            let state = STATE.load(SeqCst);
            let at = AT.load(SeqCst);
            let (x, y) = ((at >> 32) as i32, at as i32);
            if state == DROPPED {
                link.send(Msg::Picked(None));
                break;
            }
            // What is under a resting pointer may change as well.
            let colour = under(x, y);
            if preview != Some(colour) && state == LOOKING {
                if let Some(h) = window {
                    unsafe {
                        let _ = PostMessageW(Some(h), WM_APP, WPARAM(colour as usize), LPARAM(0));
                    }
                }
                preview = Some(colour);
            }
            let now = (rgb(colour), x, y, state == TAKEN);
            if last != Some(now) {
                last = Some(now);
                link.send(Msg::Picked(last));
            }
            if state == TAKEN {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        STATE.store(IDLE, SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use smooth_platform::image::Pixels;

    #[test]
    fn live_swatch_preserves_the_tip_and_replaces_the_previous_colour() {
        for w in [32, 40, 48, 64, 96] {
            let mut p = Pixels { w, h: w, bgra: vec![0; (w * w * 4) as usize] };
            let center = ((w + 1) * (w * 3 / 4) * 4) as usize;
            for c in [0x123456u32, 0xffffff, 0] {
                swatch(&mut p, c);
                let [b, g, r, _] = c.to_le_bytes();
                assert_eq!(&p.bgra[center..center + 4], &[b, g, r, 255]);
                assert!(p.bgra.chunks_exact((4 * w) as usize).all(|row| row[..w as usize].iter().all(|v| *v == 0)));
            }
        }
    }
}
