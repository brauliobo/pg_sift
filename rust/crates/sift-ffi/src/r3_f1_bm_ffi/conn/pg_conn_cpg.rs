//! `sift_cpg_conn_op` dispatcher for Format 1 connection driver (`conn_driver.rs`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_journal_tagatt;
use crate::r3_col_ffi::track_swap::sift_rs_col_swap_origin;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::abi::SIFT_SEG_IMMUTABLE;
use crate::r3_f1_bm_ffi::build::pg_choices_par::col_final_name_impl;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::conn::SiftConnSpecC;
use crate::r3_f1_bm_ffi::conn::conn_driver::sift_rs_conn_enable;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_integer_type;
use crate::r3_f1_bm_ffi::conn::pg_conn_ops::{
    SiftDependEdgeC, SiftDependScanC, check_key, conn_children_vec, conn_depend_impl,
    conn_index_column_impl, conn_rel_info, conn_relation_oid_impl, conn_specs_impl, conn_text_impl,
    has_sift_index, journal_lineage, journal_make, opt_connect, quote_ident,
};
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, SiftF1APgReq, f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cstr_of, cur_mcxt, dir_read_snap,
    index_close, index_open, list_len, list_nth_ptr, palloc_cur, pg_error, pg_notice, pstrdup,
    rel_meta_info, table_close, table_open,
};
use crate::r3_f1_bm_ffi::root::am::flush_held_impl;
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on;
use crate::r3_f1_ct_ffi::core_tomb::sift_tomb_is_seg;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::r3_tbl2_ffi::col_am_conn::{
    CSiftConnParent, sift_rs_conn_parents, sift_rs_conn_route_serving, sift_rs_conn_serving_index,
};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;

use crate::abi::consts::{
    DEPENDENCY_NORMAL, RELKIND_RELATION, SHARE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK,
};
use sift_abi::col::SIFT_COLD_FOUND;

