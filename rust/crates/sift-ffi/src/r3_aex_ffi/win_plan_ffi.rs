//! Direct C-ABI exports and thin bridges for `src/agg/win/{func,x_glue,frame_plan,runner}.c`
//! and `src/agg/topn/{topn,test}.c`, backed by `#![forbid(unsafe_code)]` `sift_agg_exec`.

use crate::r3_aex_ffi::window_step::{sift_window_free, sift_window_stats};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::slice;

use sift_agg_exec::topn::tourn::{TOURN_MAX_KEYS, TournBound, TournUnitKind};
use sift_agg_exec::topn_test_harness::{
    test_topn_bound_of, test_topn_expand_plan, test_topn_frontier_next, test_topn_row_of,
};
use sift_agg_exec::win::plan_helpers::{
    WinZoneEntry, topn_index_key_type_ok, topn_int_order_type, topn_table_key_type_ok,
    win_func_arg_vec_ok, win_func_is_value_kind, win_parse_frame_options, win_prefix_func_ok,
    win_result_vec_type, win_tail_tie_first, winx_arg_oid_ok, winx_kind_by_name, winx_order_free,
    winx_pow10, winx_result_oid, winx_value_oid_ok,
};

use crate::agg1_exec_ffi::win_datebin::CSiftWinxSpec;
use crate::r3_aex_ffi::window_abi::{CSiftWinFrame, CSiftWinFuncSpec};

/// C-ABI mirror of `SiftWinZone` (`src/agg/window.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinZone {
    pub min: i64,
    pub max: i64,
    pub has_null: bool,
    pub all_null: bool,
}

/// C-ABI mirror of `SiftTournBound` (`src/agg/topn/tourn.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournBound {
    pub known: bool,
    pub has_null: bool,
    pub all_null: bool,
    pub min: i64,
    pub max: i64,
}

/// C-ABI mirror of `SiftTopNWinRow` (`src/agg/topn/tourn.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTopNWinRow {
    pub key: [i64; TOURN_MAX_KEYS],
    pub tid: u64,
    pub part_slot: u32,
    pub local_g: u16,
    pub row_ord: u16,
    pub nulls: u8,
}

type TestPushFn = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    u32,
    u32,
    u32,
    u32,
    *const CSiftTournBound,
    *const CSiftTournBound,
);

type TestOfferFn = unsafe extern "C" fn(*mut core::ffi::c_void, *const CSiftTopNWinRow);

#[inline]
fn to_c_bound(b: TournBound) -> CSiftTournBound {
    CSiftTournBound {
        known: b.known,
        has_null: b.has_null,
        all_null: b.all_null,
        min: b.min,
        max: b.max,
    }
}

/* ---- Direct C-ABI exports (0 C lines!) ---- */

/// Direct C-ABI export of `sift_win_result_type` (`src/agg/window.h`).
///
/// # Safety
/// `f` must point to a valid `SiftWinFuncSpec`.
pub unsafe extern "C" fn sift_win_result_type(f: *const CSiftWinFuncSpec) -> u32 {
    if f.is_null() {
        return 1;
    }
    // SAFETY: caller provides a valid `SiftWinFuncSpec`.
    let spec = unsafe { &*f };
    win_result_vec_type(spec.kind, spec.arg_type)
}

/// Direct C-ABI export of `sift_win_tail_tie_first` (`src/agg/window.h`).
///
/// # Safety
/// `zones` must cover `n` valid `SiftWinZone` entries.
pub unsafe extern "C" fn sift_win_tail_tie_first(zones: *const CSiftWinZone, n: u32) -> u32 {
    if zones.is_null() || n <= 1 {
        return 0;
    }
    // SAFETY: caller provides `n` valid `SiftWinZone` entries.
    let raw = unsafe { slice::from_raw_parts(zones, n as usize) };
    let entries: Vec<WinZoneEntry> = raw
        .iter()
        .map(|z| WinZoneEntry {
            max: z.max,
            has_null: z.has_null,
        })
        .collect();
    win_tail_tie_first(&entries)
}

