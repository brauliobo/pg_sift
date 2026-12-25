//! Format 1 parent keyset membership and btree probe batch cache
//! (`src/col/f1/conn/{keys,probe}.c` core data structures cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashMap;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::r3_f1_bm_ffi::check_host_st;

const KEYS_DENSE_SLOTS: u64 = 64;
const PROBE_SEEN_MAX: usize = 1usize << 18;

enum KeySetData {
    Dense {
        lo: i64,
        slots: u64,
        bits: Vec<u64>,
        twice: Vec<u64>,
    },
    Sorted {
        keys: Vec<i64>,
        again: Vec<bool>,
    },
}

struct KeySetState {
    data: KeySetData,
}

unsafe extern "C" {
    fn sift_r3_conn_register_drop(
        mcxt: *mut HostMemCtx,
        state: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_scan_keys(
        parent: *mut c_void,
        key: i16,
        snap: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, i64, i64),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_conn_probe_seen_one(
        probe: *mut c_void,
        scan: *mut c_void,
        key: i64,
        found_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe extern "C" fn drop_keyset_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
        unsafe { drop(Box::from_raw(ptr.cast::<KeySetState>())) };
    }
}

unsafe extern "C" fn drop_probe_seen(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
        unsafe { drop(Box::from_raw(ptr.cast::<HashMap<i64, bool>>())) };
    }
}

struct KeyStats {
    rows: u64,
    lo: i64,
    hi: i64,
}

unsafe extern "C" fn count_key_cb(arg: *mut c_void, k: i64, _k2: i64) {
    // SAFETY: `arg.cast` is valid and properly aligned per caller contract.
    let st = unsafe { &mut *arg.cast::<KeyStats>() };
    if st.rows == 0 {
        st.lo = k;
        st.hi = k;
    } else {
        st.lo = st.lo.min(k);
        st.hi = st.hi.max(k);
    }
    st.rows += 1;
}

struct DenseFill {
    lo: i64,
    words: usize,
    bits: Vec<u64>,
    twice: Vec<u64>,
}

unsafe extern "C" fn set_bit_cb(arg: *mut c_void, k: i64, _k2: i64) {
    // SAFETY: `arg.cast` is valid and properly aligned per caller contract.
    let df = unsafe { &mut *arg.cast::<DenseFill>() };
    let slot = (k as u64).wrapping_sub(df.lo as u64);
    let w = (slot / 64) as usize;
    let mask = 1u64 << (slot % 64);
    if (df.bits[w] & mask) != 0 {
        if df.twice.is_empty() {
            df.twice = vec![0u64; df.words];
        }
        df.twice[w] |= mask;
    }
    df.bits[w] |= mask;
}

unsafe extern "C" fn add_key_cb(arg: *mut c_void, k: i64, _k2: i64) {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `push`.
    unsafe { (*arg.cast::<Vec<i64>>()).push(k) };
}

/// Pure C-ABI export for `sift_conn_keys_sort_unique`.
///
/// # Safety
/// `a` must point to `n` writable `i64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_keys_sort_unique(a: *mut i64, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: `a` is valid and writable for the slice length.
    let sl = unsafe { core::slice::from_raw_parts_mut(a, n as usize) };
    sl.sort_unstable();
    let mut k = 0usize;
    for i in 0..sl.len() {
        if k == 0 || sl[i] != sl[k - 1] {
            sl[k] = sl[i];
            k += 1;
        }
    }
    k as u32
}

