//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/added_keys.c`
//! - `src/col/f2/scope/added.c`

use core::cmp::Reverse;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::caches::CSiftScopeSpan;
use super::map_cells::sift_host_pg_mcxt_delete;
use super::over_core::{CSiftF2ScopeCell, CSiftScopeNewest, sift_f2b_hook_key_runs, span_empty};
use super::over_dv::sift_f2b_hook_sc_parts;
use super::{host_palloc, host_pfree, status_to_err};
use crate::ffi_guard;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_F2S_SRC_CACHED_SLAB;
const ADDED_TOP_MAX: usize = 4096;
const SIFT_F2S_OWN_IN_MAX: usize = 65536;

/// Exact C ABI layout of `SiftF2ScopeAdded` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2ScopeAdded {
    pub time: i64,
    pub src: u32,
    pub g: u32,
    pub row: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CSiftF2ScopeAdded>() == 24);

use super::delta_rt::sift_f2b_hook_added_cells_group;
use super::delta_rt::sift_f2b_hook_added_keys_info;
use super::delta_rt::sift_f2b_hook_added_keyset_info;
use super::delta_rt::sift_f2b_hook_added_keyset_member_apply;
use super::delta_rt::sift_f2b_hook_added_keyset_member_pm;
use super::delta_rt::sift_f2b_hook_added_keyset_time;
use super::delta_rt::sift_f2b_hook_added_run_time_null;
use super::delta_rt::sift_f2b_hook_added_top_ring_info;
use super::query_rt::sift_f2b_hook_added_rowset;
use super::query_rt::sift_pg_over_owns_any_fkeys as sift_f2b_hook_owns_any_fkeys;

/* ---- 1. added_keys.c ---- */

/// Replaces `sift_f2s_added_keyset` (`src/col/f2/scope/added_keys.c`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2b_added_keyset(
    p: *mut c_void,
    mr: *const c_void,
    f: *const c_void,
    ks: *mut c_void,
    empty: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes output flags.
        unsafe {
            *empty = false;
            *ok_out = false;
        }
        let (mut nkey, mut key_col0, mut time_leaf, mut member_leaf) = (0i32, -1i32, -1i32, -1i32);
        let mut time_unit = 1i64;
        let mut added_span = CSiftScopeSpan::default();
        let mut can_member_prune = false;
        // SAFETY: reads keyset metadata.
        unsafe {
            sift_f2b_hook_added_keyset_info(
                p,
                f,
                &mut nkey,
                &mut key_col0,
                &mut time_leaf,
                &mut time_unit,
                &mut member_leaf,
                &mut added_span,
                &mut can_member_prune,
            );
        }
        if nkey == 0 {
            return Ok(());
        }
        if !added_span.all && time_leaf >= 0 && key_col0 == time_leaf {
            let unit = time_unit.max(1);
            if span_empty(added_span) {
                // SAFETY: writes empty flag.
                unsafe { *empty = true };
                return Ok(());
            }
            let has_lo = added_span.lo > i64::MIN;
            let lo_val = if has_lo {
                let mut lo = added_span.lo / unit;
                if added_span.lo % unit != 0 && added_span.lo < 0 {
                    lo -= 1;
                }
                lo
            } else {
                0
            };
            let has_hi = !added_span.hi_open;
            let hi_val = if has_hi {
                let mut hi = added_span.hi / unit;
                if added_span.hi % unit > 0 {
                    hi += 1;
                }
                hi - 1
            } else {
                0
            };
            if !has_lo && !has_hi {
                return Ok(());
            }
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: builds time-range `SiftF2KeySet`.
                unsafe {
                    sift_f2b_hook_added_keyset_time(
                        p, f, time_leaf, has_lo, lo_val, has_hi, hi_val, ks, &mut ok, eb,
                    )
                }
            })?;
            // SAFETY: writes outputs.
            unsafe {
                if !ok {
                    *empty = true;
                }
                *ok_out = ok;
            }
            return Ok(());
        }
        if can_member_prune {
            let mut nmembers = 0u32;
            let mut member_ids: *const i64 = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: resolves full pair map if applicable.
                unsafe {
                    sift_f2b_hook_added_keyset_member_pm(p, mr, &mut nmembers, &mut member_ids, eb)
                }
            })?;
            if member_ids.is_null() {
                return Ok(());
            }
            let mut vals: Vec<i64> = Vec::new();
            let mut own_n = 0usize;
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for i in 0..(nmembers as usize) {
                // SAFETY: `i < nmembers`.
                let m = unsafe { *member_ids.add(i) };
                let mut owns = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: tests `sift_f2s_owns_any`.
                    unsafe { sift_f2b_hook_owns_any_fkeys(p, m, &mut owns, eb) }
                })?;
                if !owns {
                    continue;
                }
                lo = lo.min(m);
                hi = hi.max(m);
                if vals.len() < SIFT_F2S_OWN_IN_MAX {
                    vals.push(m);
                }
                own_n += 1;
            }
            let mut any = false;
            if own_n > 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: builds member IN/range `SiftF2KeySet`.
                    unsafe {
                        sift_f2b_hook_added_keyset_member_apply(
                            p,
                            f,
                            member_leaf,
                            own_n <= SIFT_F2S_OWN_IN_MAX,
                            vals.as_ptr(),
                            vals.len() as u32,
                            lo,
                            hi,
                            ks,
                            &mut any,
                            eb,
                        )
                    }
                })?;
            }
            // SAFETY: writes outputs.
            unsafe {
                *empty = !any;
                *ok_out = any;
            }
        }
        Ok(())
    })
}

