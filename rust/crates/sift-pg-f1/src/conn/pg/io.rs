use crate::abi::pg_req::{ParallelBuild, ParallelWorker, RootDescriptor, RootFormat, RootOptions};
use crate::leaf::pg;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_V43};
use crate::abi::engine::CErrCtx;
use crate::abi::pg_req::{ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM};

use crate::col::track::swap::sift_rs_col_swap_origin;
use crate::common::check_host_st;
use crate::conn::decl::{sift_conn_parse, sift_conn_specs_free};
use crate::conn::{SIFT_TOMB_TAG_SHIFT, SiftConnSpecC, SiftConnSpecsC, conn_key_tag};
use crate::host::sift_catalog;
use crate::host::sift_col_int_datum;
use crate::host::sift_keymap_type;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::host::{sift_keymap_column_refusal, sift_member_hash};
use crate::root::am::sift_col_stmt_cid;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cstr_of, dir_read_snap, index_close, index_open, list_free,
    list_len, list_nth_oid, pfree, pg_error, pstrdup, rel_meta_info, xid_op,
};
use crate::root::rowkey::sift_col_track_on;
use crate::root::supersede::tomb_hold_impl;
use crate::root::tomblog::{col_log_impl, sift_rs_col_log_create};
use crate::tomb::abi::{CSiftTombKeys, CSiftTombLog};
use crate::tomb::page_access::{tomb_peek_keys_rs, tomb_set_format_rs};
use crate::track::{SiftTombC, sift_col_track_ctid};

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};

use crate::abi::consts::{DEPENDENCY_NORMAL, RELKIND_INDEX};
use crate::conn::SIFT_TOMB_KEY_WITNESS;

use crate::conn::{SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG};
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
#[derive(Copy, Clone)]
pub(crate) struct SiftDependScanC {
    pub catalog: *mut c_void,
    pub scan: *mut c_void,
    pub dependents: bool,
}

#[inline]
pub(crate) unsafe fn quote_ident(s: *const c_char) -> Result<*const c_char, SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: s.cast_mut());
    unsafe { r.try_call()? };
    Ok(r.p1.cast())
}

#[inline]
pub(crate) unsafe fn opt_connect(rel: *mut HostRel) -> Result<*const c_char, SiftError> {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 6, p0: rel);
    unsafe { r.try_call()? };
    Ok(r.p1.cast())
}

pub(crate) unsafe fn conn_rel_info(index: *mut HostRel) -> Result<ParallelBuild, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe { pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 0, p0: index).try_run()? };
    Ok(r)
}

pub(crate) unsafe fn journal_lineage(index: *mut HostRel) -> Result<u64, SiftError> {
    let r = unsafe { conn_rel_info(index)? };
    if r.b1 {
        return Ok(r.u64s_1);
    }
    let im = unsafe { rel_meta_info(index)? };
    let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
    unsafe { sift_errctx_push(&mut ctx, im.oid) };
    let read_res = (|| -> Result<CSiftTombKeys, SiftError> {
        let (mut k, _, cov) = unsafe { peek_keys(index)? };
        if !cov {
            k = CSiftTombKeys::default();
        }
        Ok(k)
    })();
    unsafe { sift_errctx_pop(&mut ctx) };
    let k = read_res?;
    let tagatt = (k.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i32;
    // SAFETY: caller upholds PG leaf call invariants.
    let _rset = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 0, p0: index, u64s_0: k.lineage, i32s_2: tagatt, b0: true).try_run()?
    };
    Ok(k.lineage)
}

