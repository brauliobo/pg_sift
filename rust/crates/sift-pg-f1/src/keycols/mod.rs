use sift_pg_base::guard::cstr_or_empty;
pub mod cube;
pub mod gorder_point;
pub mod pg;
pub mod pg_sample;
pub mod point_auto;
pub mod report;
use crate::abi::bm::SIFT_COL_FORMAT_PRESENCE;
use crate::keycols::gorder_point::{
    GORD_AUTO_CORR, GORD_KEYORDER_ENTITIES, POINT_AUTO_UNIQUE, SCOPE_KEY_DEPTH, SCOPE_KEY_DISTINCT, SCOPE_KEY_RATIO,
    arrays_open, auto_gorder_impl, auto_point_impl,
};
use crate::pagg::types::SiftCPaggSpecC;
use crate::table::col::api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::table::col::gorder::meta::sift_cgord_leaf_time;
use crate::table::col::setsum::{sift_cset_leaf_ok, sift_cset_pres_leaf_ok};

use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
pub(crate) const SIFT_COL_AUTO_ADD_PCT: u64 = 40;
pub(crate) const SIFT_COL_AUTO_KEEP_PCT: u64 = 50;
pub(crate) const SIFT_SHRED_MAX_SPEC_BYTES: usize = 64 * 1024;
pub(crate) use crate::table::col::setsum::{SIFT_CSET_BLOOM, SIFT_CSET_PLIST, SIFT_CSET_PRES, SIFT_CSET_RUNS};
struct KeyColumnLayout<'a> {
    schema: &'a SiftColSchema,
    pagg: Option<&'a SiftCPaggSpecC>,
    key_cut: bool,
    cut: &'a [c_int],
    indnatts: c_int,
}
impl KeyColumnLayout<'_> {
    fn aggregates(&self) -> Result<&SiftCPaggSpecC, SiftError> {
        self.pagg.ok_or_else(|| SiftError::invariant("missing Format 1 aggregates"))
    }
}
fn key_columns(index: &HostRel) -> Result<KeyColumnLayout<'_>, SiftError> {
    use crate::abi::pg_req::RootOptions;
    use sift_pg_base::pg_leaf;
    unsafe {
        let r = pg_leaf!(RootOptions;i32s_0:2,p0:index.as_ptr(),p1:crate::pg::mcxt_current(),b0:true).try_run()?;
        Ok(KeyColumnLayout {
            schema: &*r.p3.cast::<SiftColSchema>(),
            pagg: r.p4.cast::<SiftCPaggSpecC>().as_ref(),
            key_cut: r.b5,
            cut: crate::guard::opt_slice(r.p5.cast(), r.u32s_0 as usize),
            indnatts: crate::root::pg_callbacks::rel_meta_info(index)?.natts,
        })
    }
}
pub(crate) use crate::keycols::pg::{
    KcHeap, sift_r3_kc_analyze_if_unknown, sift_r3_kc_attr_type, sift_r3_kc_auto_paths_jsonb, sift_r3_kc_col_nullfrac,
    sift_r3_kc_col_stats as kc_col_stats, sift_r3_kc_est_index_bytes, sift_r3_kc_heap_attno, sift_r3_kc_heap_rows,
    sift_r3_kc_is_fk, sift_r3_kc_is_time_oid, sift_r3_kc_is_unique, sift_r3_kc_leaf_name, sift_r3_kc_try_lock_heap,
    sift_r3_kc_unique_corr,
};
pub(crate) use crate::pg::externs::sift_catalog_write_ok;
pub(crate) use crate::root::am::sift_col_format_minor;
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
    body.split(',').any(|part| part.trim() == name)
}
pub(crate) fn append_name(s: &mut String, name: &str) {
    if !s.is_empty() {
        s.push_str(", ");
    }
    s.push_str(name);
}
pub(crate) fn set_opt(index: &HostRel, name: &CStr, val: Option<&str>) -> Result<(), SiftError> {
    let value =
        val.map(std::ffi::CString::new).transpose().map_err(|_| SiftError::invariant("invalid index option"))?;
    unsafe {
        crate::leaf::pg::col_set_option(
            index,
            name.as_ptr().cast(),
            value.as_ref().map_or(ptr::null(), |v| v.as_ptr().cast()),
        )
    }
}
pub(crate) fn is_entity_impl(heap: &HostRel, hatt: i16, name: &str) -> Result<bool, SiftError> {
    let fk = sift_r3_kc_is_fk(heap, hatt)?;
    Ok(fk || (name.len() > 3 && name.ends_with("_id")))
}
pub(crate) unsafe fn point_key_impl(
    heap: &HostRel,
    index: &HostRel,
    schema: &SiftColSchema,
    d: &SiftColDef,
) -> Result<Option<f64>, SiftError> {
    unsafe {
        let hatt = sift_r3_kc_heap_attno(index, d);
        if hatt == 0 || d.parent >= 0 || d.store != SIFT_COLS_INT || d.lane != 0 {
            return Ok(None);
        }
        let ty = sift_r3_kc_attr_type(index, d.attno);
        if sift_r3_kc_is_time_oid(ty) || !sift_cset_leaf_ok(Some(schema), d) {
            return Ok(None);
        }
        let name = sift_r3_kc_leaf_name(index, d.attno);
        if name.contains(',') {
            return Ok(None);
        }
        let Some((nd, corr, _width)) = kc_col_stats(heap, hatt)? else {
            return Ok(None);
        };
        let rows = sift_r3_kc_heap_rows(heap)?;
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
pub(super) fn kc_opt_flags(index: &HostRel) -> KcOptFlags {
    let (scope, ko_auto, kc_auto, dl_auto, rk_on, arrlen) = unsafe { crate::leaf::pg::index_options(index) };
    KcOptFlags { ko_auto, kc_auto, dl_auto, rk_on, arrlen: arrlen as c_int, has_scope: scope != 0 }
}
pub(crate) unsafe fn key_attr_impl(
    heap: &HostRel,
    hatt: i16,
    schema: &SiftColSchema,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    unsafe {
        if !sift_cset_pres_leaf_ok(Some(schema), d) {
            return Ok(false);
        }
        let name = sift_r3_kc_leaf_name(heap, hatt);
        if name.contains(',') || !is_entity_impl(heap, hatt, name)? {
            return Ok(false);
        }
        let uniq = sift_r3_kc_is_unique(heap, hatt)?;
        Ok(!uniq)
    }
}
pub(crate) unsafe fn key_shaped_impl(
    heap: &HostRel,
    index: &HostRel,
    schema: &SiftColSchema,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    unsafe {
        let hatt = sift_r3_kc_heap_attno(index, d);
        if hatt == 0 {
            return Ok(false);
        }
        key_attr_impl(heap, hatt, schema, d)
    }
}
pub(crate) fn scope_key_impl(heap: &HostRel, index: &HostRel, build: bool) -> Result<Option<String>, SiftError> {
    unsafe {
        let ko = cstr_or_empty(crate::col::am::tramps::sift_col_options_key_order(index.as_ptr())).to_owned();
        let flags = kc_opt_flags(index);
        if !ko.is_empty() && !flags.ko_auto {
            return Ok(None);
        }
        if build && arrays_open(index)? {
            sift_r3_kc_analyze_if_unknown(heap, index)?;
        }
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let ncols = key_schema.ncols();
        let Some(ld) = key_schema.cols().iter().find(|d| d.attno == 1) else {
            return Ok(None);
        };
        let hatt = sift_r3_kc_heap_attno(index, ld);
        let rows = sift_r3_kc_heap_rows(heap)?;
        if hatt == 0
            || ld.parent >= 0
            || ld.lane != 0
            || ld.store != SIFT_COLS_INT
            || sift_cgord_leaf_time(ld)
            || !sift_cset_pres_leaf_ok(Some(key_schema), ld)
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
        if !(GORD_KEYORDER_ENTITIES..=SCOPE_KEY_DISTINCT).contains(&nd) || rows / nd < SCOPE_KEY_DEPTH {
            return Ok(None);
        }
        let mut other = false;
        for c in 0..ncols {
            let d = &key_schema.cols()[c];
            if core::ptr::eq(d, ld) || d.parent >= 0 {
                continue;
            }
            let att = sift_r3_kc_heap_attno(index, d);
            if att == 0 || !key_attr_impl(heap, att, key_schema, d)? {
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
        if other { Ok(Some(sift_r3_kc_leaf_name(index, ld.attno).to_owned())) } else { Ok(None) }
    }
}
unsafe fn unique_needs_list(
    heap: &HostRel,
    index: &HostRel,
    rel: &KeyColumnLayout<'_>,
    d: &SiftColDef,
) -> Result<bool, SiftError> {
    unsafe {
        let hatt = sift_r3_kc_heap_attno(index, d);
        if hatt == 0 || !sift_cset_pres_leaf_ok(Some(rel.schema), d) {
            return Ok(false);
        }
        let uniq = sift_r3_kc_is_unique(heap, hatt)?;
        if !uniq {
            return Ok(false);
        }
        let name = sift_r3_kc_leaf_name(heap, hatt);
        if name.contains(',') {
            return Ok(false);
        }
        if rel.key_cut {
            return Ok(true);
        }
        Ok(!sift_r3_kc_unique_corr(heap, hatt)?)
    }
}
pub(crate) fn set_chosen(index: &HostRel, list: &str) -> Result<(), SiftError> {
    if list.is_empty() {
        set_opt(index, c"key_columns", Some("auto"))
    } else {
        let v = format!("auto: {list}");
        set_opt(index, c"key_columns", Some(&v))
    }
}
pub fn sift_rs_col_auto_keys(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE) {
            return Ok(false);
        }
        let rel = crate::keycols::key_columns(index)?;
        let key_schema = rel.schema;
        let kc_opt = crate::col::am::tramps::sift_col_options_key_columns(index.as_ptr());
        let pagg = rel.aggregates()?;
        if !kc_opt.is_null() && !pagg.keyauto {
            return Ok(false);
        }
        let ncols = key_schema.ncols();
        if pagg.set[..ncols].contains(&true) {
            return Ok(true);
        }
        let mut list = String::new();
        for c in 0..ncols {
            let d = &key_schema.cols()[c];
            if key_shaped_impl(heap, index, key_schema, d)? || unique_needs_list(heap, index, &rel, d)? {
                append_name(&mut list, sift_r3_kc_leaf_name(index, d.attno));
            }
        }
        if list.is_empty() {
            return Ok(false);
        }
        set_chosen(index, &list)?;
        Ok(true)
    }
}
pub fn sift_rs_col_redecide_busy(index: &HostRel) -> Result<bool, SiftError> {
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            || !sift_catalog_write_ok()
        {
            return Ok(false);
        }
        Ok(!sift_r3_kc_try_lock_heap(index)?)
    }
}
pub fn sift_rs_col_auto_redecide(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        if sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed) < i32::from(SIFT_COL_FORMAT_PRESENCE)
            || !sift_catalog_write_ok()
        {
            return Ok(());
        }
        if !sift_r3_kc_try_lock_heap(index)? {
            return Ok(());
        }
        let heap = KcHeap::open(index, true)?;
        let arr =
            cstr_or_empty(crate::col::am::tramps::sift_col_options_order_array_columns(index.as_ptr())).to_owned();
        let pt = cstr_or_empty(crate::col::am::tramps::sift_col_options_point_tid_columns(index.as_ptr())).to_owned();
        auto_gorder_impl(&heap, index, false)?;
        auto_point_impl(&heap, index)?;
        let arr2 =
            cstr_or_empty(crate::col::am::tramps::sift_col_options_order_array_columns(index.as_ptr())).to_owned();
        let pt2 = cstr_or_empty(crate::col::am::tramps::sift_col_options_point_tid_columns(index.as_ptr())).to_owned();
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
            crate::leaf::pg::keycols_error(index, bytes.as_ptr().cast())?;
        }
        Ok(())
    }
}
