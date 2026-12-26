//! `SIFT_HOST_TRY`-guarded PG leaf adapters for Format 1 connections:
//! journal recording/creation, dependency/catalog queries, and `sift_cpg_conn_op`
//! (`src/host_pg/f1_leaf_a2.c` op 1 + `f1_leaf_a3.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg2_planner_ffi::col_scope_keys::sift_keymap_type;
use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip7_core_root::col_types::sift_col_int_datum;
use crate::plan_pg_ffi::agg2_scope_keymap::{sift_keymap_column_refusal, sift_member_hash};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_journal_tagatt;
use crate::r3_col_ffi::track_swap::sift_rs_col_swap_origin;
use crate::r3_core_ffi::core_entry_pg_ops_ext::sift_catalog;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_V43, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::build::pg_choices_par::col_final_name_impl;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::conn_driver::sift_rs_conn_enable;
use crate::r3_f1_bm_ffi::conn::decl::{
    sift_conn_integer_type, sift_conn_parse, sift_conn_specs_free,
};
use crate::r3_f1_bm_ffi::conn::{SIFT_TOMB_TAG_SHIFT, SiftConnSpecC, SiftConnSpecsC, conn_key_tag};
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, SiftF1APgReq, f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cstr_of, cur_mcxt, dir_read_snap,
    index_close, index_open, list_free, list_len, list_member_oid, list_nth_oid, list_nth_ptr,
    palloc_cur, pfree, pg_error, pg_notice, pstrdup, rel_meta_info, table_close, table_open,
    xid_op,
};
use crate::r3_f1_bm_ffi::root::am::{flush_held_impl, sift_col_stmt_cid};
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on;
use crate::r3_f1_bm_ffi::root::supersede::tomb_hold_impl;
use crate::r3_f1_bm_ffi::root::tomblog::{col_log_impl, sift_rs_col_log_create};
use crate::r3_f1_bm_ffi::track::{SiftTombC, sift_col_track_ctid};
use crate::r3_f1_ct_ffi::core_f1_tomb_ext_abi::{tomb_peek_keys_rs, tomb_set_format_rs};
use crate::r3_f1_ct_ffi::core_tomb::sift_tomb_is_seg;
use crate::r3_f1_ct_ffi::core_tomb_abi::{CSiftTombKeys, CSiftTombLog};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::r3_tbl2_ffi::col_am_conn::{
    sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_conn_serving_index,
};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;

use sift_abi::col::SIFT_COLD_FOUND;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};

use crate::abi::consts::{
    DEPENDENCY_NORMAL, RELKIND_INDEX, RELKIND_RELATION, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
use crate::r3_f1_bm_ffi::conn::SIFT_TOMB_KEY_WITNESS;

const SIFT_TOMB_KEYCHG: u16 = 4;
const SIFT_TOMB_KEYADD: u16 = 5;
pub(super) const SIFT_TOMB_KEYS_KEY: u64 = 1u64 << 48;
pub(super) const SIFT_TOMB_KEYS_TAGATT_SHIFT: u32 = 16;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct SiftDependEdgeC {
    pub rel: u32,
    pub rel_subid: i32,
    pub subid: i32,
    pub deptype: c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftDependScanC {
    pub catalog: *mut c_void,
    pub scan: *mut c_void,
    pub dependents: bool,
}

#[inline]
pub(super) unsafe fn quote_ident(s: *const c_char) -> Result<*const c_char, SiftError> {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 1)
        .p(0, s.cast_mut().cast());
    unsafe { f1a2_try(0, &mut r)? };
    Ok(r.p[1].cast())
}

#[inline]
pub(super) unsafe fn opt_connect(rel: *mut c_void) -> Result<*const c_char, SiftError> {
    let mut r = SiftF1APgReq::sub(1).i(1, 0).i(2, 6).p(0, rel);
    unsafe { f1a2_try(0, &mut r)? };
    Ok(r.p[1].cast())
}

pub(crate) unsafe fn conn_rel_info(index: *mut c_void) -> Result<SiftF1APgReq, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 0).p(0, index);
    unsafe { f1a2_try(1, &mut r)? };
    Ok(r)
}