/// Direct C-ABI export of `sift_agg_winx_order_free` (`src/agg/win/x_glue.h`).
///
/// # Safety
/// `s` must point to a valid `SiftWinxSpec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_winx_order_free(s: *const CSiftWinxSpec) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: `s` is valid and `s.func` covers `s.nfuncs`.
    let sp = unsafe { &*s };
    if sp.nfuncs <= 0 || sp.func.is_null() {
        return true;
    }
    // SAFETY: `sp.func` covers `sp.nfuncs` entries.
    let funcs = unsafe { slice::from_raw_parts(sp.func, sp.nfuncs as usize) };
    let kinds: Vec<u32> = funcs.iter().map(|f| f.kind).collect();
    winx_order_free(sp.range_frame, &kinds)
}

/* ---- Window & Winx planning bridges ---- */

pub(crate) fn sift_rs_win_is_value_kind(kind: u32) -> bool {
    win_func_is_value_kind(kind)
}

pub(crate) fn sift_rs_win_arg_vec_ok(kind: u32, vec_type: u32) -> bool {
    win_func_arg_vec_ok(kind, vec_type)
}

/// Maps `pg_catalog` window function name to `SiftWinxKind` (`x_glue.c`).
///
/// # Safety
/// `name` must be NUL-terminated; `kind_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_winx_kind_by_name(name: *const c_char, kind_out: *mut u32) -> bool {
    // SAFETY: caller provides null or a NUL-terminated C string; `kind_out` is null or writable.
    let Some(k) = (!name.is_null())
        .then(|| unsafe { CStr::from_ptr(name) }.to_bytes())
        .and_then(winx_kind_by_name)
    else {
        return false;
    };
    // SAFETY: `kind_out` is null or writable.
    if let Some(dst) = unsafe { kind_out.as_mut() } {
        *dst = k;
    }
    true
}

pub(crate) fn sift_rs_winx_result_oid(kind: u32, arg_oid: u32) -> u32 {
    winx_result_oid(kind, arg_oid)
}

pub(crate) fn sift_rs_winx_arg_oid_ok(oid: u32) -> bool {
    winx_arg_oid_ok(oid)
}

pub(crate) fn sift_rs_winx_value_oid_ok(oid: u32) -> bool {
    winx_value_oid_ok(oid)
}

pub(crate) fn sift_rs_winx_pow10(e: c_int) -> i64 {
    winx_pow10(e)
}

/// Parses PG `WindowClause.frameOptions` into `SiftWinFrame` (`sift_agg_win_frame`).
///
/// # Safety
/// `range_out`, `has_frame_out`, and `fr_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_win_parse_frame(
    opts: c_int,
    has_start_node: bool,
    start_const_ok: bool,
    start_const_val: i64,
    has_end_node: bool,
    end_const_ok: bool,
    end_const_val: i64,
    range_out: *mut c_int,
    has_frame_out: *mut bool,
    fr_out: *mut CSiftWinFrame,
) -> bool {
    let Some((range, has_frame, desc)) = win_parse_frame_options(
        opts,
        has_start_node,
        start_const_ok,
        start_const_val,
        has_end_node,
        end_const_ok,
        end_const_val,
    ) else {
        return false;
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *range_out = range;
        *has_frame_out = has_frame;
        *fr_out = CSiftWinFrame {
            mode: desc.mode,
            start_kind: desc.start_kind,
            end_kind: desc.end_kind,
            start_off: desc.start_off,
            end_off: desc.end_off,
            exclude: desc.exclude,
        };
    }
    true
}

/// Checks whether a window function name is compatible with a prefix ORDER BY.
///
/// # Safety
/// `name` must be NUL-terminated.
pub unsafe extern "C" fn sift_rs_win_prefix_func_ok(name: *const c_char, rows_frame: bool) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    win_prefix_func_ok(unsafe { CStr::from_ptr(name) }.to_bytes(), rows_frame)
}

/* ---- Top-N type checks & test tournament bridges ---- */

pub(crate) fn sift_rs_topn_int_order_type(typid: u32) -> bool {
    topn_int_order_type(typid)
}

