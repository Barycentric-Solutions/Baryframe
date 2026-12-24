//! The desktop window of app.py, connections.py and ui.py: Win32 controls in place of the Tk widgets, with the same
//! layout, palette and texts. App holds the behavior; this file only draws it and forwards clicks and keys.
#![allow(non_snake_case, clippy::missing_safety_doc)]
use crate::app::{App, Dialog, Form, Host, View};
use crate::schedule::WAKE_OPTIONS;
use crate::store;
use crate::windows::wide;
use crate::{catalog, model_discovery, prefs, provider, py_strip, pystr, s, V};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use winapi::shared::minwindef::*;
use winapi::shared::windef::*;
use winapi::um::commctrl::*;
use winapi::um::libloaderapi::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use winapi::um::wingdi::*;
use winapi::um::winuser::*;

// ---- palette (ui.py) ----
const fn rgb(x: u32) -> COLORREF { ((x >> 16) & 0xff) | (x & 0xff00) | ((x & 0xff) << 16) }
const BG: COLORREF = rgb(0xf2e6ce); const NAV: COLORREF = rgb(0x20343b); const MUTED: COLORREF = rgb(0x55646a);
const INK: COLORREF = rgb(0x20343b); const ACCENT: COLORREF = rgb(0x1f4fbf); const SURFACE: COLORREF = rgb(0xfaf4e6);
const HAIR: COLORREF = rgb(0x857c66); const NAV_MUTED: COLORREF = rgb(0xd5c9af); const NAV_ACTIVE: COLORREF = rgb(0x344b54);
const GOLD: COLORREF = rgb(0xe2b44b); const ERROR: COLORREF = rgb(0x843b33); const PRESSED: COLORREF = rgb(0xe9d8b7);
const STATUS_ERROR: COLORREF = rgb(0x9d372a); const DISABLED: COLORREF = rgb(0x8f8f8f);
const F: &str = "Segoe UI";
const MONO: &str = "Consolas";
const IDLE: &str = "Enter to send  ·  Shift + Enter for a new line";

// ---- shared window state ----
#[derive(Clone, Copy)]
struct Style { fg: COLORREF, bg: COLORREF, font: HFONT, left: i32, button: bool }
#[derive(Clone)]
enum Kind { Keys(Rc<Keys>), Policy, Settings(Rc<Console>), Shell, Memory,
    /// "Last compaction", with the Memory window it was opened from.
    Compaction(usize),
    Name(Option<PathBuf>), ProjectLabel(PathBuf,bool), ProjectTrash(PathBuf),
    /// The name for a folder to move in, and what the owner is asked next.
    MoveName(PathBuf,String),
    /// Project CLIs, with the model the main window had selected when it opened.
    Cli(String) }
#[derive(Clone)]
struct Dlg { kind: Kind, modal: bool }
#[derive(Default)]
struct Ui {
    dpi: i32, item_h: i32, main: Option<Main>, working: bool, modal: i32,
    fonts: HashMap<(&'static str, i32, bool), usize>, brushes: HashMap<u32, usize>, styles: HashMap<usize, Style>,
    panels: HashMap<usize, Vec<(RECT, COLORREF, Option<COLORREF>)>>, dialogs: HashMap<usize, Dlg>, pending: Vec<Dialog>,
    /// (start, end, segment) of each call header now in the transcript: a click there folds or opens the call.
    call_heads: Vec<(i32, i32, usize)>,
    /// The drop-down list opened last: the row it had then, and whether the owner has chosen in it.
    opened: (isize, bool),
    /// About the message being handled: whether it ends a click, and whether a list has closed on it.
    click: bool, shut: bool,
}
thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}
/// Never held across a Win32 call: controls send messages back to the window procedures, which read it too.
fn ui<T>(f: impl FnOnce(&mut Ui) -> T) -> T { UI.with(|u| f(&mut u.borrow_mut())) }
/// Run f on the App unless it is already in use further up the stack (a message box inside an App call), as Tk would.
/// A panic is reported the way Tk's report_callback_exception shows an exception, and the window keeps running.
fn with_app<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })));
    match r {
        Ok(v) => v,
        Err(p) => {
            let m = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|x| x.to_string())).unwrap_or_default();
            message(main_hwnd(), &crate::cut(&m, 500), "Baryframe", MB_ICONERROR);
            None
        }
    }
}
fn main_hwnd() -> HWND { ui(|u| u.main.map_or(null_mut(), |m| m.hwnd)) }
fn hinst() -> HINSTANCE { unsafe { GetModuleHandleW(null()) } }

fn font(face: &'static str, pt: i32, bold: bool) -> HFONT {
    if let Some(f) = ui(|u| u.fonts.get(&(face, pt, bold)).copied()) { return f as HFONT }
    let dpi = ui(|u| u.dpi);
    let f = unsafe { CreateFontW(-(pt * dpi + 36) / 72, 0, 0, 0, if bold { FW_BOLD } else { FW_NORMAL }, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                                 CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, DEFAULT_PITCH | FF_DONTCARE, wide(face).as_ptr()) };
    ui(|u| u.fonts.insert((face, pt, bold), f as usize));
    f
}
fn brush(c: COLORREF) -> HBRUSH {
    if let Some(b) = ui(|u| u.brushes.get(&c).copied()) { return b as HBRUSH }
    let b = unsafe { CreateSolidBrush(c) };
    ui(|u| u.brushes.insert(c, b as usize));
    b
}
/// (average character width, line height) of a font.
fn metrics(f: HFONT) -> (i32, i32) {
    unsafe {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, f as _);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        (tm.tmAveCharWidth, tm.tmHeight)
    }
}
fn text_w(f: HFONT, t: &str) -> i32 {
    unsafe {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, f as _);
        let w: Vec<u16> = t.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        sz.cx
    }
}
fn message(owner: HWND, text: &str, title: &str, flags: UINT) -> i32 { unsafe { MessageBoxW(owner, wide(text).as_ptr(), wide(title).as_ptr(), flags) } }
fn ask(owner: HWND, title: &str, text: &str) -> bool { message(owner, text, title, MB_YESNO | MB_ICONQUESTION) == IDYES }
fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut b = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(h, b.as_mut_ptr(), b.len() as i32);
        String::from_utf16_lossy(&b[..got.max(0) as usize]).replace("\r\n", "\n")
    }
}
fn set_text(h: HWND, t: &str) { unsafe { SetWindowTextW(h, wide(t).as_ptr()) }; }
/// Edit controls want CRLF.
fn crlf(t: &str) -> String { t.replace("\r\n", "\n").replace('\n', "\r\n") }
fn send(h: HWND, m: impl Into<u32>, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { SendMessageW(h, m.into(), w, l) } }
/// Does something to a control that takes the keyboard from it. Windows would then leave the keyboard nowhere, so the window gets it.
fn without(h: HWND, off: bool, act: impl FnOnce()) {
    let had = off && !h.is_null() && unsafe { GetFocus() } == h;
    act();
    if had { unsafe { SetFocus(GetAncestor(h, GA_ROOT)) }; }
}
/// Which control of a window has the keyboard, kept in the window's own user data for WM_SETFOCUS in common.
fn keep_focus(root: HWND) { unsafe { let at = GetFocus(); if IsChild(root, at) != 0 { SetWindowLongPtrW(root, GWLP_USERDATA, at as isize); } } }
fn enable(h: HWND, on: bool) { without(h, !on, || unsafe { EnableWindow(h, on as BOOL); }) }
fn place(h: HWND, x: i32, y: i32, w: i32, hh: i32) { unsafe { MoveWindow(h, x, y, w.max(0), hh.max(0), 1) }; }
/// A box for several lines of text, with the padx and pady Tk keeps free inside it. An edit control forgets them when it is resized.
fn place_text(h: HWND, x: i32, y: i32, w: i32, hh: i32, padx: i32, pady: i32) {
    place(h, x, y, w, hh);
    let (cw, ch) = client(h);
    let mut inner = rect(padx, pady, cw - 2 * padx, ch - 2 * pady);
    send(h, EM_SETRECT, 0, &mut inner as *mut RECT as LPARAM);
}
fn show(h: HWND, on: bool) { without(h, !on, || unsafe { ShowWindow(h, if on { SW_SHOW } else { SW_HIDE }); }) }
fn item(d: HWND, id: i32) -> HWND { unsafe { GetDlgItem(d, id) } }
fn client(h: HWND) -> (i32, i32) { let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 }; unsafe { GetClientRect(h, &mut r) }; (r.right, r.bottom) }
fn height(h: HWND) -> i32 { let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 }; unsafe { GetWindowRect(h, &mut r) }; r.bottom - r.top }
fn checked(h: HWND) -> bool { send(h, BM_GETCHECK, 0, 0) == BST_CHECKED as isize }