pub(super) unsafe fn journal_lineage(index: *mut c_void) -> Result<u64, SiftError> {
    let r = unsafe { conn_rel_info(index)? };
    if r.b[1] {
        return Ok(r.u64s[1]);
    }
    let im = unsafe { rel_meta_info(index)? };
    let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let read_res = (|| -> Result<CSiftTombKeys, SiftError> {
        let (snap, _, _, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 0, false, false)? };
        let mut k = CSiftTombKeys::default();
        let mut n = 0u64;
        let mut cov = false;
        let mut eb = SiftErrBuf::zeroed();
        let st =
            unsafe { tomb_peek_keys_rs(index, snap.cast(), &mut k, &mut n, &mut cov, &mut eb) };
        if !snap.is_null() {
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        check_host_st(st, &eb)?;
        if !cov {
            k = CSiftTombKeys::default();
        }
        Ok(k)
    })();
    unsafe { sift_errctx_pop(&mut ctx) };
    let k = read_res?;
    let tagatt = (k.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i32;
    let mut rset = SiftF1APgReq::sub(0)
        .i(1, 0)
        .p(0, index)
        .u64v(0, k.lineage)
        .i(2, tagatt)
        .b(0, true);
    unsafe { f1a2_try(1, &mut rset)? };
    Ok(k.lineage)
}

unsafe fn journal_word(typid: u32, d: usize, member: bool) -> Option<i64> {
    if member && sift_keymap_type(typid) {
        return Some(unsafe { sift_member_hash(typid, d) } as i64);
    }
    let mut out = 0i64;
    if unsafe { sift_col_int_datum(typid, d, &mut out) } {
        Some(out)
    } else {
        None
    }
}

unsafe fn journal_record(
    index: *mut c_void,
    keytype: u32,
    key: usize,
    member: bool,
    kind: u16,
    flags: u16,
    rec: *mut SiftTombC,
) -> Result<bool, SiftError> {
    if !unsafe { sift_col_track_on(index) } || unsafe { journal_lineage(index)? } == 0 {
        return Ok(false);
    }
    let Some(k) = (unsafe { journal_word(keytype, key, member) }) else {
        return Ok(false);
    };
    let xid = unsafe { xid_op(1)? };
    let cid = unsafe { sift_col_stmt_cid() };
    // SAFETY: `rec` is writable.
    unsafe {
        *rec = SiftTombC {
            key: SIFT_TOMB_KEYS_KEY,
            xid,
            cid,
            succ: k as u64,
            kind,
            flags,
            seq: 0,
        };
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn journal_row(
    index: *mut c_void,
    heap: *mut c_void,
    kind: u16,
    key: usize,
    isnull: bool,
    tagkey: usize,
    tagnull: bool,
    mut flags: u16,
) -> Result<(), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let att = unsafe { *im.indkey } as i32;
    let r = unsafe { conn_rel_info(index)? };
    let tagatt = r.i32s[3];
    if tagatt != 0 && !tagnull {
        let mut rtd = SiftF1APgReq::sub(tagatt).p(0, heap);
        unsafe { call3(4, &mut rtd)? };
        if let Some(tagval) = unsafe { journal_word(rtd.u32s[0], tagkey, true) } {
            flags |= conn_key_tag(tagval) << SIFT_TOMB_TAG_SHIFT;
        }
    }
    if !isnull {
        let mut rtd = SiftF1APgReq::sub(att).p(0, heap);
        unsafe { call3(4, &mut rtd)? };
        let mut rec = SiftTombC {
            key: 0,
            xid: 0,
            cid: 0,
            succ: 0,
            kind: 0,
            flags: 0,
            seq: 0,
        };
        if unsafe { journal_record(index, rtd.u32s[0], key, true, kind, flags, &mut rec)? } {
            tomb_hold_impl(index, &rec)?;
        }
    }
    Ok(())
}

pub(super) unsafe fn journal_make(
    index: *mut c_void,
    trim: u32,
    tag_att: i16,
) -> Result<u64, SiftError> {
    let mut log_p = col_log_impl(index, true)?;
    if log_p.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        check_host_st(unsafe { sift_rs_col_log_create(index, &mut eb) }, &eb)?;
        log_p = col_log_impl(index, true)?;
    }
    let log = unsafe { &*log_p.cast::<CSiftTombLog>() };
    if log.keys_cover && log.keys.lineage != 0 {
        if tag_att != 0 && ((log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16) == 0 {
            let mut k = log.keys;
            k.flags |= (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
            let mut rsk = SiftF1APgReq::sub(0)
                .i(1, 1)
                .i(2, 6)
                .p(0, index)
                .p(1, log_p)
                .u64v(0, k.lineage)
                .u(0, k.trim)
                .u(1, k.flags);
            unsafe { f1a2_try(1, &mut rsk)? };
            let mut rinv = SiftF1APgReq::sub(0).i(1, 1).i(2, 3).p(0, index);
            unsafe { f1a2_try(1, &mut rinv)? };
        }
        return Ok(log.keys.lineage);
    }
    if !log.keys_cover {
        let mut rrw = SiftF1APgReq::sub(0).i(1, 1).i(2, 2).p(0, index).p(1, log_p);
        unsafe { f1a2_try(1, &mut rrw)? };
        log_p = col_log_impl(index, true)?;
    }
    let mut lineage = 0u64;
    while lineage == 0 {
        let mut rr = SiftF1APgReq::sub(0).i(1, 1).i(2, 1);
        unsafe { f1a2_try(1, &mut rr)? };
        if !rr.b[0] {
            return Err(SiftError::Invariant {
                msg: "sift: could not generate a journal id".into(),
            });
        }
        lineage = rr.u64s[0];
    }
    let eff_trim = if trim != 0 {
        trim
    } else {
        unsafe { xid_op(3)? }
    };
    let flags = (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
    let mut rsk = SiftF1APgReq::sub(0)
        .i(1, 1)
        .i(2, 6)
        .p(0, index)
        .p(1, log_p)
        .u64v(0, lineage)
        .u(0, eff_trim)
        .u(1, flags);
    unsafe { f1a2_try(1, &mut rsk)? };
    let fmt = if unsafe { sift_col_track_ctid(index) } {
        SIFT_COL_FORMAT_SCOPE
    } else {
        SIFT_COL_FORMAT_V43
    };
    let mut eb = SiftErrBuf::zeroed();
    check_host_st(unsafe { tomb_set_format_rs(index, fmt, &mut eb) }, &eb)?;
    let mut rinv = SiftF1APgReq::sub(0).i(1, 1).i(2, 3).p(0, index);
    unsafe { f1a2_try(1, &mut rinv)? };
    Ok(lineage)
}

pub(super) unsafe fn check_key(heap: *mut c_void, index: *mut c_void) -> Result<(), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let inm = unsafe { CStr::from_ptr(im.name) }.to_str().unwrap_or("");
    let ctid = unsafe { sift_col_track_ctid(index) };
    let att0 = unsafe { *im.indkey };
    if !unsafe { sift_col_track_on(index) } || (ctid && att0 == 0) {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("index \"{inm}\" cannot be connected: it does not track a key column"),
                None,
                Some("Connect to an index with track_changes naming the unique key of its table."),
            )
        };
    }
    let hatt = if ctid {
        att0
    } else {
        let mut rcr = SiftF1APgReq::sub(2).p(0, index);
        unsafe { call3(5, &mut rcr)? };
        unsafe { *im.indkey.add((rcr.i32s[2] - 1) as usize) }
    };
    let mut rtd = SiftF1APgReq::sub(i32::from(hatt)).p(0, heap);
    unsafe { call3(4, &mut rtd)? };
    let (typid, coll) = (rtd.u32s[0], rtd.u32s[1]);
    if typid != INT2OID
        && typid != INT4OID
        && typid != INT8OID
        && !(ctid && unsafe { sift_keymap_column_refusal(typid, coll) }.is_null())
    {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("index \"{inm}\" cannot be connected: its key column is not an integer"),
                None,
                Some("The key of the parent index is an int2, int4 or int8 column."),
            )
        };
    }
    Ok(())
}

