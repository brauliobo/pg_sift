//! Format 1 build-time column default choices (`src/col/f1/keycols/{keycols,cube,gorder,point,stats}.c` cutover).

pub mod cube;
pub mod gorder_point;
pub mod pg;
pub mod pg_sample;
pub mod point_auto;
pub mod report;

use crate::common::host_out;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_COL_FORMAT_PRESENCE, sift_r3_mcxt_current};
use crate::common::check_host_st;
use crate::keycols::gorder_point::{
    GORD_AUTO_CORR, GORD_KEYORDER_ENTITIES, POINT_AUTO_UNIQUE, SCOPE_KEY_DEPTH, SCOPE_KEY_DISTINCT,
    SCOPE_KEY_RATIO, arrays_open, auto_gorder_impl, auto_point_impl,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::table::col::api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::table::col::gorder::meta::sift_cgord_leaf_time;
use crate::table::col::setsum::{sift_cset_leaf_ok, sift_cset_pres_leaf_ok};
use crate::table::host_helpers::host_alloc;

pub(crate) const SIFT_COL_AUTO_ADD_PCT: u64 = 40;
pub(crate) const SIFT_COL_AUTO_KEEP_PCT: u64 = 50;
pub(crate) const SIFT_SHRED_MAX_SPEC_BYTES: usize = 64 * 1024;
pub(crate) use crate::table::col::setsum::{
    SIFT_CSET_BLOOM, SIFT_CSET_PLIST, SIFT_CSET_PRES, SIFT_CSET_RUNS,
};

/// Snapshot of index column metadata queried from PG relcache.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct KeycolsRelInfoC {
    pub schema: *const SiftColSchema,
    pub pagg: *const SiftCPaggSpecC,
    pub key_cut: bool,
    pub ncut: c_int,
    pub cut: [c_int; 8],
    pub indnatts: c_int,
    pub indnkeyatts: c_int,
}

pub(crate) use crate::root::am::sift_col_format_minor;

pub(crate) use crate::pg::externs::sift_catalog_write_ok;

pub(crate) use crate::keycols::pg::sift_r3_kc_analyze_if_unknown;
pub(crate) use crate::keycols::pg::sift_r3_kc_attr_name;
pub(crate) use crate::keycols::pg::sift_r3_kc_attr_type;
pub(crate) use crate::keycols::pg::sift_r3_kc_auto_paths_jsonb;
pub(crate) use crate::keycols::pg::sift_r3_kc_close_heap;
pub(crate) use crate::keycols::pg::sift_r3_kc_col_nullfrac;
pub(crate) use crate::keycols::pg::sift_r3_kc_col_stats;
pub(crate) use crate::keycols::pg::sift_r3_kc_est_index_bytes;
pub(crate) use crate::keycols::pg::sift_r3_kc_heap_attno;
pub(crate) use crate::keycols::pg::sift_r3_kc_heap_rows;
pub(crate) use crate::keycols::pg::sift_r3_kc_is_fk;
pub(crate) use crate::keycols::pg::sift_r3_kc_is_time_oid;
pub(crate) use crate::keycols::pg::sift_r3_kc_is_unique;
pub(crate) use crate::keycols::pg::sift_r3_kc_ktab_spec;
pub(crate) use crate::keycols::pg::sift_r3_kc_leaf_name;
pub(crate) use crate::keycols::pg::sift_r3_kc_open_heap;
pub(crate) use crate::keycols::pg::sift_r3_kc_opt_flags;
pub(crate) use crate::keycols::pg::sift_r3_kc_redecide_notice;
pub(crate) use crate::keycols::pg::sift_r3_kc_set_option;
pub(crate) use crate::keycols::pg::sift_r3_kc_try_lock_heap;
pub(crate) use crate::keycols::pg::sift_r3_kc_unique_corr;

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
    index: *mut HostRel,
    name: &CStr,
    val: Option<&str>,
) -> Result<(), SiftError> {
    if let Some(v) = val {
        let mut bytes = v.as_bytes().to_vec();
        bytes.push(0);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_set_option`.
        unsafe { sift_r3_kc_set_option(index, name.as_ptr(), bytes.as_ptr().cast()) }
    } else {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_set_option`, `null`.
        unsafe { sift_r3_kc_set_option(index, name.as_ptr(), ptr::null()) }
    }
}

pub(crate) unsafe fn get_opt_string(p: *const c_char) -> Option<String> {
    (!p.is_null()).then(|| unsafe { cstr_to_str(p) }.to_owned())
}