fn make(parent: HWND, class: &str, text: &str, style: DWORD, id: i32) -> HWND {
    unsafe { CreateWindowExW(0, wide(class).as_ptr(), wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0, parent, id as isize as HMENU, hinst(), null_mut()) }
}
fn styled(h: HWND, st: Style) -> HWND { send(h, WM_SETFONT, st.font as WPARAM, 1); ui(|u| u.styles.insert(h as usize, st)); h }
fn restyle(h: HWND, f: impl FnOnce(&mut Style)) { ui(|u| if let Some(s) = u.styles.get_mut(&(h as usize)) { f(s) }); unsafe { RedrawWindow(h, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_FRAME) }; }
/// ui.label
fn label(p: HWND, id: i32, t: &str, f: HFONT, fg: COLORREF, bg: COLORREF) -> HWND {
    styled(make(p, "STATIC", t, SS_LEFT | SS_NOPREFIX, id), Style { fg, bg, font: f, left: 0, button: false })
}
/// ui.button: flat, bold, a hand cursor; pressed shows gold on the dark colors and a pale press on the light ones.
fn button(p: HWND, id: i32, t: &str, f: HFONT, bg: COLORREF, fg: COLORREF, left: i32) -> HWND {
    styled(make(p, "BUTTON", t, BS_OWNERDRAW | WS_TABSTOP, id), Style { fg, bg, font: f, left, button: true })
}
fn bold10() -> HFONT { font(F, 10, true) }
/// The size Tk gives a button: its text plus padx on each side and pady=7 above and below.
fn bsize(h: HWND, padx: i32, pady: i32) -> (i32, i32) {
    let f = ui(|u| u.styles.get(&(h as usize)).map(|s| s.font)).unwrap_or_else(bold10);
    (text_w(f, &get_text(h)) + 2 * padx + 4, metrics(f).1 + 2 * pady)
}
fn edit(p: HWND, id: i32, t: &str, f: HFONT, style: DWORD) -> HWND {
    let h = styled(make(p, "EDIT", &crlf(t), WS_TABSTOP | style, id), Style { fg: INK, bg: SURFACE, font: f, left: 0, button: false });
    send(h, EM_SETLIMITTEXT, 0, 0);
    // EM_SETEXTENDEDSTYLE: pasted text with bare line feeds, as most of it has, keeps its lines.
    if style & ES_MULTILINE != 0 { send(h, 0x150Au32, 7, 7); }
    h
}
static EDIT_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// A box for one line as ttk.Entry draws it: a thin frame, and the text halfway down. An edit control has no such frame and starts at the top
/// of its client area, so that area is made one line high here, and the rest is drawn around it.
fn field(p: HWND, id: i32, t: &str, f: HFONT, style: DWORD) -> HWND {
    let h = edit(p, id, t, f, ES_AUTOHSCROLL | style);
    unsafe {
        EDIT_PROC.store(SetWindowLongPtrW(h, GWLP_WNDPROC, field_proc as usize as isize), std::sync::atomic::Ordering::Relaxed);
        SetWindowPos(h, null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    }
    h
}
unsafe extern "system" fn field_proc(h: HWND, m: UINT, w: WPARAM, l: LPARAM) -> LRESULT {
    let old: WNDPROC = std::mem::transmute(EDIT_PROC.load(std::sync::atomic::Ordering::Relaxed));
    let (f, bg) = ui(|u| u.styles.get(&(h as usize)).map(|s| (s.font, s.bg))).unwrap_or((null_mut(), SURFACE));
    match m {
        WM_NCCALCSIZE => {
            // Both forms of this message begin with the rectangle. It is empty until the box gets its place.
            let r = &mut *(l as *mut RECT);
            let (side, line) = (7.min((r.right - r.left) / 2), metrics(f).1.min(r.bottom - r.top));
            r.left += side;
            r.right -= side;
            r.top += (r.bottom - r.top - line) / 2;
            r.bottom = r.top + line;
            0
        }
        WM_NCHITTEST => HTCLIENT,
        WM_NCPAINT => {
            let (mut all, mut at) = (rect(0, 0, 0, 0), POINT { x: 0, y: 0 });
            GetWindowRect(h, &mut all);
            ClientToScreen(h, &mut at);
            let (x, y, (cw, ch)) = (at.x - all.left, at.y - all.top, client(h));
            all = rect(0, 0, all.right - all.left, all.bottom - all.top);
            let dc = GetWindowDC(h);
            ExcludeClipRect(dc, x, y, x + cw, y + ch);
            FillRect(dc, &all, brush(bg));
            FrameRect(dc, &all, brush(if GetFocus() == h { ACCENT } else { HAIR }));
            ReleaseDC(h, dc);
            0
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let r = CallWindowProcW(old, h, m, w, l);
            RedrawWindow(h, null(), null_mut(), RDW_INVALIDATE | RDW_FRAME);
            r
        }
        // Connections.pasted waits until the box has taken the clipboard, and does nothing when that changed nothing.
        WM_PASTE => {
            let d = GetParent(h);
            let revision = || match kind(d) { Some(Kind::Keys(k)) if GetDlgCtrlID(h) == K_KEY => Some(k.k.borrow().revision), _ => None };
            let before = revision();
            let r = match pasted_lines(h) { Some(t) => send(h, EM_REPLACESEL, 1, wide(&t).as_ptr() as LPARAM), None => CallWindowProcW(old, h, m, w, l) };
            if before.is_some() && revision() != before { PostMessageW(d, WM_PASTED, 0, 0); }
            r
        }
        _ => CallWindowProcW(old, h, m, w, l),
    }
}
/// A text of several lines from the clipboard, as the one line that such a box can hold. The control itself stops at the first line break: of a
/// key copied with a line break before it nothing would come, and of a page pasted by mistake the first line would pass for a key.
unsafe fn pasted_lines(h: HWND) -> Option<String> {
    use winapi::um::winbase::{GlobalLock, GlobalSize, GlobalUnlock};
    if GetWindowLongW(h, GWL_STYLE) as u32 & ES_READONLY != 0 || OpenClipboard(h) == 0 { return None }
    let data = GetClipboardData(CF_UNICODETEXT);
    let at = if data.is_null() { null() } else { GlobalLock(data) as *const u16 };
    let text = (!at.is_null()).then(|| {
        let all = std::slice::from_raw_parts(at, GlobalSize(data) / 2);
        let t = String::from_utf16_lossy(all.split(|c| *c == 0).next().unwrap_or(&[]));
        GlobalUnlock(data);
        t
    });
    CloseClipboard();
    text.filter(|t| t.contains(['\r', '\n'])).map(|t| t.split(['\r', '\n']).map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" "))
}
fn combo(p: HWND, id: i32, f: HFONT) -> HWND { styled(make(p, "COMBOBOX", "", CBS_DROPDOWNLIST | WS_VSCROLL | WS_TABSTOP, id), Style { fg: INK, bg: SURFACE, font: f, left: 0, button: false }) }
fn check(p: HWND, id: i32, t: &str, bg: COLORREF) -> HWND { styled(make(p, "BUTTON", t, BS_AUTOCHECKBOX | WS_TABSTOP, id), Style { fg: INK, bg, font: font(F, 10, false), left: 0, button: false }) }
fn fill_combo(h: HWND, items: &[String], selected: &str) {
    send(h, CB_RESETCONTENT, 0, 0);
    for i in items { send(h, CB_ADDSTRING, 0, wide(i).as_ptr() as LPARAM); }
    let at = items.iter().position(|i| i == selected).map_or(-1, |i| i as isize);
    send(h, CB_SETCURSEL, at as WPARAM, 0);
    // A value that is not in the list still shows, as a ttk.Combobox shows its variable.
    send(h, CB_SETCUEBANNER, 0, wide(if at < 0 { selected } else { "" }).as_ptr() as LPARAM);
}
fn combo_row(h: HWND, i: isize) -> String {
    let n = send(h, CB_GETLBTEXTLEN, i as WPARAM, 0);
    let mut b = vec![0u16; n.max(0) as usize + 1];
    send(h, CB_GETLBTEXT, i as WPARAM, b.as_mut_ptr() as LPARAM);
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
fn combo_text(h: HWND) -> String { let i = send(h, CB_GETCURSEL, 0, 0); if i < 0 { String::new() } else { combo_row(h, i) } }
/// Whether h is a list that is dropped down, or the box in one that takes typing.
fn dropped(h: HWND) -> bool { [h, unsafe { GetParent(h) }].into_iter().any(|c| !c.is_null() && send(c, CB_GETDROPPEDSTATE, 0, 0) != 0) }
fn fill_list(h: HWND, rows: &[String], sel: Option<usize>) {
    send(h, WM_SETREDRAW, 0, 0);
    send(h, LB_RESETCONTENT, 0, 0);
    for r in rows { send(h, LB_ADDSTRING, 0, wide(r).as_ptr() as LPARAM); }
    send(h, LB_SETCURSEL, sel.map_or(usize::MAX, |i| i), 0);
    send(h, WM_SETREDRAW, 1, 0);
    unsafe { InvalidateRect(h, null(), 1) };
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT { RECT { left: x, top: y, right: x + w, bottom: y + h } }
fn panels(h: HWND, p: Vec<(RECT, COLORREF, Option<COLORREF>)>) { ui(|u| u.panels.insert(h as usize, p)); unsafe { InvalidateRect(h, null(), 1) }; }

/// The drawing and colors every FreeHand window shares. None when the message is not one of these.
unsafe fn common(h: HWND, m: UINT, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    match m {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(h, &mut ps);
            for (r, fill, edge) in ui(|u| u.panels.get(&(h as usize)).cloned()).unwrap_or_default() {
                FillRect(dc, &r, brush(fill));
                if let Some(e) = edge { FrameRect(dc, &r, brush(e)); }
            }
            EndPaint(h, &ps);
            Some(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
            let st = ui(|u| u.styles.get(&(l as usize)).copied())?;
            SetTextColor(w as HDC, st.fg);
            SetBkColor(w as HDC, st.bg);
            Some(brush(st.bg) as LRESULT)
        }
        WM_SETCURSOR => {
            if ui(|u| u.styles.get(&(w as usize)).is_some_and(|s| s.button)) { SetCursor(LoadCursorW(null_mut(), IDC_HAND)); return Some(1) }
            None
        }
        // A window that comes to the front again gives the keyboard to the control that had it, and so it does after a click on a button.
        WM_ACTIVATE if LOWORD(w as u32) == WA_INACTIVE => { keep_focus(h); None }
        WM_SETFOCUS => {
            let had = GetWindowLongPtrW(h, GWLP_USERDATA) as HWND;
            let to = if IsChild(h, had) != 0 && IsWindowVisible(had) != 0 && IsWindowEnabled(had) != 0 { had }
                else if let Some(m) = ui(|u| u.main).filter(|m| m.hwnd == h) { m.input } else { GetNextDlgTabItem(h, null_mut(), 0) };
            if !to.is_null() && to != h { SetFocus(to); }
            Some(0)
        }
        WM_MEASUREITEM => { let mi = &mut *(l as *mut MEASUREITEMSTRUCT); mi.itemHeight = ui(|u| u.item_h) as u32; Some(1) }
        WM_DRAWITEM => {
            let d = &*(l as *const DRAWITEMSTRUCT);
            let dc = d.hDC;
            let mut r = d.rcItem;
            if d.CtlType == ODT_BUTTON {
                let st = ui(|u| u.styles.get(&(d.hwndItem as usize)).copied())?;
                let pressed = d.itemState & ODS_SELECTED != 0;
                let off = d.itemState & ODS_DISABLED != 0;
                let active = if [NAV, NAV_ACTIVE, ACCENT, ERROR].contains(&st.bg) { GOLD } else { PRESSED };
                FillRect(dc, &r, brush(if pressed { active } else { st.bg }));
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, if off { DISABLED } else if pressed { INK } else { st.fg });
                let old = SelectObject(dc, st.font as _);
                let t = wide(&get_text(d.hwndItem));
                r.left += st.left;
                DrawTextW(dc, t.as_ptr(), -1, &mut r, if st.left > 0 { DT_LEFT } else { DT_CENTER } | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                SelectObject(dc, old);
                return Some(1)
            }
            if d.CtlType == ODT_LISTBOX {
                let sel = d.itemState & ODS_SELECTED != 0 && d.itemID != u32::MAX;
                FillRect(dc, &r, brush(if sel { NAV_ACTIVE } else { NAV }));
                if d.itemID == u32::MAX { return Some(1) }
                let n = SendMessageW(d.hwndItem, LB_GETTEXTLEN, d.itemID as WPARAM, 0).max(0) as usize;
                let mut b = vec![0u16; n + 1];
                SendMessageW(d.hwndItem, LB_GETTEXT, d.itemID as WPARAM, b.as_mut_ptr() as LPARAM);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, SURFACE);
                let old = SelectObject(dc, font(F, 11, false) as _);
                r.left += 3;
                DrawTextW(dc, b.as_ptr(), n as i32, &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                SelectObject(dc, old);
                return Some(1)
            }
            None
        }
        _ => None,
    }
}

// ---- the transcript: a RichEdit with the Tk Text tags of app.py ----
#[repr(C)]
struct CharFormat2 { cbSize: u32, dwMask: u32, dwEffects: u32, yHeight: i32, yOffset: i32, crTextColor: u32, bCharSet: u8, bPitchAndFamily: u8,
    szFaceName: [u16; 32], wWeight: u16, sSpacing: i16, crBackColor: u32, lcid: u32, dwReserved: u32, sStyle: i16, wKerning: u16,
    bUnderlineType: u8, bAnimation: u8, bRevAuthor: u8, bUnderlineColor: u8 }
#[repr(C)]
struct ParaFormat2 { cbSize: u32, dwMask: u32, wNumbering: u16, wEffects: u16, dxStartIndent: i32, dxRightIndent: i32, dxOffset: i32, wAlignment: u16,
    cTabCount: i16, rgxTabs: [i32; 32], dySpaceBefore: i32, dySpaceAfter: i32, dyLineSpacing: i32, sStyle: i16, bLineSpacingRule: u8, bOutlineLevel: u8,
    wShadingWeight: u16, wShadingStyle: u16, wNumberingStart: u16, wNumberingStyle: u16, wNumberingTab: u16, wBorderSpace: u16, wBorderWidth: u16, wBorders: u16 }
const _: () = assert!(std::mem::size_of::<CharFormat2>() == 116 && std::mem::size_of::<ParaFormat2>() == 188);
#[repr(C)]
struct CharRange { min: i32, max: i32 }
#[repr(C)]
struct TextLength { flags: u32, codepage: u32 }
const EM_EXLIMITTEXT: UINT = WM_USER + 53; const EM_EXSETSEL: UINT = WM_USER + 55; const EM_SETBKGNDCOLOR: UINT = WM_USER + 67;
const EM_SETCHARFORMAT: UINT = WM_USER + 68; const EM_SETPARAFORMAT: UINT = WM_USER + 71; const EM_GETTEXTLENGTHEX: UINT = WM_USER + 95;
/// (face, size, bold, color, background) of a tag set. Later Tk tags win: the call headers TranscriptCalls adds,
/// then code over big, err, info, ai and you.
fn look(tags: &[&str], n: i32) -> (&'static str, i32, bool, COLORREF, Option<COLORREF>, i32, i32, i32) {
    let has = |t: &str| tags.contains(&t);
    // adopt(): Consolas at max(8, font size - 1), lmargin 8, spacing1 4, spacing3 2.
    if has("call_hdr") { return (MONO, (n - 1).max(8), false, MUTED, Some(BG), 4, 2, 8) }
    if has("call_hdr_err") { return (MONO, (n - 1).max(8), true, ERROR, Some(BG), 4, 2, 8) }
    if has("code") { return (MONO, n - 1, false, INK, Some(BG), 4, 4, 10) }
    for (t, size, bold, fg) in [("big", n + 10, true, INK), ("err", n - 1, true, ERROR), ("info", n - 1, false, MUTED), ("ai", n - 1, true, INK), ("you", n - 1, true, ACCENT)] {
        if has(t) { return (F, size, bold, fg, None, 12, 5, 0) }
    }
    (F, n, false, INK, None, 0, 0, 0)
}

#[derive(Clone, Copy)]
struct Main {
    hwnd: HWND, logo: HWND, new_project: HWND, import: HWND, move_in: HWND, plabel: HWND, refresh: HWND, projects: HWND, slabel: HWND, plus: HWND, sessions: HWND,
    /// SidebarManager.build_controls, under the project list: Sort on the left, Archived and Hidden on the right.
    sort: HWND, show_hidden: HWND, show_archived: HWND,
    export: HWND, keys: HWND, settings: HWND, vm: HWND, title: HWND, shell: HWND, memory: HWND, models: HWND, effort: HWND, transcript: HWND,
    input: HWND, action: HWND, status: HWND, meter: HWND, tools: HWND, size: i32,
    /// "Project CLIs", above "Export project…". Null in a build without the cli module, as app.py leaves the button out.
    cli: HWND,
}
const ID_NEW: i32 = 100; const ID_IMPORT: i32 = 101; const ID_REFRESH: i32 = 102; const ID_PROJECTS: i32 = 103; const ID_PLUS: i32 = 104;
const ID_SESSIONS: i32 = 105; const ID_EXPORT: i32 = 106; const ID_KEYS: i32 = 107; const ID_SETTINGS: i32 = 108; const ID_SHELL: i32 = 109;
const ID_MEMORY: i32 = 110; const ID_MODELS: i32 = 111; const ID_EFFORT: i32 = 112; const ID_ACTION: i32 = 113; const ID_TOOLS: i32 = 114;
const ID_INPUT: i32 = 115; const ID_TRANSCRIPT: i32 = 116; const ID_SORT: i32 = 117; const ID_CLI: i32 = 118;
const ID_SHOW_HIDDEN: i32 = 119; const ID_SHOW_ARCHIVED: i32 = 120; const ID_MOVE: i32 = 121;
const WM_OPEN: UINT = WM_APP + 1;

fn listbox(p: HWND, id: i32) -> HWND {
    styled(make(p, "LISTBOX", "", LBS_NOTIFY | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT | WS_TABSTOP, id),
           Style { fg: SURFACE, bg: NAV, font: font(F, 11, false), left: 0, button: false })
}
/// App._setup: the slate navigation on the left, the chat on the right.
fn build_main(h: HWND) -> Main {
    let b = bold10();
    let small = font(F, 9, false);
    let section = font(F, 8, true);
    let m = Main {
        hwnd: h,
        logo: label(h, 150, "Baryframe", font(F, 17, true), SURFACE, NAV),
        new_project: button(h, ID_NEW, "＋  New project", b, NAV_ACTIVE, SURFACE, 0),
        import: button(h, ID_IMPORT, "Import folder…", b, NAV, NAV_MUTED, 0),
        move_in: button(h, ID_MOVE, "Move folder in…", b, NAV, NAV_MUTED, 0),
        plabel: label(h, 151, "PROJECTS", section, NAV_MUTED, NAV),
        refresh: button(h, ID_REFRESH, "Refresh", font(F, 9, true), NAV, SURFACE, 0),
        projects: listbox(h, ID_PROJECTS),
        sort: button(h, ID_SORT, "Sort: Recent", font(F, 8, false), NAV, NAV_MUTED, 0),
        show_hidden: button(h, ID_SHOW_HIDDEN, "Hidden", font(F, 8, false), NAV, NAV_MUTED, 0),
        show_archived: button(h, ID_SHOW_ARCHIVED, "Archived", font(F, 8, false), NAV, NAV_MUTED, 0),
        slabel: label(h, 152, "SESSIONS", section, NAV_MUTED, NAV),
        plus: button(h, ID_PLUS, "＋", b, NAV, SURFACE, 0),
        sessions: listbox(h, ID_SESSIONS),
        cli: if crate::features::present("cli") { button(h, ID_CLI, "Project CLIs", b, NAV, SURFACE, 10) } else { null_mut() },
        export: button(h, ID_EXPORT, "Export project…", b, NAV, SURFACE, 10),
        keys: button(h, ID_KEYS, "Models & keys", b, NAV, SURFACE, 10),
        settings: button(h, ID_SETTINGS, "Settings", b, NAV, SURFACE, 10),
        vm: label(h, 153, "○  VM asleep", small, NAV_MUTED, NAV),
        title: label(h, 154, "", font(F, 16, true), INK, BG),
        shell: button(h, ID_SHELL, "Shell", b, BG, INK, 0),
        memory: button(h, ID_MEMORY, "Memory", b, BG, INK, 0),
        models: combo(h, ID_MODELS, font(F, 10, false)),
        effort: combo(h, ID_EFFORT, font(F, 10, false)),
        transcript: make(h, "RICHEDIT50W", "", ES_MULTILINE | ES_READONLY | WS_VSCROLL | ES_AUTOVSCROLL | ES_NOHIDESEL, ID_TRANSCRIPT),
        input: edit(h, ID_INPUT, "", font(F, 11, false), ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN),
        action: button(h, ID_ACTION, "Send  ↑", b, ACCENT, SURFACE, 0),
        status: label(h, 155, IDLE, small, MUTED, SURFACE),
        meter: label(h, 156, "", small, MUTED, BG),
        tools: button(h, ID_TOOLS, "Hide tools", b, BG, INK, 0),
        size: 11,
    };
    send(m.transcript, EM_EXLIMITTEXT, 0, -1);
    send(m.transcript, EM_SETBKGNDCOLOR, 0, SURFACE as LPARAM);
    send(m.transcript, WM_SETFONT, font(F, 11, false) as WPARAM, 0);
    m
}
fn layout_main(m: &Main) {
    let (w, hh) = client(m.hwnd);
    if w == 0 || hh == 0 { return }
    let lh = |f: HFONT| metrics(f).1;
    let (l8, l9) = (lh(font(F, 8, true)), lh(font(F, 9, false)));
    let item_h = ui(|u| u.item_h);
    // Navigation, top down: logo, project buttons, PROJECTS, its list, SESSIONS; the bottom buttons and the VM line from below.
    let mut y = 14;
    let h17 = lh(font(F, 17, true));
    place(m.logo, 14, y, 180, h17);
    y += h17 + 12;
    let (_, bh) = bsize(m.new_project, 10, 7);
    place(m.new_project, 14, y, 180, bh);
    y += bh + 2;
    place(m.import, 14, y, 180, bh);
    y += bh + 2;
    place(m.move_in, 14, y, 180, bh);
    y += bh + 14;
    let (rw, rh) = bsize(m.refresh, 4, 2);
    let row = rh.max(l8);
    place(m.plabel, 16, y + (row - l8) / 2, 120, l8);
    place(m.refresh, 208 - 16 - rw, y + (row - rh) / 2, rw, rh);
    y += row + 5;
    // The bottom buttons and the VM line are placed from below. Six projects show, or fewer in a low window, so that the
    // chats under them keep about three rows.
    let sh = lh(bold10()) + 14;
    let (pw, ph) = bsize(m.plus, 4, 7);
    let row = ph.max(l8);
    let vmh = 2 * l9;
    let vy = hh - 13 - vmh;
    let below: Vec<HWND> = [m.cli, m.export, m.keys, m.settings].into_iter().filter(|b| !b.is_null()).collect();
    let top = vy - 13 - below.len() as i32 * bh;
    let rows = ((top - y - (sh + 8 + row + 1)) / item_h.max(1) - 3).clamp(2, 6);
    place(m.projects, 15, y, 178, rows * item_h);
    y += rows * item_h;
    // The controls bar in the fixed 208 px nav: Sort on the left, Hidden on the right, Archived halfway between them. In Python's bold 10 pt
    // they ask for more than there is, and the packer cuts letters off the last one. In 8 pt all three fit, with both ticks too.
    let (sw, hw) = (bsize(m.sort, 0, 7).0, bsize(m.show_hidden, 0, 7).0);
    let room = 196 - hw - (12 + sw);
    let aw = bsize(m.show_archived, 0, 7).0.min(room.max(0));
    place(m.sort, 12, y, sw, sh);
    place(m.show_archived, 12 + sw + (room - aw) / 2, y, aw, sh);
    place(m.show_hidden, 196 - hw, y, hw, sh);
    y += sh + 8;
    place(m.slabel, 16, y + (row - l8) / 2, 120, l8);
    place(m.plus, 208 - 16 - pw, y, pw, ph);
    y += row + 1;
    place(m.vm, 19, vy, 186, vmh);
    for (i, b) in below.into_iter().enumerate() { place(b, 10, top + i as i32 * bh, 188, bh) }
    place(m.sessions, 15, y, 178, top - y);
    // The chat: title with Shell and Memory, the two menus, the transcript, and the input box above the meter row.
    let (x0, x1) = (208 + 24, w - 24);
    let bw = x1 - x0;
    let (mw, mh) = bsize(m.memory, 10, 7);
    let (sw, _) = bsize(m.shell, 10, 7);
    place(m.memory, x1 - mw, 16, mw, mh);
    place(m.shell, x1 - mw - sw, 16, sw, mh);
    let h16 = lh(font(F, 16, true));
    let toph = mh.max(h16);
    place(m.title, x0, 16 + (toph - h16) / 2, bw - mw - sw - 8, h16);
    let y = 16 + toph + 6;
    let (cw, _) = metrics(font(F, 10, false));
    let mw2 = 28 * cw + 26;
    place(m.models, x0, y, mw2, 320);
    place(m.effort, x0 + mw2 + 8, y, 15 * cw + 26, 240);
    let ytr = y + height(m.models) + 10;
    let (tw, th) = bsize(m.tools, 4, 7);
    let rowy = hh - 16 - th;
    place(m.tools, x1 - tw, rowy, tw, th);
    place(m.meter, x0, rowy + (th - l9) / 2, bw - tw - 8, l9);
    let inh = 3 * lh(font(F, m.size, false));
    let (aw, ah) = bsize(m.action, 21, 7);
    let fh = 1 + 10 + inh + 10 + ah + 8 + 1;
    let fy = rowy - fh;
    place(m.input, x0 + 13, fy + 11, bw - 26, inh);
    let ay = fy + 11 + inh + 10;
    place(m.action, x1 - 9 - aw, ay, aw, ah);
    place(m.status, x0 + 13, ay + (ah - l9) / 2, bw - aw - 40, l9);
    place(m.transcript, x0, ytr, bw, fy - 10 - ytr);
    let (tw2, th2) = client(m.transcript);
    let mut inner = RECT { left: 16, top: 12, right: tw2 - 16, bottom: th2 - 12 };
    send(m.transcript, EM_SETRECT, 0, &mut inner as *mut RECT as LPARAM);
    panels(m.hwnd, vec![(rect(0, 0, 208, hh), NAV, None), (rect(x0, fy, bw, fh), SURFACE, Some(HAIR))]);
}

/// The App's window. Keeps what it wrote (deskui::Transcript) so calls, Hide tools and font changes can lay the
/// transcript out again. The call header ranges live in Ui.call_heads for the click and the hand cursor.
struct WinView { m: Main, t: crate::deskui::Transcript, at_start: bool,
    // RichEdit offset for a last drawn call beginning at a paragraph boundary.
    // Text or a subsequent segment invalidates it; all other cases use the existing full rebuild.
    tail_call: Option<(usize,i32)> }
/// RichEdit's character count, the offset the next append starts at.
fn rich_end(re: HWND) -> i32 {
    let mut len = TextLength { flags: 2 | 8, codepage: 1200 };
    send(re, EM_GETTEXTLENGTHEX, &mut len as *mut TextLength as WPARAM, 0) as i32
}
static TRANSCRIPT_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// The hand cursor over a call header, as TranscriptCalls binds <Enter> and <Leave> on the header tag.
fn subclass_transcript(re: HWND) {
    let old = unsafe { SetWindowLongPtrW(re, GWLP_WNDPROC, transcript_proc as usize as isize) };
    TRANSCRIPT_PROC.store(old, std::sync::atomic::Ordering::Relaxed);
}
unsafe extern "system" fn transcript_proc(h: HWND, m: UINT, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_SETCURSOR && LOWORD(l as u32) as LRESULT == HTCLIENT {
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        ScreenToClient(h, &mut p);
        // RichEdit EM_CHARFROMPOS takes a POINTL and returns a full character offset.
        let pos = SendMessageW(h, WM_USER + 39, 0, &mut p as *mut POINT as LPARAM) as i32;
        let on_header = UI.with(|u| u.try_borrow().is_ok_and(|u| u.call_heads.iter().any(|(a, b, _)| *a <= pos && pos < *b)));
        if on_header { SetCursor(LoadCursorW(null_mut(), IDC_HAND)); return 1 }
    }
    let old: WNDPROC = std::mem::transmute(TRANSCRIPT_PROC.load(std::sync::atomic::Ordering::Relaxed));
    CallWindowProcW(old, h, m, w, l)
}
impl WinView {
    /// Put one segment on screen at the end, noting where a call's header landed.
    fn draw(&mut self, index: usize) {
        let WinView { m, t, at_start, tail_call } = self;
        *tail_call=if *at_start && matches!(t.segs.get(index),Some(crate::deskui::Segment::Call(_))) {
            Some((index,rich_end(m.transcript)))
        } else {None};
        for (text, tags, header) in t.pieces(index) {
            let start = rich_end(m.transcript);
            append_rich(m, at_start, &text, &tags);
            if header { let end = rich_end(m.transcript); ui(|u| u.call_heads.push((start, end, index))) }
        }
    }
    fn scroll(&self) { send(self.m.transcript, WM_VSCROLL, SB_BOTTOM as WPARAM, 0); }
}
fn append_rich(m: &Main, at_start: &mut bool, t: &str, tags: &[&'static str]) {
    {
        let re = m.transcript;
        let (face, size, bold, fg, bg, before, after, indent) = look(tags, m.size);
        let dpi = ui(|u| u.dpi).max(1);
        let tw = |px: i32| px * 1440 / dpi;
        let mut cf: CharFormat2 = unsafe { std::mem::zeroed() };
        cf.cbSize = 116;
        cf.dwMask = 1 | 0x4000_0000 | 0x8000_0000 | 0x2000_0000 | 0x0400_0000;
        cf.dwEffects = if bold { 1 } else { 0 } | if bg.is_none() { 0x0400_0000 } else { 0 };
        cf.yHeight = size * 20;
        cf.crTextColor = fg;
        cf.crBackColor = bg.unwrap_or(0);
        for (i, c) in face.encode_utf16().take(31).enumerate() { cf.szFaceName[i] = c }
        let mut pf: ParaFormat2 = unsafe { std::mem::zeroed() };
        pf.cbSize = 188;
        pf.dwMask = 1 | 4 | 0x40 | 0x80;
        pf.dxStartIndent = tw(indent);
        pf.dySpaceBefore = tw(before);
        pf.dySpaceAfter = tw(after);
        let mut len = TextLength { flags: 2 | 8, codepage: 1200 };
        let end = send(re, EM_GETTEXTLENGTHEX, &mut len as *mut TextLength as WPARAM, 0) as i32;
        let mut cr = CharRange { min: end, max: end };
        send(re, EM_SETREADONLY, 0, 0);
        send(re, EM_EXSETSEL, 0, &mut cr as *mut CharRange as LPARAM);
        if *at_start { send(re, EM_SETPARAFORMAT, 0, &mut pf as *mut ParaFormat2 as LPARAM); }
        send(re, EM_SETCHARFORMAT, 1, &mut cf as *mut CharFormat2 as LPARAM);
        send(re, EM_REPLACESEL, 0, wide(t).as_ptr() as LPARAM);
        send(re, EM_SETREADONLY, 1, 0);
        *at_start = t.ends_with('\n');
    }
}
impl WinView {
    fn rebuild(&mut self) {
        let re = self.m.transcript;
        send(re, WM_SETREDRAW, 0, 0);
        send(re, EM_SETREADONLY, 0, 0);
        set_text(re, "");
        self.at_start = true;
        self.tail_call=None;
        ui(|u| u.call_heads.clear());
        for i in 0..self.t.segs.len() { self.draw(i) }
        send(re,EM_SETREADONLY,1,0);
        send(re, WM_SETREDRAW, 1, 0);
        unsafe { InvalidateRect(re, null(), 1) };
        self.scroll();
    }
    /// The usual tool result updates only the final call. Redraw that block from its known
    /// paragraph boundary, retaining every prior segment and header offset. Fallback for any
    /// earlier call, unknown range, or non-paragraph boundary uses the prior full renderer.
    fn redraw_call(&mut self,index:usize) {
        let Some((tail,start))=self.tail_call else {self.rebuild();return};
        let re=self.m.transcript;
        let end=rich_end(re);
        if tail!=index || self.t.segs.len().checked_sub(1)!=Some(index) || start<0 || start>end {
            self.rebuild();return
        }
        send(re,WM_SETREDRAW,0,0);
        send(re,EM_SETREADONLY,0,0);
        let mut cr=CharRange{min:start,max:end};
        send(re,EM_EXSETSEL,0,&mut cr as *mut CharRange as LPARAM);
        send(re,EM_REPLACESEL,0,wide("").as_ptr() as LPARAM);
        self.at_start=true;
        self.tail_call=None;
        ui(|u|u.call_heads.retain(|(_,_,i)|*i!=index));
        self.draw(index);
        send(re,EM_SETREADONLY,1,0);
        send(re,WM_SETREDRAW,1,0);
        unsafe{InvalidateRect(re,null(),1)};
        self.scroll();
    }
    fn relayout(&self) { ui(|u| u.main = Some(self.m)); layout_main(&self.m) }
}
impl View for WinView {
    fn write(&mut self, t: &str, tags: &[&'static str]) {
        let i = self.t.write(t, tags);
        self.draw(i);
        self.scroll();
    }
    fn call_start(&mut self,c:crate::deskui::Call){
        let i = self.t.call_start(c);
        self.draw(i);
        self.scroll();
    }
    // A result lands inside its call's block, so the transcript is laid out again (once at the end of a replay).
    fn call_result(&mut self,id:&str,content:&str,shown:&str,failed:bool,replay:bool){
        match self.t.call_result(id, content, shown, failed) {
            Some(index) => if !replay { self.redraw_call(index) },
            None => { let i = self.t.segs.len() - 1; self.draw(i); self.scroll() }
        }
    }
    fn replay_done(&mut self){if self.t.has_calls(){self.rebuild()}}
    fn click_call(&mut self,pos:i32)->bool{
        let Some(index)=ui(|u|u.call_heads.iter().find(|(a,b,_)|*a<=pos && pos<*b).map(|h|h.2)) else{return false};
        if self.t.toggle(index).is_none() { return false }
        // Keep the reader where they are: EM_GETSCROLLPOS before, EM_SETSCROLLPOS after.
        let mut pt=POINT{x:0,y:0};
        send(self.m.transcript,WM_USER+221,0,&mut pt as *mut POINT as LPARAM);
        self.rebuild();
        send(self.m.transcript,WM_USER+222,0,&mut pt as *mut POINT as LPARAM);
        true
    }
    fn clear(&mut self) { self.t = crate::deskui::Transcript { hidden: self.t.hidden, ..Default::default() }; self.rebuild() }
    fn status(&mut self, t: &str) { set_text(self.m.status, t) }
    fn meter(&mut self, t: &str) { set_text(self.m.meter, t) }
    fn vm(&mut self, t: &str) { set_text(self.m.vm, t) }
    fn title(&mut self, t: &str) { set_text(self.m.title, t) }
    fn projects(&mut self, rows: &[String], sel: Option<usize>) { fill_list(self.m.projects, rows, sel) }
    fn chats(&mut self, rows: &[String], sel: Option<usize>) { fill_list(self.m.sessions, rows, sel) }
    fn face(&mut self, working: bool, can_stop: bool) {
        ui(|u| u.working = working);
        set_text(self.m.action, if working { "Stop" } else { "Send  ↑" });
        restyle(self.m.action, |s| s.bg = if working { ERROR } else { ACCENT });
        enable(self.m.action, !working || can_stop);
        enable(self.m.models, !working);
        if working { enable(self.m.effort, false) }
        self.relayout();
    }
    fn models(&mut self, labels: &[String], selected: &str) { fill_combo(self.m.models, labels, selected) }
    // Either list: new models fill the effort list again too.
    fn choosing(&self) -> bool { dropped(self.m.models) || dropped(self.m.effort) }
    fn effort(&mut self, values: &[String], level: &str, enabled: bool) {
        let list = self.m.effort;
        // Also asked for when a VM has gone to sleep or a turn elsewhere has ended. A list the owner is reading is left alone.
        if dropped(list) && (0..send(list, CB_GETCOUNT, 0, 0)).map(|i| combo_row(list, i)).eq(values.iter().cloned()) { return }
        fill_combo(list, values, level);
        enable(list, enabled)
    }
    fn input(&self) -> String { get_text(self.m.input) }
    /// App.grabbed: a window is open or about to open, or one of the two lists is, since Tk's drop-downs take the grab too.
    fn scheduling_blocked(&self) -> bool { ui(|u| u.modal > 0 || !u.pending.is_empty()) || self.choosing() }
    fn status_text(&self) -> String { get_text(self.m.status) }
    fn meter_text(&self) -> String { get_text(self.m.meter) }
    fn vm_text(&self) -> String { get_text(self.m.vm) }
    fn clear_input(&mut self) { set_text(self.m.input, "") }
    fn tools(&mut self, hidden: bool) {
        self.t.tools(hidden);
        set_text(self.m.tools, if hidden { "Show tools" } else { "Hide tools" });
        self.rebuild();
        self.relayout();
    }
    fn font(&mut self, size: i64) {
        let n = size.clamp(6, 40) as i32;
        if n == self.m.size { return }
        self.m.size = n;
        send(self.m.input, WM_SETFONT, font(F, n, false) as WPARAM, 1);
        send(self.m.transcript, WM_SETFONT, font(F, n, false) as WPARAM, 0);
        self.rebuild();
        self.relayout();
    }
    fn info(&mut self, title: &str, t: &str) { message(self.m.hwnd, t, title, MB_OK | MB_ICONINFORMATION); }
    fn error(&mut self, t: &str) { message(self.m.hwnd, t, "Baryframe", MB_OK | MB_ICONERROR); }
    fn open(&mut self, d: Dialog) { ui(|u| u.pending.push(d)); unsafe { PostMessageW(self.m.hwnd, WM_OPEN, 0, 0) }; }
    fn destroy(&mut self) { unsafe { DestroyWindow(self.m.hwnd) }; }
}

/// build_controls' sync(): the labels and colors follow the saved sidebar state.
fn sync_sidebar_bar() {
    let (Some(m), Some(st)) = (ui(|u| u.main), with_app(|a| crate::sidebar::State::load(&a.config))) else { return };
    set_text(m.sort, if st.sort == "name" { "Sort: Name" } else { "Sort: Recent" });
    for (b, on, text) in [(m.show_hidden, st.show_hidden, "Hidden"), (m.show_archived, st.show_archived, "Archived")] {
        set_text(b, &if on { format!("{text} ✓") } else { text.to_string() });
        restyle(b, |s| s.fg = if on { SURFACE } else { NAV_MUTED });
    }
    layout_main(&m);
}
fn pick(ctl: HWND) -> Option<usize> { let i = send(ctl, LB_GETCURSEL, 0, 0); if i < 0 { None } else { Some(i as usize) } }
/// Whether an open list is closing without a choice. Win32 reports one also when only the mouse is taken from the list: a message box
/// opens, the list is switched off, the owner goes to another program. After a key the list still has the mouse, after a click it has not.
/// A closed list sends the same two codes: when a turn of the wheel changes it, and whenever the focus leaves it.
fn given_up(list: HWND, code: u16) -> bool {
    if !dropped(list) { return false }
    let mut parts: COMBOBOXINFO = unsafe { std::mem::zeroed() };
    parts.cbSize = std::mem::size_of::<COMBOBOXINFO>() as u32;
    let mouse = unsafe { GetComboBoxInfo(list, &mut parts) != 0 && GetCapture() == parts.hwndList };
    code == CBN_SELENDCANCEL || code == CBN_SELENDOK && !mouse && !ui(|u| u.click)
}
/// Whether the owner has chosen in a drop-down list. Win32 reports each row the arrow keys pass in an open list. As in Tk, the owner has
/// chosen once the list closes on a row, and a list closed without a choice shows the old one again.
fn chose(list: HWND, code: u16) -> bool {
    match code {
        CBN_DROPDOWN => {
            let row = send(list, CB_GETCURSEL, 0, 0);
            ui(|u| u.opened = (row, false));
            false
        }
        CBN_SELENDOK | CBN_SELENDCANCEL if dropped(list) => {
            let chosen = !given_up(list, code);
            let row = ui(|u| { u.opened.1 = chosen; u.shut = true; u.opened.0 });
            if !chosen { send(list, CB_SETCURSEL, row as WPARAM, 0); }
            false
        }
        CBN_CLOSEUP => ui(|u| std::mem::take(&mut u.opened.1)),
        // One that comes as the list closes says nothing new.
        CBN_SELCHANGE => !dropped(list) && !ui(|u| u.shut),
        _ => false,
    }
}
/// The model and effort lists of the main window.
fn list_event(id: i32, code: u16, ctl: HWND) {
    // This can fill the list again, so it comes before the list's row is noted.
    if id == ID_MODELS && code == CBN_DROPDOWN { with_app(|a| a.check_model_lists()); }
    if !chose(ctl, code) { return }
    let t = combo_text(ctl);
    with_app(|a| if id == ID_MODELS { a.choose(&t) } else { a.pick_effort(&t) });
}
fn main_command(id: i32, code: u16, ctl: HWND) {
    let click = code == BN_CLICKED as u16;
    let Some(m) = ui(|u| u.main) else { return };
    let main = m.hwnd;
    // Only buttons send this one. What is typed next is meant for the input box.
    if click { unsafe { SetFocus(m.input) }; }
    match id {
        ID_NEW if click => { if with_app(|a| !a.held()) == Some(true) { name_dialog(None) } }
        ID_IMPORT if click => import_folder(main),
        ID_MOVE if click => move_folder(main),
        ID_REFRESH if click => { with_app(|a| a.rescan()); }
        ID_SORT | ID_SHOW_HIDDEN | ID_SHOW_ARCHIVED if click => {
            with_app(|a| a.sidebar_toggle(match id { ID_SORT => "sort", ID_SHOW_HIDDEN => "hidden", _ => "archived" }));
            sync_sidebar_bar();
        }
        ID_PROJECTS if code == LBN_SELCHANGE as u16 => { if let Some(i) = pick(ctl) { with_app(|a| a.pick_project(i)); } }
        ID_PLUS if click => { with_app(|a| a.new_chat()); }
        ID_SESSIONS if code == LBN_SELCHANGE as u16 => { if let Some(i) = pick(ctl) { with_app(|a| a.pick_chat(i)); } }
        ID_CLI if click => { with_app(|a| a.cli_window()); }
        ID_EXPORT if click => export_project(main),
        ID_KEYS if click => { with_app(|a| a.settings(None)); }
        ID_SETTINGS if click => { with_app(|a| a.console()); }
        ID_SHELL if click => { with_app(|a| a.shell()); }
        ID_MEMORY if click => { with_app(|a| a.memory()); }
        ID_MODELS | ID_EFFORT => list_event(id, code, ctl),
        ID_ACTION if click => { if ui(|u| u.working) { with_app(|a| a.stop()); } else { with_app(|a| a.send()); } }
        ID_TOOLS if click => { with_app(|a| a.toggle_tools()); }
        _ => {}
    }
}
/// App.project_menu: SidebarManager.context_menu (Rename…, Set group…, Remove from group when grouped, Hide or Show
/// in sidebar), then Archive or Restore and Move to trash…. The row is the nearest one to the click, as Tk's
/// nearest(); a group heading gets no menu. The keyboard's menu key opens it on the selected row.
unsafe fn projects_menu(h: HWND, list: HWND, at: LPARAM) {
    let mut p=POINT{x:(LOWORD(at as u32) as i16) as i32,y:(HIWORD(at as u32) as i16) as i32};
    let row=if at == -1 {
        let Some(row)=pick(list) else { return };
        let mut rect:RECT=std::mem::zeroed();
        if send(list,LB_GETITEMRECT,row,&mut rect as *mut RECT as LPARAM)<0{return}
        p=POINT{x:rect.left+10,y:rect.bottom};
        ClientToScreen(list,&mut p);
        row
    } else {
        let mut local=p;
        ScreenToClient(list,&mut local);
        let hit=send(list,LB_ITEMFROMPOINT,0,(((local.y as u32)&0xffff)<<16|((local.x as u32)&0xffff)) as LPARAM);
        LOWORD(hit as u32) as usize
    };
    let Some((folder,name,archived))=with_app(|a|a.project_row(row)).flatten() else { return };
    let Some(st)=with_app(|a|crate::sidebar::State::load(&a.config))else{return};
    let id=folder.file_name().and_then(|x|x.to_str()).unwrap_or("").to_string();
    let group=st.groups.get(&id).cloned().unwrap_or_default();
    let menu=CreatePopupMenu();
    if menu.is_null(){return}
    let menu_item=|id,text:&str|{AppendMenuW(menu,MF_STRING,id,wide(text).as_ptr());};
    menu_item(1,"Rename…");
    menu_item(2,"Set group…");
    if !group.is_empty(){menu_item(3,"Remove from group");}
    menu_item(4,if st.hidden.contains(&id){"Show in sidebar"}else{"Hide from sidebar"});
    if crate::features::present("lifecycle"){
        AppendMenuW(menu,MF_SEPARATOR,0,null());
        menu_item(5,if archived{"Restore"}else{"Archive"});
        menu_item(6,"Move to trash…");
    }
    ui(|u|u.modal+=1);
    let selected=TrackPopupMenu(menu,TPM_RETURNCMD|TPM_RIGHTBUTTON,p.x,p.y,0,h,null());
    DestroyMenu(menu);
    ui(|u|u.modal-=1);
    match selected {
        1=>project_label_dialog(folder,false,&name),
        2=>project_label_dialog(folder,true,&group),
        3=>{with_app(|a|a.sidebar_change(|s|{s.groups.remove(&id);}));}
        4=>{with_app(|a|a.sidebar_change(|s|{if !s.hidden.remove(&id){s.hidden.insert(id);}}));}
        5|6=>{
            if with_app(|a|a.lifecycle_busy())!=Some(false){return}
            if selected==6{project_trash_dialog(folder,&name);return}
            if !archived{
                let text=format!("Archive \"{name}\"?\n\nIts ID, VM disk, chats, evidence and settings are kept. Its timers are paused and do not run. \
                                  Restore brings it back with timers still paused.");
                ui(|u|u.modal+=1);
                let ok=message(h,&text,"Archive project",MB_OKCANCEL|MB_ICONQUESTION)==IDOK;
                ui(|u|u.modal-=1);
                if !ok{return}
            }
            with_app(|a|a.project_action(if archived{"restore"}else{"archive"},folder,None));
        }
        _=>{}
    }
}
unsafe extern "system" fn main_proc(h: HWND, m: UINT, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(r) = common(h, m, w, l) { return r }
    match m {
        WM_SIZE => { if let Some(mm) = ui(|u| u.main) { layout_main(&mm) } 0 }
        WM_GETMINMAXINFO => {
            let mut r = rect(0, 0, 850, 560);
            AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, 0, 0);
            let mi = &mut *(l as *mut MINMAXINFO);
            mi.ptMinTrackSize = POINT { x: r.right - r.left, y: r.bottom - r.top };
            0
        }
        WM_COMMAND => { main_command(LOWORD(w as u32) as i32, HIWORD(w as u32), l as HWND); 0 }
        WM_CONTEXTMENU if ui(|u|u.main.is_some_and(|m|m.projects==w as HWND)) => { projects_menu(h,w as HWND,l); 0 }
        WM_TIMER if w == 1 => { with_app(|a| a.poll()); 0 }
        WM_TIMER if w == 2 => { KillTimer(h, 2); open_pending(); 0 }
        WM_OPEN => { open_pending(); 0 }
        WM_CLOSE => {
            let quit = with_app(|a| a.quit());
            if quit.is_none() && APP.with(|a| a.try_borrow().is_ok_and(|g| g.is_none())) { DestroyWindow(h); }
            0
        }
        WM_DESTROY => { KillTimer(h, 1); PostQuitMessage(0); 0 }
        _ => DefWindowProcW(h, m, w, l),
    }
}

// ---- dialogs (App.dialog: owned by the main window, which is disabled while a modal one is open) ----
fn dialog(kind: Kind, title: &str, w: i32, h: i32, dx: i32, dy: i32, modal: bool) -> HWND {
    let main = main_hwnd();
    let mut pt = POINT { x: 0, y: 0 };
    let style = WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN;
    let mut r = rect(0, 0, w, h);
    unsafe { ClientToScreen(main, &mut pt); AdjustWindowRectEx(&mut r, style, 0, 0) };
    let d = unsafe { CreateWindowExW(0, wide("BaryframeDialog").as_ptr(), wide(title).as_ptr(), style, (pt.x + dx).max(0), (pt.y + dy).max(0),
                                     r.right - r.left, r.bottom - r.top, main, null_mut(), hinst(), null_mut()) };
    ui(|u| { u.dialogs.insert(d as usize, Dlg { kind, modal }); if modal { u.modal += 1 } });
    if modal { enable(main, false) }
    d
}
fn reveal(d: HWND, focus: HWND) { layout_dialog(d); unsafe { SetWindowLongPtrW(d, GWLP_USERDATA, focus as isize); ShowWindow(d, SW_SHOW); SetFocus(focus) }; }
fn close_dialog(d: HWND) {
    let from = kind(d);
    match &from {
        Some(Kind::Settings(c)) => c.closing.set(true),
        Some(Kind::Compaction(memory)) => enable(*memory as HWND, true),
        _ => {}
    }
    if ui(|u| u.dialogs.get(&(d as usize)).is_some_and(|x| x.modal) && u.modal == 1) { enable(main_hwnd(), true) }
    unsafe { DestroyWindow(d) };
    // What is typed next is meant for the window underneath.
    let next = match from {
        Some(Kind::Compaction(memory)) => item(memory as HWND, M_BOX),
        _ => ui(|u| u.main.filter(|_| u.modal <= 0)).map_or(null_mut(), |m| m.input),
    };
    if !next.is_null() { unsafe { SetFocus(next) }; }
}
fn kind(d: HWND) -> Option<Kind> { ui(|u| u.dialogs.get(&(d as usize)).map(|x| x.kind.clone())) }
fn open_pending() {
    if APP.with(|a| a.try_borrow_mut().is_err()) { unsafe { SetTimer(main_hwnd(), 2, 50, None) }; return }
    for d in ui(|u| std::mem::take(&mut u.pending)) {
        match d {
            Dialog::Keys(p) => keys_dialog(p),
            Dialog::Settings(first) => console_dialog(&first),
            Dialog::Shell => shell_dialog(),
            Dialog::Evidence { name, adding } => evidence_dialog(name, adding),
            Dialog::Memory { text, hint, editable } => memory_dialog(&text, &hint, editable),
            Dialog::Cli { tools, tool, model } => cli_dialog(&tools, &tool, model),
            Dialog::Original { folder, src } => original_dialog(folder, &src),
        }
    }
}
/// A bold label of Tk width 10 at the start of a Connections row.
fn lw() -> i32 { 10 * metrics(font(F, 10, true)).0 + 4 }
fn entry_h() -> i32 { metrics(font(F, 11, false)).1 + 12 }

// Connections (connections.py). What is on screen goes to App.connection as one Form.
const K_TITLE: i32 = 200; const K_POLICY: i32 = 201; const K_PLABEL: i32 = 202; const K_PROVIDER: i32 = 203; const K_TARGET: i32 = 204;
const K_KLABEL: i32 = 205; const K_KEY: i32 = 206; const K_LOAD: i32 = 207; const K_DELETE: i32 = 208; const K_INFO: i32 = 209;
const K_FLABEL: i32 = 210; const K_FILTER: i32 = 211; const K_ALL: i32 = 212; const K_LIST: i32 = 213; const K_DEFAULTS: i32 = 214;
const K_ELABEL: i32 = 215; const K_EFFORT: i32 = 216; const K_OLABEL: i32 = 217; const K_OUTPUT: i32 = 218; const K_AUTO: i32 = 219;
const K_DETAILS: i32 = 220; const K_NOTE: i32 = 221; const K_MLABEL: i32 = 222; const K_MODEL: i32 = 223; const K_USE: i32 = 224;
const K_COMP_NAME: i32 = 225; const K_COMP_URL: i32 = 226; const K_COMP_FMT: i32 = 227;
/// The labels in front of the name and the format, or of Bedrock's way in and region, and the one in front of the address.
const K_COMP_NAME_L: i32 = 228; const K_COMP_FMT_L: i32 = 230; const K_COMP_URL_L: i32 = 229;
const K_LOGIN: i32 = 231; const K_AUTH: i32 = 232; const K_PROFILE: i32 = 233; const K_REGION: i32 = 234;
/// Posted to the window when its key box has taken something from the clipboard.
const WM_PASTED: UINT = WM_APP + 2;
const NEW_SAVED: &str = "+ New saved connection";
/// The two ways into Bedrock.
const WAYS: [&str; 2] = ["AWS profile", "API key"];
type Models = serde_json::Map<String, V>;
/// A list being loaded, the connection it is asked from, and whether that one's key was typed just now.
struct Load { list: mpsc::Receiver<Result<Models, String>>, from: catalog::Params, typed: bool, route: model_discovery::Route }
struct Keys { k: RefCell<KeysData>, load: RefCell<Option<Load>> }
/// current and mid are the main window's connection and model, way is Bedrock's way in on screen, and effort is what was offered for the model
/// on screen. revision counts the changes to the connection's fields, and failed is the count at which its list could not be loaded.
#[derive(Default)]
struct KeysData { name: String, way: String, current: String, mid: String, pool: Models, cfg: V, visible: Vec<String>, effort: String, revision: u64, failed: Option<u64> }
/// Connections._rebuild_providers: each entry of the provider list, and the connection it stands for. "Saved:" alone is one being made.
fn keys_offers(cfg: &V) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = provider::names().into_iter().map(|(name, shown)| (shown.into(), name.into())).collect();
    if crate::features::present("provider_store") && crate::features::present("alternate") {
        out.extend(store::list_connections(cfg).into_iter().filter_map(|(n, _)| Some((format!("Saved · {n}"), store::provider_id(&n).ok()?))));
        out.push((NEW_SAVED.into(), store::PREFIX.into()));
    }
    out
}
fn keys_dialog(provider: Option<String>) {
    let Some((cfg, selected)) = with_app(|a| (a.config.clone(), a.selected.clone())) else { return };
    let (current, mid) = provider::resolve(&cfg, &selected).unwrap_or_else(|| ("Anthropic".into(), String::new()));
    let way = WAYS[(provider::bedrock_auth(&cfg) == "api_key") as usize];
    let keys = Rc::new(Keys { load: RefCell::new(None), k: RefCell::new(KeysData { name: provider.unwrap_or_else(|| current.clone()), way: way.into(), current, mid, ..Default::default() }) });
    let d = dialog(Kind::Keys(keys.clone()), "Models & keys", 850, 675, 60, 40, true);
    let (b, l11, l10, l9) = (bold10(), font(F, 11, false), font(F, 10, false), font(F, 9, false));
    // Tab goes through them in the order they are made.
    label(d, K_TITLE, "Models & keys", font(F, 17, true), INK, BG);
    button(d, K_POLICY, "Subagent & memory", b, BG, INK, 0);
    label(d, K_PLABEL, "Provider", b, INK, BG);
    combo(d, K_PROVIDER, l10);
    label(d, K_TARGET, "", l9, MUTED, BG);
    label(d, K_COMP_NAME_L, "Name", b, INK, BG);
    field(d, K_COMP_NAME, "", l10, 0);
    label(d, K_COMP_FMT_L, "Format", l9, MUTED, BG);
    combo(d, K_COMP_FMT, l10);
    label(d, K_COMP_URL_L, "Base URL", b, INK, BG);
    field(d, K_COMP_URL, "", l10, 0);
    // Bedrock's three keep what is chosen or typed in them for as long as the window is open.
    fill_combo(combo(d, K_AUTH, l10), &WAYS.map(String::from), way);
    field(d, K_REGION, cfg["region"].as_str().unwrap_or(""), l10, 0);
    let profile = cfg["profile"].as_str().unwrap_or("default");
    fill_combo(combo(d, K_PROFILE, l10), &[profile.into()], profile);
    label(d, K_KLABEL, "API key", b, INK, BG);
    send(field(d, K_KEY, "", l11, ES_PASSWORD), EM_SETPASSWORDCHAR, '•' as WPARAM, 0);
    button(d, K_DELETE, "Forget", b, BG, INK, 0);
    button(d, K_LOGIN, "Sign in to AWS", b, BG, INK, 0);
    button(d, K_LOAD, "Connect & list", b, ACCENT, SURFACE, 0);
    label(d, K_INFO, "", l9, ACCENT, BG);
    label(d, K_FLABEL, "Filter", b, INK, BG);
    field(d, K_FILTER, "", l11, 0);
    check(d, K_ALL, "Show all IDs", BG);
    let list = make(d, "SysListView32", "", LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | WS_TABSTOP, K_LIST);
    send(list, WM_SETFONT, l10 as WPARAM, 0);
    send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as LPARAM);
    for m in [LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR] { send(list, m, 0, SURFACE as LPARAM); }
    send(list, LVM_SETTEXTCOLOR, 0, INK as LPARAM);
    for (i, (t, w)) in [("Model", 249), ("API", 102), ("Reasoning effort", 255), ("Context", 95), ("Max output", 86)].into_iter().enumerate() {
        let tw = wide(t);
        let mut c: LVCOLUMNW = unsafe { std::mem::zeroed() };
        c.mask = LVCF_TEXT | LVCF_WIDTH;
        c.cx = w;
        c.pszText = tw.as_ptr() as *mut u16;
        send(list, LVM_INSERTCOLUMNW, i, &mut c as *mut LVCOLUMNW as LPARAM);
    }
    label(d, K_DEFAULTS, "App defaults", b, INK, SURFACE);
    label(d, K_ELABEL, "Effort", l10, MUTED, SURFACE);
    combo(d, K_EFFORT, l10);
    label(d, K_OLABEL, "Reply tokens", l10, MUTED, SURFACE);
    field(d, K_OUTPUT, &pystr(&prefs::get(&cfg, "max_output", "")), l10, 0);
    label(d, K_AUTO, "0 = auto", l9, MUTED, SURFACE);
    label(d, K_DETAILS, "", l9, INK, SURFACE);
    label(d, K_NOTE, "Switching providers sends the active conversation on your next turn. Check billing and data use.", l9, MUTED, BG);
    label(d, K_MLABEL, "Model ID", b, INK, BG);
    field(d, K_MODEL, "", l10, 0);
    button(d, K_USE, "Use model", b, ACCENT, SURFACE, 0);
    let first = keys_change(d, &keys);
    reveal(d, if first.is_null() { item(d, K_FILTER) } else { first });
    unsafe { SetTimer(d, 12, 150, None); }
}
fn keys_status(d: HWND, t: &str, error: bool) { let h = item(d, K_INFO); set_text(h, t); restyle(h, |s| s.fg = if error { STATUS_ERROR } else { ACCENT }) }
/// What the window holds, for App.connection.
fn keys_form(d: HWND, keys: &Keys) -> Form {
    let name = keys.k.borrow().name.clone();
    let (t, row) = (|id: i32| get_text(item(d, id)), |id: i32| combo_text(item(d, id)));
    Form { name, label: t(K_COMP_NAME), url: t(K_COMP_URL), format: row(K_COMP_FMT), auth: if row(K_AUTH) == WAYS[1] { "api_key" } else { "profile" }.into(),
        profile: row(K_PROFILE), region: t(K_REGION), key: t(K_KEY) }
}
/// Connections.edited
fn keys_edited(keys: &Keys) { let mut k = keys.k.borrow_mut(); k.revision += 1; k.failed = None; }
/// Whether another connection, or the other way into Bedrock, has been chosen since the window was filled. The window follows then.
fn keys_switch(d: HWND, keys: &Keys) -> bool {
    if keys.load.borrow().is_some() { return false }
    let (shown, way) = (combo_text(item(d, K_PROVIDER)), combo_text(item(d, K_AUTH)));
    {
        let mut k = keys.k.borrow_mut();
        let Some((_, name)) = keys_offers(&k.cfg).into_iter().find(|o| o.0 == shown) else { return false };
        if k.name == name && (name != "Bedrock" || k.way == way) { return false }
        (k.name, k.way) = (name, way);
    }
    keys_turn(d, keys);
    true
}
/// The window for another connection, with the keyboard at the first thing it needs.
fn keys_turn(d: HWND, keys: &Keys) { let first = keys_change(d, keys); if !first.is_null() { unsafe { SetFocus(first) }; } }
/// Connections.known: for a connection with an address of its own, a model's facts are looked up for the address on screen.
fn keys_address(d: HWND, name: &str) -> String {
    if name == "Custom" || name.starts_with(store::PREFIX) { py_strip(&get_text(item(d, K_COMP_URL))).into() } else { String::new() }
}
/// Connections.change: the fields of the chosen connection, its models as far as they are known, and what to do next. Returns the box that
/// has to be filled in first, or null.
fn keys_change(d: HWND, keys: &Keys) -> HWND {
    let asked = keys.k.borrow().name.clone();
    let Some(cfg) = with_app(|a| {
        if !a.engaged() { a.expire_connection(&asked); }
        a.config.clone()
    }) else { return null_mut() };
    let offers = keys_offers(&cfg);
    // The first entry, Anthropic, stands in for a connection that is not set up here, such as Claude Code.
    let (shown, name) = offers.iter().find(|o| o.1 == asked).unwrap_or(&offers[0]).clone();
    let (has_key, stale) = with_app(|a| (a.has_key(&name), a.list_stale(&name))).unwrap_or_default();
    let (own, custom, aws) = (name.starts_with(store::PREFIX), name == "Custom", name == "Bedrock");
    let profile = aws && combo_text(item(d, K_AUTH)) == WAYS[0];
    let entry = provider::saved_entry(&cfg, &name).unwrap_or_default();
    let format = entry["format"].as_str().unwrap_or("chat-completions");
    let mut pool = cfg["catalog"][&name].as_object().cloned().unwrap_or_default();
    let cached = match pool.len() { 0 => String::new(), n => format!("{n} cached. {}", if stale { "The last refresh failed, so this list may be out of date. " } else { "" }) };
    if pool.is_empty() {
        let first = |fixed: Option<&str>| cfg.get(&name).map(pystr).or(fixed.map(String::from)).unwrap_or_default();
        let known = if own { vec![s(&entry["model"]).to_string()] } else if name == "Anthropic" { provider::MODELS.iter().map(|m| m.1.to_string()).collect() }
            else { vec![first(provider::DEFAULT.iter().find(|m| m.0 == name).map(|m| m.1))] };
        for mid in known.into_iter().filter(|m| !m.is_empty()) { pool.insert(mid, if own { serde_json::json!({"api": format}) } else { serde_json::json!({}) }); }
    }
    let model = {
        let mut k = keys.k.borrow_mut();
        let model = if k.current == name { k.mid.clone() }
            else { entry["model"].as_str().map(String::from).or_else(|| cfg.get(&name).map(pystr)).or_else(|| pool.keys().next().cloned()).unwrap_or_default() };
        (k.name, k.pool, k.cfg) = (name.clone(), pool, cfg.clone());
        model
    };
    fill_combo(item(d, K_PROVIDER), &offers.into_iter().map(|o| o.0).collect::<Vec<_>>(), &shown);
    let fields: [(&[i32], bool); 7] = [(&[K_COMP_NAME_L, K_COMP_FMT_L], own || aws), (&[K_COMP_NAME, K_COMP_FMT], own), (&[K_COMP_URL_L, K_COMP_URL], own || custom),
        (&[K_AUTH, K_REGION], aws), (&[K_PROFILE, K_LOGIN], profile), (&[K_KEY], !profile), (&[K_DELETE], if own { store::is_saved(&name) } else { has_key && !profile })];
    for (ids, on) in fields { for id in ids { show(item(d, *id), on) } }
    for (id, t) in [(K_COMP_NAME_L, if aws { "Auth" } else { "Name" }), (K_COMP_FMT_L, if aws { "Region" } else { "Format" }),
        (K_KLABEL, if profile { "Profile" } else if has_key { "Saved key" } else { "API key" }), (K_KEY, ""),
        (K_DELETE, if own { "Delete" } else { "Forget" }), (K_LOAD, if profile { "List models" } else { "Connect & list" }),
        (K_TARGET, if own { store::format_label(format).unwrap_or("Saved connection") } else if profile { "Windows AWS CLI" } else if aws { "Bedrock API key (HTTPS Bearer)" }
            else { catalog::base_for(&name).unwrap_or("OpenAI-compatible Chat Completions") })] { set_text(item(d, id), t) }
    if own {
        set_text(item(d, K_COMP_NAME), &name[store::PREFIX.len()..]);
        set_text(item(d, K_COMP_URL), s(&entry["base_url"]));
        fill_combo(item(d, K_COMP_FMT), &store::FORMATS.map(String::from), format);
    }
    if custom { set_text(item(d, K_COMP_URL), s(&cfg["CustomBase"])) }
    if profile {
        // The AWS file is read again each time. The profile in use stays in the list, even if the file no longer has it.
        let (mut names, used) = (crate::aws::profiles(), combo_text(item(d, K_PROFILE)));
        if !names.contains(&used) { names.push(used.clone()) }
        fill_combo(item(d, K_PROFILE), &names, &used);
    }
    let next = if own { "Enter a name, URL and format. Paste a key or press Enter to list models, or type a Model ID below and click Use model." }
        else if profile { "Leave region blank for the profile default. A listed model or inference profile still needs model access and quota." }
        else if aws { "Enter an AWS region (such as us-east-1) and paste a Bedrock API key. Stored encrypted locally; never written to settings.json." }
        else if has_key { "Paste a new key to load models and replace the saved key on success. Leave blank to refresh with the saved key." }
        else if custom { "Enter the base URL first, then paste a dedicated key to load models. Local servers may leave the key blank." }
        else if name == "Zen" { "Paste a Console key to load models, or leave blank for the public list. Free models may use submitted data for training." }
        else { "Paste a key to load models automatically, or type it and press Enter. The key is saved once the list loads." };
    keys_status(d, &format!("{cached}{next}"), false);
    set_text(item(d, K_MODEL), &model);
    // Emptying the filter lists the models again by itself.
    if get_text(item(d, K_FILTER)).is_empty() { keys_filter(d, keys) } else { set_text(item(d, K_FILTER), "") }
    keys_describe(d, keys);
    layout_dialog(d);
    if name == store::PREFIX { item(d, K_COMP_NAME) } else if own || profile || has_key { null_mut() } else { item(d, K_KEY) }
}
/// Connections.login: the owner's OK, then the AWS CLI opens its own sign-in in the browser. This window closes first.
fn keys_login(d: HWND, keys: &Keys) {
    if keys.load.borrow().is_some() { return }
    if !crate::aws::aws_exe().is_file() { keys_status(d, "Windows AWS CLI v2 was not found.", true); return }
    let profile = combo_text(item(d, K_PROFILE));
    if message(d, &format!("Open AWS login for {profile}?"), "Sign in to AWS", MB_OKCANCEL | MB_ICONQUESTION) != IDOK { return }
    close_dialog(d);
    with_app(|a| a.aws_login(&profile));
}
/// Connections.filter_rows
fn keys_filter(d: HWND, keys: &Keys) { keys_rows(d, keys, false) }
/// Connections.auto_catalog: an automatic refresh finished while this window is open. Nothing the owner is typing changes,
/// and a connection being edited is left alone.
fn keys_refreshed(d: HWND, keys: &Keys) {
    let name = keys.k.borrow().name.clone();
    let Some(Some((ok, cfg))) = with_app(|a| a.take_list_note(&name).map(|ok| (ok, a.config.clone()))) else { return };
    if keys.load.borrow().is_some() { return }
    let f = keys_form(d, keys);
    if !py_strip(&f.key).is_empty() { return }
    let (url, region) = (py_strip(&f.url), py_strip(&f.region));
    let same = match name.as_str() {
        "Custom" => url == s(&cfg["CustomBase"]),
        "Bedrock" => region == s(&cfg["region"]) && f.profile == cfg["profile"].as_str().unwrap_or("default") && f.auth == provider::bedrock_auth(&cfg),
        n if n.starts_with(store::PREFIX) => provider::saved_entry(&cfg, n).is_some_and(|e| f.label == n[store::PREFIX.len()..] && url == s(&e["base_url"]) && f.format == s(&e["format"])),
        _ => true,
    };
    if !same { return }
    if !ok { keys_status(d, "Could not refresh the model list. Keeping previous results; you can still enter a model ID.", true); return }
    {
        let mut k = keys.k.borrow_mut();
        k.pool = cfg["catalog"][&name].as_object().cloned().unwrap_or_default();
        k.cfg = cfg;
    }
    keys_rows(d, keys, true);
    keys_status(d, "Model list refreshed. Listed does not mean tested.", false);
}
fn keys_rows(d: HWND, keys: &Keys, preserve: bool) {
    let q = get_text(item(d, K_FILTER)).trim().to_lowercase();
    let all = checked(item(d, K_ALL));
    let rows: Vec<(String, [String; 4])> = {
        let k = keys.k.borrow();
        let at = keys_address(d, &k.name);
        k.pool.iter().filter_map(|(mid, rep)| {
            let it = provider::informed(&k.name, mid, rep.clone(), &at);
            if crate::truthy(&it["other"]) && !all { return None }
            if !q.is_empty() && !format!("{mid} {}", s(&it["name"])).to_lowercase().contains(&q) { return None }
            let mut api = match s(&it["api"]) { "chat-completions" => "Chat", "messages" => "Messages", "responses" => "Responses", "converse" => "Converse", _ => "Manual" }.to_string();
            if crate::truthy(&it["free"]) { api += " · free" }
            let ctx = if it.get("window").is_some() { &it["window"] } else { &it["context"] };
            let num = |v: &V| v.as_u64().filter(|n| *n > 0).map_or("—".to_string(), crate::commas);
            let offered = provider::efforts(&k.name, &it);
            let levels = if offered.len() == 1 { "Default".to_string() } else if it.get("efforts").is_some() { offered[1..].join(", ") } else { "Not reported".to_string() };
            Some((mid.clone(), [api, levels, num(ctx), num(&it["output"])]))
        }).collect()
    };
    let list = item(d, K_LIST);
    send(list, LVM_DELETEALLITEMS, 0, 0);
    for (i, (mid, cols)) in rows.iter().enumerate() {
        let t = wide(mid);
        let mut it: LVITEMW = unsafe { std::mem::zeroed() };
        it.mask = LVIF_TEXT;
        it.iItem = i as i32;
        it.pszText = t.as_ptr() as *mut u16;
        send(list, LVM_INSERTITEMW, 0, &mut it as *mut LVITEMW as LPARAM);
        for (j, c) in cols.iter().enumerate() {
            let t = wide(c);
            it.iSubItem = j as i32 + 1;
            it.pszText = t.as_ptr() as *mut u16;
            send(list, LVM_SETITEMTEXTW, i, &mut it as *mut LVITEMW as LPARAM);
        }
    }
    let visible: Vec<String> = rows.into_iter().map(|r| r.0).collect();
    keys.k.borrow_mut().visible = visible.clone();
    let model = get_text(item(d, K_MODEL));
    if let Some(i) = visible.iter().position(|v| *v == model) { keys_select(d, i) }
    else if !visible.is_empty() && !q.is_empty() && !preserve { keys_select(d, 0); set_text(item(d, K_MODEL), &visible[0]) }
}
fn keys_select(d: HWND, i: usize) {
    let list = item(d, K_LIST);
    let mut it: LVITEMW = unsafe { std::mem::zeroed() };
    it.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
    it.state = LVIS_SELECTED | LVIS_FOCUSED;
    send(list, LVM_SETITEMSTATE, i, &mut it as *mut LVITEMW as LPARAM);
    send(list, LVM_ENSUREVISIBLE, i, 0);
}
/// Connections.describe: the effort levels and facts of the model ID on screen.
fn keys_describe(d: HWND, keys: &Keys) {
    let mid = get_text(item(d, K_MODEL)).trim().to_string();
    let limits = with_app(|a| a.effective());
    let (levels, initial, details) = {
        let k = keys.k.borrow();
        let rep = k.pool.get(&mid).cloned().unwrap_or_else(|| V::Object(Default::default()));
        let it = provider::informed(&k.name, &mid, rep.clone(), &keys_address(d, &k.name));
        let levels: Vec<String> = provider::efforts(&k.name, &it).into_iter().map(String::from).collect();
        let initial = provider::effective_effort(&k.cfg, &k.name, &it);
        let details = if mid.is_empty() { "Choose a model to see its configuration.".to_string() } else {
            let source = if crate::truthy(&it["reference"]) { "OpenCode reference" } else if rep.get("efforts").is_some() { "Provider list" }
                else if levels.len() > 1 && it.get("efforts").is_some() { "Effort levels from the AWS model card" }
                else if k.name == "Bedrock" { "Bedrock uses default effort" } else { "Effort not reported · manual choices unverified" };
            let mut facts = vec![source.to_string()];
            if crate::truthy(&it["card"]) { facts.push("Limits from the AWS model card".into()) }
            if let Some(n) = it["input"].as_u64().filter(|n| *n > 0) { facts.push(format!("Input {}", crate::commas(n))) }
            facts.push(format!("Auto-compact {}", crate::commas(provider::context_limit(limits.as_ref().unwrap_or(&k.cfg), &k.name, &mid, Some(&it), None))));
            let mut flags: Vec<String> = [("tools", "tools"), ("reasoning", "reasoning"), ("temperature", "temperature"), ("structured", "structured output"),
                ("images", "images"), ("pdf", "PDF"), ("batch", "batch")].iter().filter(|(key, _)| crate::truthy(&it[*key])).map(|(_, t)| t.to_string()).collect();
            if it["tools"] == V::Bool(false) { flags.insert(0, "no tools".into()) }
            if crate::truthy(&it["tiers"]) { flags.push(format!("tiers {}", crate::arr(&it["tiers"]).iter().map(pystr).collect::<Vec<_>>().join(", "))) }
            if !flags.is_empty() { facts.push(format!("Reported capabilities include {}", flags.join(", "))) }
            facts.join("  ·  ")
        };
        (levels, initial, details)
    };
    let e = item(d, K_EFFORT);
    fill_combo(e, &levels, &initial);
    enable(e, levels.len() > 1);
    set_text(item(d, K_DETAILS), &details);
    keys.k.borrow_mut().effort = initial;
}
/// Connections.pasted: a key from the clipboard loads the models at once, or the window says what is still missing.
fn keys_pasted(d: HWND, keys: &Keys) {
    let f = keys_form(d, keys);
    let blank = |t: &str| py_strip(t).is_empty();
    if keys.load.borrow().is_some() || blank(&f.key) { return }
    let missing = match f.name.as_str() {
        "Custom" if blank(&f.url) => "Enter the API base URL and press Enter to list models.",
        "Bedrock" if blank(&f.region) => "Enter an AWS region (such as us-east-1) and press Enter to list models.",
        n if n.starts_with(store::PREFIX) && (blank(&f.label) || blank(&f.url)) => "Enter the connection name and base URL, then press Enter to list models.",
        _ => return keys_load(d, keys),
    };
    keys_status(d, missing, false);
}
/// While a list is loading, nothing changes the connection it is asked from. The boxes only refuse typing, so the keyboard stays where it is.
fn keys_loading(d: HWND, on: bool) {
    for id in [K_POLICY, K_PROVIDER, K_COMP_FMT, K_AUTH, K_PROFILE, K_DELETE, K_LOGIN, K_LOAD, K_USE] { enable(item(d, id), !on) }
    for id in [K_COMP_NAME, K_COMP_URL, K_REGION, K_KEY] {
        send(item(d, id), EM_SETREADONLY, on as WPARAM, 0);
        restyle(item(d, id), |s| (s.fg, s.bg) = if on { (MUTED, BG) } else { (INK, SURFACE) });
    }
}
/// Connections.connect: asks the connection on screen for its models. Nothing is saved until they are here.
fn keys_load(d: HWND, keys: &Keys) {
    if keys.load.borrow().is_some() || keys_switch(d, keys) { return }
    let f = keys_form(d, keys);
    let typed = !py_strip(&f.key).is_empty();
    let Some(asked) = with_app(|a| a.connection(&f).map(|p|
        (a.net(), model_discovery::request_route(&a.host.data, &p), p))) else { return };
    let (net, route, from) = match asked { Ok(x) => x, Err(e) => return keys_status(d, &e, true) };
    // The account can change before the click as well as during the GET.
    // Expire the old list even if the new account's request will fail. A saved
    // connection named in another case has its list under the spelling it was saved with.
    // The window is filled again only if that list is the one it shows. "+ New saved connection"
    // naming the connection shows none of it, and what was typed there stays, as in Python.
    let shown = keys.k.borrow().name.clone();
    if !typed && with_app(|a| !a.engaged() && !a.moved(&from) && { let kept = store::kept_id(&a.config, &from.name); a.expire_connection(&kept) && kept == shown }) == Some(true) {
        keys_change(d, keys);
    }
    if unsafe { SetTimer(d, 11, 80, None) } == 0 { return keys_status(d, "Could not start model listing.", true) }
    let ((tx, list), p) = (mpsc::channel(), from.clone());
    *keys.load.borrow_mut() = Some(Load { list, from, typed, route });
    keys_loading(d, true);
    keys_status(d, "Loading models…  No chat content is sent.", false);
    std::thread::spawn(move || { let _ = tx.send(catalog::discover(&net, &p)); });
}
/// connect's poll.
fn keys_loaded(d: HWND, keys: &Keys) {
    // A VM that is going to sleep, or a message on screen, holds the settings for a moment. The list waits for that.
    if with_app(|a| a.engaged()) != Some(false) { return }
    let got = match keys.load.borrow().as_ref().map(|l| l.list.try_recv()) {
        Some(Ok(got)) => got,
        Some(Err(mpsc::TryRecvError::Disconnected)) => Err("Unable to retrieve models.".into()),
        _ => return,
    };
    let Some(Load { from, typed, route, .. }) = keys.load.borrow_mut().take() else { return };
    unsafe { KillTimer(d, 11) };
    keys_loading(d, false);
    if with_app(|a| model_discovery::request_route(&a.host.data, &from) == route) != Some(true) {
        keys_change(d, keys);
        return keys_status(d, "The connection changed during refresh. Check the connection and list its models again.", true)
    }
    let list = match got {
        Ok(list) => list,
        Err(e) => {
            { let mut k = keys.k.borrow_mut(); k.failed = Some(k.revision); }
            return keys_status(d, &e, true)
        }
    };
    let (count, prior) = (list.len(), get_text(item(d, K_MODEL)));
    match with_app(|a| a.save_list(&from, typed, py_strip(&prior), list)) {
        Some(Ok(())) => {}
        Some(Err(e)) => return keys_status(d, &format!("Could not save connection. {e}"), true),
        None => return,
    }
    let open = from.name == "Zen" && from.key.is_empty();
    keys.k.borrow_mut().name = from.name;
    keys_change(d, keys);
    let shown = { let k = keys.k.borrow(); let i = k.visible.iter().position(|v| *v == prior).unwrap_or(0); k.visible.get(i).map(|mid| (i, mid.clone())) };
    if let Some((i, mid)) = shown { set_text(item(d, K_MODEL), &mid); keys_select(d, i) }
    keys_status(d, &format!("Loaded {count} models. Select a model and choose Use model.{}", if open { " Public access may be limited." } else { "" }), false);
    unsafe { SetFocus(item(d, K_FILTER)) };
}
/// Connections.apply. A typed key loads the models first, which shows whether it works. Only after that has failed with the same entries is the
/// owner asked whether to save the connection as it is.
fn keys_apply(d: HWND, keys: &Keys) {
    if keys.load.borrow().is_some() || keys_switch(d, keys) { return }
    let f = keys_form(d, keys);
    let typed = !py_strip(&f.key).is_empty();
    let failed = { let k = keys.k.borrow(); k.failed == Some(k.revision) };
    if typed && !failed { return keys_load(d, keys) }
    let mid = py_strip(&get_text(item(d, K_MODEL))).to_string();
    if !catalog::model_ok(&mid) { return keys_status(d, "Choose a model or enter a model ID.", true) }
    let Some(asked) = with_app(|a| a.connection(&f).map(|p| (a.moved(&p), p))) else { return };
    let (moved, p) = match asked { Ok(x) => x, Err(e) => return keys_status(d, &e, true) };
    if (typed || moved) && p.auth != "profile" && !ask(d, "Use manual connection", "Save this connection without loading the model list? The API key and active chat will be sent to the selected provider when you send a turn.") { return }
    if !typed && !moved {
        // Python's window takes an automatic refresh in the same step as the app. Here the window's timer may not have
        // run yet, so a list that just arrived for this connection is shown before the two are compared.
        keys_refreshed(d, keys);
        let current = with_app(|a| {
            if a.engaged() { return true } // use_model reports the busy state.
            // A saved connection named in another case is the same one. Its list is under the spelling it was saved with.
            let kept = store::kept_id(&a.config, &p.name);
            // What another account's list said goes from the settings first. Whether the window may go on is then a question
            // of what it shows: a list that the settings no longer hold is refused, and one with nothing of the old account in
            // it is used, as in Python.
            a.expire_connection(&kept);
            let k = keys.k.borrow();
            // "+ New saved connection" shows no list. Naming a saved one there, with its address and format, replaces that
            // one's list with the model typed, as in Python: nothing that was on screen is written.
            k.name == store::PREFIX || (k.name == kept && k.cfg["catalog"][&kept] == a.config["catalog"][&kept])
        });
        if current != Some(true) {
            keys_change(d, keys);
            return keys_status(d, "The connection or its model list changed. Check the model and effort again.", true)
        }
    }
    let (pool, offered) = { let k = keys.k.borrow(); (k.pool.clone(), k.effort.clone()) };
    let (effort, output) = (combo_text(item(d, K_EFFORT)), get_text(item(d, K_OUTPUT)));
    match with_app(|a| a.use_model(&p, typed, &pool, &mid, &effort, &offered, &output)) {
        Some(Ok(())) => close_dialog(d),
        Some(Err(e)) => keys_status(d, &e, true),
        None => {}
    }
}
/// Connections.forget and its three questions. When a saved connection is gone, the window shows Anthropic.
fn keys_forget(d: HWND, keys: &Keys) {
    if keys.load.borrow().is_some() || keys_switch(d, keys) { return }
    let name = keys.k.borrow().name.clone();
    let saved = store::conn_name(&name).ok();
    let (title, text) = match &saved {
        Some(n) => ("Delete saved connection", format!("Delete saved connection \"{n}\", its key and cached model list?")),
        None if name == "Bedrock" => ("Forget Bedrock API key", "Forget the saved Bedrock API key? Your AWS CLI profiles are not touched.".to_string()),
        None => ("Remove connection", format!("Forget the {} key and cached model list?", provider::name_of(&name).unwrap_or(&name))),
    };
    if !ask(d, title, &text) { return }
    match with_app(|a| a.forget(&name)) { Some(Ok(())) => {} Some(Err(e)) => return keys_status(d, &e, true), None => return }
    if saved.is_some() { keys.k.borrow_mut().name = "Anthropic".into() }
    keys_turn(d, keys);
}
fn layout_keys(d: HWND, w: i32, h: i32) {
    let (x0, x1) = (20, w - 20);
    let (l9, l10) = (metrics(font(F, 9, false)).1, metrics(font(F, 10, true)).1);
    let (lw, eh, cw) = (lw(), entry_h(), metrics(font(F, 10, false)).0);
    // By its own style: IsWindowVisible is false for every control until the window itself is shown.
    let shown = |id: i32| unsafe { GetWindowLongW(item(d, id), GWL_STYLE) } as u32 & WS_VISIBLE != 0;
    let bold = |id: i32, y: i32, row: i32| place(item(d, id), x0, y + (row - l10) / 2, lw, l10);
    let list = |id: i32, x: i32, y: i32, row: i32, w: i32| { let c = item(d, id); place(c, x, y + (row - height(c)) / 2, w, 200) };
    let mut y = 12;
    let (pw, ph) = bsize(item(d, K_POLICY), 10, 7);
    let h17 = metrics(font(F, 17, true)).1;
    let row = ph.max(h17);
    place(item(d, K_TITLE), x0, y + (row - h17) / 2, 300, h17);
    place(item(d, K_POLICY), x1 - pw, y + (row - ph) / 2, pw, ph);
    y += row + 3 + 4;
    let ch = height(item(d, K_PROVIDER));
    bold(K_PLABEL, y, ch);
    list(K_PROVIDER, x0 + lw, y, ch, 23 * cw + 26);
    place(item(d, K_TARGET), x0 + lw + 23 * cw + 36, y + (ch - l9) / 2, 400, l9);
    y += ch + 4 + 4;
    // Name and format, or Bedrock's way in and region. Then the address.
    if shown(K_COMP_NAME_L) {
        let (own, x) = (shown(K_COMP_NAME), x0 + lw);
        let first = if own { 22 * cw + 14 } else { 14 * cw + 26 };
        let (sx, sw) = (x + first + 10, text_w(font(F, 9, false), &get_text(item(d, K_COMP_FMT_L))) + 4);
        bold(K_COMP_NAME_L, y, eh);
        place(item(d, K_COMP_FMT_L), sx, y + (eh - l9) / 2, sw, l9);
        if own { place(item(d, K_COMP_NAME), x, y, first, eh); list(K_COMP_FMT, sx + sw + 4, y, eh, 17 * cw + 26) }
        else { list(K_AUTH, x, y, eh, first); place(item(d, K_REGION), sx + sw + 4, y, 15 * cw + 14, eh) }
        y += eh + 5;
    }
    if shown(K_COMP_URL_L) {
        bold(K_COMP_URL_L, y, eh);
        place(item(d, K_COMP_URL), x0 + lw, y, x1 - x0 - lw, eh);
        y += eh + 5;
    }
    let (bw, bh) = bsize(item(d, K_LOAD), 10, 7);
    let row = bh.max(eh);
    place(item(d, K_LOAD), x1 - bw, y + (row - bh) / 2, bw, bh);
    let mut right = x1 - bw - 7;
    for id in [K_DELETE, K_LOGIN] {
        if shown(id) { let (dw, dh) = bsize(item(d, id), 10, 7); place(item(d, id), right - dw, y + (row - dh) / 2, dw, dh); right -= dw }
    }
    bold(K_KLABEL, y, row);
    if shown(K_PROFILE) { list(K_PROFILE, x0 + lw, y, row, 14 * cw + 26) } else { place(item(d, K_KEY), x0 + lw, y + (row - eh) / 2, right - x0 - lw, eh) }
    y += row + 4 + 3;
    place(item(d, K_INFO), x0, y, x1 - x0, 2 * l9);
    y += 2 * l9 + 3 + 4;
    let all = item(d, K_ALL);
    let aw = text_w(font(F, 10, false), "Show all IDs") + 24;
    bold(K_FLABEL, y, eh);
    place(item(d, K_FILTER), x0 + lw, y, x1 - x0 - lw - 10 - aw, eh);
    place(all, x1 - aw, y + (eh - l10 - 6) / 2, aw, l10 + 6);
    y += eh + 4;
    let (uw, uh) = bsize(item(d, K_USE), 16, 7);
    let row = uh.max(eh);
    let mut yb = h - 12 - row;
    place(item(d, K_USE), x1 - uw, yb + (row - uh) / 2, uw, uh);
    bold(K_MLABEL, yb, row);
    place(item(d, K_MODEL), x0 + lw, yb + (row - eh) / 2, x1 - uw - 10 - x0 - lw, eh);
    yb -= 4 + 5 + l9;
    place(item(d, K_NOTE), x0, yb, x1 - x0, l9);
    yb -= 5;
    let e = item(d, K_EFFORT);
    let ech = height(e);
    let line = ech.max(eh - 4);
    let ph = 7 + line + 4 + 2 * l9 + 7;
    yb -= 3 + ph;
    let mut x = x0 + 10;
    let lab = |id: i32, f: HFONT, gap: i32, x: &mut i32| { let t = text_w(f, &get_text(item(d, id))) + 4; *x += gap; place(item(d, id), *x, yb + 7 + (line - metrics(f).1) / 2, t, metrics(f).1); *x += t };
    lab(K_DEFAULTS, font(F, 10, true), 0, &mut x);
    lab(K_ELABEL, font(F, 10, false), 16, &mut x);
    x += 4;
    place(e, x, yb + 7 + (line - ech) / 2, 10 * cw + 26, 200);
    x += 10 * cw + 26;
    lab(K_OLABEL, font(F, 10, false), 16, &mut x);
    x += 4;
    place(item(d, K_OUTPUT), x, yb + 7 + (line - (eh - 4)) / 2, 9 * cw + 14, eh - 4);
    x += 9 * cw + 14;
    lab(K_AUTO, font(F, 9, false), 6, &mut x);
    place(item(d, K_DETAILS), x0 + 10, yb + 7 + line + 4, x1 - x0 - 20, 2 * l9);
    panels(d, vec![(rect(x0, yb, x1 - x0, ph), SURFACE, None)]);
    yb -= 3;
    place(item(d, K_LIST), x0, y + 4, x1 - x0, yb - 4 - (y + 4));
}

// connections.policies: this project's subagent, and the handoff writer, prompt cache and service tier of every project.
const P_TITLE: i32 = 700; const P_SUB: i32 = 701; const P_SUBNOTE: i32 = 702; const P_WTITLE: i32 = 703; const P_MODE: i32 = 704; const P_DEST: i32 = 705;
const P_NOTE: i32 = 706; const P_CTITLE: i32 = 707; const P_CACHE_L: i32 = 708; const P_CACHE: i32 = 709; const P_TIER_L: i32 = 710; const P_TIER: i32 = 711;
const P_CNOTE: i32 = 712; const P_SAVE: i32 = 713;
/// handoff_writer: its value, its name in the list, and what it does.
const WRITERS: [(&str, &str, &str); 3] = [
    ("auto", "Automatic", "The current model writes memory. Small Anthropic and Claude Code models use Sonnet on their own connection."),
    ("self", "Current model", "Always use the current model. No separate account is needed."),
    ("sonnet", "Sonnet for small models", "Small models outside Anthropic and Claude Code send the active chat to Sonnet through the selected API key. ChatGPT always writes its own."),
];
fn pref_choices(key: &str) -> Vec<String> {
    match prefs::spec(key).map(|s| &s.kind) { Some(prefs::Kind::Choices(c)) => c.iter().map(|c| c.to_string()).collect(), _ => vec![] }
}
fn policy_dialog() {
    let Some(p) = with_app(|a| a.policies()) else { return };
    let d = dialog(Kind::Policy, "Subagent & memory", 660, 560, 70, 55, true);
    let l10 = font(F, 10, false);
    label(d, P_TITLE, "Project subagent", font(F, 16, true), INK, BG);
    let sub = combo(d, P_SUB, l10);
    let mut items = vec!["Off".to_string()];
    items.extend(p.choices.iter().cloned());
    fill_combo(sub, &items, &p.subagent);
    if p.choices.is_empty() { enable(sub, false) }
    label(d, P_SUBNOTE, &format!("Up to {} questions per turn. Questions may include project text.\nReplies appear in chat. Claude Code uses your Windows login.", p.calls), l10, MUTED, BG);
    label(d, P_WTITLE, "Handoff writer · all projects", font(F, 13, true), INK, BG);
    fill_combo(combo(d, P_MODE, l10), &WRITERS.map(|w| w.1.to_string()), WRITERS.iter().find(|w| w.0 == p.mode).map_or(WRITERS[0].1, |w| w.1));
    let dests: Vec<String> = ["Anthropic", "Zen"].iter().filter_map(|k| provider::name_of(k)).map(String::from).collect();
    fill_combo(combo(d, P_DEST, l10), &dests, if p.writer == "Zen" { "OpenCode" } else { "Anthropic" });
    label(d, P_NOTE, "", l10, MUTED, BG);
    label(d, P_CTITLE, "API prompt cache & service tier · all projects", font(F, 13, true), INK, BG);
    label(d, P_CACHE_L, "Prompt cache", l10, MUTED, BG);
    fill_combo(combo(d, P_CACHE, l10), &pref_choices("api_cache"), &p.api_cache);
    label(d, P_TIER_L, "Service tier", l10, MUTED, BG);
    fill_combo(combo(d, P_TIER, l10), &pref_choices("service_tier"), &p.service_tier);
    label(d, P_CNOTE, "1h/24h cache asks for longer retention where supported. Service tier applies where advertised (OpenAI flex/priority).", l10, MUTED, BG);
    button(d, P_SAVE, "Save settings", bold10(), ACCENT, SURFACE, 0);
    policy_refresh(d);
    reveal(d, sub);
}
fn policy_mode(d: HWND) -> usize { send(item(d, P_MODE), CB_GETCURSEL, 0, 0).clamp(0, 2) as usize }
/// The Sonnet connection matters for one choice only, and the note says what the chosen one does.
fn policy_refresh(d: HWND) {
    let mode = WRITERS[policy_mode(d)];
    enable(item(d, P_DEST), mode.0 == "sonnet");
    set_text(item(d, P_NOTE), mode.2);
}
fn policy_save(d: HWND) {
    let sub = combo_text(item(d, P_SUB));
    let writer = if combo_text(item(d, P_DEST)) == "OpenCode" { "Zen" } else { "Anthropic" };
    let (cache, tier) = (combo_text(item(d, P_CACHE)), combo_text(item(d, P_TIER)));
    match with_app(|a| a.save_policies(if sub.is_empty() { "Off" } else { &sub }, WRITERS[policy_mode(d)].0, writer, &cache, &tier)) {
        Some(Ok(())) => close_dialog(d),
        Some(Err(e)) => { message(d, &e, "Missing key", MB_OK | MB_ICONINFORMATION); }
        None => {}
    }
}
fn layout_policy(d: HWND, w: i32) {
    let (x0, x1) = (20, w - 20);
    let l10 = font(F, 10, false);
    let (cw, lh) = metrics(l10);
    let ch = height(item(d, P_SUB));
    let (h16, h13) = (metrics(font(F, 16, true)).1, metrics(font(F, 13, true)).1);
    let mut y = 15;
    place(item(d, P_TITLE), x0, y, x1 - x0, h16);
    y += h16 + 3 + 4;
    place(item(d, P_SUB), x0, y, x1 - x0, 300);
    y += ch + 4 + 4;
    place(item(d, P_SUBNOTE), x0, y, x1 - x0, 2 * lh);
    y += 2 * lh + 4 + 10;
    place(item(d, P_WTITLE), x0, y, x1 - x0, h13);
    y += h13 + 4;
    let mw = 26 * cw + 26;
    place(item(d, P_MODE), x0, y, mw, 200);
    place(item(d, P_DEST), x0 + mw + 10, y, 20 * cw + 26, 200);
    y += ch + 4 + 4;
    place(item(d, P_NOTE), x0, y, x1 - x0, 3 * lh);
    y += 3 * lh + 4 + 10;
    place(item(d, P_CTITLE), x0, y, x1 - x0, h13);
    y += h13 + 4;
    let mut x = x0;
    for (name, list) in [(P_CACHE_L, P_CACHE), (P_TIER_L, P_TIER)] {
        let t = text_w(l10, &get_text(item(d, name))) + 4;
        place(item(d, name), x, y + (ch - lh) / 2, t, lh);
        x += t + 6;
        place(item(d, list), x, y, 10 * cw + 26, 200);
        x += 10 * cw + 26 + 18;
    }
    y += ch + 4 + 4;
    place(item(d, P_CNOTE), x0, y, x1 - x0, 2 * lh);
    y += 2 * lh + 4 + 4;
    let (bw, bh) = bsize(item(d, P_SAVE), 10, 7);
    place(item(d, P_SAVE), x1 - bw, y, bw, bh);
}

// App.console: the Settings window. Two cards for the settings that need explaining, then a console for all of them.
const S_TITLE: i32 = 300; const S_CONSOLE: i32 = 301; const S_STRIPPED: i32 = 302; const S_PROMPT: i32 = 303; const S_LOG: i32 = 304;
const S_HINT: i32 = 305; const S_OUT: i32 = 306; const S_GT: i32 = 307; const S_ENTRY: i32 = 308;
/// Three ids in a row for a card's texts: its name, what it covers, and what the saved value does.
const S_CACHE_CARD: i32 = 310; const S_CACHE: i32 = 313; const S_CACHE_ARROWS: i32 = 314; const S_CACHE_UNIT: i32 = 315;
const S_WAKE_CARD: i32 = 316; const S_WAKE: i32 = 319;
#[derive(Default)]
struct Console { past: RefCell<Vec<String>>, at: std::cell::Cell<usize>,
    /// The window is closing. The focus leaves the cache box then too, and Tk saves nothing in that case.
    closing: std::cell::Cell<bool> }
fn cache_most() -> i64 { match prefs::spec("claude_cache").map(|s| &s.kind) { Some(prefs::Kind::Num(_, most)) => *most, _ => 0 } }
fn wake_says(value: &str) -> &'static str {
    match value {
        "both" => "You and the session can set timers. Type wake in 30m <prompt>, or ask the session to wake itself.",
        "user" => "Only you can set timers. The session is not told about them.",
        _ => "No timers can be set, and timers already set do not fire.",
    }
}
/// The smallest size at which nothing is cut off, with the longest explanation on each card. Text grows with the DPI.
fn console_least() -> (i32, i32) { let dpi = ui(|u| u.dpi); (640 * dpi / 96, 490 * dpi / 96) }
fn console_dialog(first: &str) {
    let (w, h) = console_least();
    let d = dialog(Kind::Settings(Default::default()), "Settings", w.max(760), h.max(690), 70, 55, true);
    let b = bold10();
    label(d, S_TITLE, "Settings", font(F, 16, true), INK, BG);
    let card = |id: i32, name: &str, covers: &str| {
        label(d, id, name, font(F, 11, true), INK, SURFACE);
        label(d, id + 1, covers, font(F, 9, false), MUTED, SURFACE);
        label(d, id + 2, "", font(F, 9, false), ACCENT, SURFACE);
    };
    if crate::features::present("claude_cli") {
        card(S_CACHE_CARD, "Claude Code prompt cache time", &format!("All projects · Minutes after a chat's last turn, 0 to {} · Enter saves", cache_most()));
        let entry = edit(d, S_CACHE, "", font(F, 11, false), ES_AUTOHSCROLL);
        // The arrows stay in the middle of their own range and only say which way to go (dlg_notify).
        let arrows = make(d, "msctls_updown32", "", UDS_ARROWKEYS, S_CACHE_ARROWS);
        send(arrows, UDM_SETBUDDY, entry as WPARAM, 0);
        send(arrows, UDM_SETRANGE32, 0, 2);
        send(arrows, UDM_SETPOS32, 0, 1);
        label(d, S_CACHE_UNIT, "minutes", font(F, 10, false), MUTED, SURFACE);
    }
    if crate::features::present("schedule") {
        card(S_WAKE_CARD, "Wake timers and scheduled tasks", "This project · Who may set them · Saves automatically");
        fill_combo(combo(d, S_WAKE, font(F, 11, false)), &WAKE_OPTIONS.map(|o| o.1.to_string()), "");
    }
    label(d, S_CONSOLE, "Settings console", font(F, 11, true), INK, BG);
    button(d, S_STRIPPED, "Filtered returns", b, BG, INK, 0);
    button(d, S_PROMPT, "Preview prompt", b, BG, INK, 0);
    check(d, S_LOG, "Log removed text", BG);
    label(d, S_HINT, "Enter a command below. Type help for commands or list for current values.", font(F, 10, false), MUTED, BG);
    let out = edit(d, S_OUT, "", font(MONO, 10, false), ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL);
    // Tk's Tab key passes by a text that cannot be changed.
    unsafe { SetWindowLongW(out, GWL_STYLE, GetWindowLongW(out, GWL_STYLE) & !(WS_TABSTOP as i32)) };
    label(d, S_GT, ">", font(F, 11, true), ACCENT, SURFACE);
    edit(d, S_ENTRY, "", font(MONO, 11, false), ES_AUTOHSCROLL);
    console_saved(d);
    console_show(d, &format!("{first}\n"));
    reveal(d, item(d, S_ENTRY));
    // Only now has the output a size to scroll in. It opens at the end of the list, as out.see('end') does.
    send(out, EM_SCROLLCARET, 0, 0);
}
/// The open project's own value, which is stored under its folder's name.
fn wake_saved(a: &App) -> String {
    prefs::get_s(&a.config, "wake_timers", a.folder.as_ref().and_then(|f| f.file_name()).and_then(|n| n.to_str()).unwrap_or(""))
}
/// run()'s refreshes: the cards and "Log removed text" show what is saved, whatever was typed, refused or set by a command.
fn console_saved(d: HWND) {
    let Some((cache, wake, detail)) = with_app(|a| (prefs::get_n(&a.config, "claude_cache", ""), wake_saved(a), prefs::get_s(&a.config, "strip_log", "") == "detail")) else { return };
    send(item(d, S_LOG), BM_SETCHECK, if detail { BST_CHECKED } else { BST_UNCHECKED } as WPARAM, 0);
    let renew = |id: i32, t: &str| { let h = item(d, id); let old = !h.is_null() && get_text(h) != t; if old { set_text(h, t) } old };
    if renew(S_CACHE, &cache.to_string()) { send(item(d, S_CACHE), EM_SETSEL, usize::MAX >> 1, (usize::MAX >> 1) as LPARAM); }
    send(item(d, S_WAKE), CB_SETCURSEL, WAKE_OPTIONS.iter().position(|o| o.0 == wake).unwrap_or(0), 0);
    // An explanation of another length moves what stands below it.
    if renew(S_CACHE_CARD + 2, &crate::claude_native::describe(cache)) | renew(S_WAKE_CARD + 2, wake_says(&wake)) { layout_dialog(d) }
}
/// pick_cache: whatever stands in the box goes through the console's own command, which also says what is wrong with it.
fn console_cache(d: HWND) {
    let t = get_text(item(d, S_CACHE));
    let t = crate::py_strip(&t);
    let new = |a: &mut App| !t.is_empty() && t != prefs::get_n(&a.config, "claude_cache", "").to_string();
    if let Some(Some(out)) = with_app(|a| new(a).then(|| a.command(&format!("set claude_cache {t}")))) { console_show(d, &out) }
    console_saved(d);
}
/// ttk.Spinbox: an arrow goes 5 up or down from the number the box begins with, or to 0 without one, and saves it.
fn console_step(d: HWND, up: bool) {
    let entry = item(d, S_CACHE);
    let t: String = get_text(entry).trim_start().chars().take(20).collect();
    let from = (1..=t.len()).rev().filter_map(|n| t.get(..n)?.parse::<f64>().ok()).find(|n| n.is_finite());
    let to = from.map_or(0.0, |n| n + if up { 5.0 } else { -5.0 }).clamp(0.0, cache_most() as f64);
    set_text(entry, &format!("{to:.0}"));
    console_cache(d);
    send(entry, EM_SETSEL, 0, -1);
}
/// pick_timers
fn console_wake(d: HWND) {
    let Some((value, _)) = WAKE_OPTIONS.get(send(item(d, S_WAKE), CB_GETCURSEL, 0, 0) as usize) else { return };
    if let Some(Some(out)) = with_app(|a| (wake_saved(a) != *value).then(|| a.command(&format!("set wake_timers {value}")))) { console_show(d, &out) }
    console_saved(d);
}
fn console_show(d: HWND, t: &str) {
    let out = item(d, S_OUT);
    let end = unsafe { GetWindowTextLengthW(out) } as usize;
    send(out, EM_SETSEL, end, end as LPARAM);
    send(out, EM_SETREADONLY, 0, 0);
    send(out, EM_REPLACESEL, 0, wide(&crlf(&format!("{t}\n"))).as_ptr() as LPARAM);
    send(out, EM_SETREADONLY, 1, 0);
    send(out, EM_SCROLLCARET, 0, 0);
}
fn console_command(d: HWND, line: &str) { if let Some(out) = with_app(|a| a.command(line)) { console_show(d, &format!("{out}\n")) } }
fn console_run(d: HWND, c: &Console) {
    let e = item(d, S_ENTRY);
    let t = get_text(e).trim().to_string();
    if t.is_empty() { return }
    if ["close", "exit", "quit"].contains(&t.to_lowercase().as_str()) { close_dialog(d); return }
    set_text(e, "");
    c.past.borrow_mut().push(t.clone());
    c.at.set(c.past.borrow().len());
    console_show(d, &format!("> {t}"));
    console_command(d, &t);
    console_saved(d);
}
fn console_recall(d: HWND, c: &Console, step: i64) {
    let past = c.past.borrow().clone();
    let at = (c.at.get() as i64 + step).clamp(0, past.len() as i64) as usize;
    c.at.set(at);
    let e = item(d, S_ENTRY);
    set_text(e, past.get(at).map_or("", |s| s.as_str()));
    send(e, EM_SETSEL, usize::MAX >> 1, (usize::MAX >> 1) as LPARAM);
}
/// One card at y, packed as Tk does it: texts on the left, explained in at most wrap pixels, and right pixels at the other end for
/// what is set there, halfway down. Returns the card's rectangle.
fn layout_card(d: HWND, id: i32, y: i32, x0: i32, x1: i32, wrap: i32, right: i32) -> RECT {
    let (l11, l9) = (metrics(font(F, 11, true)).1, metrics(font(F, 9, false)).1);
    let says = item(d, id + 2);
    let tw = x1 - x0 - 2 - 2 * 12 - right;
    let sh = wrapped_h(font(F, 9, false), &get_text(says), tw.min(wrap));
    let (x, mut ty) = (x0 + 1 + 12, y + 1 + 8);
    place(item(d, id), x, ty, tw, l11);
    ty += l11;
    place(item(d, id + 1), x, ty, tw, l9);
    ty += l9 + 1;
    place(says, x, ty, tw.min(wrap), sh);
    rect(x0, y, x1 - x0, ty + sh + 9 + 1 - y)
}
fn layout_console(d: HWND, w: i32, h: i32) {
    let (x0, x1) = (18, w - 18);
    let h16 = metrics(font(F, 16, true)).1;
    place(item(d, S_TITLE), x0, 14, x1 - x0, h16);
    let mut y = 14 + h16 + 8;
    let (l10, f11) = (metrics(font(F, 10, false)).1, font(F, 11, false));
    let digit = text_w(f11, "0");
    let mut boxes = vec![];
    if !item(d, S_CACHE).is_null() {
        let (aw, uw) = (unsafe { GetSystemMetrics(SM_CXVSCROLL) }, text_w(font(F, 10, false), "minutes") + 4);
        let (bw, bh) = (1 + 6 + 6 * digit + 6 + aw + 1, entry_h());
        let card = layout_card(d, S_CACHE_CARD, y, x0, x1, 470, bw + 4 + uw + 14);
        let (bx, by) = (x1 - 1 - 14 - uw - 4 - bw, (card.top + card.bottom - bh) / 2);
        place(item(d, S_CACHE), bx + 7, by + 6, 6 * digit + 3, bh - 12);
        place(item(d, S_CACHE_ARROWS), bx + bw - 1 - aw, by + 1, aw, bh - 2);
        place(item(d, S_CACHE_UNIT), bx + bw + 4, (card.top + card.bottom - l10) / 2, uw, l10);
        boxes.extend([(card, SURFACE, Some(HAIR)), (rect(bx, by, bw, bh), SURFACE, Some(HAIR))]);
        y = card.bottom;
    }
    if !item(d, S_WAKE).is_null() {
        let (list, lw) = (item(d, S_WAKE), 19 * digit + 26);
        let card = layout_card(d, S_WAKE_CARD, y + 8, x0, x1, 430, lw + 14);
        place(list, x1 - 1 - 14 - lw, (card.top + card.bottom - height(list)) / 2, lw, 200);
        boxes.push((card, SURFACE, Some(HAIR)));
        y = card.bottom;
    }
    y += 10;
    let (fw, fh) = bsize(item(d, S_STRIPPED), 10, 7);
    let (pw, _) = bsize(item(d, S_PROMPT), 10, 7);
    let l11 = metrics(font(F, 11, true)).1;
    place(item(d, S_CONSOLE), x0, y + (fh - l11) / 2, text_w(font(F, 11, true), "Settings console") + 4, l11);
    place(item(d, S_STRIPPED), x1 - fw, y, fw, fh);
    place(item(d, S_PROMPT), x1 - fw - 6 - pw, y, pw, fh);
    let cw = text_w(font(F, 10, false), "Log removed text") + 24;
    place(item(d, S_LOG), x1 - fw - 6 - pw - 4 - cw, y + (fh - 20) / 2, cw, 20);
    y += fh;
    place(item(d, S_HINT), x0, y, x1 - x0, l10);
    y += l10;
    let lm = metrics(font(MONO, 11, false)).1;
    let lh = lm + 14 + 2;
    let ly = h - 14 - lh;
    let gw = text_w(font(F, 11, true), ">") + 4;
    place(item(d, S_GT), x0 + 11, ly + (lh - l11) / 2, gw, l11);
    place(item(d, S_ENTRY), x0 + 11 + gw + 4, ly + 8, x1 - x0 - gw - 26, lm);
    place_text(item(d, S_OUT), x0, y + 10, x1 - x0, ly - 14 - (y + 10), 12, 10);
    boxes.push((rect(x0, ly, x1 - x0, lh), SURFACE, Some(HAIR)));
    panels(d, boxes);
}