pub(super) unsafe fn conn_specs_impl(
    child_index: *mut c_void,
) -> Result<*mut SiftConnSpecsC, SiftError> {
    let text = unsafe { opt_connect(child_index)? };
    let tb = if text.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(text).to_bytes() }
    };
    if tb.is_empty() || tb == b"off" || tb == b"auto" || tb == b"auto:" {
        return Ok(ptr::null_mut());
    }
    let mut err_s: *const c_char = ptr::null();
    let s = unsafe { sift_conn_parse(text, &mut err_s) };
    if s.is_null() {
        let ts = core::str::from_utf8(tb).unwrap_or("");
        let es = if err_s.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(err_s) }.to_str().unwrap_or("")
        };
        return unsafe {
            pg_error(
                ERRCODE_INVALID_PARAM,
                &format!("invalid connect option \"{ts}\": {es}"),
                None,
                None,
            )
        }
        .map(|()| ptr::null_mut());
    }
    Ok(s)
}

pub(super) unsafe fn conn_index_column_impl(
    index: *mut c_void,
    heap_att: i16,
) -> Result<i16, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    for i in 0..im.nkeyatts as usize {
        if unsafe { *im.indkey.add(i) } == heap_att {
            return Ok((i + 1) as i16);
        }
    }
    Ok(0)
}

