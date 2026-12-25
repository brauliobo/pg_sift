//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/map_dispatch.c`
//! - `src/col/f2/scope/cells.c`

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::host_pfree;
use super::map_rows_ffi::sift_scope_dict_code;
use super::over_core::{CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, SIFT_SCOPE_MEAS_CAP};
use crate::ffi_guard;

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};

/// Exact C ABI layout of `MapDispatch` (4096 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDispatch {
    pub bucket: [CSiftMeasMask; 2 * SIFT_SCOPE_MEAS_CAP],
}

/// Exact C ABI layout of `SiftScopeMapMeasure` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMapMeasure {
    pub slot: u16,
    pub val_leaf: u16,
    pub key_leaf: u16,
    pub key: [u8; 64],
    pub has_bins: u8,
    pub complete: u8,
    pub bin_cut: [f64; 2],
}

/// Exact C ABI layout of `SiftMapProjection` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMapProjection {
    pub m: *const CSiftScopeMapMeasure,
    pub val: c_int,
    pub code: i32,
    pub key_len: u32,
    pub pad: u32,
    pub out: *mut i64,
    pub out_null: *mut u8,
    pub values: *const i64,
    pub nulls: *const bool,
}

/// Exact C ABI layout of `SiftGranuleDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleDict {
    pub n: u32,
    pub pad: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub rest: [u64; 2],
}

/// Exact C ABI layout of `SiftStrCell` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStrCell {
    pub p: *const u8,
    pub len: u32,
    pub isnull: bool,
    pub pad: [u8; 3],
}

const _: () = assert!(size_of::<CMapDispatch>() == 4096);
const _: () = assert!(size_of::<CSiftScopeMapMeasure>() == 88);
const _: () = assert!(size_of::<CSiftMapProjection>() == 56);
const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);
const _: () = assert!(size_of::<CSiftStrCell>() == 16);

pub(crate) use super::query_rt::sift_f2b_hook_allocset_create;
use super::query_rt::sift_f2b_hook_copy_cstr_in;
use super::query_rt::sift_f2b_hook_granule_decode_col;
use super::query_rt::sift_f2b_hook_granule_open_for_cells;
use super::query_rt::sift_f2b_hook_leaf_store_kind;
use super::query_rt::sift_f2b_hook_map_part_code_get;
use super::query_rt::sift_f2b_hook_map_part_dict_code;
use super::query_rt::sift_f2b_hook_map_strings_get_or_init;
use super::query_rt::sift_f2b_hook_scope_cells_run_group;
use super::query_rt::sift_f2b_hook_string_bucket;
use super::query_rt::sift_pg_preagg_gran_step as sift_f2b_hook_preagg_gran_step;
use super::query_rt::sift_pg_preagg_ngranules as sift_f2b_hook_preagg_ngranules;
unsafe extern "C" {
    pub fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
}

/* ---- 1. map_dispatch.c ---- */

/// Replaces `sift_f2s_map_strings` (`src/col/f2/scope/map_dispatch.c`).
///
/// # Safety
/// `p`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_map_strings(
    p: *mut c_void,
    out: *mut *const CMapDispatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut existing: *const CMapDispatch = ptr::null();
        let mut n = 0i32;
        let mut entries: *const CSiftScopeMapMeasure = ptr::null();
        let mut alloc: *mut CMapDispatch = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: returns cached `map_strings` or allocates zeroed `MapDispatch`.
            unsafe {
                sift_f2b_hook_map_strings_get_or_init(
                    p,
                    &mut existing,
                    &mut n,
                    &mut entries,
                    &mut alloc,
                    eb,
                )
            }
        })?;
        if !existing.is_null() {
            // SAFETY: writes cached pointer.
            unsafe { *out = existing };
            return Ok(());
        }
        // SAFETY: `alloc` is valid and `entries` has `n` entries.
        let md = unsafe { &mut *alloc };
        for i in 0..(n.max(0) as usize) {
            // SAFETY: `i < n`.
            let m = unsafe { &*entries.add(i) };
            let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len());
            // SAFETY: hashes key bytes via PG `hash_bytes`.
            let b = unsafe {
                sift_f2b_hook_string_bucket(m.key.as_ptr() as *const c_char, key_len as u32)
            } as usize;
            md.bucket[b].set(u32::from(m.slot));
        }
        // SAFETY: writes output pointer.
        unsafe { *out = alloc as *const CMapDispatch };
        Ok(())
    })
}