fn journal_word(typid: u32, d: usize, member: bool) -> Option<i64> {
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
    index: *mut HostRel,
    keytype: u32,
    key: usize,
    member: bool,
    kind: u16,
    flags: u16,
    rec: &mut SiftTombC,
) -> Result<bool, SiftError> {
    if !unsafe { sift_col_track_on(index) } || unsafe { journal_lineage(index)? } == 0 {
        return Ok(false);
    }
    let Some(k) = journal_word(keytype, key, member) else {
        return Ok(false);
    };
    let xid = xid_op(1)?;
    let cid = unsafe { sift_col_stmt_cid() };
    // SAFETY: `rec` is writable.
    {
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
    index: *mut HostRel,
    heap: *mut HostRel,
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
    let tagatt = r.i32s_3;
    if tagatt != 0 && !tagnull {
        let mut rtd = pg_leaf!(RootDescriptor; i32s_0: tagatt, p0: heap);
        unsafe { rtd.try_call()? };
        if let Some(tagval) = journal_word(rtd.u32s_0, tagkey, true) {
            flags |= conn_key_tag(tagval) << SIFT_TOMB_TAG_SHIFT;
        }
    }
    if !isnull {
        // SAFETY: caller upholds PG leaf call invariants.
        let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: att, p0: heap).try_run()? };
        let mut rec = SiftTombC {
            key: 0,
            xid: 0,
            cid: 0,
            succ: 0,
            kind: 0,
            flags: 0,
            seq: 0,
        };
        if unsafe { journal_record(index, rtd.u32s_0, key, true, kind, flags, &mut rec)? } {
            tomb_hold_impl(index, &rec)?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn journal_make(
    index: *mut HostRel,
    trim: u32,
    tag_att: i16,
) -> Result<u64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut log_p = col_log_impl(index, true)?;
        if log_p.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            check_host_st(sift_rs_col_log_create(index, &mut eb), &eb)?;
            log_p = col_log_impl(index, true)?;
        }
        let log = &*log_p.cast::<CSiftTombLog>();
        if log.keys_cover && log.keys.lineage != 0 {
            if tag_att != 0 && ((log.keys.flags >> SIFT_TOMB_KEYS_TAGATT_SHIFT) as i16) == 0 {
                let mut k = log.keys;
                k.flags |= (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
                let _rsk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: index, p1: log_p, u64s_0: k.lineage, u32s_0: k.trim, u32s_1: k.flags).try_run()?;
                let _rinv = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 3, p0: index)
                    .try_run()?;
            }
            return Ok(log.keys.lineage);
        }
        if !log.keys_cover {
            let mut rrw =
                pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 2, p0: index, p1: log_p);
            rrw.try_call()?;
            log_p = col_log_impl(index, true)?;
        }
        let mut lineage = 0u64;
        while lineage == 0 {
            let rr = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 1).try_run()?;
            if !rr.b0 {
                return Err(SiftError::Invariant {
                    msg: "sift: could not generate a journal id".into(),
                });
            }
            lineage = rr.u64s_0;
        }
        let eff_trim = if trim != 0 { trim } else { xid_op(3)? };
        let flags = (tag_att as u16 as u32) << SIFT_TOMB_KEYS_TAGATT_SHIFT;
        let _rsk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: index, p1: log_p, u64s_0: lineage, u32s_0: eff_trim, u32s_1: flags).try_run()?;
        let fmt = if sift_col_track_ctid(index) {
            SIFT_COL_FORMAT_SCOPE
        } else {
            SIFT_COL_FORMAT_V43
        };
        let mut eb = SiftErrBuf::zeroed();
        check_host_st(tomb_set_format_rs(index, fmt, &mut eb), &eb)?;
        let _rinv =
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 3, p0: index).try_run()?;
        Ok(lineage)
    }
}

pub(crate) unsafe fn check_key(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let im = rel_meta_info(index)?;
        let inm = CStr::from_ptr(im.name).to_str().unwrap_or("");
        let ctid = sift_col_track_ctid(index);
        let att0 = *im.indkey;
        if !sift_col_track_on(index) || (ctid && att0 == 0) {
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
            let rcr = pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()?;
            *im.indkey.add((rcr.i32s_2 - 1) as usize)
        };
        let rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(hatt), p0: heap).try_run()?;
        let (typid, coll) = (rtd.u32s_0, rtd.u32s_1);
        if typid != INT2OID
            && typid != INT4OID
            && typid != INT8OID
            && !(ctid && sift_keymap_column_refusal(typid, coll).is_null())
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