unsafe fn is_consumer_edge_impl(e: &SiftDependEdgeC, parent_heap: u32) -> bool {
    if e.deptype != DEPENDENCY_NORMAL || e.rel_subid != 0 || e.subid != 0 {
        return false;
    }
    let mut rk = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, e.rel);
    if unsafe { f1a2_try(1, &mut rk) }.is_err() || rk.u32s[1] != RELKIND_INDEX {
        return false;
    }
    let mut ram = SiftF1APgReq::sub(0).i(1, 3).i(2, 1).u(0, e.rel);
    if unsafe { f1a2_try(1, &mut ram) }.is_err() {
        return false;
    }
    let cat = unsafe { &*sift_catalog() };
    let am = ram.u32s[1];
    if am != cat.col_am && am != cat.scope_am && am != cat.preagg_am {
        return false;
    }
    let mut rch = SiftF1APgReq::sub(0).i(1, 3).i(2, 0).u(0, e.rel);
    if unsafe { f1a2_try(1, &mut rch) }.is_err() {
        return false;
    }
    let child_heap = rch.u32s[1];
    child_heap != 0 && child_heap != parent_heap
}

pub(super) unsafe fn conn_children_vec(parent_index: u32) -> Result<Vec<u32>, SiftError> {
    let mut rph = SiftF1APgReq::sub(0).i(1, 3).i(2, 0).u(0, parent_index);
    unsafe { f1a2_try(1, &mut rph)? };
    let parent_heap = rph.u32s[1];
    if parent_heap == 0 {
        return Ok(Vec::new());
    }
    let mut scan = SiftDependScanC {
        catalog: ptr::null_mut(),
        scan: ptr::null_mut(),
        dependents: true,
    };
    let mut rb = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 0)
        .p(0, ptr::from_mut(&mut scan).cast())
        .u(0, parent_index)
        .b(0, true);
    unsafe { f1a2_try(1, &mut rb)? };
    let mut out = Vec::new();
    let loop_res = (|| -> Result<(), SiftError> {
        let mut e = SiftDependEdgeC::default();
        loop {
            let mut rn = SiftF1APgReq::sub(0)
                .i(1, 2)
                .i(2, 1)
                .p(0, ptr::from_mut(&mut scan).cast())
                .p(1, ptr::from_mut(&mut e).cast());
            unsafe { f1a2_try(1, &mut rn)? };
            if !rn.b[0] {
                break;
            }
            if unsafe { is_consumer_edge_impl(&e, parent_heap) } {
                out.push(e.rel);
            }
        }
        Ok(())
    })();
    let mut re = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 2)
        .p(0, ptr::from_mut(&mut scan).cast());
    let _ = unsafe { f1a2_try(1, &mut re) };
    loop_res?;
    Ok(out)
}

