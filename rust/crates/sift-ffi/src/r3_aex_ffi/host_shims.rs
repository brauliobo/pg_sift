//! Host PG C-ABI shims split from `handles.rs` (`sift_pwt_guard_hook`,
//! `sift_host_numeric_{cmp,hash}`, `sift_agg_live_register`, `sift_agg_scaled_numeric`).

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::agg_pwt_ffi::pg_leaves::{c_try, fn_ptr};
use crate::agg_pwt_ffi::pg_sys::{DirectFunctionCall1Coll, DirectFunctionCall2Coll};

static PWT_GUARD_ABORT_FN: AtomicUsize = AtomicUsize::new(0);
static PWT_GUARD_HOOKED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn pwt_guard_xact(ev: c_int, _arg: *mut c_void) {
    if matches!(ev, 0 | 1 | 5 | 6) {
        let f = PWT_GUARD_ABORT_FN.load(Ordering::Acquire);
        if f != 0 {
            let cb: unsafe extern "C" fn() = unsafe { fn_ptr(f as *const c_void) };
            unsafe { cb() };
        }
    }
}

unsafe extern "C" fn pwt_guard_exit(_code: c_int, _arg: usize) {
    let f = PWT_GUARD_ABORT_FN.load(Ordering::Acquire);
    if f != 0 {
        let cb: unsafe extern "C" fn() = unsafe { fn_ptr(f as *const c_void) };
        unsafe { cb() };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pwt_guard_hook(cb: Option<unsafe extern "C" fn()>) {
    let addr = cb.map_or(0, |f| f as usize);
    PWT_GUARD_ABORT_FN.store(addr, Ordering::Release);
    if !PWT_GUARD_HOOKED.swap(true, Ordering::AcqRel) {
        unsafe {
            crate::r3_core_ffi::crt::shm_budget_host::sift_shm_register_before_exit(
                pwt_guard_exit,
                0,
            );
            let _ = crate::r3_core_ffi::dispatch::sift_xact_callback(
                Some(pwt_guard_xact),
                ptr::null_mut(),
            );
        }
    }
    crate::r3_core_ffi::dispatch::sift_xact_touch();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_numeric_cmp(a: usize, b: usize) -> c_int {
    unsafe extern "C" {
        fn numeric_cmp(fcinfo: *mut c_void) -> u64;
    }
    unsafe {
        c_try(|| DirectFunctionCall2Coll(numeric_cmp, 0, a as u64, b as u64) as i32).unwrap_or(0)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_numeric_hash(a: usize) -> u32 {
    unsafe extern "C" {
        fn hash_numeric(fcinfo: *mut c_void) -> u64;
    }
    unsafe { c_try(|| DirectFunctionCall1Coll(hash_numeric, 0, a as u64) as u32).unwrap_or(0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_live_register() {
    unsafe extern "C" {
        fn RegisterCustomScanMethods(methods: *const c_void);
        static sift_agg_two_plan_methods: c_void;
        static sift_agg_topn_plan_methods: c_void;
        static sift_agg_window_plan_methods: c_void;
        static sift_agg_first_plan_methods: c_void;
        static sift_agg_stream_plan_methods: c_void;
        static sift_agg_sip_plan_methods: c_void;
        static sift_agg_col_scan_plan_methods: c_void;
        static sift_agg_rank_plan_methods: c_void;
        static sift_agg_scope_scan_methods: c_void;
    }
    unsafe {
        let ms: [*const c_void; 9] = [
            &raw const sift_agg_two_plan_methods,
            &raw const sift_agg_topn_plan_methods,
            &raw const sift_agg_window_plan_methods,
            &raw const sift_agg_first_plan_methods,
            &raw const sift_agg_stream_plan_methods,
            &raw const sift_agg_sip_plan_methods,
            &raw const sift_agg_col_scan_plan_methods,
            &raw const sift_agg_rank_plan_methods,
            &raw const sift_agg_scope_scan_methods,
        ];
        for m in ms {
            RegisterCustomScanMethods(m);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scaled_numeric(v: sift_abi::ffi::CSiftI128, scale: c_int) -> u64 {
    unsafe extern "C" {
        fn DirectFunctionCall3Coll(
            func: unsafe extern "C" fn(*mut c_void) -> u64,
            coll: u32,
            a: u64,
            b: u64,
            c: u64,
        ) -> u64;
        fn numeric_recv(fcinfo: *mut c_void) -> u64;
    }
    const POW10: [u128; 4] = [1, 10, 100, 1000];
    unsafe {
        let neg = v.hi < 0;
        let raw = ((v.hi as u128) << 64) | u128::from(v.lo);
        let mag = if neg { raw.wrapping_neg() } else { raw };
        let pad = (4 - scale % 4) % 4;
        let frac = (scale + pad) / 4;
        let p10 = POW10[pad as usize];
        if mag > u128::MAX / p10 {
            let words = [mag as u64, (mag >> 64) as u64];
            return crate::r3_apv_ffi::core_a::datum::sift_agg_numeric_from_words(
                words.as_ptr(),
                2,
                neg,
                scale,
            ) as u64;
        }
        let mut u = mag * p10;
        let mut raw_d = [0u16; 16];
        let mut n = 0usize;
        while u != 0 {
            let q = u / 10000;
            raw_d[n] = (u - q * 10000) as u16;
            u = q;
            n += 1;
        }
        let mut buf = [0u8; 40];
        let mut len = 0usize;
        let mut push_be16 = |val: i16| {
            let b = val.to_be_bytes();
            buf[len] = b[0];
            buf[len + 1] = b[1];
            len += 2;
        };
        if n == 0 {
            push_be16(0);
            push_be16(0);
            push_be16(if neg { 0x4000u16 as i16 } else { 0 });
            push_be16(scale as i16);
        } else {
            let mut last = 0usize;
            while raw_d[last] == 0 {
                last += 1;
            }
            let nd = (n - last) as i16;
            let weight = (n as i32 - 1 - frac) as i16;
            push_be16(nd);
            push_be16(weight);
            push_be16(if neg { 0x4000u16 as i16 } else { 0 });
            push_be16(scale as i16);
            for i in (last..n).rev() {
                push_be16(raw_d[i] as i16);
            }
        }
        let mut wire = sift_abi::ffi::CStringInfoData {
            data: buf.as_mut_ptr().cast(),
            len: len as c_int,
            maxlen: buf.len() as c_int,
            cursor: 0,
            pad: 0,
        };
        DirectFunctionCall3Coll(
            numeric_recv,
            0,
            (&raw mut wire) as usize as u64,
            0,
            (-1i32) as u32 as u64,
        )
    }
}