pub(crate) unsafe fn conn_specs_impl(
    child_index: *mut c_void,
) -> Result<*mut SiftConnSpecsC, SiftError> {
    let text = unsafe { opt_connect(child_index.cast())? };
    let tb = if text.is_null() {
        b""
    } else {
        unsafe { CStr::from_ptr(text).to_bytes() }
    };
    if tb.is_empty() || tb == b"off" || tb == b"auto" || tb == b"auto:" {
        return Ok(ptr::null_mut());
    }
    let mut err_s = ptr::null();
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

pub(crate) unsafe fn conn_index_column_impl(
    index: *mut HostRel,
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

fn is_consumer_edge_impl(e: &SiftDependEdgeC, parent_heap: u32) -> bool {
    if e.deptype != DEPENDENCY_NORMAL || e.rel_subid != 0 || e.subid != 0 {
        return false;
    }
    let mut rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 2, u32s_0: e.rel);
    if unsafe { rk.try_call() }.is_err() || rk.u32s_1 != RELKIND_INDEX {
        return false;
    }
    let mut ram = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 1, u32s_0: e.rel);
    if unsafe { ram.try_call() }.is_err() {
        return false;
    }
    let cat = unsafe { &*sift_catalog() };
    let am = ram.u32s_1;
    if am != cat.col_am && am != cat.scope_am && am != cat.preagg_am {
        return false;
    }
    let mut rch = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 0, u32s_0: e.rel);
    if unsafe { rch.try_call() }.is_err() {
        return false;
    }
    let child_heap = rch.u32s_1;
    child_heap != 0 && child_heap != parent_heap
}

pub(crate) fn conn_children_vec(parent_index: u32) -> Result<Vec<u32>, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let rph = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 0, u32s_0: parent_index).try_run()?
    };
    let parent_heap = rph.u32s_1;
    if parent_heap == 0 {
        return Ok(Vec::new());
    }
    let mut scan = SiftDependScanC {
        catalog: ptr::null_mut(),
        scan: ptr::null_mut(),
        dependents: true,
    };
    // SAFETY: caller upholds PG leaf call invariants.
    let _rb = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: ptr::from_mut(&mut scan), u32s_0: parent_index, b0: true).try_run()?
    };
    let mut out = Vec::new();
    let loop_res = (|| -> Result<(), SiftError> {
        while let Some(e) = unsafe { scan.next_edge()? } {
            if is_consumer_edge_impl(&e, parent_heap) {
                out.push(e.rel);
            }
        }
        Ok(())
    })();
    let mut re =
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: ptr::from_mut(&mut scan));
    let _ = unsafe { re.try_call() };
    loop_res?;
    Ok(out)
}

pub(crate) fn vec_to_oid_list(oids: &[u32]) -> Result<*mut c_void, SiftError> {
    let mut lst: *mut c_void = ptr::null_mut();
    for &o in oids {
        let r = unsafe { pg::lappend_oid(lst, o) }?;
        lst = r;
    }
    Ok(lst)
}