pub(super) unsafe fn vec_to_oid_list(oids: &[u32]) -> Result<*mut c_void, SiftError> {
    let mut lst: *mut c_void = ptr::null_mut();
    for &o in oids {
        let mut r = SiftF1APgReq::sub(3).i(1, 1).i(2, 12).p(0, lst).u(0, o);
        unsafe { call1(1, &mut r)? };
        lst = r.p[2];
    }
    Ok(lst)
}

/// Public C entrypoint `sift_conn_children`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_children(parent_index: u32) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let v = conn_children_vec(parent_index)?;
                out = vec_to_oid_list(&v)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_build_children`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_build_children(
    heap: *mut c_void,
    index: *mut c_void,
    origin_out: *mut u32,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let im = rel_meta_info(index)?;
                let mut origin = im.oid;
                let mut v = conn_children_vec(origin)?;
                if v.is_empty() {
                    let mut swap = 0u32;
                    let mut eb2 = SiftErrBuf::zeroed();
                    check_host_st(
                        sift_rs_col_swap_origin(heap, index, false, &mut swap, &mut eb2),
                        &eb2,
                    )?;
                    if swap != 0 {
                        origin = swap;
                        v = conn_children_vec(origin)?;
                    }
                }
                if !origin_out.is_null() {
                    *origin_out = origin;
                }
                out = vec_to_oid_list(&v)?;
                Ok(())
            })
        });
    }
    out
}

pub(super) unsafe fn conn_depend_impl(child_oid: u32, parent_oid: u32) -> Result<(), SiftError> {
    let children = unsafe { conn_children_vec(parent_oid)? };
    if children.contains(&child_oid) {
        return Ok(());
    }
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 3)
        .u(0, child_oid)
        .u(1, parent_oid);
    unsafe { f1a2_try(1, &mut r) }
}

pub(super) unsafe fn conn_relation_oid_impl(
    index_table: u32,
    schema: *const c_char,
    name: *const c_char,
    lock: i32,
    missing_ok: bool,
) -> Result<u32, SiftError> {
    let home: *mut c_void = if schema.is_null() {
        let mut rns = SiftF1APgReq::sub(0).i(1, 3).i(2, 3).u(0, index_table);
        unsafe { f1a2_try(1, &mut rns)? };
        let mut rnm = SiftF1APgReq::sub(0)
            .i(1, 3)
            .i(2, 5)
            .u(0, rns.u32s[1])
            .b(0, true);
        unsafe { f1a2_try(1, &mut rnm)? };
        rnm.p[1]
    } else {
        ptr::null_mut()
    };
    let try_anc = if schema.is_null() && index_table != 0 {
        let mut rp = SiftF1APgReq::sub(0).i(1, 3).i(2, 4).u(0, index_table);
        unsafe { f1a2_try(1, &mut rp)? };
        rp.b[0]
    } else {
        false
    };
    let mut rrv = SiftF1APgReq::sub(1)
        .i(1, 0)
        .p(
            0,
            if !schema.is_null() {
                schema.cast_mut().cast()
            } else {
                home
            },
        )
        .p(1, name.cast_mut().cast())
        .i(2, lock)
        .b(0, missing_ok || try_anc);
    let rv_res = unsafe { f1a2_try(1, &mut rrv) };
    let mut relid = match rv_res {
        Ok(()) => rrv.u32s[0],
        Err(e) => {
            if !home.is_null() {
                unsafe { pfree(home) };
            }
            return Err(e);
        }
    };
    if relid == 0 && try_anc {
        let mut ranc = SiftF1APgReq::sub(0)
            .i(1, 3)
            .i(2, 5)
            .u(0, index_table)
            .b(1, true);
        unsafe { f1a2_try(1, &mut ranc)? };
        let ancs = ranc.p[1];
        let nanc = unsafe { list_len(ancs) };
        for i in 0..nanc {
            let anc = unsafe { list_nth_oid(ancs, i) };
            let mut rns = SiftF1APgReq::sub(0).i(1, 3).i(2, 3).u(0, anc);
            unsafe { f1a2_try(1, &mut rns)? };
            let mut rnm = SiftF1APgReq::sub(0)
                .i(1, 3)
                .i(2, 5)
                .u(0, rns.u32s[1])
                .b(0, true);
            unsafe { f1a2_try(1, &mut rnm)? };
            let ns = rnm.p[1];
            let mut rrv2 = SiftF1APgReq::sub(1)
                .i(1, 0)
                .p(0, ns)
                .p(1, name.cast_mut().cast())
                .i(2, lock)
                .b(0, true);
            let res2 = unsafe { f1a2_try(1, &mut rrv2) };
            if !ns.is_null() {
                unsafe { pfree(ns) };
            }
            res2?;
            relid = rrv2.u32s[0];
            if relid != 0 {
                break;
            }
        }
        unsafe { list_free(ancs) };
        if relid == 0 && !missing_ok {
            let mut rrv3 = SiftF1APgReq::sub(1)
                .i(1, 0)
                .p(0, home)
                .p(1, name.cast_mut().cast())
                .i(2, lock)
                .b(0, false);
            let res3 = unsafe { f1a2_try(1, &mut rrv3) };
            if !home.is_null() {
                unsafe { pfree(home) };
            }
            res3?;
            return Ok(rrv3.u32s[0]);
        }
    }
    if !home.is_null() {
        unsafe { pfree(home) };
    }
    Ok(relid)
}

pub(super) unsafe fn conn_text_impl(s: &SiftConnSpecC) -> Result<*mut c_char, SiftError> {
    let qfk = unsafe { CStr::from_ptr(quote_ident(s.fk)?) }
        .to_str()
        .unwrap_or("");
    let qpt = unsafe { CStr::from_ptr(quote_ident(s.parent_table)?) }
        .to_str()
        .unwrap_or("");
    let qpk = unsafe { CStr::from_ptr(quote_ident(s.parent_key)?) }
        .to_str()
        .unwrap_or("");
    let text = if !s.parent_schema.is_null() {
        let qps = unsafe { CStr::from_ptr(quote_ident(s.parent_schema)?) }
            .to_str()
            .unwrap_or("");
        format!("{qfk} -> {qps}.{qpt}({qpk})")
    } else {
        format!("{qfk} -> {qpt}({qpk})")
    };
    let cs = cstr_of(&text);
    unsafe { pstrdup(cs.as_ptr()) }
}

pub(super) unsafe fn has_sift_index(table: *mut c_void) -> Result<bool, SiftError> {
    let mut ril = SiftF1APgReq::sub(7).p(0, table);
    unsafe { call3(2, &mut ril)? };
    let ilist = ril.p[1];
    let n = unsafe { list_len(ilist) };
    let mut found = false;
    for i in 0..n {
        let oid = unsafe { list_nth_oid(ilist, i) };
        let idx = unsafe { index_open(oid, ACCESS_SHARE_LOCK)? };
        let is_col = unsafe { rel_meta_info(idx) }.map(|m| m.is_col_index);
        let _ = unsafe { index_close(idx, ACCESS_SHARE_LOCK) };
        found |= is_col?;
    }
    Ok(found)
}

/// Public C entrypoint `sift_conn_record`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_record(
    index: *mut c_void,
    keytype: u32,
    key: usize,
    flags: u16,
    rec: *mut SiftTombC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = journal_record(index, keytype, key, false, SIFT_TOMB_KEYCHG, flags, rec)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_ended_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_ended_row(
    index: *mut c_void,
    heap: *mut c_void,
    old: *mut c_void,
    hot: bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let im = rel_meta_info(index)?;
                let att0 = i32::from(*im.indkey);
                let mut rk = SiftF1APgReq::sub(0)
                    .i(1, 1)
                    .i(2, 0)
                    .p(0, old)
                    .p(1, heap)
                    .i(3, att0);
                f1a2_try(1, &mut rk)?;
                let (key, isnull) = (rk.u64s[0] as usize, rk.b[0]);
                let _ = journal_lineage(index)?;
                let cr = conn_rel_info(index)?;
                let (mut tag, mut tagnull) = (0usize, true);
                if cr.i32s[3] != 0 {
                    let mut rt = SiftF1APgReq::sub(0)
                        .i(1, 1)
                        .i(2, 0)
                        .p(0, old)
                        .p(1, heap)
                        .i(3, cr.i32s[3]);
                    f1a2_try(1, &mut rt)?;
                    tag = rt.u64s[0] as usize;
                    tagnull = rt.b[0];
                }
                journal_row(
                    index,
                    heap,
                    SIFT_TOMB_KEYCHG,
                    key,
                    isnull,
                    tag,
                    tagnull,
                    if hot { SIFT_TOMB_KEY_WITNESS } else { 0 },
                )
            })
        });
    }
}

/// Public C entrypoint `sift_conn_added_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_added_row(
    index: *mut c_void,
    heap: *mut c_void,
    values: *const usize,
    isnull: *const bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let _ = journal_lineage(index)?;
                let cr = conn_rel_info(index)?;
                let tagatt = cr.i32s[3] as i16;
                let im = rel_meta_info(index)?;
                let (mut tag, mut tagnull) = (0usize, true);
                if tagatt != 0 {
                    for i in 0..im.natts as usize {
                        if *im.indkey.add(i) == tagatt {
                            tag = *values.add(i);
                            tagnull = *isnull.add(i);
                        }
                    }
                }
                journal_row(
                    index,
                    heap,
                    SIFT_TOMB_KEYADD,
                    *values,
                    *isnull,
                    tag,
                    tagnull,
                    0,
                )
            })
        });
    }
}

