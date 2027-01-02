use crate::abi::bm::{SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_V43};
use crate::abi::consts::{DEPENDENCY_NORMAL, RELKIND_INDEX};
use crate::abi::pg_req::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, ParallelBuild, ParallelWorker, RootDescriptor, RootFormat,
    RootOptions,
};
use crate::col::track::swap::sift_rs_col_swap_origin;
use crate::conn::SIFT_TOMB_KEY_WITNESS;
use crate::conn::decl::Specs;
use crate::conn::{
    SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG, SIFT_TOMB_TAG_SHIFT, SiftConnSpecC, SiftConnSpecsC, conn_key_tag,
};
use crate::dml::open_table::in_context;
use crate::host::{sift_catalog, sift_col_int_datum, sift_keymap_column_refusal, sift_keymap_type, sift_member_hash};
use crate::root::am::sift_col_stmt_cid;
use crate::root::pg_callbacks::{NO_LOCK, pg_error, rel_meta_info, xid_op};
use crate::root::rowkey::sift_col_track_on;
use crate::root::supersede::tomb_hold_impl;
use crate::root::tomblog::{col_log_impl, sift_rs_col_log_create};
use crate::tomb::abi::{CSiftTombKeys, CSiftTombLog};
use crate::tomb::page_access::{tomb_peek_keys_rs, tomb_set_format_rs};
use crate::track::{SiftTombC, sift_col_track_ctid};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel};
use sift_pg_base::pg_leaf;
pub(crate) const SIFT_TOMB_KEYS_KEY: u64 = 1u64 << 48;
pub(crate) const SIFT_TOMB_KEYS_TAGATT_SHIFT: u32 = 16;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftDependEdgeC {
    pub rel: u32,
    pub rel_subid: i32,
    pub subid: i32,
    pub deptype: c_char,
}
#[repr(C)]
pub(crate) struct SiftDependScanC {
    catalog: Option<ptr::NonNull<sift_abi::HostRel>>,
    scan: Option<ptr::NonNull<c_void>>,
    pub dependents: bool,
}
pub(crate) fn quote_ident(s: &CStr) -> Result<&str, SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: s.as_ptr().cast_mut());
    unsafe { r.try_call()? };
    Ok(unsafe { sift_pg_base::guard::cstr_or_empty(r.p1.cast()) })
}
pub(crate) fn opt_connect(rel: &HostRel) -> Result<&CStr, SiftError> {
    let r = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: rel.as_ptr()).try_run()? };
    Ok(if r.p1.is_null() { c"" } else { unsafe { CStr::from_ptr(r.p1.cast()) } })
}
pub(crate) fn conn_rel_info(index: Option<&HostRel>) -> Result<ParallelBuild, SiftError> {
    let p0 = index.map_or(ptr::null_mut(), HostRel::as_ptr);
    let r = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 0, p0: p0).try_run()? };
    Ok(r)
}
pub(crate) fn journal_lineage(index: &HostRel) -> Result<u64, SiftError> {
    let r = conn_rel_info(Some(index))?;
    if r.b1 {
        return Ok(r.u64s_1);
    }
    let k = in_context(index, || {
        let (mut k, _, cov) = peek_keys(index)?;
        if !cov {
            k = CSiftTombKeys::default();
        }
        Ok(k)
    })?;
    let tagatt = (k.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i32;
    let _rset = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 0, p0: index.as_ptr(), u64s_0: k.lineage, i32s_2: tagatt, b0: true)
            .try_run()?
    };
    Ok(k.lineage)
}
fn journal_word(typid: u32, d: usize, member: bool) -> Option<i64> {
    unsafe {
        if member && sift_keymap_type(typid) {
            return Some(sift_member_hash(typid, d) as i64);
        }
        sift_col_int_datum(typid, d)
    }
}
fn journal_record(
    index: &HostRel,
    keytype: u32,
    key: usize,
    member: bool,
    kind: u16,
    flags: u16,
    rec: &mut SiftTombC,
) -> Result<bool, SiftError> {
    unsafe {
        if !sift_col_track_on(index.as_ptr()) || { journal_lineage(index)? } == 0 {
            return Ok(false);
        }
        let Some(k) = journal_word(keytype, key, member) else {
            return Ok(false);
        };
        let xid = xid_op(1)?;
        let cid = sift_col_stmt_cid();
        *rec = SiftTombC { key: SIFT_TOMB_KEYS_KEY, xid, cid, succ: k as u64, kind, flags, seq: 0 };
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
fn journal_row(
    index: &HostRel,
    heap: &HostRel,
    kind: u16,
    key: usize,
    isnull: bool,
    tagkey: usize,
    tagnull: bool,
    mut flags: u16,
) -> Result<(), SiftError> {
    unsafe {
        let im = rel_meta_info(index)?;
        let att = (im.indkey[0]) as i32;
        let r = conn_rel_info(Some(index))?;
        let tagatt = r.i32s_3;
        if tagatt != 0 && !tagnull {
            let rtd = pg_leaf!(RootDescriptor; i32s_0: tagatt, p0: heap.as_ptr()).try_run()?;
            if let Some(tagval) = journal_word(rtd.u32s_0, tagkey, true) {
                flags |= conn_key_tag(tagval) << SIFT_TOMB_TAG_SHIFT;
            }
        }
        if !isnull {
            let rtd = pg_leaf!(RootDescriptor; i32s_0: att, p0: heap.as_ptr()).try_run()?;
            let mut rec = SiftTombC { key: 0, xid: 0, cid: 0, succ: 0, kind: 0, flags: 0, seq: 0 };
            if journal_record(index, rtd.u32s_0, key, true, kind, flags, &mut rec)? {
                tomb_hold_impl(index, &rec)?;
            }
        }
        Ok(())
    }
}
pub(crate) fn journal_make(index: &HostRel, trim: u32, tag_att: i16) -> Result<u64, SiftError> {
    unsafe {
        let index_p = index.as_ptr();
        let mut log_p = col_log_impl(index, true)?;
        if log_p.is_none() {
            sift_rs_col_log_create(index)?;
            log_p = col_log_impl(index, true)?;
        }
        let mut log_p = log_p.ok_or_else(|| SiftError::invariant("missing journal after creation"))?;
        let log = &*log_p.as_ptr().cast::<CSiftTombLog>();
        if log.keys_cover && log.keys.lineage != 0 {
            if tag_att != 0 && ((log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16) == 0 {
                let mut k = log.keys;
                k.flags |= (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
                let _rsk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: index_p, p1: log_p.as_ptr(), u64s_0: k.lineage, u32s_0: k.trim, u32s_1: k.flags).try_run()?;
                let _rinv = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 3, p0: index_p).try_run()?;
            }
            return Ok(log.keys.lineage);
        }
        if !log.keys_cover {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 2, p0: index_p, p1: log_p.as_ptr()).try_run()?;
            log_p = col_log_impl(index, true)?
                .ok_or_else(|| SiftError::invariant("missing journal after key initialization"))?;
        }
        let mut lineage = 0u64;
        while lineage == 0 {
            let rr = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 1).try_run()?;
            if !rr.b0 {
                return Err(SiftError::invariant("sift: could not generate a journal id"));
            }
            lineage = rr.u64s_0;
        }
        let eff_trim = if trim != 0 { trim } else { xid_op(3)? };
        let flags = (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
        let _rsk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: index_p, p1: log_p.as_ptr(), u64s_0: lineage, u32s_0: eff_trim, u32s_1: flags).try_run()?;
        let fmt = if sift_col_track_ctid(index_p) { SIFT_COL_FORMAT_SCOPE } else { SIFT_COL_FORMAT_V43 };
        tomb_set_format_rs(index, fmt)?;
        let _rinv = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 3, p0: index_p).try_run()?;
        Ok(lineage)
    }
}
pub(crate) fn check_key(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let index_p = index.as_ptr();
        let im = rel_meta_info(&*index_p)?;
        let inm = im.name.to_str().unwrap_or("");
        let ctid = sift_col_track_ctid(index_p);
        let att0 = im.indkey[0];
        if !sift_col_track_on(index_p) || (ctid && att0 == 0) {
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("index \"{inm}\" cannot be connected: it does not track a key column"),
                None,
                Some("Connect to an index with track_changes naming the unique key of its table."),
            );
        }
        let hatt = if ctid {
            att0
        } else {
            let rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: index_p).try_run()?;
            im.indkey[(rcr.i32s_2 - 1) as usize]
        };
        let rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap.as_ptr()).try_run()?;
        let (typid, coll) = (rtd.u32s_0, rtd.u32s_1);
        if typid != INT2OID
            && typid != INT4OID
            && typid != INT8OID
            && !(ctid && sift_keymap_column_refusal(typid, coll).is_none())
        {
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("index \"{inm}\" cannot be connected: its key column is not an integer"),
                None,
                Some("The key of the parent index is an int2, int4 or int8 column."),
            );
        }
        Ok(())
    }
}
pub(crate) fn conn_specs(child_index: &HostRel) -> Result<Option<Specs<'_>>, SiftError> {
    let text = opt_connect(child_index)?;
    if matches!(text.to_bytes(), b"" | b"off" | b"auto" | b"auto:") {
        return Ok(None);
    }
    match Specs::parse(text) {
        Ok(specs) => Ok(Some(specs)),
        Err(why) => {
            let ts = text.to_str().unwrap_or("");
            let es = why.to_str().unwrap_or("");
            pg_error(ERRCODE_INVALID_PARAM, &format!("invalid connect option \"{ts}\": {es}"), None, None)?;
            Ok(None)
        }
    }
}
pub(crate) fn conn_index_column_impl(index: &HostRel, heap_att: i16) -> Result<i16, SiftError> {
    let im = rel_meta_info(index)?;
    for i in 0..im.nkeyatts as usize {
        if im.indkey[i] == heap_att {
            return Ok((i + 1) as i16);
        }
    }
    Ok(0)
}
fn is_consumer_edge_impl(e: &SiftDependEdgeC, parent_heap: u32) -> bool {
    unsafe {
        if e.deptype != DEPENDENCY_NORMAL || e.rel_subid != 0 || e.subid != 0 {
            return false;
        }
        let mut rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: e.rel);
        if rk.try_call().is_err() || rk.u32s_1 != RELKIND_INDEX {
            return false;
        }
        let mut ram = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 1, u32s_0: e.rel);
        if ram.try_call().is_err() {
            return false;
        }
        let cat = sift_catalog();
        let am = ram.u32s_1;
        if am != cat.col_am && am != cat.scope_am && am != cat.preagg_am {
            return false;
        }
        let mut rch = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 0, u32s_0: e.rel);
        if rch.try_call().is_err() {
            return false;
        }
        let child_heap = rch.u32s_1;
        child_heap != 0 && child_heap != parent_heap
    }
}
pub(crate) fn conn_children_vec(parent_index: u32) -> Result<Vec<u32>, SiftError> {
    let rph = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 0, u32s_0: parent_index).try_run()? };
    let parent_heap = rph.u32s_1;
    if parent_heap == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    SiftDependScanC::each(parent_index, true, |e| {
        if is_consumer_edge_impl(&e, parent_heap) {
            out.push(e.rel);
        }
        Ok(())
    })?;
    Ok(out)
}
fn vec_to_oid_list(oids: &[u32]) -> Result<sift_pg_base::pg::borrow::PgOidList<'_>, SiftError> {
    let mut lst: *mut c_void = ptr::null_mut();
    for &o in oids {
        let r = unsafe { sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::lappend_oid(lst.cast(), o)) }?;
        lst = r.cast();
    }
    Ok(unsafe { sift_pg_base::pg::borrow::PgOidList::from_raw(lst.cast()) })
}
pub extern "C" fn sift_conn_children(parent_index: u32) -> *mut sift_abi::PgList {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            let v = conn_children_vec(parent_index)?;
            out = vec_to_oid_list(&v)?.as_ptr();
            Ok(())
        });
    }
    out.cast()
}
pub unsafe extern "C" fn sift_conn_build_children(
    heap: *mut HostRel,
    index: *mut HostRel,
    origin_out: *mut u32,
) -> *mut sift_abi::PgList {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            let im = rel_meta_info(&*index)?;
            let mut origin = im.oid;
            let mut v = conn_children_vec(origin)?;
            if v.is_empty() {
                let swap = sift_rs_col_swap_origin(&*heap, &*index, false)?;
                if swap != 0 {
                    origin = swap;
                    v = conn_children_vec(origin)?;
                }
            }
            sift_pg_base::guard::write_opt(origin_out, origin);
            out = vec_to_oid_list(&v)?.as_ptr();
            Ok(())
        });
    }
    out.cast()
}
pub fn conn_depend_impl(child_oid: u32, parent_oid: u32) -> Result<(), SiftError> {
    let children = conn_children_vec(parent_oid)?;
    if children.contains(&child_oid) {
        return Ok(());
    }
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 3, u32s_0: child_oid, u32s_1: parent_oid);
    unsafe { r.try_call() }
}
pub(crate) fn conn_relation_oid_impl(
    index_table: u32,
    schema: Option<&CStr>,
    name: &CStr,
    lock: i32,
    missing_ok: bool,
) -> Result<u32, SiftError> {
    let lookup = |schema: Option<&CStr>, allow_missing: bool| {
        let mut req = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 0, p0: schema.map_or(ptr::null_mut(), |s|s.as_ptr().cast_mut()), p1: name.as_ptr().cast_mut(), i32s_2: lock, b0: allow_missing);
        unsafe { req.try_call()? };
        Ok(req.u32s_0)
    };
    if schema.is_some() {
        return lookup(schema, missing_ok);
    }
    let namespace = |table| {
        let r = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 3, u32s_0: table).try_run()? };
        namespace_name(r.u32s_1)
    };
    let home = namespace(index_table)?;
    let ancestors = index_table != 0
        && unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: index_table).try_run()? }.b0;
    let oid = lookup(home.as_deref(), missing_ok || ancestors)?;
    if oid != 0 || !ancestors {
        return Ok(oid);
    }
    let ranc =
        unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, u32s_0: index_table, b1: true).try_run()? };
    let result = (|| {
        for anc in unsafe { sift_pg_base::pg::ast::list_iter_oid(ranc.p1.cast()) } {
            let oid = lookup(namespace(anc)?.as_deref(), true)?;
            if oid != 0 {
                return Ok(oid);
            }
        }
        if missing_ok { Ok(0) } else { lookup(home.as_deref(), false) }
    })();
    unsafe { crate::pg::ast::list_free(ranc.p1.cast()) };
    result
}
pub fn conn_text_impl(s: &SiftConnSpecC) -> Result<String, SiftError> {
    let q = |p: *const c_char| -> Result<&str, SiftError> {
        let cs = if p.is_null() { c"" } else { unsafe { CStr::from_ptr(p) } };
        quote_ident(cs)
    };
    let (qfk, qpt, qpk) = (q(s.fk)?, q(s.parent_table)?, q(s.parent_key)?);
    let text = if !s.parent_schema.is_null() {
        let qps = q(s.parent_schema)?;
        format!("{qfk} -> {qps}.{qpt}({qpk})")
    } else {
        format!("{qfk} -> {qpt}({qpk})")
    };
    Ok(text)
}
pub(super) fn has_sift_index(table: &HostRel) -> Result<bool, SiftError> {
    let ril = unsafe { pg_leaf!(RootFormat; i32s_0: 7, p0: table.as_ptr()).try_run()? };
    let mut found = false;
    for oid in unsafe { sift_pg_base::pg::ast::list_iter_oid(ril.p1.cast()) } {
        let idx = OpenRel::<IndexRel>::open(oid, LockMode::ACCESS_SHARE)?;
        found |= rel_meta_info(&idx)?.is_col_index;
    }
    Ok(found)
}
pub extern "C" fn sift_conn_record(index: &HostRel, keytype: u32, key: usize, flags: u16, rec: &mut SiftTombC) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            Ok(*out = journal_record(index, keytype, key, false, SIFT_TOMB_KEYCHG as u16, flags, rec)?)
        })
    }
}
pub extern "C" fn sift_conn_ended_row(
    index_r: &HostRel,
    heap_r: &HostRel,
    old: PgRef<'_, sift_pg_base::sys::pg::HeapTupleData>,
    hot: bool,
) {
    unsafe {
        pg_global::result(|| {
            let im = rel_meta_info(index_r)?;
            let att0 = i32::from(im.indkey[0]);
            let rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 0, p0: old.as_ptr(), p1: heap_r.as_ptr(), i32s_3: att0)
                .try_run()?;
            let (key, isnull) = (rk.u64s_0 as usize, rk.b0);
            let _ = journal_lineage(index_r)?;
            let cr = conn_rel_info(Some(index_r))?;
            let (mut tag, mut tagnull) = (0usize, true);
            if cr.i32s_3 != 0 {
                let rt =
                    pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 0, p0: old.as_ptr(), p1: heap_r.as_ptr(), i32s_3: cr.i32s_3)
                        .try_run()?;
                tag = rt.u64s_0 as usize;
                tagnull = rt.b0;
            }
            journal_row(
                index_r,
                heap_r,
                SIFT_TOMB_KEYCHG as u16,
                key,
                isnull,
                tag,
                tagnull,
                if hot { SIFT_TOMB_KEY_WITNESS } else { 0 },
            )
        });
    }
}
pub extern "C" fn sift_conn_added_row(
    index_r: &HostRel,
    heap_r: &HostRel,
    values: Option<PgRef<'_, usize>>,
    isnull: Option<PgRef<'_, bool>>,
) {
    unsafe {
        let values = values.map_or(ptr::null(), |p| p.as_ptr().cast_const());
        let isnull = isnull.map_or(ptr::null(), |p| p.as_ptr().cast_const());
        pg_global::result(|| {
            let _ = journal_lineage(index_r)?;
            let cr = conn_rel_info(Some(index_r))?;
            let tagatt = cr.i32s_3 as i16;
            let (mut tag, mut tagnull) = (0usize, true);
            if tagatt != 0 {
                for i in 0..index_r.column_count() {
                    if index_r.index_attno(i) == Some(tagatt) {
                        tag = *values.add(i);
                        tagnull = *isnull.add(i);
                    }
                }
            }
            journal_row(index_r, heap_r, SIFT_TOMB_KEYADD as u16, *values, *isnull, tag, tagnull, 0)
        });
    }
}
pub extern "C" fn sift_conn_journal_on(index: Option<&HostRel>) -> bool {
    let Some(index) = index else { return false };
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            out = sift_col_track_on(index.as_ptr()) && journal_lineage(index)? != 0;
            Ok(())
        });
    }
    out
}
pub fn journal_tagatt(index: &HostRel) -> Result<i16, SiftError> {
    journal_lineage(index)?;
    Ok(conn_rel_info(Some(index))?.i32s_3 as i16)
}
pub extern "C" fn sift_conn_specs(child_index: Option<&sift_abi::HostRel>) -> *mut SiftConnSpecsC {
    let Some(child_index) = child_index else { return ptr::null_mut() };
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            out = conn_specs(child_index)?.map_or(ptr::null_mut(), |s| s.into_record());
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_conn_parent_key(child_index: Option<&sift_abi::HostRel>, parent: u32) -> i16 {
    let Some(child_index) = child_index else { return 0 };
    let mut out = 0i16;
    unsafe {
        pg_global::result(|| {
            if let Some(specs) = conn_specs(child_index)? {
                let im = rel_meta_info(child_index)?;
                for s in specs.iter() {
                    if conn_relation_oid_impl(
                        im.indrelid,
                        (!s.parent_schema.is_null()).then(|| CStr::from_ptr(s.parent_schema)),
                        CStr::from_ptr(s.parent_table),
                        NO_LOCK,
                        true,
                    )? == parent
                    {
                        let r = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: parent, p0: s.parent_key).try_run()?;
                        out = r.i32s_2 as i16;
                        break;
                    }
                }
            }
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_conn_index_column(index: Option<&HostRel>, heap_att: i16) -> i16 {
    let Some(index) = index else { return 0 };
    let mut out = 0i16;
    unsafe {
        pg_global::result(|| {
            out = conn_index_column_impl(index, heap_att)?;
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_conn_is_consumer_edge(e: Option<&SiftDependEdgeC>, parent_heap: u32) -> bool {
    e.is_some_and(|e| is_consumer_edge_impl(e, parent_heap))
}
pub extern "C" fn sift_conn_depend(child_index: Option<&sift_abi::HostRel>, parent_index: Option<&sift_abi::HostRel>) {
    let (Some(child_index), Some(parent_index)) = (child_index, parent_index) else { return };
    unsafe {
        pg_global::result(|| {
            let cm = rel_meta_info(child_index)?;
            let pm = rel_meta_info(parent_index)?;
            conn_depend_impl(cm.oid, pm.oid)
        });
    }
}
pub(crate) fn peek_keys(index: &HostRel) -> Result<(CSiftTombKeys, u64, bool), SiftError> {
    let dir = crate::store::ops::Directory::read(index)?;
    tomb_peek_keys_rs(index, Some(dir.header()))
}
impl SiftDependScanC {
    pub(super) fn each(
        oid: u32,
        dependents: bool,
        mut visit: impl FnMut(SiftDependEdgeC) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let mut scan = Self { catalog: None, scan: None, dependents };
        unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: ptr::from_mut(&mut scan), u32s_0: oid, b0: dependents).try_run()?
        };
        let result = (|| {
            while let Some(edge) = scan.next_edge()? {
                visit(edge)?
            }
            Ok(())
        })();
        let mut end = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: ptr::from_mut(&mut scan));
        result.and(unsafe { end.try_call() })
    }
    fn next_edge(&mut self) -> Result<Option<SiftDependEdgeC>, SiftError> {
        let mut e = SiftDependEdgeC::default();
        let rn = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 1, p0: ptr::from_mut(self), p1: ptr::from_mut(&mut e))
                .try_run()?
        };
        Ok(rn.b0.then_some(e))
    }
}
pub(crate) fn namespace_name(oid: u32) -> Result<Option<std::ffi::CString>, SiftError> {
    let rnm = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, u32s_0: oid, b0: true).try_run()? };
    if rnm.p1.is_null() {
        return Ok(None);
    }
    unsafe {
        let name = CStr::from_ptr(rnm.p1.cast()).to_owned();
        crate::pg::externs::pfree(rnm.p1.cast());
        Ok(Some(name))
    }
}