/// Public C entrypoint `sift_conn_children`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_children(parent_index: u32) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            let v = conn_children_vec(parent_index)?;
            out = vec_to_oid_list(&v)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_build_children`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_build_children(
    heap: *mut HostRel,
    index: *mut HostRel,
    origin_out: *mut u32,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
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
            sift_pg_base::guard::write_opt(origin_out, origin);
            out = vec_to_oid_list(&v)?;
            Ok(())
        });
    }
    out
}

pub(crate) fn conn_depend_impl(child_oid: u32, parent_oid: u32) -> Result<(), SiftError> {
    let children = conn_children_vec(parent_oid)?;
    if children.contains(&child_oid) {
        return Ok(());
    }
    let mut r = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 3, u32s_0: child_oid, u32s_1: parent_oid);
    unsafe { r.try_call() }
}

pub(crate) unsafe fn conn_relation_oid_impl(
    index_table: u32,
    schema: *const c_char,
    name: *const c_char,
    lock: i32,
    missing_ok: bool,
) -> Result<u32, SiftError> {
    let home: *mut c_void = if schema.is_null() {
        // SAFETY: caller upholds PG leaf call invariants.
        let rns = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 3, u32s_0: index_table)
                .try_run()?
        };
        let mut rnm =
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, u32s_0: rns.u32s_1, b0: true);
        unsafe { rnm.try_call()? };
        rnm.p1
    } else {
        ptr::null_mut()
    };
    let try_anc = if schema.is_null() && index_table != 0 {
        // SAFETY: caller upholds PG leaf call invariants.
        let rp = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 4, u32s_0: index_table)
                .try_run()?
        };
        rp.b0
    } else {
        false
    };
    let mut rrv = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 0, p0: if !schema.is_null() { schema.cast_mut().cast() } else { home }, p1: name.cast_mut(), i32s_2: lock, b0: missing_ok || try_anc);
    let rv_res = unsafe { rrv.try_call() };
    let mut relid = match rv_res {
        Ok(()) => rrv.u32s_0,
        Err(e) => {
            if !home.is_null() {
                unsafe { pfree(home) };
            }
            return Err(e);
        }
    };
    if relid == 0 && try_anc {
        let mut ranc =
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, u32s_0: index_table, b1: true);
        unsafe { ranc.try_call()? };
        let ancs = ranc.p1;
        let nanc = unsafe { list_len(ancs.cast()) };
        for i in 0..nanc {
            let anc = unsafe { list_nth_oid(ancs.cast(), i) };
            // SAFETY: caller upholds PG leaf call invariants.
            let rns = unsafe {
                pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 3, u32s_0: anc).try_run()?
            };
            let ns = namespace_name(rns.u32s_1)?;
            let mut rrv2 = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 0, p0: ns, p1: name.cast_mut(), i32s_2: lock, b0: true);
            let res2 = unsafe { rrv2.try_call() };
            if !ns.is_null() {
                unsafe { pfree(ns) };
            }
            res2?;
            relid = rrv2.u32s_0;
            if relid != 0 {
                break;
            }
        }
        unsafe { list_free(ancs.cast()) };
        if relid == 0 && !missing_ok {
            let mut rrv3 = pg_leaf!(ParallelBuild; i32s_0: 1, i32s_1: 0, p0: home, p1: name.cast_mut(), i32s_2: lock, b0: false);
            let res3 = unsafe { rrv3.try_call() };
            if !home.is_null() {
                unsafe { pfree(home) };
            }
            res3?;
            return Ok(rrv3.u32s_0);
        }
    }
    if !home.is_null() {
        unsafe { pfree(home) };
    }
    Ok(relid)
}

pub(crate) fn conn_text_impl(s: &SiftConnSpecC) -> Result<*mut c_char, SiftError> {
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

pub(crate) unsafe fn has_sift_index(table: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let ril = unsafe { pg_leaf!(RootFormat; i32s_0: 7, p0: table).try_run()? };
    let ilist = ril.p1;
    let n = unsafe { list_len(ilist.cast()) };
    let mut found = false;
    for i in 0..n {
        let oid = unsafe { list_nth_oid(ilist.cast(), i) };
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
    index: *mut HostRel,
    keytype: u32,
    key: usize,
    flags: u16,
    rec: *mut SiftTombC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = journal_record(
                index,
                keytype,
                key,
                false,
                SIFT_TOMB_KEYCHG as u16,
                flags,
                &mut *(rec),
            )?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_ended_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_ended_row(
    index: *mut HostRel,
    heap: *mut HostRel,
    old: *mut c_void,
    hot: bool,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let im = rel_meta_info(index)?;
            let att0 = i32::from(*im.indkey);
            let rk = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 0, p0: old, p1: heap, i32s_3: att0).try_run()?;
            let (key, isnull) = (rk.u64s_0 as usize, rk.b0);
            let _ = journal_lineage(index)?;
            let cr = conn_rel_info(index)?;
            let (mut tag, mut tagnull) = (0usize, true);
            if cr.i32s_3 != 0 {
                let rt = pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 1, i32s_2: 0, p0: old, p1: heap, i32s_3: cr.i32s_3).try_run()?;
                tag = rt.u64s_0 as usize;
                tagnull = rt.b0;
            }
            journal_row(
                index,
                heap,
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

/// Public C entrypoint `sift_conn_added_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_added_row(
    index: *mut HostRel,
    heap: *mut HostRel,
    values: *const usize,
    isnull: *const bool,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let _ = journal_lineage(index)?;
            let cr = conn_rel_info(index)?;
            let tagatt = cr.i32s_3 as i16;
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
                SIFT_TOMB_KEYADD as u16,
                *values,
                *isnull,
                tag,
                tagnull,
                0,
            )
        });
    }
}

