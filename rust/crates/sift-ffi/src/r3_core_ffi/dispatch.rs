//! Rust cutover of `src/core/dispatch.c` (xact/subxact 128-bit listener registry, syscache multiplexer, plain-relation 256-slot cache).

pub(crate) use crate::r3_core_ffi::crt::worker_par::{
    sift_r3_host_is_xact_state, sift_r3_host_register_syscache_cb, sift_r3_host_rel_is_plain_slow,
    sift_r3_host_stmt_start_ts,
};
use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_flush_requests;
use core::cell::RefCell;
use core::ffi::c_void;

use super::INVALID_OID;

pub const SIFT_XACT_LISTENERS: usize = 128;
pub const SIFT_SYSCACHE_LISTENERS: usize = 64;
const PLAIN_CACHE_SIZE: usize = 256;

pub type CXactCb = Option<unsafe extern "C" fn(i32, *mut c_void)>;
pub type CSubXactCb = Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>;
pub type CSyscacheCb = Option<unsafe extern "C" fn(usize, i32, u32)>;

#[derive(Clone, Copy)]
struct Listener {
    xact: CXactCb,
    sub: CSubXactCb,
    arg: *mut c_void,
}

#[derive(Clone, Copy)]
struct SyscacheListener {
    cacheid: i32,
    cb: CSyscacheCb,
    arg: usize,
}

#[derive(Clone, Copy, Default)]
struct PlainRelSlot {
    relid: u32,
    gen_id: u64,
    plain: bool,
}

struct DispatchState {
    listeners: [Listener; SIFT_XACT_LISTENERS],
    nlisteners: usize,
    xact_mask: u128,
    subxact_mask: u128,
    dirty_xact_mask: u128,
    statement_xact_mask: u128,
    statement_start: i64,
    syscache_listeners: [SyscacheListener; SIFT_SYSCACHE_LISTENERS],
    nsyscache_listeners: usize,
    plain_rels: [PlainRelSlot; PLAIN_CACHE_SIZE],
    plain_rel_gen: u64,
    dispatches: u64,
}

impl DispatchState {
    const fn new() -> Self {
        Self {
            listeners: [Listener {
                xact: None,
                sub: None,
                arg: core::ptr::null_mut(),
            }; SIFT_XACT_LISTENERS],
            nlisteners: 0,
            xact_mask: 0,
            subxact_mask: 0,
            dirty_xact_mask: 0,
            statement_xact_mask: 0,
            statement_start: 0,
            syscache_listeners: [SyscacheListener {
                cacheid: 0,
                cb: None,
                arg: 0,
            }; SIFT_SYSCACHE_LISTENERS],
            nsyscache_listeners: 0,
            plain_rels: [PlainRelSlot {
                relid: 0,
                gen_id: 0,
                plain: false,
            }; PLAIN_CACHE_SIZE],
            plain_rel_gen: 1,
            dispatches: 0,
        }
    }
}

thread_local! {
    static DISPATCH: RefCell<DispatchState> = const { RefCell::new(DispatchState::new()) };
}

/// Replaces `sift_xact_touch` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_xact_touch() {
    DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        s.dirty_xact_mask |= s.xact_mask | s.subxact_mask;
    });
}

/// Replaces `sift_xact_touch_callback` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_xact_touch_callback(listener: i32) {
    if listener >= 0 && (listener as usize) < SIFT_XACT_LISTENERS {
        DISPATCH.with(|c| {
            c.borrow_mut().dirty_xact_mask |= 1u128 << (listener as u32);
        });
    }
}

/// Replaces `sift_dispatch_invalidate` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_dispatch_invalidate() {
    DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        s.plain_rel_gen = s.plain_rel_gen.wrapping_add(1);
    });
}

/// Returns xact dispatch counter for `sift_test_xact_dispatches`.
pub(crate) extern "C" fn sift_rs_r3_dispatch_count() -> u64 {
    DISPATCH.with(|c| c.borrow().dispatches)
}

fn register_listener(l: Listener) -> i32 {
    // SAFETY: `IsTransactionState` is infallible.
    let in_tx = unsafe { sift_r3_host_is_xact_state() };
    DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        let idx = s.nlisteners;
        if idx >= SIFT_XACT_LISTENERS {
            return -1;
        }
        let bit = 1u128 << (idx as u32);
        if l.xact.is_some() {
            s.xact_mask |= bit;
        } else {
            s.subxact_mask |= bit;
        }
        if in_tx {
            s.dirty_xact_mask |= bit;
        }
        s.listeners[idx] = l;
        s.nlisteners = idx + 1;
        idx as i32
    })
}

/// Replaces `sift_xact_callback` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_xact_callback(fn_ptr: CXactCb, arg: *mut c_void) -> i32 {
    register_listener(Listener {
        xact: fn_ptr,
        sub: None,
        arg,
    })
}

/// Replaces `sift_subxact_callback` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_subxact_callback(fn_ptr: CSubXactCb, arg: *mut c_void) {
    let _ = register_listener(Listener {
        xact: None,
        sub: fn_ptr,
        arg,
    });
}

/// Replaces `sift_xact_keep_for_statement` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_xact_keep_for_statement(fn_ptr: CXactCb) {
    let Some(target) = fn_ptr else { return };
    // SAFETY: `GetCurrentStatementStartTimestamp` is infallible.
    let start = unsafe { sift_r3_host_stmt_start_ts() };
    DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        if s.statement_start != start {
            s.statement_xact_mask = 0;
        }
        s.statement_start = start;
        for i in 0..s.nlisteners {
            if let Some(cur) = s.listeners[i].xact
                && core::ptr::fn_addr_eq(cur, target)
            {
                s.statement_xact_mask |= 1u128 << (i as u32);
            }
        }
    });
}