/// Replaces `sift_f2s_map_part_code` (`src/col/f2/scope/map_dispatch.c`).
///
/// # Safety
/// `p`, `s`, `m`, `code_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_map_part_code(
    p: *mut c_void,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    key_leaf: i32,
    code_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `m` is valid.
        let slot = unsafe { (*m).slot };
        let mut known = false;
        let mut code = -1i32;
        // SAFETY: reads cached map code on `s`.
        unsafe { sift_f2b_hook_map_part_code_get(s, slot, &mut known, &mut code) };
        if !known {
            crate::guard::host_try(|eb| {
                // SAFETY: loads part dict and caches code + bucket.
                unsafe { sift_f2b_hook_map_part_dict_code(p, s, m, key_leaf, &mut code, eb) }
            })?;
        }
        // SAFETY: writes output.
        unsafe { *code_out = code };
        Ok(())
    })
}

/// Replaces `sift_f2s_map_local_codes` (`src/col/f2/scope/map_dispatch.c`).
///
/// # Safety
/// `local`, `d`, and `proj` must be valid pointers.
pub unsafe extern "C" fn sift_f2s_map_local_codes(
    local: *mut CMapDispatch,
    d: *const CSiftGranuleDict,
    proj: *mut CSiftMapProjection,
    mut slots: CSiftMeasMask,
) {
    // SAFETY: `local` and `d` are valid pointers.
    let md = unsafe { &mut *local };
    // SAFETY: `d` is valid.
    let gd = unsafe { &*d };
    loop {
        let j = slots.pop_next();
        if j < 0 {
            break;
        }
        // SAFETY: `j` is a valid projection index.
        let pr = unsafe { &mut *proj.add(j as usize) };
        // SAFETY: `pr.m` is valid.
        let key_ptr = unsafe { (*pr.m).key.as_ptr() as *const c_char };
        // SAFETY: pure binary search on granule dict.
        let code = unsafe { sift_scope_dict_code(gd.n, gd.off, gd.bytes, key_ptr) };
        pr.code = code;
        if code >= 0 {
            let bucket = (code as u32) % (2 * SIFT_SCOPE_MEAS_CAP as u32);
            md.bucket[bucket as usize].set(j as u32);
        }
    }
}

/// Replaces `sift_f2s_map_accum_cells` (`src/col/f2/scope/map_dispatch.c`).
///
/// # Safety
/// `rel`, `pp`, `counts`, `inexact`, `covered_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_map_accum_cells(
    rel: *mut c_void,
    pp: *const c_void,
    cube: i32,
    dict_n: u32,
    counts: *mut u64,
    inexact: *mut bool,
    covered_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `pp->hdr.ngranules`.
        let ngran = unsafe { sift_f2b_hook_preagg_ngranules(pp) };
        let mut covered = false;
        for g in 0..ngran {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts.
                unsafe { crate::c_host::sift_host_check_interrupts(eb) }
            })?;
            let mut has_cells = false;
            crate::guard::host_try(|eb| {
                // SAFETY: reads preagg granule `g` and accumulates cell counts.
                unsafe {
                    sift_f2b_hook_preagg_gran_step(
                        rel,
                        pp,
                        cube,
                        g,
                        dict_n,
                        counts,
                        inexact,
                        &mut has_cells,
                        eb,
                    )
                }
            })?;
            covered |= has_cells;
        }
        // SAFETY: writes output.
        unsafe { *covered_out = covered };
        Ok(())
    })
}

/* ---- 2. cells.c ---- */