pub(crate) unsafe extern "C" fn sift_cpg_conn_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let c = unsafe { &mut *c };
        match op {
            0 => {
                c.p[1] = unsafe { conn_specs_impl(c.p[0])? }.cast();
            }
            1 => {
                let (heap, index) = (c.p[0], c.p[1]);
                let im = unsafe { rel_meta_info(index)? };
                let hm = unsafe { rel_meta_info(heap)? };
                if !im.is_col_index || !hm.is_heap_am {
                    return unsafe {
                        pg_error(
                            ERRCODE_FEATURE_NOT_SUPPORTED,
                            "connect: the index must be a sift_col index on a heap table",
                            None,
                            Some(
                                "Connect a sift_col index of a heap table to a sift_col index of another heap table.",
                            ),
                        )
                    };
                }
                let mut refs = [CSiftConnParent {
                    table: 0,
                    index: 0,
                    spec: ptr::null(),
                }; 8];
                let mut n = 0i32;
                let mut eb2 = SiftErrBuf::zeroed();
                check_host_st(
                    unsafe {
                        sift_rs_conn_parents(
                            heap,
                            index,
                            c.p[2].cast(),
                            refs.as_mut_ptr().cast(),
                            &mut n,
                            &mut eb2,
                        )
                    },
                    &eb2,
                )?;
                let cnt = n.max(1) as usize;
                let tbls = unsafe { palloc_cur(cnt * size_of::<u32>(), false)? }.cast::<u32>();
                let idxs = unsafe { palloc_cur(cnt * size_of::<u32>(), false)? }.cast::<u32>();
                for i in 0..n as usize {
                    unsafe {
                        *tbls.add(i) = refs[i].table;
                        *idxs.add(i) = refs[i].index;
                    }
                }
                c.i[0] = i64::from(n);
                c.p[3] = tbls.cast();
                c.p[4] = idxs.cast();
            }
            2 => {
                let index = c.p[0];
                let pindex = unsafe {
                    index_open(
                        c.u[1] as u32,
                        if c.b[0] {
                            SHARE_UPDATE_EXCLUSIVE_LOCK
                        } else {
                            ACCESS_SHARE_LOCK
                        },
                    )?
                };
                let step_res = if c.b[0] {
                    let parent = unsafe { table_open(c.u[0] as u32, NO_LOCK)? };
                    let mut out_lin = 0u64;
                    let mut eb2 = SiftErrBuf::zeroed();
                    let st = unsafe {
                        sift_rs_conn_enable(parent, pindex, false, 0, &mut out_lin, &mut eb2)
                    };
                    let _ = unsafe { table_close(parent, NO_LOCK) };
                    check_host_st(st, &eb2)
                } else {
                    let im = unsafe { rel_meta_info(index)? };
                    let pm = unsafe { rel_meta_info(pindex)? };
                    unsafe { conn_depend_impl(im.oid, pm.oid) }
                };
                let _ = unsafe { index_close(pindex, NO_LOCK) };
                step_res?;
            }
            3 => {
                let im = unsafe { rel_meta_info(c.p[0])? };
                let child = im.oid;
                let keep = unsafe {
                    crate::guard::opt_slice(c.p[1].cast::<u32>(), c.i[0].max(0) as usize)
                };
                let mut scan = SiftDependScanC {
                    catalog: ptr::null_mut(),
                    scan: ptr::null_mut(),
                    dependents: false,
                };
                let mut rb = SiftF1APgReq::sub(0)
                    .i(1, 2)
                    .i(2, 0)
                    .p(0, ptr::from_mut(&mut scan).cast())
                    .u(0, child)
                    .b(0, false);
                unsafe { f1a2_try(1, &mut rb)? };
                let mut stale = Vec::new();
                let scan_res = (|| -> Result<(), SiftError> {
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
                        if e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && !keep.contains(&e.rel)
                        {
                            let mut rci =
                                SiftF1APgReq::sub(0).i(1, 3).i(2, 4).u(0, e.rel).b(1, true);
                            unsafe { f1a2_try(1, &mut rci)? };
                            if rci.b[0] {
                                let mut rsj =
                                    SiftF1APgReq::sub(0).i(1, 3).i(2, 4).u(0, e.rel).b(2, true);
                                unsafe { f1a2_try(1, &mut rsj)? };
                                if !rsj.b[0] {
                                    stale.push(e.rel);
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                let mut re = SiftF1APgReq::sub(0)
                    .i(1, 2)
                    .i(2, 2)
                    .p(0, ptr::from_mut(&mut scan).cast());
                let _ = unsafe { f1a2_try(1, &mut re) };
                scan_res?;
                for old in stale {
                    let mut ru = SiftF1APgReq::sub(0).i(1, 2).i(2, 4).u(0, child).u(1, old);
                    unsafe { f1a2_try(1, &mut ru)? };
                }
            }
            4 => {
                let im = unsafe { rel_meta_info(c.p[0])? };
                c.p[1] = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)? };
            }
            5 => {
                unsafe { table_close(c.p[0], NO_LOCK)? };
            }
            6 => {
                let index = c.p[0];
                let im = unsafe { rel_meta_info(index)? };
                let mut ran = SiftF1APgReq::sub(10).u(0, im.indrelid).p(0, c.p[1]);
                unsafe { call3(2, &mut ran)? };
                let col = unsafe { conn_index_column_impl(index, ran.i32s[2] as i16)? };
                c.i[0] = i64::from(col);
                if col != 0 {
                    let fk = unsafe { CStr::from_ptr(c.p[1].cast()) }
                        .to_str()
                        .unwrap_or("");
                    let cf = cstr_of(&format!("{fk}#found"));
                    c.p[2] = unsafe { pstrdup(cf.as_ptr())? }.cast();
                }
            }
            7 => {
                let (heap, index) = (c.p[0], c.p[1]);
                let s = unsafe { &*c.p[2].cast::<SiftConnSpecC>() };
                let hm = unsafe { rel_meta_info(heap)? };
                let mut raf = SiftF1APgReq::sub(10).u(0, hm.oid).p(0, s.fk.cast());
                unsafe { call3(2, &mut raf)? };
                let fk_col = unsafe { conn_index_column_impl(index, raf.i32s[2] as i16)? };
                let ok_fk = i64::from(fk_col) == c.i[0];
                let ok_rel = ok_fk
                    && unsafe {
                        conn_relation_oid_impl(
                            hm.oid,
                            s.parent_schema,
                            s.parent_table,
                            NO_LOCK,
                            false,
                        )?
                    } == c.u[0] as u32;
                let ok = if ok_rel {
                    let mut rap = SiftF1APgReq::sub(10)
                        .u(0, c.u[0] as u32)
                        .p(0, s.parent_key.cast());
                    unsafe { call3(2, &mut rap)? };
                    i64::from(rap.i32s[2]) == c.i[1]
                } else {
                    false
                };
                c.b[0] = ok;
                if ok {
                    let mut rd = SiftF1APgReq::sub(4).p(0, index);
                    unsafe { call3(5, &mut rd)? };
                    let cols_ptr = rd.p[1].cast::<SiftColDef>();
                    let ncols = rd.i32s[3] as usize;
                    let fk_s = unsafe { CStr::from_ptr(s.fk) }.to_str().unwrap_or("");
                    let flag_s = format!("{fk_s}#found");
                    c.i[2] = -1;
                    for i in 0..ncols {
                        let d = unsafe { &*cols_ptr.add(i) };
                        if (d.flags & SIFT_COLD_FOUND) != 0
                            && !d.path.is_null()
                            && unsafe { CStr::from_ptr(d.path).to_bytes() } == flag_s.as_bytes()
                        {
                            c.i[2] = i as i64;
                            break;
                        }
                    }
                    let mut parent: *mut c_void = ptr::null_mut();
                    let mut srv = 0u32;
                    let mut eb2 = SiftErrBuf::zeroed();
                    let st = unsafe {
                        sift_rs_conn_route_serving(
                            heap,
                            index,
                            c.p[2].cast(),
                            &mut parent,
                            &mut srv,
                            &mut eb2,
                        )
                    };
                    if !parent.is_null() {
                        let _ = unsafe { table_close(parent, NO_LOCK) };
                    }
                    check_host_st(st, &eb2)?;
                    c.u[1] = u64::from(srv);
                }
            }
            8 => {
                let (heap, index) = (c.p[0], c.p[1]);
                let im = unsafe { rel_meta_info(index)? };
                let hm = unsafe { rel_meta_info(heap)? };
                let opt = unsafe { opt_connect(index)? };
                let ob = if opt.is_null() {
                    b""
                } else {
                    unsafe { CStr::from_ptr(opt).to_bytes() }
                };
                let cr = unsafe { conn_rel_info(ptr::null_mut())? };
                let enable = im.is_col_index
                    && hm.is_heap_am
                    && if ob.is_empty() {
                        cr.b[2]
                    } else {
                        ob == b"auto"
                    };
                c.b[0] = enable;
                if enable {
                    let mut rfks = SiftF1APgReq::sub(0).i(1, 3).i(2, 5).p(0, heap);
                    unsafe { f1a2_try(1, &mut rfks)? };
                    let fks = rfks.p[1];
                    let n = unsafe { list_len(fks) };
                    let arr = if n > 0 {
                        let a =
                            unsafe { palloc_cur(n as usize * size_of::<*mut c_void>(), false)? }
                                .cast::<*mut c_void>();
                        for i in 0..n {
                            unsafe { *a.add(i as usize) = list_nth_ptr(fks, i) };
                        }
                        a.cast()
                    } else {
                        ptr::null_mut()
                    };
                    c.i[0] = i64::from(n);
                    c.p[2] = arr;
                }
            }
            9 => {
                let (heap, index, fk) = (c.p[0], c.p[1], c.p[2]);
                let mut rfk = SiftF1APgReq::sub(1).i(1, 1).p(0, fk);
                unsafe { f1a2_try(1, &mut rfk)? };
                if !rfk.b[0] {
                    return Err(SiftError::Invariant {
                        msg: format!("sift_col: no pg_constraint row for {}", rfk.u32s[0]),
                    });
                }
                c.p[3] = rfk.p[1];
                let valid = rfk.b[1];
                let (confrelid, nkeys, fkatt, key) = (
                    rfk.u32s[1],
                    rfk.i32s[3],
                    rfk.i32s[4] as i16,
                    rfk.i32s[5] as i16,
                );
                let conkey = rfk.p[2].cast::<i16>();
                c.i[0] = i64::from(fkatt);
                let hm = unsafe { rel_meta_info(heap)? };
                let mut why: *const c_char = ptr::null();
                let mut say = false;
                if confrelid == hm.oid {
                    why = c"it references its own table".as_ptr();
                } else {
                    let mut inside = false;
                    for i in 0..nkeys as usize {
                        if unsafe { conn_index_column_impl(index, *conkey.add(i))? } != 0 {
                            inside = true;
                        }
                    }
                    if !inside {
                        why = c"its columns are not in the index".as_ptr();
                    }
                }
                let mut parent: *mut c_void = ptr::null_mut();
                let res_fk = (|| -> Result<(), SiftError> {
                    if why.is_null() {
                        parent = unsafe { table_open(confrelid, ACCESS_SHARE_LOCK)? };
                        let pm = unsafe { rel_meta_info(parent)? };
                        if pm.relkind as u8 as u32 != RELKIND_RELATION || !pm.is_heap_am {
                            why = c"the referenced table is not a plain heap table".as_ptr();
                        } else if !unsafe { has_sift_index(parent)? } {
                            why = c"the referenced table has no sift_col index".as_ptr();
                        }
                        if why.is_null() {
                            say = true;
                            let mut rht = SiftF1APgReq::sub(i32::from(fkatt)).p(0, heap);
                            unsafe { call3(4, &mut rht)? };
                            let mut rpt = SiftF1APgReq::sub(i32::from(key)).p(0, parent);
                            unsafe { call3(4, &mut rpt)? };
                            let mut rfm = SiftF1APgReq::sub(0).i(1, 1).i(2, 4).p(0, index);
                            unsafe { f1a2_try(1, &mut rfm)? };
                            let mut srv = 0u32;
                            let mut eb2 = SiftErrBuf::zeroed();
                            if nkeys != 1 {
                                why = c"it has more than one column".as_ptr();
                            } else if unsafe { conn_index_column_impl(index, fkatt)? } == 0 {
                                why = c"its column is not in the index".as_ptr();
                            } else if !valid {
                                why = c"it is not validated".as_ptr();
                            } else if !sift_conn_integer_type(rht.u32s[0]) {
                                why = c"its column is not an int2, int4 or int8".as_ptr();
                            } else if !sift_conn_integer_type(rpt.u32s[0]) {
                                why =
                                    c"the referenced column is not an int2, int4 or int8".as_ptr();
                            } else {
                                check_host_st(
                                    unsafe {
                                        sift_rs_conn_serving_index(
                                            parent,
                                            key,
                                            rfm.u32s[0] as u16,
                                            &mut srv,
                                            &mut eb2,
                                        )
                                    },
                                    &eb2,
                                )?;
                                if srv == 0 {
                                    why = c"no sift_col index of the referenced table in the format of this index is ready and tracks the referenced column".as_ptr();
                                }
                            }
                        }
                    }
                    c.b[0] = why.is_null();
                    c.b[1] = say;
                    if why.is_null() {
                        let pm = unsafe { rel_meta_info(parent)? };
                        let s = unsafe { palloc_cur(size_of::<SiftConnSpecC>(), true)? }
                            .cast::<SiftConnSpecC>();
                        let mut ran1 = SiftF1APgReq::sub(1)
                            .u(0, hm.oid)
                            .i(2, i32::from(fkatt))
                            .b(0, false);
                        unsafe { call3(2, &mut ran1)? };
                        let mut ran2 = SiftF1APgReq::sub(1)
                            .u(0, pm.oid)
                            .i(2, i32::from(key))
                            .b(0, false);
                        unsafe { call3(2, &mut ran2)? };
                        let pschema = if pm.nsp == hm.nsp {
                            ptr::null_mut()
                        } else {
                            let mut rnm =
                                SiftF1APgReq::sub(0).i(1, 3).i(2, 5).u(0, pm.nsp).b(0, true);
                            unsafe { f1a2_try(1, &mut rnm)? };
                            rnm.p[1].cast()
                        };
                        unsafe {
                            (*s).fk = ran1.p[1].cast();
                            (*s).parent_schema = pschema;
                            (*s).parent_table = pstrdup(pm.name)?;
                            (*s).parent_key = ran2.p[1].cast();
                            c.p[4] = s.cast();
                            c.p[5] = conn_text_impl(&*s)?.cast();
                        }
                    } else {
                        c.p[4] = why.cast_mut().cast();
                    }
                    Ok(())
                })();
                if !parent.is_null() {
                    let _ = unsafe { table_close(parent, NO_LOCK) };
                }
                res_fk?;
            }
            10 => {
                let inm = unsafe { CStr::from_ptr(col_final_name_impl(c.p[0])?) }
                    .to_str()
                    .unwrap_or("");
                let cnm = unsafe { CStr::from_ptr(c.p[1].cast()) }
                    .to_str()
                    .unwrap_or("");
                let why = unsafe { CStr::from_ptr(c.p[2].cast()) }
                    .to_str()
                    .unwrap_or("");
                let msg = format!(
                    "sift_col index \"{inm}\": foreign key \"{cnm}\" is not connected: {why}"
                );
                if c.b[0] {
                    unsafe { pg_notice(&msg, None, None)? };
                } else {
                    let cm = cstr_of(&msg);
                    let mut rl = SiftF1APgReq::sub(1)
                        .i(1, 6)
                        .p(0, cm.as_ptr().cast_mut().cast())
                        .b(0, false);
                    unsafe { call1_infallible(2, &mut rl) };
                }
            }
            11 => {
                let s = unsafe { &*c.p[2].cast::<SiftConnSpecC>() };
                let inm = unsafe { CStr::from_ptr(col_final_name_impl(c.p[0])?) }
                    .to_str()
                    .unwrap_or("");
                let qpt = unsafe { CStr::from_ptr(quote_ident(s.parent_table)?) }
                    .to_str()
                    .unwrap_or("");
                let qpk = unsafe { CStr::from_ptr(quote_ident(s.parent_key)?) }
                    .to_str()
                    .unwrap_or("");
                let cnm = unsafe { CStr::from_ptr(c.p[1].cast()) }
                    .to_str()
                    .unwrap_or("");
                unsafe {
                    pg_notice(
                        &format!(
                            "sift_col index \"{inm}\" connected to {qpt}({qpk}) through foreign key \"{cnm}\""
                        ),
                        None,
                        Some("connect = 'off' on the index turns it off."),
                    )?;
                }
            }
            12 => {
                let dup = unsafe { pstrdup(c.p[1].cast())? };
                let mut r = SiftF1APgReq::sub(16)
                    .p(0, c.p[0])
                    .p(2, c"connect".as_ptr().cast_mut().cast())
                    .p(3, dup.cast());
                unsafe { call3(2, &mut r)? };
            }
            13 => {
                let (heap, index) = (c.p[0], c.p[1]);
                unsafe { check_key(heap, index)? };
                let im = unsafe { rel_meta_info(index)? };
                let ch = unsafe { conn_children_vec(im.oid)? };
                let _ = unsafe { journal_lineage(index)? };
                let cr = unsafe { conn_rel_info(index)? };
                c.b[0] = !ch.is_empty();
                c.b[1] = (c.i[0] as i16) == 0 || cr.i32s[3] != 0;
            }
            14 => {
                let (heap, index) = (c.p[0], c.p[1]);
                let hm = unsafe { rel_meta_info(heap)? };
                let im = unsafe { rel_meta_info(index)? };
                let mut eb2 = SiftErrBuf::zeroed();
                check_host_st(
                    unsafe { sift_rs_col_drain_writers(hm.oid, SHARE_LOCK, &mut eb2) },
                    &eb2,
                )?;
                let mut rlk = SiftF1APgReq::sub(1).i(1, 2).i(2, 0).u(0, hm.oid);
                unsafe { f1a2_try(1, &mut rlk)? };
                let trim = if c.b[0] {
                    let mut rsn = SiftF1APgReq::sub(1).i(1, 5).b(0, true).b(1, false);
                    unsafe { call1(2, &mut rsn)? };
                    let mut rsi = SiftF1APgReq::sub(1).i(1, 2).i(2, 5).p(0, rsn.p[1]);
                    let res_i = unsafe { f1a2_try(1, &mut rsi) };
                    let mut run = SiftF1APgReq::sub(1).i(1, 5).p(0, rsn.p[1]).b(0, false);
                    unsafe { call1_infallible(2, &mut run) };
                    res_i?;
                    rsi.u32s[0]
                } else {
                    0
                };
                let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
                unsafe { sift_errctx_push(&mut ctx, im.oid) };
                let mk_res = unsafe { journal_make(index, trim, c.i[0] as i16) };
                unsafe { sift_errctx_pop(&mut ctx) };
                c.u[0] = mk_res?;
            }
            15 => {
                let index = c.p[0];
                let im = unsafe { rel_meta_info(index)? };
                let mut ctx: CErrCtx = unsafe { core::mem::zeroed() };
                unsafe { sift_errctx_push(&mut ctx, im.oid) };
                let r =
                    (|| -> Result<(*mut c_void, *const SiftSegEntry, c_int, u64), SiftError> {
                        flush_held_impl()?;
                        let mut rsnap = SiftF1APgReq::sub(0).p(0, index);
                        unsafe { call3(6, &mut rsnap)? };
                        Ok((rsnap.p[1], rsnap.p[2].cast(), rsnap.i32s[2], rsnap.u64s[1]))
                    })();
                unsafe { sift_errctx_pop(&mut ctx) };
                let (snap, segs, nsegs, inserted) = r?;
                c.p[1] = snap;
                c.p[2] = segs.cast_mut().cast();
                c.i[0] = i64::from(nsegs);
                c.u[0] = inserted;
            }
            16 => {
                if !c.p[0].is_null() {
                    unsafe { crate::r3_aex_ffi::sift_dir_free(c.p[0]) };
                }
            }
            17 => {
                let mut r = SiftF1APgReq::sub(0).p(0, c.p[0]).b(5, true);
                unsafe { call3(11, &mut r)? };
            }
            18 => {
                let (snap, segs, nsegs, _, _, _, _, _, _) =
                    unsafe { dir_read_snap(c.p[0], 0, false, false)? };
                let _ = snap;
                c.p[1] = segs.cast_mut().cast();
                c.i[0] = i64::from(nsegs);
                c.p[2] = unsafe { cur_mcxt() }.cast();
            }
            19 => {
                let mut r = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .i(2, 1)
                    .p(0, c.p[0])
                    .i(3, c.i[0] as i32)
                    .i64v(0, c.i[1])
                    .i64v(1, c.i[2]);
                unsafe { f1a2_try(1, &mut r)? };
            }
            20 => {
                let mut r = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .i(2, 2)
                    .p(0, c.p[0])
                    .u(0, c.u[0] as u32);
                unsafe { f1a2_try(1, &mut r)? };
            }
            21 => {
                let index = c.p[0];
                let e = unsafe { &*c.p[1].cast::<SiftSegEntry>() };
                let xmin = c.u[0] as u32;
                c.u[1] = 0;
                if unsafe { sift_tomb_is_seg(c.p[1].cast()) } {
                    return Ok(());
                }
                if e.kind == SIFT_SEG_IMMUTABLE {
                    let mut rx = SiftF1APgReq::sub(1).i(1, 2).i(2, 4).p(0, c.p[1]);
                    unsafe { f1a2_try(1, &mut rx)? };
                    let follows = rx.b[0] && ((rx.u32s[1].wrapping_sub(xmin)) as i32) > 0;
                    c.u[1] = if !rx.b[0] || follows { e.ndocs } else { 0 };
                } else {
                    let mut rwb = SiftF1APgReq::sub(10).p(1, c.p[1]);
                    unsafe { call3_infallible(0, &mut rwb) };
                    if rwb.b[0] {
                        let mut rcr = SiftF1APgReq::sub(2).p(0, index);
                        unsafe { call3(5, &mut rcr)? };
                        let mut ins = 0u64;
                        let mut eb2 = SiftErrBuf::zeroed();
                        check_host_st(
                            unsafe {
                                sift_rs_cwbuf_inserted_since(
                                    index,
                                    c.p[1].cast(),
                                    rcr.p[3].cast(),
                                    xmin,
                                    &mut ins,
                                    &mut eb2,
                                )
                            },
                            &eb2,
                        )?;
                        c.u[1] = ins;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    })();
    status_from_res(res, eb)
}

/// Public C entrypoint `sift_conn_connect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_connect(
    child_index: *mut c_void,
    parent_heap: *mut c_void,
    parent_index: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut out_lin = 0u64;
                let mut eb2 = SiftErrBuf::zeroed();
                check_host_st(
                    sift_rs_conn_enable(
                        parent_heap,
                        parent_index,
                        false,
                        0,
                        &mut out_lin,
                        &mut eb2,
                    ),
                    &mut eb2,
                )?;
                let cm = rel_meta_info(child_index)?;
                let pm = rel_meta_info(parent_index)?;
                conn_depend_impl(cm.oid, pm.oid)
            })
        });
    }
}