/// Public C entrypoint `sift_conn_journal_on`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_journal_on(index: *mut c_void) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = sift_col_track_on(index) && journal_lineage(index)? != 0;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_journal_tagatt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_journal_tagatt(index: *mut c_void) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let _ = journal_lineage(index)?;
                out = conn_rel_info(index)?.i32s[3] as i16;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_specs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_specs(child_index: *mut c_void) -> *mut SiftConnSpecsC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = conn_specs_impl(child_index)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_parent_key`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_parent_key(child_index: *mut c_void, parent: u32) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let specs = conn_specs_impl(child_index)?;
                if !specs.is_null() {
                    let im = rel_meta_info(child_index)?;
                    let n = (*specs).n as usize;
                    for i in 0..n {
                        let s = &*(*specs).c[i];
                        if conn_relation_oid_impl(
                            im.indrelid,
                            s.parent_schema,
                            s.parent_table,
                            NO_LOCK,
                            true,
                        )? == parent
                        {
                            let mut r =
                                SiftF1APgReq::sub(10).u(0, parent).p(0, s.parent_key.cast());
                            call3(2, &mut r)?;
                            out = r.i32s[2] as i16;
                            break;
                        }
                    }
                    sift_conn_specs_free(specs);
                }
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_index_column`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_index_column(index: *mut c_void, heap_att: i16) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = conn_index_column_impl(index, heap_att)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_is_consumer_edge`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_is_consumer_edge(
    e: *const SiftDependEdgeC,
    parent_heap: u32,
) -> bool {
    unsafe { is_consumer_edge_impl(&*e, parent_heap) }
}

/// Public C entrypoint `sift_conn_depend`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_depend(child_index: *mut c_void, parent_index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let cm = rel_meta_info(child_index)?;
                let pm = rel_meta_info(parent_index)?;
                conn_depend_impl(cm.oid, pm.oid)
            })
        });
    }
}