// App.shell
const H_TITLE: i32 = 400; const H_SUB: i32 = 401; const H_BOX: i32 = 402; const H_STRICT: i32 = 403; const H_RUN: i32 = 404;
fn shell_dialog() {
    let d = dialog(Kind::Shell, "Bash · private VM", 670, 390, 70, 55, true);
    label(d, H_TITLE, "Run inside /data/project", font(F, 15, true), INK, BG);
    label(d, H_SUB, "Alpine Linux · Bash · BusyBox · Python 3 · Git     /     Outside model history.", font(F, 10, false), MUTED, BG);
    edit(d, H_BOX, "", font(MONO, 11, false), ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | WS_VSCROLL);
    check(d, H_STRICT, "Strict checks (set -eo pipefail)", BG);
    button(d, H_RUN, "Run   Ctrl + Enter", bold10(), ACCENT, SURFACE, 0);
    reveal(d, item(d, H_BOX));
}
fn shell_run(d: HWND) {
    let raw = get_text(item(d, H_BOX)).trim().to_string();
    if raw.is_empty() { return }
    let strict = checked(item(d, H_STRICT));
    close_dialog(d);
    with_app(|a| a.shell_run(&raw, strict));
}
// App.cli_window: one prompt to a CLI inside the project's VM.
const C_TITLE: i32 = 800; const C_SUB: i32 = 801; const C_TOOL: i32 = 802; const C_MODEL: i32 = 803; const C_HINT: i32 = 804;
const C_BOX: i32 = 805; const C_NOTE: i32 = 806; const C_RUN: i32 = 807;
fn cli_dialog(tools: &[String], tool: &str, model: String) {
    let d = dialog(Kind::Cli(model.clone()), "Project CLIs", 665, 510, 70, 55, true);
    let (l10, l9) = (font(F, 10, false), font(F, 9, false));
    label(d, C_TITLE, "Run a CLI in this VM", font(F, 16, true), INK, BG);
    label(d, C_SUB, "Runs in the VM. Claude Code continues per chat and model. Other CLIs run once.", l10, MUTED, BG);
    fill_combo(combo(d, C_TOOL, l10), tools, tool);
    // The model box lists the provider's models and takes typing too, as a ttk.Combobox that is not read-only.
    styled(make(d, "COMBOBOX", "", CBS_DROPDOWN | CBS_AUTOHSCROLL | WS_VSCROLL | WS_TABSTOP, C_MODEL), Style { fg: INK, bg: SURFACE, font: l10, left: 0, button: false });
    label(d, C_HINT, "", l9, ACCENT, BG);
    let prompt = edit(d, C_BOX, "", font(F, 11, false), ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | WS_VSCROLL);
    label(d, C_NOTE, "Uses API billing and a temporary connection to one model. No subscription sign-in.\nThe tool pack uses 896 MB of VM memory. Output stays outside the chat context.", l9, MUTED, BG);
    button(d, C_RUN, "Run  ·  Ctrl + Enter", bold10(), ACCENT, SURFACE, 0);
    cli_fill(d, &model);
    reveal(d, prompt);
}
/// fill(): the chosen CLI's models, the main window's model shown if it is one of them, and what that CLI may do.
fn cli_fill(d: HWND, selected: &str) {
    let tool = combo_text(item(d, C_TOOL));
    let Some((ids, shown, hint)) = with_app(|a| a.cli_models(&tool, selected)) else { return };
    let models = item(d, C_MODEL);
    send(models, CB_RESETCONTENT, 0, 0);
    for i in &ids { send(models, CB_ADDSTRING, 0, wide(i).as_ptr() as LPARAM); }
    set_text(models, &shown);
    set_text(item(d, C_HINT), hint);
    layout_dialog(d);
}
fn cli_run(d: HWND) {
    let (tool, model, prompt) = (combo_text(item(d, C_TOOL)), get_text(item(d, C_MODEL)), get_text(item(d, C_BOX)));
    match with_app(|a| a.cli_run(&tool, &model, &prompt)) {
        Some(Ok(true)) => close_dialog(d),
        // An exception in run() reaches report_callback_exception: an error box over the main window.
        Some(Err(("Baryframe", text))) => { message(main_hwnd(), &text, "Baryframe", MB_OK | MB_ICONERROR); }
        Some(Err((title, text))) => { message(d, &text, title, MB_OK | MB_ICONINFORMATION); }
        _ => {}
    }
}
fn layout_cli(d: HWND, w: i32, h: i32) {
    let (x0, x1) = (20, w - 20);
    let (l10, l9) = (font(F, 10, false), font(F, 9, false));
    let (cw, lh10) = metrics(l10);
    let lh9 = metrics(l9).1;
    let h16 = metrics(font(F, 16, true)).1;
    let mut y = 16;
    place(item(d, C_TITLE), x0, y, x1 - x0, h16);
    y += h16 + 5;
    place(item(d, C_SUB), x0, y, x1 - x0, lh10);
    y += lh10 + 15;
    let tw = 15 * cw + 26;
    place(item(d, C_TOOL), x0, y, tw, 200);
    place(item(d, C_MODEL), x0 + tw + 10, y, x1 - x0 - tw - 10, 300);
    y += height(item(d, C_TOOL)) + 6;
    // The hint wraps where it must, as Tk wraps it at 610 pixels.
    let lines = if text_w(l9, &get_text(item(d, C_HINT))) > x1 - x0 { 2 } else { 1 };
    place(item(d, C_HINT), x0, y, x1 - x0, lines * lh9);
    y += lines * lh9 + 10;
    // From below: the Run button, the two lines about billing above it, and the prompt takes what is left.
    let (bw, bh) = bsize(item(d, C_RUN), 10, 7);
    let by = h - 14 - bh;
    place(item(d, C_RUN), x1 - bw, by, bw, bh);
    let ny = by - 14 - 2 * lh9;
    place(item(d, C_NOTE), x0, ny, x1 - x0, 2 * lh9);
    place_text(item(d, C_BOX), x0, y, x1 - x0, ny - 10 - y, 12, 10);
}
/// between places what stands between the line under the title and the box, at the y it is given, and returns its height.
fn layout_bottom(d: HWND, w: i32, h: i32, title: i32, sub: i32, top: i32, gap: i32, between: impl Fn(i32) -> i32, bx: i32, buttons: &[(i32, i32, bool)], tall: i32) {
    let ht = metrics(font(F, tall, true)).1;
    let l10 = metrics(font(F, 10, false)).1;
    place(item(d, title), 18, top, w - 36, ht);
    let y = top + ht + gap;
    place(item(d, sub), 18, y, w - 36, l10);
    let y = y + l10;
    let y = y + between(y) + 12;
    let mut bottom = h - 12;
    let (mut left, mut right) = (18, w - 18);
    for &(id, pad, on_right) in buttons {
        let b = item(d, id);
        if b.is_null() { continue }
        let (bw, bh) = if pad == 0 {
            (text_w(font(F, 10, false), &get_text(b)) + 24, 22) } else { bsize(b, pad, 7) };
        let by = h - 14 - bh;
        if on_right { place(b, right - bw, by, bw, bh); right -= bw + 8 } else { place(b, left, by, bw, bh); left += bw + 8 }
        bottom = bottom.min(by - 12 + 2);
    }
    place_text(item(d, bx), 18, y, w - 36, bottom - y, 12, if bx == H_BOX { 10 } else { 12 });
}

