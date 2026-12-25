//! Format 1 build-time column default choices (`src/col/f1/keycols/{keycols,cube,gorder,point,stats}.c` cutover).

pub mod cube;
pub mod gorder_point;
pub mod point_auto;
pub mod report;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_leaf_time;
use crate::am_table_ffi::f1_setsum::{sift_cset_leaf_ok, sift_cset_pres_leaf_ok};
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_PRESENCE, sift_r3_mcxt_current};
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::keycols::gorder_point::{
    GORD_AUTO_CORR, GORD_KEYORDER_ENTITIES, POINT_AUTO_UNIQUE, SCOPE_KEY_DEPTH, SCOPE_KEY_DISTINCT,
    SCOPE_KEY_RATIO, arrays_open, auto_gorder_impl, auto_point_impl,
};

pub(crate) const SIFT_COL_AUTO_ADD_PCT: u64 = 40;
pub(crate) const SIFT_COL_AUTO_KEEP_PCT: u64 = 50;
pub(crate) const SIFT_SHRED_MAX_SPEC_BYTES: usize = 64 * 1024;
pub(crate) const SIFT_CSET_BLOOM: u8 = 2;
pub(crate) const SIFT_CSET_PRES: u8 = 3;
pub(crate) const SIFT_CSET_PLIST: u8 = 4;
pub(crate) const SIFT_CSET_RUNS: u8 = 5;

/// Snapshot of index column metadata queried from PG relcache.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct KeycolsRelInfoC {
    pub schema: *const SiftColSchema,
    pub pagg: *const SiftCPaggSpecC,
    pub key_cut: bool,
    pub ncut: c_int,
    pub cut: [c_int; 8],
    pub indnatts: c_int,
    pub indnkeyatts: c_int,
}

pub(crate) use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;