/// Invoked from C `xact_entry`.
pub(crate) extern "C" fn sift_rs_r3_dispatch_xact(event: i32, is_end: bool, is_pre_end: bool) {
    // SAFETY: `GetCurrentStatementStartTimestamp` is infallible.
    let start = unsafe { sift_r3_host_stmt_start_ts() };
    let (pending, snap_n, snap_listeners) = DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        if s.statement_xact_mask != 0 && s.statement_start != start {
            s.statement_xact_mask = 0;
        }
        let pending = (s.dirty_xact_mask | s.statement_xact_mask) & s.xact_mask;
        if pending != 0 {
            s.dispatches = s.dispatches.wrapping_add(1);
        }
        (pending, s.nlisteners, s.listeners)
    });
    if pending != 0 {
        for i in (0..snap_n).rev() {
            if (pending & (1u128 << (i as u32))) != 0
                && let Some(cb) = snap_listeners[i].xact
            {
                // SAFETY: calls listener outside `DISPATCH` borrow so listeners can re-enter `sift_xact_touch`.
                unsafe { cb(event, snap_listeners[i].arg) };
            }
        }
        if is_end {
            DISPATCH.with(|c| c.borrow_mut().dirty_xact_mask = 0);
        }
    }
    if is_pre_end {
        // SAFETY: flushes pending derived requests on PRE_COMMIT / PRE_PREPARE.
        unsafe { sift_derived_flush_requests() };
    }
}

/// Invoked from C `subxact_entry`.
pub(crate) extern "C" fn sift_rs_r3_dispatch_subxact(event: i32, sub: u32, parent: u32) {
    let (pending, snap_n, snap_listeners) = DISPATCH.with(|c| {
        let s = c.borrow();
        let p = s.dirty_xact_mask & s.subxact_mask;
        (p, s.nlisteners, s.listeners)
    });
    if pending == 0 {
        return;
    }
    for i in (0..snap_n).rev() {
        if (pending & (1u128 << (i as u32))) != 0
            && let Some(cb) = snap_listeners[i].sub
        {
            // SAFETY: invokes subxact callback outside `DISPATCH` borrow.
            unsafe { cb(event, sub, parent, snap_listeners[i].arg) };
        }
    }
}

/// Replaces `sift_syscache_register` from `src/core/dispatch.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_syscache_register(cacheid: i32, fn_ptr: CSyscacheCb, arg: usize) {
    let Some(target) = fn_ptr else { return };
    let need_pg_reg = DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        let mut have_cacheid = false;
        for i in 0..s.nsyscache_listeners {
            let l = s.syscache_listeners[i];
            if l.cacheid == cacheid {
                have_cacheid = true;
                if let Some(cur) = l.cb
                    && core::ptr::fn_addr_eq(cur, target)
                    && l.arg == arg
                {
                    return None;
                }
            }
        }
        let idx = s.nsyscache_listeners;
        if idx >= SIFT_SYSCACHE_LISTENERS {
            return None;
        }
        s.syscache_listeners[idx] = SyscacheListener {
            cacheid,
            cb: Some(target),
            arg,
        };
        s.nsyscache_listeners = idx + 1;
        Some(!have_cacheid)
    });
    if need_pg_reg == Some(true) {
        // SAFETY: registers multiplexed callback once per cacheid.
        unsafe { sift_r3_host_register_syscache_cb(cacheid) };
    }
}

/// Invoked from C `syscache_entry`.
pub(crate) extern "C" fn sift_rs_r3_dispatch_syscache(cacheid: i32, hashvalue: u32) {
    let (n, snap) = DISPATCH.with(|c| {
        let s = c.borrow();
        (s.nsyscache_listeners, s.syscache_listeners)
    });
    for item in &snap[..n] {
        if item.cacheid == cacheid
            && let Some(cb) = item.cb
        {
            // SAFETY: invokes listener outside `DISPATCH` borrow.
            unsafe { cb(item.arg, cacheid, hashvalue) };
        }
    }
}

/// Fast 256-slot cached `rel_is_plain` check for `plain_walker`.
pub(crate) extern "C" fn sift_rs_r3_dispatch_rel_is_plain(relid: u32) -> bool {
    if relid == INVALID_OID {
        return true;
    }
    let idx = (relid as usize) & (PLAIN_CACHE_SIZE - 1);
    let (gen_before, cached) = DISPATCH.with(|c| {
        let s = c.borrow();
        let slot = s.plain_rels[idx];
        if slot.relid == relid && slot.gen_id == s.plain_rel_gen {
            (s.plain_rel_gen, Some(slot.plain))
        } else {
            (s.plain_rel_gen, None)
        }
    });
    if let Some(p) = cached {
        return p;
    }
    let mut valid = false;
    // SAFETY: inspects relation in PG relcache outside `DISPATCH` borrow.
    let plain = unsafe { sift_r3_host_rel_is_plain_slow(relid, &mut valid) };
    if !valid {
        return false;
    }
    DISPATCH.with(|c| {
        let mut s = c.borrow_mut();
        if s.plain_rel_gen == gen_before {
            s.plain_rels[idx] = PlainRelSlot {
                relid,
                gen_id: gen_before,
                plain,
            };
        }
    });
    plain
}