/// Replaces `sift_f2s_granule_cells` (`src/col/f2/scope/cells.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_granule_cells(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    rows: *const *const CSiftScopeNewest,
    nrows: i32,
    base: *const CSiftScopeNewest,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut CSiftF2ScopeCell,
    out_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut gnrows = 0i32;
        let mut v_buf = [0u64; 32]; // SiftGranuleView <= 256 bytes
        crate::guard::host_try(|eb| {
            // SAFETY: opens granule view for requested leaves.
            unsafe {
                sift_f2b_hook_granule_open_for_cells(
                    p,
                    s,
                    g,
                    leaves,
                    nleaves,
                    &mut gnrows,
                    v_buf.as_mut_ptr() as *mut c_void,
                    eb,
                )
            }
        })?;
        let n = gnrows.max(0) as usize;
        let mut iv: Vec<i64> = Vec::new();
        let mut fv: Vec<f64> = Vec::new();
        let mut sv: Vec<CSiftStrCell> = Vec::new();
        let mut nl: Vec<bool> = vec![false; n.max(1)];
        let mut tag: Vec<u8> = vec![0u8; n.max(1)];
        for j in 0..(nleaves.max(0) as usize) {
            // SAFETY: `j < nleaves`.
            let leaf = unsafe { *leaves.add(j) };
            let mut kind = 0i32;
            crate::guard::host_try(|eb| {
                // SAFETY: reads column store kind.
                unsafe { sift_f2b_hook_leaf_store_kind(p, leaf, &mut kind, eb) }
            })?;
            let is_int = kind == i32::from(SIFT_COLS_INT);
            let is_flt = kind == i32::from(SIFT_COLS_F4) || kind == i32::from(SIFT_COLS_F8);
            let is_str = kind == i32::from(SIFT_COLS_STR);
            if is_int {
                iv.resize(n.max(1), 0);
            } else if is_flt {
                fv.resize(n.max(1), 0.0);
            } else {
                sv.resize(n.max(1), CSiftStrCell::default());
            }
            crate::guard::host_try(|eb| {
                // SAFETY: decodes column values and tags into scratch buffers.
                unsafe {
                    sift_f2b_hook_granule_decode_col(
                        v_buf.as_ptr() as *const c_void,
                        leaf,
                        kind,
                        if is_int {
                            iv.as_mut_ptr()
                        } else {
                            ptr::null_mut()
                        },
                        if is_flt {
                            fv.as_mut_ptr()
                        } else {
                            ptr::null_mut()
                        },
                        if is_str {
                            sv.as_mut_ptr()
                        } else {
                            ptr::null_mut()
                        },
                        nl.as_mut_ptr(),
                        tag.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            for k in 0..(nrows.max(0) as usize) {
                // SAFETY: `k < nrows`.
                let row_ptr = unsafe { *rows.add(k) };
                // SAFETY: `row_ptr` points within `base`.
                let r = unsafe { (*row_ptr).row_ord as usize };
                // SAFETY: computes row offset relative to `base`.
                let row_idx = unsafe { row_ptr.offset_from(base) as usize };
                // SAFETY: writes cell `(row_idx, j)`.
                let c = unsafe { &mut *cells.add(row_idx * (nleaves as usize) + j) };
                let isnull = if is_str { sv[r].isnull } else { nl[r] };
                *c = CSiftF2ScopeCell {
                    i: 0,
                    f: 0.0,
                    s: ptr::null(),
                    len: 0,
                    isnull,
                    tag: tag[r],
                    pad: [0; 2],
                };
                if isnull {
                    continue;
                }
                if is_int {
                    c.i = iv[r];
                } else if is_flt {
                    c.f = fv[r];
                } else {
                    let mut copy: *const c_char = ptr::null();
                    crate::guard::host_try(|eb| {
                        // SAFETY: copies string into `out_cx`.
                        unsafe {
                            sift_f2b_hook_copy_cstr_in(out_cx, sv[r].p, sv[r].len, &mut copy, eb)
                        }
                    })?;
                    c.s = copy;
                    c.len = sv[r].len;
                }
            }
        }
        let _ = host_pfree;
        Ok(())
    })
}

/// Replaces `sift_f2_scope_cells` (`src/col/f2/scope/cells.c`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2b_scope_cells(
    sc: *mut c_void,
    rows: *const CSiftScopeNewest,
    nrows: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut CSiftF2ScopeCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nrows.max(0) as usize;
        let mut order: Vec<*const CSiftScopeNewest> = Vec::with_capacity(n);
        for k in 0..n {
            // SAFETY: `k < n`.
            order.push(unsafe { rows.add(k) });
        }
        order.sort_by_key(|&ptr| {
            // SAFETY: `ptr` points into `rows[0..n]`.
            unsafe { (*ptr).gidx }
        });
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope row cells")?;
        let _eb = SiftErrBuf::zeroed();
        let mut res = Ok(());
        let mut k = 0usize;
        while k < n {
            // SAFETY: `order[k]` is valid.
            let gidx = unsafe { (*order[k]).gidx };
            let mut e = k + 1;
            while e < n {
                // SAFETY: `order[e]` is valid.
                if unsafe { (*order[e]).gidx } != gidx {
                    break;
                }
                e += 1;
            }
            // SAFETY: runs `sift_f2s_granule_cells` for group `k..e` inside `cx`.
            let r2 = crate::guard::host_try(|eb| {
                // SAFETY: runs group cell decoding inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_scope_cells_run_group(
                        sc,
                        cx,
                        out_cx,
                        order.as_ptr().add(k),
                        (e - k) as i32,
                        rows,
                        leaves,
                        nleaves,
                        cells,
                        eb,
                    )
                }
            });
            if r2.is_err() {
                res = r2;
                break;
            }
            k = e;
        }
        let mut eb = SiftErrBuf::uninit_header();
        // SAFETY: deletes temporary context via canonical `SIFT_HOST_TRY` wrapper.
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
        res
    })
}