unsafe extern "C" {
    pub(crate) fn sift_r3_kc_rel_info(
        index: *mut c_void,
        out: *mut KeycolsRelInfoC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_leaf_name(index: *mut c_void, attno: i16) -> *const c_char;
    pub(crate) fn sift_r3_kc_heap_attno(index: *mut c_void, d: *const SiftColDef) -> i16;
    pub(crate) fn sift_r3_kc_attr_name(heap: *mut c_void, hatt: i16) -> *const c_char;
    pub(crate) fn sift_r3_kc_attr_type(index: *mut c_void, attno: i16) -> u32;
    pub(crate) fn sift_r3_kc_is_fk(
        heap: *mut c_void,
        hatt: i16,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_is_unique(
        heap: *mut c_void,
        hatt: i16,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_col_stats(
        heap: *mut c_void,
        hatt: i16,
        ndistinct: *mut f64,
        corr: *mut f64,
        width: *mut i32,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_col_nullfrac(
        heap: *mut c_void,
        hatt: i16,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_heap_rows(
        heap: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_est_index_bytes(
        heap: *mut c_void,
        index: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_analyze_if_unknown(
        heap: *mut c_void,
        index: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_set_option(
        index: *mut c_void,
        name: *const c_char,
        value: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_opt_str(
        index: *mut c_void,
        which: c_int,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_opt_flags(
        index: *mut c_void,
        key_order_auto: *mut bool,
        key_cut_auto: *mut bool,
        dict_lookup_auto: *mut bool,
        row_key_on: *mut bool,
        arrlen_mode: *mut c_int,
        has_scope: *mut bool,
    );
    pub(crate) fn sift_r3_kc_is_time_oid(ty: u32) -> bool;
    pub(crate) fn sift_catalog_write_ok() -> bool;
    pub(crate) fn sift_r3_kc_try_lock_heap(
        index: *mut c_void,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_open_heap(
        index: *mut c_void,
        push_snap: bool,
        heap_out: *mut *mut c_void,
        pushed_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_close_heap(
        heap: *mut c_void,
        pop_snap: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_redecide_notice(
        index: *mut c_void,
        what: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_ktab_spec(
        schema: *const SiftColSchema,
        spec: *mut SiftCPaggSpecC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_auto_paths_jsonb(
        heap: *mut c_void,
        index: *mut c_void,
        sample: *const c_void,
        buf: *mut c_char,
        cap: usize,
        len_out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_kc_unique_corr(
        heap: *mut c_void,
        hatt: i16,
        follows_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) unsafe fn cstr_to_str<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}

pub(crate) fn auto_list_body(s: &str) -> (&str, bool) {
    let trimmed = s.trim_start();
    if let Some(rest) = trimmed.strip_prefix("auto") {
        if rest.is_empty() {
            return ("", true);
        }
        if let Some(after) = rest.strip_prefix(':') {
            return (after, true);
        }
    }
    (s, false)
}

pub(crate) fn list_has_str(list: &str, name: &str) -> bool {
    let (body, _) = auto_list_body(list);
    for part in body.split(',') {
        if part.trim() == name {
            return true;
        }
    }
    false
}

pub(crate) fn append_name(s: &mut String, name: &str) {
    if !s.is_empty() {
        s.push_str(", ");
    }
    s.push_str(name);
}

pub(crate) unsafe fn set_opt(
    index: *mut c_void,
    name: &CStr,
    val: Option<&str>,
) -> Result<(), SiftError> {
    if let Some(v) = val {
        let mut bytes = v.as_bytes().to_vec();
        bytes.push(0);
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_set_option`.
            unsafe { sift_r3_kc_set_option(index, name.as_ptr(), bytes.as_ptr().cast(), eb) }
        })
    } else {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_set_option`, `null`.
            unsafe { sift_r3_kc_set_option(index, name.as_ptr(), ptr::null(), eb) }
        })
    }
}

pub(crate) unsafe fn get_opt_string(
    index: *mut c_void,
    which: c_int,
) -> Result<Option<String>, SiftError> {
    let mut p: *const c_char = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_opt_str`.
        unsafe { sift_r3_kc_opt_str(index, which, &mut p, eb) }
    })?;
    if p.is_null() {
        Ok(None)
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`.
        Ok(Some(unsafe { cstr_to_str(p) }.to_owned()))
    }
}

pub(crate) unsafe fn is_entity_impl(
    heap: *mut c_void,
    hatt: i16,
    name: &str,
) -> Result<bool, SiftError> {
    let mut fk = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_fk`.
        unsafe { sift_r3_kc_is_fk(heap, hatt, &mut fk, eb) }
    })?;
    Ok(fk || (name.len() > 3 && name.ends_with("_id")))
}

pub(crate) unsafe fn point_key_impl(
    heap: *mut c_void,
    index: *mut c_void,
    schema: *const SiftColSchema,
    d: &SiftColDef,
) -> Result<Option<f64>, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
    let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
    if hatt == 0 || d.parent >= 0 || d.store != SIFT_COLS_INT || d.lane != 0 {
        return Ok(None);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_attr_type`.
    let ty = unsafe { sift_r3_kc_attr_type(index, d.attno) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_time_oid`.
    if unsafe { sift_r3_kc_is_time_oid(ty) } || !unsafe { sift_cset_leaf_ok(schema, d) } {
        return Ok(None);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
    let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
    if name.contains(',') {
        return Ok(None);
    }
    // SAFETY: queries column statistics for `hatt`.
    let Some((nd, corr, _width)) = (unsafe { kc_col_stats(heap, hatt)? }) else {
        return Ok(None);
    };
    let mut rows = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_rows`.
        unsafe { sift_r3_kc_heap_rows(heap, &mut rows, eb) }
    })?;
    if nd < POINT_AUTO_UNIQUE * rows {
        return Ok(None);
    }
    let mut uniq = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
        unsafe { sift_r3_kc_is_unique(heap, hatt, &mut uniq, eb) }
    })?;
    if uniq {
        return Ok(None);
    }
    Ok(Some(corr))
}

pub(super) struct KcOptFlags {
    pub ko_auto: bool,
    pub kc_auto: bool,
    pub dl_auto: bool,
    pub rk_on: bool,
    pub arrlen: c_int,
    pub has_scope: bool,
}

pub(super) unsafe fn kc_opt_flags(index: *mut c_void) -> KcOptFlags {
    let mut f = KcOptFlags {
        ko_auto: false,
        kc_auto: false,
        dl_auto: false,
        rk_on: false,
        arrlen: 0,
        has_scope: false,
    };
    // SAFETY: `index` is valid.
    unsafe {
        sift_r3_kc_opt_flags(
            index,
            &mut f.ko_auto,
            &mut f.kc_auto,
            &mut f.dl_auto,
            &mut f.rk_on,
            &mut f.arrlen,
            &mut f.has_scope,
        );
    }
    f
}

pub(super) unsafe fn kc_col_stats(
    heap: *mut c_void,
    hatt: i16,
) -> Result<Option<(f64, f64, i32)>, SiftError> {
    let (mut nd, mut corr, mut width, mut ok) = (0.0f64, 0.0f64, 0i32, false);
    crate::guard::host_try(|eb| {
        // SAFETY: `heap` is valid.
        unsafe { sift_r3_kc_col_stats(heap, hatt, &mut nd, &mut corr, &mut width, &mut ok, eb) }
    })?;
    Ok(ok.then_some((nd, corr, width)))
}

pub(crate) unsafe fn key_attr_impl(
    heap: *mut c_void,
    hatt: i16,
    schema: *const SiftColSchema,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_pres_leaf_ok`.
    if !unsafe { sift_cset_pres_leaf_ok(schema, d) } {
        return Ok(false);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_attr_name`.
    let name = unsafe { cstr_to_str(sift_r3_kc_attr_name(heap, hatt)) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `is_entity_impl`.
    if name.contains(',') || !unsafe { is_entity_impl(heap, hatt, name)? } {
        return Ok(false);
    }
    let mut uniq = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
        unsafe { sift_r3_kc_is_unique(heap, hatt, &mut uniq, eb) }
    })?;
    Ok(!uniq)
}

pub(crate) unsafe fn key_shaped_impl(
    heap: *mut c_void,
    index: *mut c_void,
    schema: *const SiftColSchema,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
    let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
    if hatt == 0 {
        return Ok(false);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_attr_impl`.
    unsafe { key_attr_impl(heap, hatt, schema, d) }
}

pub(crate) unsafe fn scope_key_impl(
    heap: *mut c_void,
    index: *mut c_void,
    build: bool,
) -> Result<Option<String>, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let ko = unsafe { get_opt_string(index, 0)? }.unwrap_or_default();
    // SAFETY: reads keycols option flags from `index`.
    let flags = unsafe { kc_opt_flags(index) };
    if !ko.is_empty() && !flags.ko_auto {
        return Ok(None);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `arrays_open`.
    if build && unsafe { arrays_open(index)? } {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_analyze_if_unknown`.
            unsafe { sift_r3_kc_analyze_if_unknown(heap, index, eb) }
        })?;
    }
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
        unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
    })?;
    // SAFETY: `rel.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*rel.schema).ncols as usize };
    let mut lead: Option<&SiftColDef> = None;
    for c in 0..ncols {
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let d = unsafe { &*(*rel.schema).cols.add(c) };
        if d.attno == 1 {
            lead = Some(d);
            break;
        }
    }
    let Some(ld) = lead else {
        return Ok(None);
    };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
    let hatt = unsafe { sift_r3_kc_heap_attno(index, ld) };
    let mut rows = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_rows`.
        unsafe { sift_r3_kc_heap_rows(heap, &mut rows, eb) }
    })?;
    if hatt == 0
        || ld.parent >= 0
        || ld.lane != 0
        || ld.store != SIFT_COLS_INT
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_time`.
        || unsafe { sift_cgord_leaf_time(ld) }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_pres_leaf_ok`.
        || !unsafe { sift_cset_pres_leaf_ok(rel.schema, ld) }
    {
        return Ok(None);
    }
    let mut is_fk = false;
    let mut is_uniq = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_fk`.
        unsafe { sift_r3_kc_is_fk(heap, hatt, &mut is_fk, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
        unsafe { sift_r3_kc_is_unique(heap, hatt, &mut is_uniq, eb) }
    })?;
    if is_fk || is_uniq {
        return Ok(None);
    }
    // SAFETY: queries column stats for `hatt`.
    let Some((nd, corr, _width)) = (unsafe { kc_col_stats(heap, hatt)? }) else {
        return Ok(None);
    };
    if !(GORD_KEYORDER_ENTITIES..=SCOPE_KEY_DISTINCT).contains(&nd) || rows / nd < SCOPE_KEY_DEPTH {
        return Ok(None);
    }
    let mut other = false;
    for c in 0..ncols {
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let d = unsafe { &*(*rel.schema).cols.add(c) };
        if core::ptr::eq(d, ld) || d.parent >= 0 {
            continue;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
        let att = unsafe { sift_r3_kc_heap_attno(index, d) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_attr_impl`.
        if att == 0 || !unsafe { key_attr_impl(heap, att, rel.schema, d)? } {
            continue;
        }
        // SAFETY: queries column stats for `att`.
        let Some((nd2, corr2, _w2)) = (unsafe { kc_col_stats(heap, att)? }) else {
            continue;
        };
        if nd2 < SCOPE_KEY_RATIO * nd {
            continue;
        }
        if corr2 >= GORD_AUTO_CORR && corr < GORD_AUTO_CORR {
            return Ok(None);
        }
        other = true;
    }
    if other {
        Ok(Some(
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, ld.attno)) }.to_owned(),
        ))
    } else {
        Ok(None)
    }
}

unsafe fn unique_needs_list(
    heap: *mut c_void,
    index: *mut c_void,
    rel: &KeycolsRelInfoC,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
    let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cset_pres_leaf_ok`.
    if hatt == 0 || !unsafe { sift_cset_pres_leaf_ok(rel.schema, d) } {
        return Ok(false);
    }
    let mut uniq = false;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
        unsafe { sift_r3_kc_is_unique(heap, hatt, &mut uniq, eb) }
    })?;
    if !uniq {
        return Ok(false);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_attr_name`.
    let name = unsafe { cstr_to_str(sift_r3_kc_attr_name(heap, hatt)) };
    if name.contains(',') {
        return Ok(false);
    }
    if rel.key_cut {
        return Ok(true);
    }
    let mut follows = true;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_unique_corr`.
        unsafe { sift_r3_kc_unique_corr(heap, hatt, &mut follows, eb) }
    })?;
    Ok(!follows)
}

pub(crate) unsafe fn set_chosen(index: *mut c_void, list: &str) -> Result<(), SiftError> {
    if list.is_empty() {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"key_columns", Some("auto")) }
    } else {
        let v = format!("auto: {list}");
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"key_columns", Some(&v)) }
    }
}

/* ---------- FFI entrypoints ---------- */

/// Pure C-ABI export for `sift_col_list_has`.
///
/// # Safety
/// `list` and `name` must be valid C strings (`list` may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_list_has(list: *const c_char, name: *const c_char) -> bool {
    if list.is_null() || name.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`.
    list_has_str(unsafe { cstr_to_str(list) }, unsafe { cstr_to_str(name) })
}

/// FFI entrypoint for `sift_col_leaf_unique`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_leaf_unique(
    heap: *mut c_void,
    index: *mut c_void,
    d: *const SiftColDef,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
        let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
        let mut uniq = false;
        if hatt != 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_unique`.
                unsafe { sift_r3_kc_is_unique(heap, hatt, &mut uniq, eb) }
            })?;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = uniq };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_key_attr`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_attr(
    heap: *mut c_void,
    hatt: i16,
    schema: *const SiftColSchema,
    d: *const SiftColDef,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_attr_impl`.
        let ok = unsafe { key_attr_impl(heap, hatt, schema, &*d)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_key_shaped`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_col_key_shaped(
    heap: *mut c_void,
    index: *mut c_void,
    schema: *const SiftColSchema,
    d: *const SiftColDef,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_shaped_impl`.
        let ok = unsafe { key_shaped_impl(heap, index, schema, &*d)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_scope_key`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_scope_key(
    heap: *mut c_void,
    index: *mut c_void,
    build: bool,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scope_key_impl`.
        let res = unsafe { scope_key_impl(heap, index, build)? };
        if let Some(s) = res {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
            let cx = unsafe { sift_r3_mcxt_current() };
            let bytes = s.as_bytes();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
            let dst: *mut u8 = unsafe { host_alloc(cx, bytes.len() + 1, 1, false) }.cast();
            // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                *dst.add(bytes.len()) = 0;
                *out = dst.cast();
            }
        } else {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `null`.
            unsafe { *out = ptr::null() };
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_auto_keys`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_keys(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
        let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
            unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
        })?;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
        let kc_opt = unsafe { get_opt_string(index, 1)? };
        // SAFETY: `rel.pagg` is valid and properly aligned per caller contract.
        let pagg = unsafe { &*rel.pagg };
        if kc_opt.is_some() && !pagg.keyauto {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*rel.schema).ncols as usize };
        for c in 0..ncols {
            if pagg.set[c] {
                // SAFETY: `out` is valid and within bounds per caller contract.
                unsafe { *out = true };
                return Ok(());
            }
        }
        let mut list = String::new();
        for c in 0..ncols {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_shaped_impl`.
            if unsafe { key_shaped_impl(heap, index, rel.schema, d)? }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `unique_needs_list`.
                || unsafe { unique_needs_list(heap, index, &rel, d)? }
            {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                append_name(&mut list, unsafe {
                    cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
                });
            }
        }
        if list.is_empty() {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_chosen`.
        unsafe { set_chosen(index, &list)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = true };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_redecide_busy`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_redecide_busy(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_catalog_write_ok`.
            || !unsafe { sift_catalog_write_ok() }
        {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = false };
            return Ok(());
        }
        let mut locked = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_try_lock_heap`.
            unsafe { sift_r3_kc_try_lock_heap(index, &mut locked, eb) }
        })?;
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = !locked };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_auto_redecide`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_auto_redecide(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_catalog_write_ok`.
            || !unsafe { sift_catalog_write_ok() }
        {
            return Ok(());
        }
        let mut locked = false;
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_try_lock_heap`.
            unsafe { sift_r3_kc_try_lock_heap(index, &mut locked, eb) }
        })?;
        if !locked {
            return Ok(());
        }
        let mut heap: *mut c_void = ptr::null_mut();
        let mut pushed = false;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_open_heap`.
            unsafe { sift_r3_kc_open_heap(index, true, &mut heap, &mut pushed, eb) }
        })?;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
            let arr = unsafe { get_opt_string(index, 2)? }.unwrap_or_default();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
            let pt = unsafe { get_opt_string(index, 3)? }.unwrap_or_default();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_gorder_impl`.
            unsafe { auto_gorder_impl(heap, index, false)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `auto_point_impl`.
            unsafe { auto_point_impl(heap, index)? };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
            let arr2 = unsafe { get_opt_string(index, 2)? }.unwrap_or_default();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
            let pt2 = unsafe { get_opt_string(index, 3)? }.unwrap_or_default();
            let mut what = String::new();
            if arr != arr2 {
                what.push_str(&format!("order_array_columns = '{arr2}' (was '{arr}'); "));
            }
            if pt != pt2 {
                what.push_str(&format!("point_tid_columns = '{pt2}' (was '{pt}'); "));
            }
            if let Some(trimmed) = what.strip_suffix("; ") {
                let mut bytes = trimmed.as_bytes().to_vec();
                bytes.push(0);
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_redecide_notice`.
                    unsafe { sift_r3_kc_redecide_notice(index, bytes.as_ptr().cast(), eb) }
                })?;
            }
            Ok(())
        })();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_close_heap`.
        let close_st = unsafe { sift_r3_kc_close_heap(heap, pushed, &mut eb) };
        res?;
        check_host_st(close_st, &eb)
    })
}