pub(crate) fn sift_rs_topn_table_key_type_ok(typid: u32) -> bool {
    topn_table_key_type_ok(typid)
}

pub(crate) fn sift_rs_topn_index_key_type_ok(typid: u32, vec_type: u32) -> bool {
    topn_index_key_type_ok(typid, vec_type)
}

#[inline]
fn unit_kind_from_u32(k: u32) -> TournUnitKind {
    match k {
        1 => TournUnitKind::Partition,
        2 => TournUnitKind::Part,
        3 => TournUnitKind::Granule,
        4 => TournUnitKind::KeyFrontier,
        _ => TournUnitKind::L0Slab,
    }
}

/// Computes `bound_of` and calls `push_cb` for `test_expand` / `test_frontier_next` (`topn/test.c`).
///
/// # Safety
/// `key_vals` and `key_nulls` must cover `nkeys` arrays each of length `nrows`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_topn_push_range(
    nkeys: c_int,
    nrows: c_int,
    unit_rows: c_int,
    key_vals: *const *const i64,
    key_nulls: *const *const bool,
    kind: u32,
    slot: u32,
    g: u32,
    from: c_int,
    to: c_int,
    tourn_ctx: *mut core::ffi::c_void,
    push_cb: TestPushFn,
) {
    let n = nrows.max(0) as usize;
    let ur = unit_rows.max(0) as usize;
    // SAFETY: caller provides `nkeys >= 1` arrays each of length `n`.
    let (v0, n0) = unsafe {
        (
            slice::from_raw_parts(*key_vals, n),
            slice::from_raw_parts(*key_nulls, n),
        )
    };
    let b0 = to_c_bound(test_topn_bound_of(
        v0,
        n0,
        from.max(0) as usize,
        to.max(0) as usize,
        ur,
    ));
    if nkeys > 1 {
        // SAFETY: `nkeys > 1` guarantees index 1 is valid.
        let (v1, n1) = unsafe {
            (
                slice::from_raw_parts(*key_vals.add(1), n),
                slice::from_raw_parts(*key_nulls.add(1), n),
            )
        };
        let b1 = to_c_bound(test_topn_bound_of(
            v1,
            n1,
            from.max(0) as usize,
            to.max(0) as usize,
            ur,
        ));
        // SAFETY: invokes C `sift_tourn_push` wrapper.
        unsafe { push_cb(tourn_ctx, kind, slot, g, 0, &b0, &b1) };
    } else {
        // SAFETY: invokes C `sift_tourn_push` wrapper.
        unsafe { push_cb(tourn_ctx, kind, slot, g, 0, &b0, core::ptr::null()) };
    }
}

/// Runs `test_expand` or `test_frontier_next` for `src/agg/topn/test.c`.
///
/// # Safety
/// `key_vals` and `key_nulls` must cover `nkeys` arrays each of length `nrows`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_topn_expand(
    is_frontier_next: bool,
    tok_kind: u32,
    part_slot: u32,
    local_g: u32,
    nkeys: c_int,
    nrows: c_int,
    unit_rows: c_int,
    granule_rows: c_int,
    granules_per_part: c_int,
    parts_per_partition: c_int,
    frontier: bool,
    desc0: bool,
    key_vals: *const *const i64,
    key_nulls: *const *const bool,
    tourn_ctx: *mut core::ffi::c_void,
    push_cb: TestPushFn,
) {
    let pushes = if is_frontier_next {
        test_topn_frontier_next(
            part_slot,
            local_g,
            granule_rows.max(1) as usize,
            granules_per_part.max(1) as usize,
            unit_rows.max(0) as usize,
            desc0,
        )
        .into_iter()
        .collect()
    } else {
        test_topn_expand_plan(
            unit_kind_from_u32(tok_kind),
            part_slot,
            granule_rows.max(1) as usize,
            granules_per_part.max(1) as usize,
            parts_per_partition.max(1) as usize,
            unit_rows.max(0) as usize,
            frontier,
            desc0,
        )
    };
    for p in pushes {
        // SAFETY: forwards valid slices to `sift_rs_test_topn_push_range`.
        unsafe {
            sift_rs_test_topn_push_range(
                nkeys,
                nrows,
                unit_rows,
                key_vals,
                key_nulls,
                p.kind as u32,
                p.slot,
                p.g,
                p.from as c_int,
                p.to as c_int,
                tourn_ctx,
                push_cb,
            );
        }
    }
}

