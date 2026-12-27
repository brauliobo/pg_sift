//! Direct C-ABI exports and thin bridges for `src/agg/win/{func,x_glue,frame_plan,runner}.c`
//! and `src/agg/topn/{topn,test}.c`, backed by `#![forbid(unsafe_code)]` `sift_agg_exec`.

use crate::pg::externs::sift_par_host_pfree;
use crate::win::stream_step::{sift_window_free, sift_window_stats};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::slice;

use sift_agg_exec::topn::tourn::TOURN_MAX_KEYS;
use sift_agg_exec::win::plan::WinZoneEntry;
use sift_agg_exec::win::plan::topn_index_key_type_ok;
use sift_agg_exec::win::plan::topn_int_order_type;
use sift_agg_exec::win::plan::topn_table_key_type_ok;
use sift_agg_exec::win::plan::win_func_arg_vec_ok;
use sift_agg_exec::win::plan::win_func_is_value_kind;
use sift_agg_exec::win::plan::win_parse_frame_options;
use sift_agg_exec::win::plan::win_prefix_func_ok;
use sift_agg_exec::win::plan::win_tail_tie_first;
use sift_agg_exec::win::plan::winx_arg_oid_ok;
use sift_agg_exec::win::plan::winx_kind_by_name;
use sift_agg_exec::win::plan::winx_order_free;
use sift_agg_exec::win::plan::winx_pow10;
use sift_agg_exec::win::plan::winx_result_oid;
use sift_agg_exec::win::plan::winx_value_oid_ok;

use crate::win::datebin::CSiftWinxSpec;
use crate::win::stream_abi::CSiftWinFrame;

/// C-ABI mirror of `SiftWinZone` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinZone {
    pub min: i64,
    pub max: i64,
    pub has_null: bool,
    pub all_null: bool,
}

/// C-ABI mirror of `SiftTournBound` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTournBound {
    pub known: bool,
    pub has_null: bool,
    pub all_null: bool,
    pub min: i64,
    pub max: i64,
}

/// C-ABI mirror of `SiftTopNWinRow` (`src/agg/two/ffi.h`).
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

/* ---- Direct C-ABI exports (0 C lines!) ---- */

/// Direct C-ABI export of `sift_win_tail_tie_first` (`src/agg/vec.h`).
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
pub unsafe fn sift_agg_winx_order_free(s: *const CSiftWinxSpec) -> bool {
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

pub fn sift_rs_win_is_value_kind(kind: u32) -> bool {
    win_func_is_value_kind(kind)
}

pub fn sift_rs_win_arg_vec_ok(kind: u32, vec_type: u32) -> bool {
    win_func_arg_vec_ok(kind, vec_type)
}

/// Maps `pg_catalog` window function name to `SiftWinxKind` (`x_glue.c`).
///
/// # Safety
/// `name` must be NUL-terminated; `kind_out` must be writable when non-null.
pub unsafe fn sift_rs_winx_kind_by_name(name: *const c_char, kind_out: *mut u32) -> bool {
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

pub fn sift_rs_winx_result_oid(kind: u32, arg_oid: u32) -> u32 {
    winx_result_oid(kind, arg_oid)
}

pub fn sift_rs_winx_arg_oid_ok(oid: u32) -> bool {
    winx_arg_oid_ok(oid)
}

pub fn sift_rs_winx_value_oid_ok(oid: u32) -> bool {
    winx_value_oid_ok(oid)
}

pub fn sift_rs_winx_pow10(e: c_int) -> i64 {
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

pub fn sift_rs_topn_int_order_type(typid: u32) -> bool {
    topn_int_order_type(typid)
}

pub fn sift_rs_topn_table_key_type_ok(typid: u32) -> bool {
    topn_table_key_type_ok(typid)
}

pub fn sift_rs_topn_index_key_type_ok(typid: u32, vec_type: u32) -> bool {
    topn_index_key_type_ok(typid, vec_type)
}

/* ---- Window runner direct exports (`src/agg/par/ffi.h`) ---- */

/// Returns window execution statistics (`sift_agg_window_stats`).
///
/// # Safety
/// `r` must point to a valid `SiftAggWindowRun` whose first field is `SiftWindowExec *`.
pub unsafe fn sift_agg_window_stats(r: *const *mut c_void) -> *const c_void {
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
pub unsafe fn sift_agg_window_close(r: *mut *mut c_void) {
    if r.is_null() {
        return;
    }
    // SAFETY: `SiftAggWindowRun`'s first field is `SiftWindowExec *w`; `pfree` frees `r`.
    unsafe {
        sift_window_free((*r).cast());
        sift_par_host_pfree(r.cast());
    }
}