/// Public C entrypoint `sift_conn_journal_on`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_journal_on(index: *mut HostRel) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = sift_col_track_on(index) && journal_lineage(index)? != 0;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_journal_tagatt`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_journal_tagatt(index: *mut HostRel) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let _ = journal_lineage(index)?;
            out = conn_rel_info(index)?.i32s_3 as i16;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_specs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_specs(child_index: *mut c_void) -> *mut SiftConnSpecsC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = conn_specs_impl(child_index)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_parent_key`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_parent_key(child_index: *mut c_void, parent: u32) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let specs = conn_specs_impl(child_index)?;
            if !specs.is_null() {
                let im = rel_meta_info(child_index.cast())?;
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
                            pg_leaf!(RootFormat; i32s_0: 10, u32s_0: parent, p0: s.parent_key);
                        r.try_call()?;
                        out = r.i32s_2 as i16;
                        break;
                    }
                }
                sift_conn_specs_free(specs);
            }
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_conn_index_column`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_index_column(index: *mut HostRel, heap_att: i16) -> i16 {
    let mut out = 0i16;
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = conn_index_column_impl(index, heap_att)?;
            Ok(())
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
        pg_result(ptr::null_mut(), || {
            let cm = rel_meta_info(child_index.cast())?;
            let pm = rel_meta_info(parent_index.cast())?;
            conn_depend_impl(cm.oid, pm.oid)
        });
    }
}

pub(crate) unsafe fn peek_keys(
    index: *mut HostRel,
) -> Result<(CSiftTombKeys, u64, bool), SiftError> {
    let (snap, _, _, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 0, false, false)? };
    let mut k = CSiftTombKeys::default();
    let mut n = 0u64;
    let mut cov = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { tomb_peek_keys_rs(index, snap.cast(), &mut k, &mut n, &mut cov, &mut eb) };
    if !snap.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(snap) };
    }
    check_host_st(st, &eb)?;
    Ok((k, n, cov))
}

impl SiftDependScanC {
    pub(crate) unsafe fn next_edge(&mut self) -> Result<Option<SiftDependEdgeC>, SiftError> {
        let mut e = SiftDependEdgeC::default();
        // SAFETY: caller upholds PG leaf call invariants.
        let rn = unsafe {
            pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 2, i32s_2: 1, p0: ptr::from_mut(self), p1: ptr::from_mut(&mut e)).try_run()?
        };
        Ok(rn.b0.then_some(e))
    }
}

pub(crate) fn namespace_name(oid: u32) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let rnm = unsafe {
        pg_leaf!(ParallelBuild; i32s_0: 0, i32s_1: 3, i32s_2: 5, u32s_0: oid, b0: true).try_run()?
    };
    Ok(rnm.p1)
}
