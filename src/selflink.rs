//! Startup pieces for linking the Windows build with rust-lld alone (no mingw-w64 gcc, crt2.o or libgcc).
//! Built only with `--cfg fh_selflink` (see link/build.sh). A normal mingw or MSVC build does not use this file.
//!
//! - The entry points call rustc's C `main` and exit with its status. Rust's std reads its arguments
//!   from GetCommandLineW, so argc/argv are not needed.
//! - `_tls_used` gives the image a TLS directory so std's `.CRT$XLB` callback runs on thread exit
//!   (mingw's tlssup.c does the same).
//! - The build is panic=abort, so nothing unwinds: the `_Unwind_*` entry points that std's
//!   personality routine names are never reached, and the SEH handler declines every exception.
//! - `ceil`, `floor`, `round`, `rint` and `trunc` are musl's, because msvcrt.dll lacks the C99 ones.
#![allow(non_upper_case_globals, non_snake_case, clippy::missing_safety_doc)]
use core::ffi::c_void;

extern "C" {
    fn main(argc: i32, argv: *const *const u8) -> i32;
}
extern "system" {
    fn ExitProcess(code: u32) -> !;
}

#[no_mangle]
pub unsafe extern "C" fn WinMainCRTStartup() -> ! {
    // Referencing the TLS directory keeps it (and its callback bounds) in the link.
    core::ptr::read_volatile(&raw const _tls_used.zero_fill);
    ExitProcess(main(0, core::ptr::null()) as u32)
}
#[no_mangle]
pub unsafe extern "C" fn mainCRTStartup() -> ! {
    WinMainCRTStartup()
}
/// GCC's `main` calls this to run static constructors; Rust registers none.
#[no_mangle]
pub extern "C" fn __main() {}

// TLS directory (IMAGE_TLS_DIRECTORY64), laid out as mingw-w64's tlssup.c.
#[no_mangle]
#[link_section = ".tls"]
pub static mut _tls_start: u8 = 0;
#[no_mangle]
#[link_section = ".tls$ZZZ"]
pub static mut _tls_end: u8 = 0;
#[no_mangle]
pub static mut _tls_index: u32 = 0;
type Callback = Option<unsafe extern "system" fn(*mut c_void, u32, *mut c_void)>;
#[no_mangle]
#[used]
#[link_section = ".CRT$XLA"]
pub static __xl_a: Callback = None;
#[no_mangle]
#[used]
#[link_section = ".CRT$XLZ"]
pub static __xl_z: Callback = None;
#[repr(C)]
pub struct TlsDirectory {
    start: *const u8,
    end: *const u8,
    index: *const u32,
    callbacks: *const Callback,
    zero_fill: u32,
    characteristics: u32,
}
unsafe impl Sync for TlsDirectory {}
#[no_mangle]
#[used]
pub static _tls_used: TlsDirectory = TlsDirectory {
    start: &raw const _tls_start,
    end: &raw const _tls_end,
    index: &raw const _tls_index,
    callbacks: unsafe { (&raw const __xl_a).add(1) },
    zero_fill: 0,
    characteristics: 0,
};

// Unwinder entry points named by std (panic=abort: never called).
#[no_mangle]
pub extern "C" fn _Unwind_Resume(_e: *mut c_void) -> ! {
    std::process::abort()
}
#[no_mangle]
pub extern "C" fn _Unwind_GetTextRelBase(_c: *mut c_void) -> usize { 0 }
#[no_mangle]
pub extern "C" fn _Unwind_GetDataRelBase(_c: *mut c_void) -> usize { 0 }
#[no_mangle]
pub extern "C" fn _Unwind_GetLanguageSpecificData(_c: *mut c_void) -> *mut c_void { core::ptr::null_mut() }
#[no_mangle]
pub unsafe extern "C" fn _Unwind_GetIPInfo(_c: *mut c_void, before: *mut i32) -> usize {
    if !before.is_null() { *before = 0; }
    0
}
#[no_mangle]
pub extern "C" fn _Unwind_GetRegionStart(_c: *mut c_void) -> usize { 0 }
#[no_mangle]
pub extern "C" fn _Unwind_SetGR(_c: *mut c_void, _i: i32, _v: usize) {}
#[no_mangle]
pub extern "C" fn _Unwind_SetIP(_c: *mut c_void, _v: usize) {}
/// The SEH language handler std's personality forwards to: decline (ExceptionContinueSearch).
#[no_mangle]
pub extern "C" fn _GCC_specific_handler(_r: *mut c_void, _f: *mut c_void, _c: *mut c_void, _d: *mut c_void, _p: *mut c_void) -> i32 { 1 }

// musl libm (MIT): bit-exact, no calls back into the intrinsics they implement.
const TOINT: f64 = 1.0 / f64::EPSILON;
#[inline(never)]
fn keep(y: f64) -> f64 { unsafe { core::ptr::read_volatile(&y) } }
#[no_mangle]
pub extern "C" fn trunc(x: f64) -> f64 {
    let mut i = x.to_bits();
    let mut e = ((i >> 52) & 0x7ff) as i32 - 0x3ff + 12;
    if e >= 52 + 12 { return x; }
    if e < 12 { e = 1; }
    let m = u64::MAX >> e;
    if i & m == 0 { return x; }
    i &= !m;
    f64::from_bits(i)
}
#[no_mangle]
pub extern "C" fn rint(x: f64) -> f64 {
    let i = x.to_bits();
    let e = ((i >> 52) & 0x7ff) as i32;
    let s = i >> 63 != 0;
    if e >= 0x3ff + 52 { return x; }
    let y = if s { keep(x - TOINT) + TOINT } else { keep(x + TOINT) - TOINT };
    if y == 0.0 { return if s { -0.0 } else { 0.0 }; }
    y
}
#[no_mangle]
pub extern "C" fn ceil(x: f64) -> f64 {
    let i = x.to_bits();
    let e = ((i >> 52) & 0x7ff) as i32;
    if e >= 0x3ff + 52 || x == 0.0 { return x; }
    let y = if i >> 63 != 0 { keep(keep(x - TOINT) + TOINT) - x } else { keep(keep(x + TOINT) - TOINT) - x };
    if e <= 0x3ff - 1 { return if i >> 63 != 0 { -0.0 } else { 1.0 }; }
    if y < 0.0 { x + y + 1.0 } else { x + y }
}
#[no_mangle]
pub extern "C" fn floor(x: f64) -> f64 {
    let i = x.to_bits();
    let e = ((i >> 52) & 0x7ff) as i32;
    if e >= 0x3ff + 52 || x == 0.0 { return x; }
    let y = if i >> 63 != 0 { keep(keep(x - TOINT) + TOINT) - x } else { keep(keep(x + TOINT) - TOINT) - x };
    if e <= 0x3ff - 1 { return if i >> 63 != 0 { -1.0 } else { 0.0 }; }
    if y > 0.0 { x + y - 1.0 } else { x + y }
}
#[no_mangle]
pub extern "C" fn round(x0: f64) -> f64 {
    let i = x0.to_bits();
    let e = ((i >> 52) & 0x7ff) as i32;
    if e >= 0x3ff + 52 { return x0; }
    let x = if i >> 63 != 0 { -x0 } else { x0 };
    if e < 0x3ff - 1 { return 0.0 * x0; }
    let mut y = keep(keep(x + TOINT) - TOINT) - x;
    if y > 0.5 { y = y + x - 1.0; } else if y <= -0.5 { y = y + x + 1.0; } else { y += x; }
    if i >> 63 != 0 { -y } else { y }
}