/* ---- 2. added.c ---- */

fn heap_offer(h: &mut Vec<i64>, cap: usize, t: i64) {
    if h.len() == cap {
        if t <= h[0] {
            return;
        }
        let mut i = 0usize;
        loop {
            let mut c = 2 * i + 1;
            if c >= h.len() {
                break;
            }
            if c + 1 < h.len() && h[c + 1] < h[c] {
                c += 1;
            }
            if h[c] >= t {
                break;
            }
            h[i] = h[c];
            i = c;
        }
        h[i] = t;
        return;
    }
    h.push(t);
    let mut i = h.len() - 1;
    while i > 0 && h[(i - 1) / 2] > t {
        h[i] = h[(i - 1) / 2];
        i = (i - 1) / 2;
    }
    h[i] = t;
}

/// Replaces `sift_f2_scope_added_null_time` (`src/col/f2/scope/added.c`).
///
/// # Safety
/// `sc`, `has_null_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_added_null_time(
    sc: *mut c_void,
    key: i64,
    has_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets `p` and `p->added`.
        let p = unsafe { sift_f2b_hook_sc_parts(sc) };
        // SAFETY: gets `p->added`.
        let added = unsafe { sift_f2b_hook_added_rowset(p) };
        if added.is_null() {
            // SAFETY: writes output.
            unsafe { *has_null_out = false };
            return Ok(());
        }
        let mut nruns = 0u32;
        let mut runs: *mut u32 = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: gets key runs for `key`.
            unsafe { sift_f2b_hook_key_runs(p, added, key, &mut nruns, &mut runs, eb) }
        })?;
        let mut has_null = false;
        for r in 0..(nruns as usize) {
            // SAFETY: `r < nruns`.
            let run = unsafe { *runs.add(r) };
            let (mut first, mut last) = (0u32, 0u32);
            let mut time_null: *const u8 = ptr::null();
            // SAFETY: reads run range and `time_null`.
            unsafe {
                sift_f2b_hook_added_run_time_null(
                    added,
                    run,
                    &mut first,
                    &mut last,
                    &mut time_null,
                );
            }
            if !time_null.is_null() && last > first {
                // SAFETY: `first..last` is within `time_null`.
                let sl = unsafe {
                    core::slice::from_raw_parts(
                        time_null.add(first as usize),
                        (last - first) as usize,
                    )
                };
                if sl.contains(&1u8) {
                    has_null = true;
                    break;
                }
            }
        }
        // SAFETY: frees `runs` and writes output.
        unsafe {
            host_pfree(runs as *mut c_void);
            *has_null_out = has_null;
        }
        Ok(())
    })
}

fn read_added_keys_info(p: *const c_void) -> (u32, usize, *const u8, u32, *const i64, *const u32) {
    let mut out = (
        0u32,
        0usize,
        ptr::null::<u8>(),
        0u32,
        ptr::null::<i64>(),
        ptr::null::<u32>(),
    );
    // SAFETY: reads key_edits and added rowset key table.
    unsafe {
        sift_f2b_hook_added_keys_info(
            p, &mut out.0, &mut out.1, &mut out.2, &mut out.3, &mut out.4, &mut out.5,
        );
    }
    out
}

