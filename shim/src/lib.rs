//! Navigation bridge, preloaded into the stock Android Auto service (`jciAAPA`).
//!
//! The stock service opens its Android Auto session with `aap_create_session` and leaves the
//! navigation callback of the callback list empty, so the phone's turn data is dropped. This
//! library defines `aap_create_session`, fills that one slot and calls the real function.
//! The callback copies each navigation message and sends it as one datagram to the `aa-hud`
//! daemon, without blocking.
//!
//! It also lets the service repeat a session request lost during start-up (see `retry`).
//! `cmu-re-boot-order` preloads a library for that too, but the system manager keeps only one
//! `LD_PRELOAD` value per service, so the retry must work whichever library is loaded.
//!
//! The library runs inside a stock process whose failure resets the head unit, so it must never
//! panic, block or allocate: every buffer is fixed, every pointer is checked, every error is
//! ignored. It links no Rust runtime and resolves `dlopen`, `dlsym`, `socket` and `sendto`
//! from the process's own C library at load time.

#![no_std]

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

/// Callback list of `aap_create_session`: 19 words, copied by the callee.
const CALLBACKS: usize = 19;
/// Slot of the navigation callback, `cb(context, nav_data *)`.
const NAV_SLOT: usize = 10;
/// Navigation data: nine 32-bit words, the first one the message type.
const NAV_WORDS: usize = 9;
const NEXT_TURN: u32 = 0x501;
/// Longest road name forwarded (bytes); the HUD shows at most 40 characters.
const ROAD_MAX: usize = 255;
/// Abstract unix socket of the daemon (leading NUL, no file).
const DAEMON: &[u8] = b"\0cmu-re-aa-hud";

const AF_UNIX: u16 = 1;
const SOCK_DGRAM: c_int = 2;
const SOCK_NONBLOCK: c_int = 0o4000;
const SOCK_CLOEXEC: c_int = 0o2000000;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
const RTLD_NOW: c_int = 2;

extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn sendto(
        fd: c_int,
        buf: *const u8,
        len: usize,
        flags: c_int,
        addr: *const u8,
        addrlen: u32,
    ) -> isize;
}

type CreateSession = unsafe extern "C" fn(usize, usize, *const usize, usize) -> usize;

static FD: AtomicI32 = AtomicI32::new(-1);
static REAL: AtomicUsize = AtomicUsize::new(0);
static ATTEMPTS: AtomicI32 = AtomicI32::new(0);

/// Results of `aap_create_session`: the request got no answer; the receiver is not responding.
const NO_RESPONSE: usize = 262;
const NOT_RESPONDING: usize = 260;
/// A failed attempt takes 6 s and the service manager resets the unit when the service does not
/// answer for 30 s: three attempts (20 s) stay below that.
const RETRIES: i32 = 2;

/// Reports a lost request as "not responding", the code the stock retry loop repeats, at most
/// `RETRIES` times. Every other result passes through.
fn retry(rc: usize) -> usize {
    let n = ATTEMPTS.load(Ordering::Relaxed);
    if rc != NO_RESPONSE || n >= RETRIES {
        return rc;
    }
    ATTEMPTS.store(n + 1, Ordering::Relaxed);
    NOT_RESPONDING
}

/// The real `aap_create_session`. The library that defines it is loaded by `dlopen` as a
/// dependency of the stock service, outside the global scope, so `RTLD_NEXT` cannot find it;
/// opening it by name returns the copy already loaded.
unsafe fn real() -> Option<CreateSession> {
    let mut f = REAL.load(Ordering::Relaxed);
    if f == 0 {
        let lib = dlopen(c"libaap_interface.so".as_ptr(), RTLD_NOW);
        if lib.is_null() {
            return None;
        }
        f = dlsym(lib, c"aap_create_session".as_ptr()) as usize;
        if f == 0 || f == aap_create_session as *const () as usize {
            return None;
        }
        REAL.store(f, Ordering::Relaxed);
    }
    Some(core::mem::transmute::<usize, CreateSession>(f))
}

/// Opens the session with the navigation callback added when the slot is empty. Other arguments
/// pass through unchanged: config path, flags, callback list, session handle out.
///
/// # Safety
/// Called by the stock service with the arguments of the real function.
#[no_mangle]
pub unsafe extern "C" fn aap_create_session(
    cfg: usize,
    flags: usize,
    cbs: *const usize,
    out: usize,
) -> usize {
    let Some(real) = real() else {
        return usize::MAX; // no real function: the session fails as it would without this library
    };
    if cbs.is_null() || *cbs.add(NAV_SLOT) != 0 {
        return retry(real(cfg, flags, cbs, out));
    }
    if FD.load(Ordering::Relaxed) < 0 {
        FD.store(
            socket(
                AF_UNIX as c_int,
                SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC,
                0,
            ),
            Ordering::Relaxed,
        );
    }
    let mut list = [0usize; CALLBACKS];
    core::ptr::copy_nonoverlapping(cbs, list.as_mut_ptr(), CALLBACKS);
    list[NAV_SLOT] = on_nav as *const () as usize;
    retry(real(cfg, flags, list.as_ptr(), out))
}

/// Navigation callback: forwards the nine words, pointers zeroed, then the road name of a
/// next-turn message. A full or missing daemon socket drops the message.
unsafe extern "C" fn on_nav(_context: usize, nav: *const u32) {
    let fd = FD.load(Ordering::Relaxed);
    if fd < 0 || nav.is_null() {
        return;
    }
    let mut buf = [0u8; NAV_WORDS * 4 + ROAD_MAX];
    let mut len = NAV_WORDS * 4;
    let mut words = [0u32; NAV_WORDS];
    core::ptr::copy_nonoverlapping(nav, words.as_mut_ptr(), NAV_WORDS);
    if words[0] == NEXT_TURN {
        let road = words[1] as usize as *const u8;
        let max = if (words[2] as usize) < ROAD_MAX {
            words[2] as usize
        } else {
            ROAD_MAX
        };
        let mut i = 0;
        while !road.is_null() && i < max {
            let b = *road.add(i);
            if b == 0 {
                break;
            }
            buf[len] = b;
            len += 1;
            i += 1;
        }
        words[1] = 0;
        words[5] = 0;
    }
    let mut w = 0;
    while w < NAV_WORDS {
        let b = words[w].to_le_bytes();
        let mut k = 0;
        while k < 4 {
            buf[w * 4 + k] = b[k];
            k += 1;
        }
        w += 1;
    }
    let mut addr = [0u8; 2 + 14];
    addr[0..2].copy_from_slice(&AF_UNIX.to_ne_bytes());
    addr[2..2 + DAEMON.len()].copy_from_slice(DAEMON);
    sendto(
        fd,
        buf.as_ptr(),
        len,
        MSG_DONTWAIT | MSG_NOSIGNAL,
        addr.as_ptr(),
        (2 + DAEMON.len()) as u32,
    );
}

// Unreachable: no code above can panic (fixed bounds only). Kept for the no_std build.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