/// FFI entrypoint for `sift_conn_keyset_load`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_keyset_load(
    cx: *mut HostMemCtx,
    parent: *mut c_void,
    key: i16,
    snap: *mut c_void,
    limit: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut st = KeyStats {
            rows: 0,
            lo: 0,
            hi: 0,
        };
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_scan_keys`.
            unsafe {
                sift_r3_conn_scan_keys(
                    parent,
                    key,
                    snap,
                    count_key_cb,
                    (&mut st as *mut KeyStats).cast(),
                    eb,
                )
            }
        })?;
        let range = if st.rows == 0 {
            0
        } else {
            (st.hi as u64).wrapping_sub(st.lo as u64)
        };
        let dense = st.rows > 0 && range < KEYS_DENSE_SLOTS.saturating_mul(st.rows);
        let bytes = if dense {
            let slots = range + 1;
            slots.div_ceil(64) * 8
        } else {
            st.rows.saturating_mul(9)
        };
        if bytes > (limit as u64) {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `null_mut`.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        let data = if dense {
            let slots = range + 1;
            let words = slots.div_ceil(64) as usize;
            let mut df = DenseFill {
                lo: st.lo,
                words,
                bits: vec![0u64; words],
                twice: Vec::new(),
            };
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_scan_keys`.
                unsafe {
                    sift_r3_conn_scan_keys(
                        parent,
                        key,
                        snap,
                        set_bit_cb,
                        (&mut df as *mut DenseFill).cast(),
                        eb,
                    )
                }
            })?;
            KeySetData::Dense {
                lo: st.lo,
                slots,
                bits: df.bits,
                twice: df.twice,
            }
        } else {
            let mut keys: Vec<i64> = Vec::with_capacity(st.rows as usize);
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_scan_keys`.
                unsafe {
                    sift_r3_conn_scan_keys(
                        parent,
                        key,
                        snap,
                        add_key_cb,
                        (&mut keys as *mut Vec<i64>).cast(),
                        eb,
                    )
                }
            })?;
            keys.sort_unstable();
            let mut uniq: Vec<i64> = Vec::with_capacity(keys.len());
            let mut again: Vec<bool> = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(&last) = uniq.last()
                    && last == k
                {
                    if let Some(flag) = again.last_mut() {
                        *flag = true;
                    }
                } else {
                    uniq.push(k);
                    again.push(false);
                }
            }
            KeySetData::Sorted { keys: uniq, again }
        };
        let boxed = Box::into_raw(Box::new(KeySetState { data }));
        let reg_st =
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_register_drop`.
            unsafe { sift_r3_conn_register_drop(cx, boxed.cast(), drop_keyset_state, &mut eb) };
        if reg_st != SiftStatus::Ok {
            // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
            unsafe { drop(Box::from_raw(boxed)) };
            check_host_st(reg_st, &eb)?;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = boxed.cast() };
        Ok(())
    })
}

/// Pure C-ABI export for `sift_conn_keyset_has_one`.
///
/// # Safety
/// `set` must be a valid pointer returned by `sift_conn_keyset_load`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_keyset_has_one(set: *const c_void, k: i64) -> bool {
    // SAFETY: `set.cast` is valid and properly aligned per caller contract.
    let st = unsafe { &*set.cast::<KeySetState>() };
    match &st.data {
        KeySetData::Dense {
            lo,
            slots,
            bits,
            twice,
        } => {
            if k < *lo {
                return false;
            }
            let slot = (k as u64).wrapping_sub(*lo as u64);
            if slot >= *slots {
                return false;
            }
            let w = (slot / 64) as usize;
            let mask = 1u64 << (slot % 64);
            if (bits[w] & mask) == 0 {
                return false;
            }
            twice.is_empty() || (twice[w] & mask) == 0
        }
        KeySetData::Sorted { keys, again } => {
            if keys.is_empty() {
                return false;
            }
            keys.binary_search(&k).is_ok_and(|idx| !again[idx])
        }
    }
}

/// Allocates a PG-context-managed Rust `HashMap<i64, bool>` for `SiftConnProbe.seen`.
///
/// # Safety
/// `cx`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_probe_seen_new(
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let map = Box::into_raw(Box::new(HashMap::<i64, bool>::with_capacity(1024)));
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_register_drop`.
        let st = unsafe { sift_r3_conn_register_drop(cx, map.cast(), drop_probe_seen, &mut eb) };
        if st != SiftStatus::Ok {
            // SAFETY: Pointer was allocated by `Box::into_raw` and is uniquely owned here.
            unsafe { drop(Box::from_raw(map)) };
            check_host_st(st, &eb)?;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = map.cast() };
        Ok(())
    })
}

/// Runs `sift_conn_probe_batch` loop using Rust `HashMap<i64, bool>` memoization.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_conn_probe_batch_loop(
    probe: *mut c_void,
    scan: *mut c_void,
    seen_ptr: *mut c_void,
    keys: *const i64,
    nulls: *const u64,
    nrows: u32,
    one: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seen_ptr.cast` is valid and properly aligned per caller contract.
        let seen = unsafe { &mut *seen_ptr.cast::<HashMap<i64, bool>>() };
        for row in 0..nrows {
            let is_null = !nulls.is_null()
                // SAFETY: `nulls.add` is valid and within bounds per caller contract.
                && unsafe { (*nulls.add((row / 64) as usize) >> (row % 64)) & 1 } != 0;
            if is_null {
                // SAFETY: `one.add` is valid and within bounds per caller contract.
                unsafe { *one.add(row as usize) = false };
                continue;
            }
            // SAFETY: `keys.add` is valid and within bounds per caller contract.
            let key = unsafe { *keys.add(row as usize) };
            let ans = if let Some(&cached) = seen.get(&key) {
                cached
            } else {
                let mut found = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_probe_seen_one`.
                    unsafe { sift_r3_conn_probe_seen_one(probe, scan, key, &mut found, eb) }
                })?;
                if seen.len() >= PROBE_SEEN_MAX {
                    seen.clear();
                }
                seen.insert(key, found);
                found
            };
            // SAFETY: `one.add` is valid and within bounds per caller contract.
            unsafe { *one.add(row as usize) = ans };
        }
        let _ = c_int::default();
        Ok(())
    })
}