/// Replaces `sift_f2_scope_added_keys` (`src/col/f2/scope/added.c`).
///
/// # Safety
/// `sc`, `keys`, `n_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_added_keys(
    sc: *const c_void,
    keys: *mut *mut i64,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes outputs.
        unsafe {
            *keys = ptr::null_mut();
            *n_out = 0;
        }
        // SAFETY: gets `p`.
        let p = unsafe { sift_f2b_hook_sc_parts(sc) };
        let (nkey_edits, stride, edits_ptr, ankeys, key_val, key_off) = read_added_keys_info(p);
        let count = nkey_edits as usize + ankeys as usize;
        if count == 0 {
            return Ok(());
        }
        let mut buf: Vec<i64> = Vec::with_capacity(count);
        for i in 0..(nkey_edits as usize) {
            // SAFETY: `key` is the first `int64` field of `SiftScopeDirty`.
            buf.push(unsafe { *(edits_ptr.add(i * stride) as *const i64) });
        }
        for k in 0..(ankeys as usize) {
            // SAFETY: `key_off` has `ankeys + 1` elements.
            let o0 = unsafe { *key_off.add(k) };
            // SAFETY: `k + 1 <= ankeys`.
            let o1 = unsafe { *key_off.add(k + 1) };
            if o1 > o0 {
                // SAFETY: `k < ankeys`.
                buf.push(unsafe { *key_val.add(k) });
            }
        }
        if buf.is_empty() {
            return Ok(());
        }
        buf.sort_unstable();
        buf.dedup();
        let out = host_palloc(buf.len() * size_of::<i64>(), false)? as *mut i64;
        // SAFETY: copies sorted unique keys into PG allocation.
        unsafe {
            ptr::copy_nonoverlapping(buf.as_ptr(), out, buf.len());
            *keys = out;
            *n_out = buf.len() as u32;
        }
        Ok(())
    })
}

/// Replaces `sift_f2_scope_added_top_ring` (`src/col/f2/scope/added.c`).
///
/// # Safety
/// `sc`, `out`, `count_out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_added_top_ring(
    sc: *const c_void,
    key: i64,
    ring: i32,
    n: u32,
    lo: i64,
    hi: i64,
    out: *mut *mut CSiftF2ScopeAdded,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: initializes outputs.
        unsafe {
            *out = ptr::null_mut();
            *count_out = 0;
        }
        // SAFETY: gets `p` and `p->added`.
        let p = unsafe { sift_f2b_hook_sc_parts(sc) };
        // SAFETY: gets `p->added`.
        let a = unsafe { sift_f2b_hook_added_rowset(p) };
        if a.is_null() || n == 0 {
            return Ok(());
        }
        let (mut nrings, mut val, mut vnull, mut run_first, mut src, mut g, mut row) = (
            0i32,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        );
        // SAFETY: reads ring column arrays.
        unsafe {
            sift_f2b_hook_added_top_ring_info(
                p,
                ring,
                &mut nrings,
                &mut val,
                &mut vnull,
                &mut run_first,
                &mut src,
                &mut g,
                &mut row,
            );
        }
        if ring < 0 || (ring > 0 && ring >= nrings) {
            // SAFETY: writes sentinel.
            unsafe { *count_out = u32::MAX };
            return Ok(());
        }
        if val.is_null() {
            return Ok(());
        }
        let mut nruns = 0u32;
        let mut runs: *mut u32 = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: gets runs for `key`.
            unsafe { sift_f2b_hook_key_runs(p, a, key, &mut nruns, &mut runs, eb) }
        })?;
        let cap_n = n as usize;
        let mut heap: Vec<i64> = Vec::with_capacity(cap_n);
        for r in 0..(nruns as usize) {
            // SAFETY: `r < nruns`.
            let run = unsafe { *runs.add(r) } as usize;
            // SAFETY: `run_first` is valid.
            let first = unsafe { *run_first.add(run) };
            // SAFETY: `run + 1` is valid.
            let last = unsafe { *run_first.add(run + 1) };
            for i in first..last {
                // SAFETY: `i < last`.
                let is_null = unsafe { *vnull.add(i as usize) != 0 };
                // SAFETY: `i < last`.
                let v = unsafe { *val.add(i as usize) };
                if !is_null && v >= lo && v <= hi {
                    heap_offer(&mut heap, cap_n, v);
                }
            }
        }
        let cut = if heap.len() < cap_n {
            i64::MIN
        } else {
            heap[0]
        };
        let mut picked: Vec<CSiftF2ScopeAdded> =
            Vec::with_capacity((heap.len().max(1) + 16).min(ADDED_TOP_MAX));
        let mut overflowed = false;
        'outer: for r in 0..(nruns as usize) {
            // SAFETY: `r < nruns`.
            let run = unsafe { *runs.add(r) } as usize;
            // SAFETY: `run_first` is valid.
            let first = unsafe { *run_first.add(run) };
            // SAFETY: `run + 1` is valid.
            let last = unsafe { *run_first.add(run + 1) };
            for i in first..last {
                // SAFETY: `i < last`.
                let is_null = unsafe { *vnull.add(i as usize) != 0 };
                // SAFETY: `i < last`.
                let v = unsafe { *val.add(i as usize) };
                if !is_null && v >= cut && v >= lo && v <= hi {
                    if picked.len() == ADDED_TOP_MAX {
                        overflowed = true;
                        break 'outer;
                    }
                    // SAFETY: `i < last`.
                    let s_val = unsafe { *src.add(i as usize) };
                    // SAFETY: `i < last`.
                    let g_val = unsafe { *g.add(i as usize) };
                    let row_val = if (s_val & SIFT_F2S_SRC_CACHED_SLAB) != 0 {
                        i
                    } else {
                        // SAFETY: `i < last`.
                        unsafe { *row.add(i as usize) }
                    };
                    picked.push(CSiftF2ScopeAdded {
                        time: v,
                        src: s_val,
                        g: g_val,
                        row: row_val,
                        pad: 0,
                    });
                }
            }
        }
        // SAFETY: frees `runs`.
        unsafe { host_pfree(runs as *mut c_void) };
        if overflowed {
            // SAFETY: writes overflow sentinel.
            unsafe { *count_out = u32::MAX };
            return Ok(());
        }
        picked.sort_by_key(|a| Reverse(a.time));
        let out_ptr = host_palloc(picked.len().max(1) * size_of::<CSiftF2ScopeAdded>(), false)?
            as *mut CSiftF2ScopeAdded;
        if !picked.is_empty() {
            // SAFETY: copies sorted entries to PG allocation.
            unsafe { ptr::copy_nonoverlapping(picked.as_ptr(), out_ptr, picked.len()) };
        }
        // SAFETY: writes outputs.
        unsafe {
            *out = out_ptr;
            *count_out = picked.len() as u32;
        }
        Ok(())
    })
}