pub(crate) unsafe fn is_entity_impl(
    heap: *mut HostRel,
    hatt: i16,
    name: &str,
) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_is_fk`.
    let fk = unsafe { sift_r3_kc_is_fk(heap, hatt) }?;
    Ok(fk || (name.len() > 3 && name.ends_with("_id")))
}

pub(crate) unsafe fn point_key_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
    schema: *const SiftColSchema,
    d: &SiftColDef,
) -> Result<Option<f64>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let hatt = sift_r3_kc_heap_attno(index, d);
        if hatt == 0 || d.parent >= 0 || d.store != SIFT_COLS_INT || d.lane != 0 {
            return Ok(None);
        }
        let ty = sift_r3_kc_attr_type(index, d.attno);
        if sift_r3_kc_is_time_oid(ty) || !sift_cset_leaf_ok(schema, d) {
            return Ok(None);
        }
        let name = cstr_to_str(sift_r3_kc_leaf_name(index, d.attno));
        if name.contains(',') {
            return Ok(None);
        }
        let Some((nd, corr, _width)) = kc_col_stats(heap, hatt)? else {
            return Ok(None);
        };
        let rows = crate::common::host_out(0.0f64, |out, eb| sift_r3_kc_heap_rows(heap, out, eb))?;
        if nd < POINT_AUTO_UNIQUE * rows {
            return Ok(None);
        }
        let uniq = sift_r3_kc_is_unique(heap, hatt)?;
        if uniq {
            return Ok(None);
        }
        Ok(Some(corr))
    }
}

pub(super) struct KcOptFlags {
    pub ko_auto: bool,
    pub kc_auto: bool,
    pub dl_auto: bool,
    pub rk_on: bool,
    pub arrlen: c_int,
    pub has_scope: bool,
}

pub(super) unsafe fn kc_opt_flags(index: *mut HostRel) -> KcOptFlags {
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
    heap: *mut HostRel,
    hatt: i16,
) -> Result<Option<(f64, f64, i32)>, SiftError> {
    let (nd, corr, width, ok) = host_out(
        (0.0f64, 0.0f64, 0i32, false),
        |(nd, corr, width, ok), eb| {
            // SAFETY: `heap` is valid.
            unsafe { sift_r3_kc_col_stats(heap, hatt, nd, corr, width, ok, eb) }
        },
    )?;
    Ok(ok.then_some((nd, corr, width)))
}

pub(crate) unsafe fn key_attr_impl(
    heap: *mut HostRel,
    hatt: i16,
    schema: *const SiftColSchema,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !sift_cset_pres_leaf_ok(schema, d) {
            return Ok(false);
        }
        let name = cstr_to_str(sift_r3_kc_attr_name(heap, hatt));
        if name.contains(',') || !is_entity_impl(heap, hatt, name)? {
            return Ok(false);
        }
        let uniq = sift_r3_kc_is_unique(heap, hatt)?;
        Ok(!uniq)
    }
}

pub(crate) unsafe fn key_shaped_impl(
    heap: *mut HostRel,
    index: *mut HostRel,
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
    heap: *mut HostRel,
    index: *mut HostRel,
    build: bool,
) -> Result<Option<String>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ko = get_opt_string(crate::col::am::tramps::sift_col_options_key_order(index))
            .unwrap_or_default();
        let flags = kc_opt_flags(index);
        if !ko.is_empty() && !flags.ko_auto {
            return Ok(None);
        }
        if build && arrays_open(index)? {
            host_result!(sift_r3_kc_analyze_if_unknown(heap, index))?;
        }
        let rel = crate::leaf::pg::keycols_info(index)?;
        let ncols = (*rel.schema).ncols as usize;
        let mut lead: Option<&SiftColDef> = None;
        for c in 0..ncols {
            let d = &*(*rel.schema).cols.add(c);
            if d.attno == 1 {
                lead = Some(d);
                break;
            }
        }
        let Some(ld) = lead else {
            return Ok(None);
        };
        let hatt = sift_r3_kc_heap_attno(index, ld);
        let rows = crate::common::host_out(0.0f64, |out, eb| sift_r3_kc_heap_rows(heap, out, eb))?;
        if hatt == 0
            || ld.parent >= 0
            || ld.lane != 0
            || ld.store != SIFT_COLS_INT
            || sift_cgord_leaf_time(ld)
            || !sift_cset_pres_leaf_ok(rel.schema, ld)
        {
            return Ok(None);
        }
        let is_fk = sift_r3_kc_is_fk(heap, hatt)?;
        let is_uniq = sift_r3_kc_is_unique(heap, hatt)?;
        if is_fk || is_uniq {
            return Ok(None);
        }
        let Some((nd, corr, _width)) = kc_col_stats(heap, hatt)? else {
            return Ok(None);
        };
        if !(GORD_KEYORDER_ENTITIES..=SCOPE_KEY_DISTINCT).contains(&nd)
            || rows / nd < SCOPE_KEY_DEPTH
        {
            return Ok(None);
        }
        let mut other = false;
        for c in 0..ncols {
            let d = &*(*rel.schema).cols.add(c);
            if core::ptr::eq(d, ld) || d.parent >= 0 {
                continue;
            }
            let att = sift_r3_kc_heap_attno(index, d);
            if att == 0 || !key_attr_impl(heap, att, rel.schema, d)? {
                continue;
            }
            let Some((nd2, corr2, _w2)) = kc_col_stats(heap, att)? else {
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
                cstr_to_str(sift_r3_kc_leaf_name(index, ld.attno)).to_owned(),
            ))
        } else {
            Ok(None)
        }
    }
}

unsafe fn unique_needs_list(
    heap: *mut HostRel,
    index: *mut HostRel,
    rel: &KeycolsRelInfoC,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let hatt = sift_r3_kc_heap_attno(index, d);
        if hatt == 0 || !sift_cset_pres_leaf_ok(rel.schema, d) {
            return Ok(false);
        }
        let uniq = sift_r3_kc_is_unique(heap, hatt)?;
        if !uniq {
            return Ok(false);
        }
        let name = cstr_to_str(sift_r3_kc_attr_name(heap, hatt));
        if name.contains(',') {
            return Ok(false);
        }
        if rel.key_cut {
            return Ok(true);
        }
        let follows = host_out(true, |output, err| {
            sift_r3_kc_unique_corr(heap, hatt, output, err)
        })?;
        Ok(!follows)
    }
}

pub(crate) unsafe fn set_chosen(index: *mut HostRel, list: &str) -> Result<(), SiftError> {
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

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_key_attr(
    heap: *mut HostRel,
    hatt: i16,
    schema: *const SiftColSchema,
    d: *const SiftColDef,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `key_attr_impl`.
    let ok = unsafe { key_attr_impl(heap, hatt, schema, &*d)? };
    // SAFETY: `out` is valid and within bounds per caller contract.
    unsafe { *out = ok };
    Ok(())
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_scope_key(
    heap: *mut HostRel,
    index: *mut HostRel,
    build: bool,
    out: *mut *const c_char,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let res = scope_key_impl(heap, index, build)?;
        if let Some(s) = res {
            let cx = sift_r3_mcxt_current();
            let bytes = s.as_bytes();
            let dst: *mut u8 = host_alloc(cx, bytes.len() + 1, 1, false).cast();

            sift_pg_base::guard::write_cstr(dst, bytes.as_ref());
            *out = dst.cast();
        } else {
            *out = ptr::null();
        }
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_keys(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            < i32::from(SIFT_COL_FORMAT_PRESENCE)
        {
            *out = false;
            return Ok(());
        }
        let rel = crate::leaf::pg::keycols_info(index)?;
        let kc_opt = get_opt_string(crate::col::am::tramps::sift_col_options_key_columns(index));
        let pagg = &*rel.pagg;
        if kc_opt.is_some() && !pagg.keyauto {
            *out = false;
            return Ok(());
        }
        let ncols = (*rel.schema).ncols as usize;
        for c in 0..ncols {
            if pagg.set[c] {
                *out = true;
                return Ok(());
            }
        }
        let mut list = String::new();
        for c in 0..ncols {
            let d = &*(*rel.schema).cols.add(c);
            if key_shaped_impl(heap, index, rel.schema, d)?
                || unique_needs_list(heap, index, &rel, d)?
            {
                append_name(&mut list, cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)));
            }
        }
        if list.is_empty() {
            *out = false;
            return Ok(());
        }
        set_chosen(index, &list)?;
        *out = true;
        Ok(())
    }
}

/// FFI entrypoint for `sift_col_redecide_busy`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_redecide_busy(
    index: *mut HostRel,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_catalog_write_ok`.
            || !unsafe { sift_catalog_write_ok() }
    {
        *out = false;
        return Ok(());
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_try_lock_heap`.
    let locked = unsafe { sift_r3_kc_try_lock_heap(index) }?;
    *out = !locked;
    Ok(())
}

/// FFI entrypoint for `sift_col_auto_redecide`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_auto_redecide(index: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
                < i32::from(SIFT_COL_FORMAT_PRESENCE)
                || !sift_catalog_write_ok()
            {
                return Ok(());
            }
            let mut eb = SiftErrBuf::zeroed();
            let locked = sift_r3_kc_try_lock_heap(index)?;
            if !locked {
                return Ok(());
            }
            let mut heap = ptr::null_mut();
            let pushed = host_out(false, |output, err| {
                sift_r3_kc_open_heap(index, true, &mut heap, output, err)
            })?;
            let res = (|| -> Result<(), SiftError> {
                let arr = get_opt_string(
                    crate::col::am::tramps::sift_col_options_order_array_columns(index),
                )
                .unwrap_or_default();
                let pt = get_opt_string(
                    crate::col::am::tramps::sift_col_options_point_tid_columns(index),
                )
                .unwrap_or_default();
                auto_gorder_impl(heap, index, false)?;
                auto_point_impl(heap, index)?;
                let arr2 = get_opt_string(
                    crate::col::am::tramps::sift_col_options_order_array_columns(index),
                )
                .unwrap_or_default();
                let pt2 = get_opt_string(
                    crate::col::am::tramps::sift_col_options_point_tid_columns(index),
                )
                .unwrap_or_default();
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
                    sift_r3_kc_redecide_notice(index, bytes.as_ptr().cast())?;
                }
                Ok(())
            })();
            let close_st = sift_r3_kc_close_heap(heap, pushed, &mut eb);
            res?;
            check_host_st(close_st, &eb)
        };
        crate::guard::run_ffi(err, _f)
    }
}