/// Runs `test_scan` over a granule or L0 slab (`src/agg/topn/test.c`).
///
/// # Safety
/// `key_vals`, `key_nulls`, and `keep` must cover `nrows` rows.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_test_topn_scan(
    tok_kind: u32,
    local_g: u32,
    nkeys: c_int,
    nrows: c_int,
    unit_rows: c_int,
    granule_rows: c_int,
    granules_per_part: c_int,
    key_vals: *const *const i64,
    key_nulls: *const *const bool,
    keep: *const bool,
    tourn_ctx: *mut core::ffi::c_void,
    offer_cb: TestOfferFn,
) {
    let nk = nkeys.clamp(0, TOURN_MAX_KEYS as c_int) as usize;
    let n = nrows.max(0) as usize;
    let ur = unit_rows.max(0) as usize;
    let gr = granule_rows.max(1) as usize;
    let gpp = granules_per_part.max(1) as usize;
    let (from, to) = if tok_kind == TournUnitKind::L0Slab as u32 {
        (ur, n)
    } else {
        let f = (local_g as usize) * gr;
        (f, (f + gr).min(ur))
    };
    // SAFETY: caller provides `nk` arrays and `keep` of length `n`.
    let keep_s = unsafe { slice::from_raw_parts(keep, n) };
    let mut vals_arr: [&[i64]; TOURN_MAX_KEYS] = [&[]; TOURN_MAX_KEYS];
    let mut nulls_arr: [&[bool]; TOURN_MAX_KEYS] = [&[]; TOURN_MAX_KEYS];
    for j in 0..nk {
        // SAFETY: `key_vals[j]` and `key_nulls[j]` cover `n`.
        unsafe {
            vals_arr[j] = slice::from_raw_parts(*key_vals.add(j), n);
            nulls_arr[j] = slice::from_raw_parts(*key_nulls.add(j), n);
        }
    }
    for (r, &kept) in keep_s.iter().enumerate().take(to).skip(from) {
        if !kept {
            continue;
        }
        let row = test_topn_row_of(nk, &vals_arr[..nk], &nulls_arr[..nk], r, gr, gpp);
        let crow = CSiftTopNWinRow {
            key: row.key,
            tid: row.tid,
            part_slot: row.part_slot,
            local_g: row.local_g,
            row_ord: row.row_ord,
            nulls: row.nulls,
        };
        // SAFETY: invokes C `sift_tourn_offer` wrapper.
        unsafe { offer_cb(tourn_ctx, &crow) };
    }
}

/* ---- Window runner direct exports (`src/agg/win/window.h`) ---- */

unsafe extern "C" {
    fn sift_par_host_pfree(p: *mut c_void);
}

/// Returns window execution statistics (`sift_agg_window_stats`).
///
/// # Safety
/// `r` must point to a valid `SiftAggWindowRun` whose first field is `SiftWindowExec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_stats(r: *const *mut c_void) -> *const c_void {
    if r.is_null() {
        return core::ptr::null();
    }
    // SAFETY: `SiftAggWindowRun`'s first field is `SiftWindowExec *w`.
    unsafe { sift_window_stats((*r).cast()).cast() }
}

/// Closes and frees a `SiftAggWindowRun` (`sift_agg_window_close`).
///
/// # Safety
/// `r` must point to a valid `SiftAggWindowRun` allocated in a PG `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_close(r: *mut *mut c_void) {
    if r.is_null() {
        return;
    }
    // SAFETY: `SiftAggWindowRun`'s first field is `SiftWindowExec *w`; `pfree` frees `r`.
    unsafe {
        sift_window_free((*r).cast());
        sift_par_host_pfree(r.cast());
    }
}