/// Replaces `sift_f2_scope_added_cells` (`src/col/f2/scope/added.c`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2b_added_cells(
    sc: *mut c_void,
    rows: *const CSiftF2ScopeAdded,
    nrows: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut CSiftF2ScopeCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets `p`.
        let p = unsafe { sift_f2b_hook_sc_parts(sc) };
        let n = nrows.max(0) as usize;
        let mut order: Vec<*const CSiftF2ScopeAdded> = Vec::with_capacity(n);
        let mut as_rows: Vec<CSiftScopeNewest> = Vec::with_capacity(n);
        for k in 0..n {
            // SAFETY: `k < n`.
            let rp = unsafe { rows.add(k) };
            order.push(rp);
            // SAFETY: `rp` is valid.
            let r = unsafe { &*rp };
            as_rows.push(CSiftScopeNewest {
                time: r.time,
                gidx: 0,
                row_ord: r.row,
            });
        }
        order.sort_by_key(|&ptr| {
            // SAFETY: `ptr` points into `rows[0..n]`.
            let r = unsafe { &*ptr };
            (r.src, r.g)
        });
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope added cells")?;
        let mut eb = SiftErrBuf::zeroed();
        let mut res = Ok(());
        let mut k = 0usize;
        while k < n {
            // SAFETY: `order[k]` is valid.
            let first = unsafe { &*order[k] };
            let mut e = k + 1;
            while e < n {
                // SAFETY: `order[e]` is valid.
                let cur = unsafe { &*order[e] };
                if cur.src != first.src || cur.g != first.g {
                    break;
                }
                e += 1;
            }
            // SAFETY: dispatches cached slab, rowbuf, or part granule decode for `k..e`.
            let st2 = unsafe {
                sift_f2b_hook_added_cells_group(
                    p,
                    cx,
                    out_cx,
                    order.as_ptr().add(k),
                    (e - k) as i32,
                    rows,
                    as_rows.as_ptr(),
                    leaves,
                    nleaves,
                    cells,
                    &mut eb,
                )
            };
            if st2 != SiftStatus::Ok {
                res = status_to_err(st2, &eb);
                break;
            }
            k = e;
        }
        // SAFETY: deletes temporary context via canonical `SIFT_HOST_TRY` wrapper.
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, &mut eb) };
        res
    })
}