// App.memory: editable when no turn runs, a read-only snapshot otherwise.
const M_TITLE: i32 = 500; const M_HINT: i32 = 501; const M_BOX: i32 = 502; const M_USE: i32 = 503; const M_SUM: i32 = 504; const M_LAST:i32=505;
const M_FACTS: i32 = 506; const M_KEPT: i32 = 507; const M_CLOSE: i32 = 508;
fn memory_dialog(text: &str, hint: &str, editable: bool) {
    let d = dialog(Kind::Memory, "Working memory", 650, 480, 70, 55, editable);
    label(d, M_TITLE, "Working memory", font(F, 16, true), INK, BG);
    label(d, M_HINT, hint, font(F, 10, false), MUTED, BG);
    if editable { button(d, M_LAST, "Last compaction", bold10(), BG, INK, 0); }
    edit(d, M_BOX, text, font(F, 11, false), ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | WS_VSCROLL | if editable { 0 } else { ES_READONLY });
    if editable {
        button(d, M_USE, "Use this handoff", bold10(), ACCENT, SURFACE, 0);
        button(d, M_SUM, "Summarize now", bold10(), BG, INK, 0);
    }
    reveal(d, item(d, M_BOX));
}
fn layout_last(d: HWND, w: i32, y: i32) -> i32 {
    let b = item(d, M_LAST);
    if b.is_null() { return 0 }
    let (bw, bh) = bsize(b, 10, 7);
    place(b, w - 18 - bw, y, bw, bh);
    bh
}
/// deskui.CompactionInspector. Memory waits until it is closed, as Tk's grab makes it.
fn compaction_dialog(memory: HWND) {
    let Some(text) = with_app(|a| a.command("/compaction")) else { return };
    let mut at = POINT { x: 60, y: 50 };
    unsafe { MapWindowPoints(memory, main_hwnd(), &mut at, 1) };
    let d = dialog(Kind::Compaction(memory as usize), "Last compaction", 680, 520, at.x, at.y, true);
    enable(memory, false);
    label(d, M_TITLE, "Last compaction", font(F, 16, true), INK, BG);
    label(d, M_HINT, "Audit of what the most recent handoff preserved.", font(F, 10, false), MUTED, BG);
    if let Some((facts, kept)) = compaction_card(&text) {
        label(d, M_FACTS, &facts, bold10(), INK, SURFACE);
        label(d, M_KEPT, &kept, font(F, 9, false), MUTED, SURFACE);
    }
    edit(d, M_BOX, &text, font(F, 11, false), ES_MULTILINE | ES_AUTOVSCROLL | WS_VSCROLL | ES_READONLY);
    button(d, M_CLOSE, "Close", bold10(), ACCENT, SURFACE, 0);
    reveal(d, item(d, M_BOX));
}
/// The two lines of its card, taken from the first lines of what /compaction answers. None when no compaction has run.
fn compaction_card(text: &str) -> Option<(String, String)> {
    let mut rows = text.lines().skip(1);
    let (facts, range) = rows.next()?.rsplit_once(" · Source range: ")?;
    let (turns, rest) = rows.next()?.strip_prefix("Kept: ")?.split_once(" user turn(s) · ")?;
    let apart = |t: &str| t.replace(" · ", "  ·  ");
    Some((apart(facts), format!("Source events: {}  ·  Kept user turns: {turns}  ·  {}", range.trim_end_matches(" (legacy)"), apart(rest))))
}
fn layout_facts(d: HWND, w: i32, y: i32) -> i32 {
    if item(d, M_FACTS).is_null() { return 0 }
    let tw = (w - 36 - 2 - 24).min(620);
    let mut ty = y + 10 + 1 + 8;
    for (id, f, gap) in [(M_FACTS, bold10(), 2), (M_KEPT, font(F, 9, false), 8)] {
        let th = wrapped_h(f, &get_text(item(d, id)), tw);
        place(item(d, id), 18 + 1 + 12, ty, tw, th);
        ty += th + gap;
    }
    panels(d, vec![(rect(18, y + 10, w - 36, ty + 1 - y - 10), SURFACE, Some(HAIR))]);
    ty + 1 - y
}