pub(crate) unsafe fn conn_build_impl(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(), SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    let mut children = unsafe { conn_children_vec(im.oid)? };
    if children.is_empty() {
        let mut swap = 0u32;
        let mut eb2 = SiftErrBuf::zeroed();
        check_host_st(
            unsafe { sift_rs_col_swap_origin(heap, index, false, &mut swap, &mut eb2) },
            &eb2,
        )?;
        if swap != 0 {
            children = unsafe { conn_children_vec(swap)? };
        }
    }
    if !children.is_empty() && unsafe { sift_col_track_on(index) } {
        unsafe { check_key(heap, index)? };
        let mut tag_att = 0i16;
        let mut eb2 = SiftErrBuf::zeroed();
        for ch in children {
            if tag_att == 0 {
                check_host_st(
                    unsafe {
                        sift_rs_scope_journal_tagatt(ch, heap, index, &mut tag_att, &mut eb2)
                    },
                    &eb2,
                )?;
            }
        }
        let _ = unsafe { journal_make(index, 0, tag_att)? };
    }
    Ok(())
}

/// Public C entrypoint `sift_conn_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_build(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { conn_build_impl(heap, index) })
        });
    }
}

/// Public C entrypoint `sift_conn_relation_oid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_relation_oid(
    index_table: u32,
    schema: *const c_char,
    name: *const c_char,
    lock: i32,
    missing_ok: bool,
) -> u32 {
    let mut out = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = conn_relation_oid_impl(index_table, schema, name, lock, missing_ok)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_conn_text`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_text(s: *const SiftConnSpecC) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = conn_text_impl(&*s)?;
                Ok(())
            })
        });
    }
    out
}