// simpledialog.askstring('New project', 'Name this private project'). For Import folder it starts with the folder's name, selected.
const N_LABEL: i32 = 600; const N_ENTRY: i32 = 601; const N_OK: i32 = 602; const N_CANCEL: i32 = 603;
fn name_dialog(src: Option<PathBuf>) {
    let first = src.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let d = dialog(Kind::Name(src), "New project", 320, 128, 120, 120, true);
    label(d, N_LABEL, "Name this private project", font(F, 10, false), INK, BG);
    let entry = field(d, N_ENTRY, &first, font(F, 11, false), 0);
    send(entry, EM_SETSEL, 0, -1);
    button(d, N_OK, "OK", bold10(), ACCENT, SURFACE, 0);
    button(d, N_CANCEL, "Cancel", bold10(), BG, INK, 0);
    reveal(d, entry);
}
fn project_label_dialog(folder:PathBuf,group:bool,initial:&str){
    let title=if group{"Project group"}else{"Rename project"};
    let text=if group{"Group name (empty to ungroup):"}else{"Display name (folder unchanged):"};
    let d=dialog(Kind::ProjectLabel(folder,group),title,360,128,120,120,true);
    label(d,N_LABEL,text,font(F,10,false),INK,BG);
    let entry=field(d,N_ENTRY,initial,font(F,11,false),0);
    send(entry,EM_SETSEL,0,-1);
    button(d,N_OK,"OK",bold10(),ACCENT,SURFACE,0);
    button(d,N_CANCEL,"Cancel",bold10(),BG,INK,0);
    reveal(d,entry);
}
/// Height of t wrapped to width w in font f, as a word-wrapping static control draws it.
fn wrapped_h(f: HFONT, t: &str, w: i32) -> i32 {
    unsafe {
        let dc = GetDC(null_mut());
        let old = SelectObject(dc, f as _);
        let mut r = rect(0, 0, w, 0);
        let t = wide(t);
        DrawTextW(dc, t.as_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(dc, old);
        ReleaseDC(null_mut(), dc);
        r.bottom
    }
}
// project_action('trash'): simpledialog.askstring('Move to trash', ...). Cancel leaves the project as it is.
const TRASH_W: i32 = 520;
fn project_trash_dialog(folder:PathBuf,name:&str){
    let chats=crate::profile::chats(&folder).len();
    let disk=if folder.join("project.raw").is_file(){" its VM disk,"}else{""};
    let text=format!("Move \"{name}\" to FreeHand trash?\n\nThis takes {chats} chat(s),{disk} evidence and settings out of the sidebar \
                      and pauses its timers. Folders you imported from are not touched. Type trash in Settings to restore it or to purge it for good.\
                      \n\nType the project name to confirm:");
    let f=font(F,10,false);
    // The layout below: the wrapped prompt, the entry, then the OK row (bsize with pady 5).
    let h=12+wrapped_h(f,&text,TRASH_W-28)+6+entry_h()+12+metrics(bold10()).1+10+12;
    let d=dialog(Kind::ProjectTrash(folder),"Move to trash",TRASH_W,h,120,120,true);
    label(d,N_LABEL,&text,f,INK,BG);
    let entry=field(d,N_ENTRY,"",font(F,11,false),0);
    button(d,N_OK,"OK",bold10(),ACCENT,SURFACE,0);
    button(d,N_CANCEL,"Cancel",bold10(),BG,INK,0);
    reveal(d,entry);
}
fn name_ok(d: HWND) {
    let name = get_text(item(d, N_ENTRY));
    if let Some(Kind::MoveName(src,text))=kind(d){
        close_dialog(d);
        if crate::py_strip(&name).is_empty() { return }
        if message(main_hwnd(),&text,"Move folder in",MB_OKCANCEL|MB_ICONQUESTION)!=IDOK { return }
        with_app(|a|a.move_project(src,&name));
        return
    }
    // askstring returns, then the action runs: its refusal comes after the prompt has closed.
    if let Some(Kind::ProjectTrash(folder))=kind(d){
        close_dialog(d);
        with_app(|a|a.project_action("trash",folder,Some(name)));
        return
    }
    if let Some(Kind::ProjectLabel(folder,group))=kind(d){
        close_dialog(d);
        // do_rename does nothing for a blank name; do_group ungroups.
        if !group && crate::py_strip(&name).is_empty() { return }
        let res=with_app(|a|if group{a.project_group_change(&folder,&name)}else{a.project_name_change(&folder,&name)});
        // SidebarManager's ValueError reaches report_callback_exception, which shows it in an error box.
        if let Some(Err(e))=res{message(main_hwnd(),&crate::cut(&e,500),"Baryframe",MB_OK|MB_ICONERROR);}
        return
    }
    let src = match kind(d) { Some(Kind::Name(src)) => src, _ => None };
    close_dialog(d);
    let Some(src) = src else { with_app(|a| a.new_project(&name)); return };
    if name.trim().is_empty() { return }
    let text = format!("{}\n\nA one-time copy will live inside a new VM. Windows files stay unchanged. Common secrets, links, Git history and dependency folders are skipped. \
                        Filters cannot detect every secret. Review your folder first. Content read by the agent may be sent to the selected provider.", tk_path(&src));
    if message(main_hwnd(), &text, "Import a copy", MB_OKCANCEL | MB_ICONQUESTION) != IDOK { return }
    with_app(|a| a.import_project(src, &name));
}
/// Tk's file dialogs hand back paths with forward slashes, and the app shows them that way.
fn tk_path(p: &std::path::Path) -> String { p.display().to_string().replace('\\', "/") }
// new_project(copy=True): pick a folder, refuse a root, home or FreeHand folder before any project exists, then ask for a name.
fn import_folder(main: HWND) {
    if with_app(|a| !a.held()) != Some(true) { return }
    let Some(src) = file_dialog(main, "Copy a project into a new VM", false) else { return };
    if let Some(Err(e)) = with_app(|a| a.importable(&src)) { message(main, &e, "Import folder", MB_OK | MB_ICONINFORMATION); return }
    name_dialog(Some(src));
}
// move_project: pick a folder, preview it, and stop there if any of it would be left out. Then a name, and the OK in name_ok.
fn move_folder(main: HWND) {
    if with_app(|a| !a.held()) != Some(true) { return }
    let Some(src) = file_dialog(main, "Move a folder into FreeHand", false) else { return };
    let text = match with_app(|a| a.move_preview(&src)) {
        Some(Ok(t)) => t,
        Some(Err(e)) => { message(main, &e, "Move folder in", MB_OK | MB_ICONINFORMATION); return }
        None => return,
    };
    let first = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let d = dialog(Kind::MoveName(src, text), "Move folder in", 320, 128, 120, 120, true);
    label(d, N_LABEL, "Name this private project", font(F, 10, false), INK, BG);
    let entry = field(d, N_ENTRY, &first, font(F, 11, false), 0);
    send(entry, EM_SETSEL, 0, -1);
    button(d, N_OK, "OK", bold10(), ACCENT, SURFACE, 0);
    button(d, N_CANCEL, "Cancel", bold10(), BG, INK, 0);
    reveal(d, entry);
}
// move_project's offer(): the second approval, asked only after every file was verified in the VM. No timer starts a turn meanwhile.
fn original_dialog(folder: PathBuf, src: &str) {
    ui(|u| u.modal += 1);
    let ok = message(main_hwnd(), &format!("Every file was verified in the VM.\n\nDelete the original folder now?\n{src}\n\n\
                     Cancel keeps it. It is checked again first and kept if anything changed."), "Remove the original?", MB_OKCANCEL | MB_ICONQUESTION) == IDOK;
    ui(|u| u.modal -= 1);
    if ok { with_app(|a| a.remove_original(folder)); }
}
// App.export: asksaveasfilename(title='Save a new archive. ...', defaultextension='.zip', filetypes=[('ZIP', '*.zip')]).
fn export_project(main: HWND) {
    if with_app(|a| !a.held()) != Some(true) { return }
    let Some(path) = file_dialog(main, "Save a new archive. Treat generated files as untrusted.", true) else { return };
    ui(|u|u.modal+=1);
    let freeze=ask(main,"Export project","Make a verified freeze? Yes adds SHA-256 checksums, finalized chat cursors and evidence digests, then verifies the archive. It is not a full backup and does not include the VM disk, keys or app settings. No makes a plain file export.");
    ui(|u|u.modal-=1);
    with_app(|a|if freeze{a.export_freeze(path)}else if !a.held(){a.export(path)});
}
// App.evidence from its first question on. The command has already said that the change waits for this window, so what comes of
// it is added below that: in the Settings console if it is open, otherwise in the chat.
fn evidence_dialog(name: String, adding: bool) {
    if with_app(|a| !a.held()) != Some(true) { return }
    let owner = unsafe { GetLastActivePopup(main_hwnd()) };
    let owner = if owner.is_null() { main_hwnd() } else { owner };
    ui(|u| u.modal += 1);
    let approved = evidence_ask(owner, &name, adding);
    ui(|u| u.modal -= 1);
    let answer = match approved { Ok(source) => { with_app(|a| a.evidence_update(name, source)); return } Err(answer) => answer };
    match ui(|u| u.dialogs.iter().find(|(_, d)| matches!(d.kind, Kind::Settings(_))).map(|(d, _)| *d)) {
        Some(console) => console_show(console as HWND, &format!("{answer}\n")),
        None => { with_app(|a| a.view.write(&format!("{answer}\n"), &["info"])); }
    }
}
/// The folder to add, or None to remove the set. Err is what the command answers instead.
fn evidence_ask(owner: HWND, name: &str, adding: bool) -> Result<Option<PathBuf>, String> {
    let agreed = |title: &str, text: &str| message(owner, text, title, MB_OKCANCEL | MB_ICONQUESTION) == IDOK;
    if !adding {
        // The last sentence is this version's own.
        let text = format!("Delete evidence set {name} and its image from this project? The Windows source folder is not touched. Files in /data/project are not affected. \
                            Information already sent to a model is not removed.");
        return if agreed("Remove evidence", &text) { Ok(None) } else { Err("Not removed.".into()) }
    }
    let Some(src) = file_dialog(owner, &format!("Folder to copy into evidence set {name}"), false) else { return Err("No folder chosen.".into()) };
    if let Some(Err(refusal)) = with_app(|a| a.importable(&src)) { return Err(refusal) }
    let text = format!("{}\n\nA one-time copy goes into a new read-only disk for this project, mounted at /evidence/{name}. A SHA-256 manifest is made from the copied bytes. \
                        Windows files stay unchanged. The same filters as Import folder apply, so common secrets, links, Git history and dependency folders are skipped. \
                        The model in this project can read the evidence and send its content to the selected provider.", tk_path(&src));
    if agreed("Add read-only evidence", &text) { Ok(Some(src)) } else { Err("Not added.".into()) }
}
/// The shell's folder picker or save dialog, as Tk uses them on Windows. None when cancelled.
fn file_dialog(owner: HWND, title: &str, save: bool) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use winapi::shared::wtypesbase::CLSCTX_INPROC_SERVER;
    use winapi::um::combaseapi::{CoCreateInstance, CoTaskMemFree};
    use winapi::um::shobjidl::{IFileDialog, IFileOpenDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS};
    use winapi::um::shobjidl_core::{CLSID_FileOpenDialog, CLSID_FileSaveDialog, IShellItem, SIGDN_FILESYSPATH};
    use winapi::um::shtypes::COMDLG_FILTERSPEC;
    use winapi::Interface;
    unsafe {
        let mut p: *mut winapi::ctypes::c_void = null_mut();
        let made = if save { CoCreateInstance(&CLSID_FileSaveDialog, null_mut(), CLSCTX_INPROC_SERVER, &IFileSaveDialog::uuidof(), &mut p) }
                   else { CoCreateInstance(&CLSID_FileOpenDialog, null_mut(), CLSCTX_INPROC_SERVER, &IFileOpenDialog::uuidof(), &mut p) };
        if made < 0 || p.is_null() { return None }
        let d = &*(p as *mut IFileDialog);
        let mut opts = 0;
        d.GetOptions(&mut opts);
        d.SetOptions(opts | FOS_FORCEFILESYSTEM | if save { FOS_OVERWRITEPROMPT } else { FOS_PICKFOLDERS });
        let t = wide(title);
        d.SetTitle(t.as_ptr());
        let (name, spec, ext) = (wide("ZIP (*.zip)"), wide("*.zip"), wide("zip"));
        if save {
            let types = [COMDLG_FILTERSPEC { pszName: name.as_ptr(), pszSpec: spec.as_ptr() }];
            d.SetFileTypes(1, types.as_ptr());
            d.SetDefaultExtension(ext.as_ptr());
        }
        let mut out = None;
        if d.Show(owner) >= 0 {
            let mut item: *mut IShellItem = null_mut();
            if d.GetResult(&mut item) >= 0 && !item.is_null() {
                let mut s: *mut u16 = null_mut();
                if (*item).GetDisplayName(SIGDN_FILESYSPATH, &mut s) >= 0 && !s.is_null() {
                    let n = (0..).take_while(|&i| *s.add(i) != 0).count();
                    out = Some(PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(s, n))));
                    CoTaskMemFree(s as _);
                }
                (*item).Release();
            }
        }
        d.Release();
        out
    }
}

fn layout_dialog(d: HWND) {
    let Some(k) = kind(d) else { return };
    let (w, h) = client(d);
    match k {
        Kind::Keys(_) => layout_keys(d, w, h),
        Kind::Policy => layout_policy(d, w),
        Kind::Settings(_) => layout_console(d, w, h),
        Kind::Shell => layout_bottom(d, w, h, H_TITLE, H_SUB, 16, 6, |_| 0, H_BOX, &[(H_RUN, 10, true), (H_STRICT, 0, false)], 15),
        Kind::Memory => layout_bottom(d, w, h, M_TITLE, M_HINT, 15, 4, |y| layout_last(d, w, y), M_BOX, &[(M_USE, 10, true), (M_SUM, 10, false)], 16),
        Kind::Compaction(_) => layout_bottom(d, w, h, M_TITLE, M_HINT, 14, 4, |y| layout_facts(d, w, y), M_BOX, &[(M_CLOSE, 10, true)], 16),
        Kind::Cli(_) => layout_cli(d, w, h),
        Kind::Name(_) | Kind::MoveName(_,_) | Kind::ProjectLabel(_,_) | Kind::ProjectTrash(_) => {
            let l10 = if matches!(k, Kind::ProjectTrash(_)) { wrapped_h(font(F, 10, false), &get_text(item(d, N_LABEL)), w - 28) } else { metrics(font(F, 10, false)).1 };
            place(item(d, N_LABEL), 14, 12, w - 28, l10);
            place(item(d, N_ENTRY), 14, 12 + l10 + 6, w - 28, entry_h());
            let (ow, oh) = bsize(item(d, N_OK), 14, 5);
            let (cw, _) = bsize(item(d, N_CANCEL), 10, 5);
            place(item(d, N_CANCEL), w - 14 - cw, h - 12 - oh, cw, oh);
            place(item(d, N_OK), w - 14 - cw - 8 - ow, h - 12 - oh, ow, oh);
        }
    }
}
fn dlg_command(d: HWND, id: i32, code: u16) {
    let Some(k) = kind(d) else { return };
    let click = code == BN_CLICKED as u16;
    // A list the owner has chosen in. The model box of Project CLIs takes typing and is only read when it is needed.
    let chosen = id != C_MODEL && chose(item(d, id), code);
    match (k, id) {
        // Connections.policies: the one window gives way to the other.
        (Kind::Keys(_), K_POLICY) if click => { close_dialog(d); policy_dialog() }
        (Kind::Policy, P_MODE) if chosen => policy_refresh(d),
        (Kind::Policy, P_SAVE) if click => policy_save(d),
        (Kind::Keys(k), K_PROVIDER | K_AUTH) if chosen => { keys_switch(d, &k); }
        (Kind::Keys(k), K_COMP_FMT) if chosen => { keys_edited(&k); set_text(item(d, K_TARGET), store::format_label(&combo_text(item(d, K_COMP_FMT))).unwrap_or("")) }
        (Kind::Keys(k), K_KEY | K_COMP_NAME | K_COMP_URL | K_REGION) if code == EN_CHANGE as u16 => keys_edited(&k),
        (Kind::Keys(k), K_LOAD) if click => keys_load(d, &k),
        (Kind::Keys(k), K_DELETE) if click => keys_forget(d, &k),
        (Kind::Keys(k), K_LOGIN) if click => keys_login(d, &k),
        (Kind::Keys(k), K_USE) if click => keys_apply(d, &k),
        (Kind::Keys(k), K_ALL) if click => keys_filter(d, &k),
        (Kind::Keys(k), K_FILTER) if code == EN_CHANGE as u16 => keys_filter(d, &k),
        (Kind::Keys(k), K_MODEL) if code == EN_CHANGE as u16 => keys_describe(d, &k),
        (Kind::Settings(c), S_CACHE) if code == EN_KILLFOCUS && !c.closing.get() => console_cache(d),
        (Kind::Settings(_), S_WAKE) if chosen => console_wake(d),
        (Kind::Settings(_), S_STRIPPED) if click => console_command(d, "stripped"),
        (Kind::Settings(_), S_PROMPT) if click => console_command(d, "prompt"),
        (Kind::Settings(_), S_LOG) if click => { let v = if checked(item(d, S_LOG)) { "detail" } else { "summary" }; if let Some(o) = with_app(|a| a.command(&format!("strip_log {v}"))) { console_show(d, &o) } }
        (Kind::Shell, H_RUN) if click => shell_run(d),
        (Kind::Cli(model), C_TOOL) if chosen => cli_fill(d, &model),
        (Kind::Cli(_), C_RUN) if click => cli_run(d),
        (Kind::Memory, M_USE) if click => { let v = get_text(item(d, M_BOX)); if with_app(|a| a.memory_save(&v)) == Some(true) { close_dialog(d) } }
        (Kind::Memory, M_LAST) if click => compaction_dialog(d),
        (Kind::Compaction(_), M_CLOSE) if click => close_dialog(d),
        (Kind::Memory, M_SUM) if click => { close_dialog(d); with_app(|a| a.summarize()); }
        (Kind::Name(_) | Kind::MoveName(_,_) | Kind::ProjectLabel(_,_) | Kind::ProjectTrash(_), N_OK) if click => name_ok(d),
        (Kind::Name(_) | Kind::MoveName(_,_) | Kind::ProjectLabel(_,_) | Kind::ProjectTrash(_), N_CANCEL) if click => close_dialog(d),
        _ => {}
    }
}
unsafe fn dlg_notify(d: HWND, l: LPARAM) -> LRESULT {
    let hdr = &*(l as *const NMHDR);
    if hdr.idFrom == S_CACHE_ARROWS as usize && hdr.code == UDN_DELTAPOS {
        console_step(d, (*(l as *const NMUPDOWN)).iDelta > 0);
        return 1
    }
    let Some(Kind::Keys(k)) = kind(d) else { return 0 };
    if hdr.idFrom != K_LIST as usize { return 0 }
    if hdr.code == LVN_ITEMCHANGED {
        let nm = &*(l as *const NMLISTVIEW);
        if nm.uNewState & LVIS_SELECTED != 0 && nm.uOldState & LVIS_SELECTED == 0 {
            let mid = k.k.borrow().visible.get(nm.iItem as usize).cloned();
            if let Some(mid) = mid { if mid != get_text(item(d, K_MODEL)) { set_text(item(d, K_MODEL), &mid) } }
        }
    } else if hdr.code == NM_DBLCLK { keys_apply(d, &k) }
    0
}
unsafe extern "system" fn dlg_proc(h: HWND, m: UINT, w: WPARAM, l: LPARAM) -> LRESULT {
    // connect's cursor, over everything in the window.
    if m == WM_SETCURSOR && LOWORD(l as u32) as LRESULT == HTCLIENT && matches!(kind(h), Some(Kind::Keys(k)) if k.load.borrow().is_some()) {
        SetCursor(LoadCursorW(null_mut(), IDC_WAIT));
        return 1
    }
    if let Some(r) = common(h, m, w, l) { return r }
    match m {
        WM_SIZE => { layout_dialog(h); 0 }
        WM_COMMAND => {
            let code = HIWORD(w as u32);
            // As in Tk, a click on a button leaves the keyboard where it was.
            if code == BN_CLICKED as u16 && ui(|u| u.click && u.styles.get(&(l as usize)).is_some_and(|s| s.button)) { SetFocus(h); }
            dlg_command(h, LOWORD(w as u32) as i32, code);
            0
        }
        WM_PASTED => { if let Some(Kind::Keys(k)) = kind(h) { keys_pasted(h, &k) } 0 }
        WM_NOTIFY => dlg_notify(h, l),
        WM_GETMINMAXINFO if matches!(kind(h), Some(Kind::Settings(_))) => {
            let (w, hh) = console_least();
            let mut r = rect(0, 0, w, hh);
            AdjustWindowRectEx(&mut r, GetWindowLongW(h, GWL_STYLE) as u32, 0, 0);
            (*(l as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: r.right - r.left, y: r.bottom - r.top };
            0
        }
        WM_TIMER if w == 11 => { if let Some(Kind::Keys(k)) = kind(h) { keys_loaded(h, &k) }; 0 }
        WM_TIMER if w == 12 => {
            // A list set by a script tells nobody, so both are looked at here too, unless the owner has one open.
            if let Some(Kind::Keys(k)) = kind(h) {
                if ![K_PROVIDER, K_AUTH].iter().any(|i| dropped(item(h, *i))) && !keys_switch(h, &k) { keys_refreshed(h, &k) }
            }
            0
        }
        WM_CLOSE => { close_dialog(h); 0 }
        WM_DESTROY => {
            let gone = ui(|u| { u.panels.remove(&(h as usize)); u.dialogs.remove(&(h as usize)) });
            if gone.is_some_and(|d| d.modal) && ui(|u| { u.modal -= 1; u.modal <= 0 }) { enable(main_hwnd(), true) }
            0
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}

fn is_class(h: HWND, name: &str) -> bool {
    let mut class = [0u16; 32];
    let n = unsafe { GetClassNameW(h, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
    String::from_utf16_lossy(&class[..n]).eq_ignore_ascii_case(name)
}
/// Keys on a drop-down list, as Tk has them: Down opens a closed one, and no other key changes its choice. Win32 would take another
/// row at once, for a letter too. Tab in an open list takes the row it is on before it goes on.
unsafe fn list_key(msg: &MSG) -> bool {
    if !is_class(msg.hwnd, "ComboBox") { return false }
    let key = if msg.message == WM_KEYDOWN { msg.wParam as i32 } else { 0 };
    if dropped(msg.hwnd) {
        if key == VK_TAB { send(msg.hwnd, WM_KEYDOWN, VK_RETURN as WPARAM, 0); }
        return false
    }
    if key == VK_DOWN { send(msg.hwnd, CB_SHOWDROPDOWN, 1, 0); }
    msg.message == WM_CHAR || (VK_PRIOR..=VK_DOWN).contains(&key)
}
/// Ctrl + Backspace erases what is selected, or else the word before the caret. An edit control types a box character for it.
unsafe fn erase_word(h: HWND) -> bool {
    let style = GetWindowLongW(h, GWL_STYLE) as u32;
    if !is_class(h, "Edit") || style & ES_READONLY != 0 { return false }
    let (mut from, mut to) = (0u32, 0u32);
    send(h, EM_GETSEL, &mut from as *mut u32 as WPARAM, &mut to as *mut u32 as LPARAM);
    if from == to {
        // As the control counts: a line break is two characters.
        let mut t = vec![0u16; GetWindowTextLengthW(h).max(0) as usize + 1];
        let n = GetWindowTextW(h, t.as_mut_ptr(), t.len() as i32).max(0) as usize;
        let t = &t[..n.min(to as usize)];
        let (blank, ends) = (|c: u16| c == 32 || c == 9 || c == 0xa0, |c: u16| c == 13 || c == 10);
        let mut at = t.len();
        // Where a word of a hidden key begins is not shown.
        if style & ES_PASSWORD != 0 { at = 0 }
        else if at > 0 && ends(t[at - 1]) { at -= if t[..at].ends_with(&[13, 10]) { 2 } else { 1 } }
        else {
            while at > 0 && blank(t[at - 1]) { at -= 1 }
            while at > 0 && !blank(t[at - 1]) && !ends(t[at - 1]) { at -= 1 }
        }
        send(h, EM_SETSEL, at, to as LPARAM);
    }
    send(h, EM_REPLACESEL, 1, wide("").as_ptr() as LPARAM);
    true
}
/// Keys the Tk window bound: Enter sends (Shift + Enter is a new line), Ctrl+K, Ctrl+N, Escape; and in dialogs Escape
/// closes, Ctrl+Enter runs the shell, Enter runs a console line, Up and Down recall one.
unsafe fn pre(msg: &MSG) -> bool {
    ui(|u| { u.click = msg.message == WM_LBUTTONUP; u.shut = false });
    let root = GetAncestor(msg.hwnd, GA_ROOT);
    let main = ui(|u| u.main).filter(|m| m.hwnd == root);
    if msg.message == WM_LBUTTONDOWN {
        // Before a button takes the keyboard. It gets it back after the click (WM_SETFOCUS in common).
        keep_focus(root);
        if main.is_none_or(|m| m.transcript != msg.hwnd) { return false }
        let mut point=POINT{x:msg.lParam as i16 as i32,y:(msg.lParam>>16) as i16 as i32};
        // RichEdit EM_CHARFROMPOS uses a POINTL and returns a full character offset.
        let pos=send(msg.hwnd,WM_USER+39,0,&mut point as *mut POINT as LPARAM) as i32;
        return with_app(|a|a.view.click_call(pos)).unwrap_or(false);
    }
    if !matches!(msg.message, WM_KEYDOWN | WM_CHAR) { return false }
    let key = msg.wParam as i32;
    let held = |k: i32| GetKeyState(k) < 0;
    // AltGr arrives as Ctrl with Alt. What it types is text.
    let (ctrl, shift) = (held(VK_CONTROL) && !held(VK_MENU), held(VK_SHIFT));
    // Typing and pasting are meant for the input box, wherever the last click went. Neither has a use in the transcript or a sidebar list.
    if let Some(m) = main.filter(|m| msg.hwnd != m.input && !dropped(msg.hwnd)) {
        let typed = msg.message == WM_CHAR && key >= 32 && key != 127;
        let paste = msg.message == WM_KEYDOWN && (ctrl && key == 'V' as i32 || shift && key == VK_INSERT);
        if typed || paste {
            SetFocus(m.input);
            if typed { send(m.input, WM_CHAR, msg.wParam, msg.lParam); } else { send(m.input, WM_PASTE, 0, 0); }
            return true
        }
    }
    if list_key(msg) { return true }
    if msg.message != WM_KEYDOWN { return false }
    if ctrl && key == VK_BACK && erase_word(msg.hwnd) { return true }
    if let Some(m) = main {
        if key == VK_RETURN && msg.hwnd == m.input && !shift { with_app(|a| a.send()); return true }
        if ctrl && key == 'K' as i32 { with_app(|a| a.settings(Some("Anthropic"))); return true }
        if ctrl && key == 'N' as i32 { with_app(|a| a.new_chat()); return true }
        if key == VK_ESCAPE && !dropped(msg.hwnd) { with_app(|a| a.stop()); return true }
        return false
    }
    let Some(k) = kind(root) else { return false };
    // Escape on an open list closes the list and nothing else.
    if key == VK_ESCAPE { if dropped(msg.hwnd) { return false } close_dialog(root); return true }
    // In a box for several lines, as Tk's Text has it: Tab types a tab, Ctrl + Tab goes on to the next control, and so does Tab in a
    // text that cannot be changed. An edit control does none of it here: it asks its dialog box to move on, and this window is not one.
    if key == VK_TAB && send(msg.hwnd, WM_GETDLGCODE, 0, 0) & (DLGC_WANTALLKEYS | DLGC_HASSETSEL) as isize == (DLGC_WANTALLKEYS | DLGC_HASSETSEL) as isize {
        let fixed = GetWindowLongW(msg.hwnd, GWL_STYLE) as u32 & ES_READONLY != 0;
        if ctrl || fixed && !shift { SetFocus(GetNextDlgTabItem(root, msg.hwnd, shift as BOOL)); }
        else if !shift { send(msg.hwnd, EM_REPLACESEL, 1, wide("\t").as_ptr() as LPARAM); }
        return true
    }
    match k {
        Kind::Shell if key == VK_RETURN && ctrl => { shell_run(root); true }
        Kind::Cli(_) if key == VK_RETURN && ctrl => { cli_run(root); true }
        Kind::Settings(_) if msg.hwnd == item(root, S_CACHE) && key == VK_RETURN => { console_cache(root); true }
        Kind::Settings(c) if msg.hwnd == item(root, S_ENTRY) => match key {
            VK_RETURN => { console_run(root, &c); true }
            VK_UP => { console_recall(root, &c, -1); true }
            VK_DOWN => { console_recall(root, &c, 1); true }
            _ => false,
        },
        Kind::Keys(k) if key == VK_RETURN => {
            let at = |ids: &[i32]| ids.iter().any(|i| item(root, *i) == msg.hwnd);
            if at(&[K_KEY, K_COMP_URL, K_REGION]) { keys_load(root, &k) } else if at(&[K_MODEL, K_LIST]) { keys_apply(root, &k) } else { return false }
            true
        }
        Kind::Name(_) | Kind::MoveName(_,_) | Kind::ProjectLabel(_,_) | Kind::ProjectTrash(_) if key == VK_RETURN => { name_ok(root); true }
        _ => false,
    }
}

/// Common controls 6 (themed combo boxes and list views) without a resource: an activation context from a manifest file.
unsafe fn visual_styles() {
    use winapi::um::winbase::{ActivateActCtx, CreateActCtxW, ACTCTXW};
    let path = std::env::temp_dir().join(format!("Baryframe.controls.{}.manifest", std::process::id()));
    let text = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0"><dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency></assembly>"#;
    if std::fs::write(&path, text).is_err() { return }
    let p = wide(&path.to_string_lossy());
    let mut ctx: ACTCTXW = std::mem::zeroed();
    ctx.cbSize = std::mem::size_of::<ACTCTXW>() as u32;
    ctx.lpSource = p.as_ptr();
    let h = CreateActCtxW(&ctx);
    // Windows has read it by now.
    let _ = std::fs::remove_file(&path);
    if h != winapi::um::handleapi::INVALID_HANDLE_VALUE { let mut cookie = 0; ActivateActCtx(h, &mut cookie); }
}
/// ctypes.windll.<dll>.<name>(arg), ignoring a missing DLL or function as app.py's contextlib.suppress does.
unsafe fn optional(dll: &str, name: &str, arg: usize) {
    let m = LoadLibraryW(wide(dll).as_ptr());
    if m.is_null() { return }
    let f = GetProcAddress(m, format!("{name}\0").as_ptr() as *const i8);
    if f.is_null() { return }
    let f: unsafe extern "system" fn(usize) -> i32 = std::mem::transmute(f);
    f(arg);
}

/// app.py's __main__: DATA is the data folder beside the program, the guest tools come from Windows and the runtime folder.
pub fn run() {
    let _ = crate::provider::NATIVE.set(crate::claude_native::native_factory);
    unsafe {
        optional("shcore.dll", "SetProcessDpiAwareness", 1);
        // The shell's file dialogs are COM objects, and Tk's run in a single-threaded apartment too.
        winapi::um::combaseapi::CoInitializeEx(null_mut(), winapi::um::objbase::COINIT_APARTMENTTHREADED | winapi::um::objbase::COINIT_DISABLE_OLE1DDE);
        let id = wide("Barycentric.Baryframe");
        optional("shell32.dll", "SetCurrentProcessExplicitAppUserModelID", id.as_ptr() as usize);
        visual_styles();
        let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES | ICC_UPDOWN_CLASS };
        InitCommonControlsEx(&icc);
        LoadLibraryW(wide("Msftedit.dll").as_ptr());
        let dc = GetDC(null_mut());
        let dpi = GetDeviceCaps(dc, LOGPIXELSY);
        ReleaseDC(null_mut(), dc);
        ui(|u| u.dpi = dpi.max(96));
        let item_h = metrics(font(F, 11, false)).1 + 4;
        ui(|u| u.item_h = item_h);
        let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
        let ico = exe.join("assets").join("orbit.ico");
        let icon = if ico.is_file() { LoadImageW(null_mut(), wide(&ico.to_string_lossy()).as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE | LR_DEFAULTSIZE) as HICON } else { null_mut() };
        let icon = if icon.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { icon };
        for (name, proc_) in [("Baryframe", main_proc as unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT), ("BaryframeDialog", dlg_proc)] {
            let cls = wide(name);
            let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, style: CS_HREDRAW | CS_VREDRAW, lpfnWndProc: Some(proc_), cbClsExtra: 0, cbWndExtra: 0,
                hInstance: hinst(), hIcon: icon, hCursor: LoadCursorW(null_mut(), IDC_ARROW), hbrBackground: brush(BG), lpszMenuName: null(), lpszClassName: cls.as_ptr(), hIconSm: icon };
            RegisterClassExW(&wc);
        }
        let mut r = rect(0, 0, 1100, 760);
        AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, 0, 0);
        let hwnd = CreateWindowExW(0, wide("Baryframe").as_ptr(), wide("Baryframe").as_ptr(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT,
                                   r.right - r.left, r.bottom - r.top, null_mut(), null_mut(), hinst(), null_mut());
        if hwnd.is_null() { return }
        let m = build_main(hwnd);
        ui(|u| u.main = Some(m));
        layout_main(&m);
        subclass_transcript(m.transcript);
        let view = WinView { m, t: Default::default(), at_start: true,tail_call:None };
        #[cfg(not(fh_fixture_route))]
        let endpoint = None;
        // The test-only build talks to a loopback fixture and nothing else: without one it does not start.
        #[cfg(fh_fixture_route)]
        let endpoint = match crate::cli::fixture_port() {
            Some(port) => Some((false, "127.0.0.1".to_string(), port)),
            None => { message(hwnd, "Fixture build: set BF_FIXTURE_ROUTE to a loopback port.", "Baryframe", MB_OK | MB_ICONERROR); DestroyWindow(hwnd); return }
        };
        let host = Host { data: exe.join("data"), seal: Arc::new(crate::windows::Dpapi), paths: crate::guest::Paths::installed(&exe), endpoint };
        match App::new(Box::new(view), host) {
            Ok(mut app) => {
                app.check_model_lists();
                APP.with(|a| *a.borrow_mut() = Some(app)); sync_sidebar_bar()
            }
            Err(e) => {
                // 'FreeHand is already running.' has been said and the window is gone; anything else is shown like app.py's showerror.
                if IsWindow(hwnd) != 0 { message(hwnd, &crate::cut(&e, 500), "Baryframe", MB_OK | MB_ICONERROR); DestroyWindow(hwnd); }
                return;
            }
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetTimer(hwnd, 1, 60, None);
        SetFocus(m.input);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL) {
                with_app(|a| a.touch());
            }
            if pre(&msg) { continue }
            let root = GetAncestor(msg.hwnd, GA_ROOT);
            if !root.is_null() && kind(root).is_some() && IsDialogMessageW(root, &mut msg) != 0 { continue }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        APP.with(|a| drop(a.borrow_mut().take()));
        crate::run_folders_gone(std::time::Duration::from_secs(3));
    }
}


#[cfg(test)]
mod long_transcript_repro {
    use super::*;
    use std::time::{Instant,Duration};

    // This is an entirely hidden fixture RichEdit, not the live app, and it never creates App, Host, VM or provider.
    struct Hidden(HWND);
    impl Drop for Hidden { fn drop(&mut self){unsafe{DestroyWindow(self.0);}} }

    fn measure(calls: usize, replay: bool) -> (String,Vec<(i32,i32,usize)>,usize,Duration,Duration) {
        let parent=unsafe{CreateWindowExW(0,wide("STATIC").as_ptr(),wide("isolated transcript fixture").as_ptr(),
            WS_POPUP,0,0,800,600,null_mut(),null_mut(),hinst(),null_mut())};
        assert!(!parent.is_null());
        let _guard=Hidden(parent);
        let re=unsafe{CreateWindowExW(0,wide("RICHEDIT50W").as_ptr(),wide("").as_ptr(),
            WS_CHILD|ES_MULTILINE|ES_READONLY|WS_VSCROLL|ES_AUTOVSCROLL|ES_NOHIDESEL,0,0,800,600,
            parent,null_mut(),hinst(),null_mut())};
        assert!(!re.is_null());
        send(re,EM_EXLIMITTEXT,0,-1);
        send(re,EM_SETBKGNDCOLOR,0,SURFACE as LPARAM);
        send(re,WM_SETFONT,font(F,11,false) as WPARAM,0);
        ui(|u|{u.dpi=96;u.call_heads.clear();});
        let mut m:Main=unsafe{std::mem::zeroed()};
        m.hwnd=parent;m.transcript=re;m.size=11;
        let mut view=WinView{m,t:Default::default(),at_start:true,tail_call:None};
        let began=Instant::now();let mut result_time=Duration::ZERO;
        let text="Synthetic long transcript line (not real data). ".repeat(9);
        let output=format!("Exit 0
{}
","synthetic result ".repeat(40));
        for i in 0..calls {
            for j in 0..8 {view.write(&format!("{i}:{j} {text}
"),&[]);}
            let id=format!("fixture-{i}");
            view.call_start(crate::deskui::Call::new(&id,"synthetic command",true));
            let start=Instant::now();
            view.call_result(&id,&output,&output,i%8==0,replay);
            result_time+=start.elapsed();
        }
        if replay {view.replay_done();}
        let spent=began.elapsed();
        let shown=get_text(re);
        let heads=ui(|u|u.call_heads.clone());
        (shown,heads,view.t.segs.len(),spent,result_time)
    }

    fn format_samples(re:HWND,heads:&[(i32,i32,usize)]) -> Vec<(u32,i32,u32,u32,[u16;32],i32,i32,i32)> {
        let end=rich_end(re);
        let mut positions=(0..end).step_by(40).collect::<Vec<_>>();
        positions.extend(heads.iter().flat_map(|(a,b,_)|[*a,b.saturating_sub(1)]));
        positions.push(end.saturating_sub(1));positions.sort_unstable();positions.dedup();
        let mut result=vec![];
        for pos in positions.into_iter().filter(|p|*p>=0&&*p<end) {
            let mut cr=CharRange{min:pos,max:pos+1};
            send(re,EM_EXSETSEL,0,&mut cr as *mut CharRange as LPARAM);
            let mut cf:CharFormat2=unsafe{std::mem::zeroed()};cf.cbSize=116;
            send(re,WM_USER+58,1,&mut cf as *mut CharFormat2 as LPARAM);
            let mut pf:ParaFormat2=unsafe{std::mem::zeroed()};pf.cbSize=188;
            send(re,WM_USER+61,0,&mut pf as *mut ParaFormat2 as LPARAM);
            result.push((cf.dwEffects,cf.yHeight,cf.crTextColor,cf.crBackColor,cf.szFaceName,pf.dxStartIndent,pf.dySpaceBefore,pf.dySpaceAfter));
        }
        result
    }
    fn assert_matches_full(v:&mut WinView){
        let re=v.m.transcript;
        let before=get_text(re);
        let heads=ui(|u|u.call_heads.clone());
        let formats=format_samples(re,&heads);
        v.rebuild();
        let after=get_text(re);
        let new_heads=ui(|u|u.call_heads.clone());
        assert!(before==after,"tail text differs from full rebuild: {} vs {}",before.len(),after.len());
        assert_eq!(heads,new_heads);
        assert_eq!(formats,format_samples(re,&new_heads),"character/paragraph formatting differs");
    }
    #[test]
    fn tail_render_matches_full_rebuild(){
        let loaded=unsafe{LoadLibraryW(wide("Msftedit.dll").as_ptr())};assert!(!loaded.is_null());
        let parent=unsafe{CreateWindowExW(0,wide("STATIC").as_ptr(),wide("isolated transcript fixture").as_ptr(),
            WS_POPUP,0,0,800,600,null_mut(),null_mut(),hinst(),null_mut())};assert!(!parent.is_null());
        let _guard=Hidden(parent);
        let re=unsafe{CreateWindowExW(0,wide("RICHEDIT50W").as_ptr(),wide("").as_ptr(),
            WS_CHILD|ES_MULTILINE|ES_READONLY|WS_VSCROLL|ES_AUTOVSCROLL|ES_NOHIDESEL,0,0,800,600,
            parent,null_mut(),hinst(),null_mut())};assert!(!re.is_null());
        send(re,EM_EXLIMITTEXT,0,-1);send(re,EM_SETBKGNDCOLOR,0,SURFACE as LPARAM);
        send(re,WM_SETFONT,font(F,11,false) as WPARAM,0);
        ui(|u|{u.dpi=96;u.call_heads.clear();});
        let mut m:Main=unsafe{std::mem::zeroed()};m.hwnd=parent;m.transcript=re;m.size=11;
        let mut v=WinView{m,t:Default::default(),at_start:true,tail_call:None};
        v.write("Owner λ 😀
next line
",&["you"]);
        v.write("assistant body
",&[]);
        v.call_start(crate::deskui::Call::new("folded","line1
line2",true));
        v.call_result("folded","Exit 0
","Exit 0
",false,false);assert_matches_full(&mut v);
        v.call_result("folded","Exit 1
","failure λ
",true,false);assert_matches_full(&mut v);
        v.call_start(crate::deskui::Call::new("open","open command",false));
        v.call_result("open","result","result
",false,false);assert_matches_full(&mut v);
        v.tools(true);
        v.call_start(crate::deskui::Call::new("hidden","hidden command",true));
        v.call_result("hidden","OK","OK
",false,false);assert_matches_full(&mut v);
        v.call_result("hidden","bad","error
",true,false);assert_matches_full(&mut v);
        v.tools(false);
        v.call_start(crate::deskui::Call::new("earlier","earlier command",true));
        v.call_start(crate::deskui::Call::new("later","later command",true));
        v.call_result("earlier","OK","OK
",false,false);assert_matches_full(&mut v);
        v.call_result("later","OK","OK
",false,false);assert_matches_full(&mut v);
        v.write("partial paragraph",&[]);
        v.call_start(crate::deskui::Call::new("mid","mid command",true));
        v.call_result("mid","OK","OK
",false,false);assert_matches_full(&mut v);
        v.call_result("missing","orphan","orphan
",false,false);assert_matches_full(&mut v);
    }

    #[test]
    fn synthetic_transcript_rebuild_scaling(){
        let loaded=unsafe{LoadLibraryW(wide("Msftedit.dll").as_ptr())};assert!(!loaded.is_null());
        let calls=std::env::var("BF_TRANSCRIPT_REPRO_CALLS").ok().and_then(|n|n.parse().ok()).unwrap_or(24usize).clamp(8,64);
        let (live,lh,segments,lall,lres)=measure(calls,false);
        let (batched,bh,bseg,ball,bres)=measure(calls,true);
        assert!(live==batched,"render text mismatch: {} vs {}",live.len(),batched.len());assert_eq!(lh,bh);assert_eq!(segments,bseg);
        assert!(live.contains("synthetic command"));
        assert_eq!(lh.len(),calls);
        println!("SYNTH calls={calls} segments={segments} visible_chars={} live_total_ms={} live_result_ms={} replay_total_ms={} replay_result_ms={}",
            live.len(),lall.as_millis(),lres.as_millis(),ball.as_millis(),bres.as_millis());
    }
}


#[cfg(test)]
pub(crate) mod metrics_hidden_fixture {
    use super::*;
    use std::cell::Cell;

    #[derive(Clone)]
    pub(crate) struct Snapshot { transcript: HWND, writes: Rc<Cell<usize>> }
    impl Snapshot {
        pub(crate) fn reset(&self){self.writes.set(0);}
        pub(crate) fn count(&self)->usize{self.writes.get()}
        pub(crate) fn text(&self)->String{get_text(self.transcript)}
    }
    struct Fixture { inner: WinView, parent:HWND, writes:Rc<Cell<usize>> }
    impl Drop for Fixture {fn drop(&mut self){unsafe{DestroyWindow(self.parent);}}}
    pub(crate) fn create()->(Box<dyn View>,Snapshot){
        let loaded=unsafe{LoadLibraryW(wide("Msftedit.dll").as_ptr())};assert!(!loaded.is_null());
        let parent=unsafe{CreateWindowExW(0,wide("STATIC").as_ptr(),wide("isolated metrics fixture").as_ptr(),
            WS_POPUP,0,0,800,600,null_mut(),null_mut(),hinst(),null_mut())};assert!(!parent.is_null());
        let child=|class:&str,style:DWORD|unsafe{CreateWindowExW(0,wide(class).as_ptr(),wide("").as_ptr(),
            WS_CHILD|style,0,0,800,600,parent,null_mut(),hinst(),null_mut())};
        let transcript=child("RICHEDIT50W",ES_MULTILINE|ES_READONLY|WS_VSCROLL|ES_AUTOVSCROLL|ES_NOHIDESEL);
        let meter=child("STATIC",0);let status=child("STATIC",0);let vm=child("STATIC",0);
        assert!([transcript,meter,status,vm].iter().all(|h|!h.is_null()));
        send(transcript,EM_EXLIMITTEXT,0,-1);send(transcript,EM_SETBKGNDCOLOR,0,SURFACE as LPARAM);
        send(transcript,WM_SETFONT,font(F,11,false) as WPARAM,0);
        ui(|u|{u.dpi=96;u.call_heads.clear();});
        let mut m:Main=unsafe{std::mem::zeroed()};m.hwnd=parent;m.transcript=transcript;m.meter=meter;m.status=status;m.vm=vm;m.size=11;
        let writes=Rc::new(Cell::new(0));let snapshot=Snapshot{transcript,writes:writes.clone()};
        let inner=WinView{m,t:Default::default(),at_start:true,tail_call:None};
        (Box::new(Fixture{inner,parent,writes}),snapshot)
    }
    impl View for Fixture {
        fn write(&mut self,t:&str,tags:&[&'static str]){self.inner.write(t,tags)}
        fn call_start(&mut self,c:crate::deskui::Call){self.inner.call_start(c)}
        fn call_result(&mut self,id:&str,content:&str,shown:&str,failed:bool,replay:bool){self.inner.call_result(id,content,shown,failed,replay)}
        fn replay_done(&mut self){self.inner.replay_done()}
        fn clear(&mut self){self.inner.clear()}
        fn status(&mut self,t:&str){self.inner.status(t)}
        fn meter(&mut self,t:&str){self.writes.set(self.writes.get()+1);self.inner.meter(t)}
        fn vm(&mut self,t:&str){self.inner.vm(t)}
        fn meter_text(&self)->String{self.inner.meter_text()}
        fn status_text(&self)->String{self.inner.status_text()}
        fn vm_text(&self)->String{self.inner.vm_text()}
        fn title(&mut self,_:&str){}
        fn projects(&mut self,_:&[String],_:Option<usize>){}
        fn chats(&mut self,_:&[String],_:Option<usize>){}
        fn face(&mut self,_:bool,_:bool){}
        fn models(&mut self,_:&[String],_:&str){}
        fn effort(&mut self,_:&[String],_:&str,_:bool){}
        fn input(&self)->String{String::new()}
        fn clear_input(&mut self){}
        fn tools(&mut self,hidden:bool){self.inner.t.tools(hidden);self.inner.rebuild()}
        fn font(&mut self,_:i64){}
        fn info(&mut self,_:&str,_:&str){}
        fn error(&mut self,t:&str){panic!("{t}")}
        fn open(&mut self,_:Dialog){panic!("No dialog expected in hidden metrics test")}
        fn destroy(&mut self){}
    }
}
