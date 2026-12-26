//! `SIFT_HOST_TRY`-guarded Format 1 index choices derivation ops, same-layout
//! advisory, `sift_col_index_choices`, `sift_help`, and build peak memory tracking
//! (`src/host_pg/f1_leaf_a2.c` op 0 + `f1_leaf_a3.c`).

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip2_f1::pagg_opt::sift_cpagg_auto_list;
use crate::flip4_table_f2::col_am_opts::sift_col_paths_auto;
use crate::flip7_core_root::col_types::sift_col_is_array_type;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::scope_decl::sift_rs_scope_coded;
use crate::r3_col_ffi::scope_journal::sift_rs_scope_two_paths;
use crate::r3_col_ffi::track_swap::sift_col_ric_origin;
use crate::r3_f1_bm_ffi::build::choices::{
    sift_rs_col_choices_say, sift_rs_col_index_choices, sift_rs_help,
};
use crate::r3_f1_bm_ffi::build::choices_orch::SiftMsgRowC;
use crate::r3_f1_bm_ffi::build::pg_build_spill::colb_scope_say_rollup;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::keycols::point_auto::sift_rs_col_group_reason;
use crate::r3_f1_bm_ffi::keycols::sift_rs_col_scope_key;
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, call3, call3_infallible, cstr_of, cur_mcxt, index_close, list_len,
    list_nth_oid, opt_str, palloc_cur, pg_notice, pstrdup, rel_meta_info, table_close, table_open,
};
use crate::r3_f1_bm_ffi::root::cluster::col_key_cut_note_impl;
use crate::r3_f1_bm_ffi::root::rel_cache::leaf_cache_entry;
use crate::r3_f1_bm_ffi::root::rel_cache_ffi::col_gorder_chunks_impl;
use crate::r3_f1_bm_ffi::root::rowkey::{row_key_on_impl, row_key_why_impl, sift_col_track_on};
use crate::r3_f1_bm_ffi::track::sift_col_track_ctid;
use crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_incomplete;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_spool_used_rows: core::sync::atomic::AtomicI32;
    static sift_test_col_spool_est_bytes: core::sync::atomic::AtomicI32;
    static sift_test_col_spool_ranges: core::sync::atomic::AtomicI32;
}
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

unsafe fn ch_str_op(
    which: i32,
    p0: *mut c_void,
    p2: *mut c_void,
    u0: u32,
) -> Result<*const c_char, SiftError> {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, which)
        .p(0, p0)
        .p(2, p2)
        .u(0, u0);
    // SAFETY: invokes `f1_leaf_a2.c` op 0, k=1, m=0 string helper.
    unsafe { f1a2_try(0, &mut r)? };
    Ok(r.p[1].cast())
}

pub(crate) unsafe fn col_final_name_impl(index: *mut c_void) -> Result<*const c_char, SiftError> {
    let orig = unsafe { sift_col_ric_origin(index) };
    if orig != 0 {
        unsafe { ch_str_op(0, ptr::null_mut(), ptr::null_mut(), orig) }
    } else {
        Ok(unsafe { rel_meta_info(index)? }.name)
    }
}

pub(crate) unsafe fn col_index_ref_impl(index: *mut c_void) -> Result<*const c_char, SiftError> {
    let nm = unsafe { col_final_name_impl(index)? };
    unsafe { ch_str_op(1, nm.cast_mut().cast(), ptr::null_mut(), 0) }
}

/// Public C entrypoint `sift_col_final_name`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_final_name(index: *mut c_void) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_final_name_impl(index)?;
                Ok(())
            })
        });
    }
    out
}

/// Public C entrypoint `sift_col_index_ref`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_ref(index: *mut c_void) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_index_ref_impl(index)?;
                Ok(())
            })
        });
    }
    out
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_leaf_name(
    idx: *mut c_void,
    def: *const SiftColDef,
) -> *const c_char {
    let mut r = SiftF1APgReq::sub(6).p(0, idx).p(2, def.cast_mut().cast());
    // SAFETY: calls `sift_col_leaf_name` via `f1_leaf_a3.c` op 2, k=6.
    unsafe { call3_infallible(2, &mut r) };
    r.p[1].cast()
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_chunks(
    idx: *mut c_void,
    col: c_int,
    flags: u32,
    any: bool,
) -> u64 {
    // SAFETY: calls `col_gorder_chunks_impl` directly in Rust.
    unsafe { col_gorder_chunks_impl(idx, col, flags, any) }
        .map(|v| v as u64)
        .unwrap_or(0)
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_grp_reason(
    heap: *mut c_void,
    idx: *mut c_void,
    col: *const c_char,
) -> *const c_char {
    let mut out: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls `sift_rs_col_group_reason` directly in Rust.
    let _ = unsafe { sift_rs_col_group_reason(heap, idx, col, &mut out, &mut eb) };
    out
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_help_row(
    rsi: *mut c_void,
    cells: *const *const c_char,
    n: c_int,
) {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 3)
        .p(0, rsi)
        .p(1, cells.cast_mut().cast())
        .i(2, n);
    // SAFETY: calls `tuplestore_putvalues` via `f1_leaf_a2.c` op 0, k=1, m=3.
    let _ = unsafe { f1a2_try(0, &mut r) };
}

unsafe fn same_opt(a: *const c_char, b: *const c_char) -> bool {
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe { CStr::from_ptr(a).to_bytes() == CStr::from_ptr(b).to_bytes() }
}

unsafe fn is_rebuilding(index: *mut c_void) -> Result<bool, SiftError> {
    let mut r1 = SiftF1APgReq::sub(1).i(1, 5).i(2, 0).p(0, index).b(1, false);
    unsafe { call1(3, &mut r1)? };
    if r1.b[0] {
        return Ok(true);
    }
    let mut r2 = SiftF1APgReq::sub(1).i(1, 4);
    unsafe { f1a2_try(0, &mut r2)? };
    Ok(r2.b[0])
}

unsafe fn say_same_layout(heap: *mut c_void, index: *mut c_void) -> Result<(), SiftError> {
    if unsafe { is_rebuilding(index)? } {
        return Ok(());
    }
    let nm_c = unsafe { col_final_name_impl(index)? };
    let nm = unsafe { CStr::from_ptr(nm_c) }.to_str().unwrap_or("");
    let im = unsafe { rel_meta_info(index)? };
    let hm = unsafe { rel_meta_info(heap)? };
    let mut rim = SiftF1APgReq::default().p(0, index);
    unsafe { call3(1, &mut rim)? };
    let idx_pred = rim.p[6];

    let mut ril = SiftF1APgReq::sub(7).p(0, heap);
    unsafe { call3(2, &mut ril)? };
    let ilist = ril.p[1];
    let nidx = unsafe { list_len(ilist) };
    for idx_i in 0..nidx {
        let oid = unsafe { list_nth_oid(ilist, idx_i) };
        if oid == im.oid {
            continue;
        }
        let mut rpo = SiftF1APgReq::sub(4).u(0, oid);
        unsafe { call3(2, &mut rpo)? };
        let o = rpo.p[1];
        let mut found_cols: Option<(String, String)> = None;
        let check_res = (|| -> Result<(), SiftError> {
            let mut rom = SiftF1APgReq::default().p(0, o);
            unsafe { call3(1, &mut rom)? };
            let om = unsafe { rel_meta_info(o)? };
            if om.relam == im.relam && om.indisvalid {
                let onm = unsafe { CStr::from_ptr(col_final_name_impl(o)?) }
                    .to_str()
                    .unwrap_or("");
                if onm != nm {
                    let mut req = SiftF1APgReq::sub(0)
                        .i(1, 2)
                        .i(2, 5)
                        .p(0, rom.p[6])
                        .p(1, idx_pred);
                    unsafe { call1(1, &mut req)? };
                    if req.b[0]
                        && unsafe {
                            same_opt(opt_str(o, 2), opt_str(index, 2))
                                && same_opt(opt_str(o, 5), opt_str(index, 5))
                                && same_opt(opt_str(o, 8), opt_str(index, 8))
                                && same_opt(opt_str(o, 11), opt_str(index, 11))
                                && same_opt(opt_str(o, 13), opt_str(index, 13))
                                && same_opt(opt_str(o, 12), opt_str(index, 12))
                        }
                    {
                        let mut cols = String::new();
                        for i in 0..om.natts as usize {
                            let a = unsafe { *om.indkey.add(i) };
                            if a <= 0 {
                                continue;
                            }
                            let mut has = false;
                            for j in 0..im.natts as usize {
                                if unsafe { *im.indkey.add(j) } == a {
                                    has = true;
                                    break;
                                }
                            }
                            if has {
                                let mut ran = SiftF1APgReq::sub(1)
                                    .u(0, hm.oid)
                                    .i(2, i32::from(a))
                                    .b(0, false);
                                unsafe { call3(2, &mut ran)? };
                                let qn = unsafe { ch_str_op(1, ran.p[1], ptr::null_mut(), 0)? };
                                if !cols.is_empty() {
                                    cols.push_str(", ");
                                }
                                cols.push_str(unsafe { CStr::from_ptr(qn) }.to_str().unwrap_or(""));
                            }
                        }
                        if !cols.is_empty() {
                            let o_relname =
                                unsafe { CStr::from_ptr(om.name) }.to_str().unwrap_or("");
                            found_cols = Some((cols, o_relname.to_owned()));
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Some((ref cols, ref oname)) = found_cols {
            let _ = unsafe {
                pg_notice(
                    &format!(
                        "sift_col index \"{nm}\" stores columns {cols} of index \"{oname}\", which has the same layout"
                    ),
                    None,
                    Some(
                        "One index over the union of their columns is smaller at the same read cost: create it, drop both.",
                    ),
                )
            };
        }
        let mut rpc = SiftF1APgReq::sub(17).p(0, o);
        unsafe { call3_infallible(2, &mut rpc) };
        check_res?;
        if found_cols.is_some() {
            return Ok(());
        }
    }
    Ok(())
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_op(
    op: i32,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let c = unsafe { &mut *c };
        match op {
            0 => {
                let mut rd = SiftF1APgReq::sub(4).p(0, c.p[0]);
                unsafe { call3(5, &mut rd)? };
                let mut rm = SiftF1APgReq::sub(1).i(1, 1);
                unsafe { f1a2_try(0, &mut rm)? };
                c.p[1] = unsafe { cur_mcxt() }.cast();
                c.p[2] = rm.p[1];
                c.i[0] = i64::from(rm.i32s[3]);
                c.p[3] = rd.p[1];
                c.i[1] = i64::from(rd.i32s[3]);
            }
            1 => {
                let idx = c.p[0];
                let mut rti = SiftF1APgReq::sub(0).i(1, 6).i(2, 5).p(0, idx);
                unsafe { call1_infallible(0, &mut rti) };
                let (ls, _, _, _) = leaf_cache_entry(idx, ptr::null())?;
                c.p[1] = ls.cast_mut().cast();
            }
            2 => {
                let w = match c.i[0] {
                    0 => 2,
                    1 => 10,
                    2 => 6,
                    _ => 8,
                };
                c.p[1] = unsafe { opt_str(c.p[0], w) }.cast_mut().cast();
            }
            3 => {
                let mut out: *const c_char = ptr::null();
                let mut eb2 = SiftErrBuf::zeroed();
                check_host_st(
                    unsafe { sift_rs_col_scope_key(c.p[0], c.p[1], false, &mut out, &mut eb2) },
                    &eb2,
                )?;
                c.p[2] = out.cast_mut().cast();
            }
            4 => {
                let idx = c.p[0];
                c.p[1] = ptr::null_mut();
                let mut ro = SiftF1APgReq::sub(0).p(0, idx);
                unsafe { call3(5, &mut ro)? };
                if ro.b[3] {
                    let im = unsafe { rel_meta_info(idx)? };
                    let mut nm = String::new();
                    for i in 0..im.nkeyatts {
                        let mut rtd = SiftF1APgReq::sub(i + 1).p(0, idx);
                        unsafe { call3(4, &mut rtd)? };
                        if sift_col_is_array_type(rtd.u32s[0]) {
                            if !nm.is_empty() {
                                nm.push_str(", ");
                            }
                            nm.push_str(
                                unsafe { CStr::from_ptr(rtd.p[1].cast()) }
                                    .to_str()
                                    .unwrap_or(""),
                            );
                        }
                    }
                    if !nm.is_empty() {
                        let cnm = cstr_of(&nm);
                        c.p[1] = unsafe { pstrdup(cnm.as_ptr())? }.cast();
                    }
                }
            }
            5 => {
                let idx = c.p[0];
                let raw = unsafe { ch_str_op(3, idx, ptr::null_mut(), 0)? };
                let is_auto = unsafe { sift_col_paths_auto(raw) }
                    && !raw.is_null()
                    && unsafe { CStr::from_ptr(raw).to_bytes().get(4) == Some(&b':') };
                c.b[0] = is_auto;
                if is_auto {
                    c.p[1] = unsafe { ch_str_op(4, idx, ptr::null_mut(), 0)? }
                        .cast_mut()
                        .cast();
                }
            }
            6 => {
                let idx = c.p[0];
                let opt = unsafe { opt_str(idx, 1) };
                let mut al = false;
                c.p[1] = opt.cast_mut().cast();
                c.p[2] = unsafe { sift_cpagg_auto_list(opt, &mut al) }
                    .cast_mut()
                    .cast();
                c.p[3] = if row_key_on_impl(idx) {
                    unsafe { opt_str(idx, 0) }.cast_mut().cast()
                } else {
                    ptr::null_mut()
                };
                c.b[0] = al;
                let kc = unsafe { opt_str(idx, 5) };
                c.b[1] = !kc.is_null() && unsafe { *kc != 0 };
            }
            7 => {
                let idx = c.p[0];
                let opt = unsafe { opt_str(idx, 11) };
                let mut al = false;
                let mut ga = false;
                let _ = unsafe { sift_cpagg_auto_list(opt, &mut al) };
                let grp = unsafe { sift_cpagg_auto_list(opt_str(idx, 13), &mut ga) };
                c.p[1] = opt.cast_mut().cast();
                c.p[2] = unsafe { pstrdup(grp)? }.cast();
                c.b[0] = al;
                c.b[1] = ga;
                let ol = unsafe { opt_str(idx, 12) };
                c.b[2] = !ol.is_null() && unsafe { *ol != 0 };
            }
            8 => {
                let (heap, idx) = (c.p[0], c.p[1]);
                let rk = unsafe { pstrdup(opt_str(idx, 0))? };
                let on = unsafe { sift_col_track_on(idx) };
                let ctid = on && unsafe { sift_col_track_ctid(idx) };
                let mut inc = false;
                if on {
                    let mut eb2 = SiftErrBuf::zeroed();
                    check_host_st(
                        unsafe { sift_rs_col_track_incomplete(idx, &mut inc, &mut eb2) },
                        &eb2,
                    )?;
                }
                let why = if !on
                    && !heap.is_null()
                    && unsafe { CStr::from_ptr(rk).to_bytes() } == b"auto"
                {
                    let mut pk = 0i16;
                    row_key_why_impl(heap, idx, &mut pk)?
                } else {
                    ptr::null()
                };
                c.p[2] = rk.cast();
                c.b[0] = on;
                c.b[1] = ctid;
                c.b[2] = inc;
                c.p[3] = why.cast_mut().cast();
            }
            9 => {
                c.p[1] = unsafe { col_key_cut_note_impl(c.p[0])? }.cast();
            }
            10 => {
                let (heap, idx) = (c.p[0], c.p[1]);
                let hm = unsafe { rel_meta_info(heap)? };
                let im = unsafe { rel_meta_info(idx)? };
                let mut rfk = SiftF1APgReq::sub(1).i(1, 5).u(0, hm.oid);
                unsafe { f1a2_try(0, &mut rfk)? };
                let mut fk = rfk.p[1];
                for i in 0..im.natts as usize {
                    let mut rdel = SiftF1APgReq::sub(3)
                        .i(1, 1)
                        .i(2, 1)
                        .p(0, fk)
                        .i(3, i32::from(unsafe { *im.indkey.add(i) }));
                    unsafe { call1(1, &mut rdel)? };
                    fk = rdel.p[2];
                }
                let mut nm = String::new();
                let mut an = -1;
                loop {
                    let mut rnx = SiftF1APgReq::sub(3).i(1, 1).i(2, 8).p(0, fk).i(3, an);
                    unsafe { call1_infallible(1, &mut rnx) };
                    an = rnx.i32s[4];
                    if an < 0 {
                        break;
                    }
                    let mut ran = SiftF1APgReq::sub(1).u(0, hm.oid).i(2, an).b(0, false);
                    unsafe { call3(2, &mut ran)? };
                    let qn = unsafe { ch_str_op(1, ran.p[1], ptr::null_mut(), 0)? };
                    if !nm.is_empty() {
                        nm.push_str(", ");
                    }
                    nm.push_str(unsafe { CStr::from_ptr(qn) }.to_str().unwrap_or(""));
                }
                c.p[2] = if nm.is_empty() {
                    ptr::null_mut()
                } else {
                    let cnm = cstr_of(&nm);
                    unsafe { pstrdup(cnm.as_ptr())? }.cast()
                };
            }
            11 => {
                let (heap, idx) = (c.p[0], c.p[1]);
                let hm = unsafe { rel_meta_info(heap)? };
                let im = unsafe { rel_meta_info(idx)? };
                let n = im.natts as usize;
                let names = unsafe { palloc_cur(n.max(1) * size_of::<*const c_char>(), false)? }
                    .cast::<*const c_char>();
                for i in 0..n {
                    let a = unsafe { *im.indkey.add(i) };
                    let p = if a > 0 {
                        let mut ran = SiftF1APgReq::sub(1)
                            .u(0, hm.oid)
                            .i(2, i32::from(a))
                            .b(0, true);
                        unsafe { call3(2, &mut ran)? };
                        ran.p[1].cast()
                    } else {
                        ptr::null()
                    };
                    unsafe { *names.add(i) = p };
                }
                c.p[2] = names.cast();
                c.i[0] = i64::from(im.natts);
            }
            12 => {
                let mut rc = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .p(0, c.p[0])
                    .p(2, c.p[1])
                    .p(3, c.p[2])
                    .b(0, true);
                unsafe { f1a2_try(0, &mut rc)? };
            }
            13 => {
                let idx = c.p[0];
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, idx);
                unsafe { call1(2, &mut rsp)? };
                let has = !rsp.p[3].is_null();
                let mut coded = false;
                let mut two = false;
                let mut eb2 = SiftErrBuf::zeroed();
                if has {
                    check_host_st(
                        unsafe { sift_rs_scope_coded(idx, &mut coded, &mut eb2) },
                        &eb2,
                    )?;
                    if !coded {
                        check_host_st(
                            unsafe { sift_rs_scope_two_paths(idx, &mut two, &mut eb2) },
                            &eb2,
                        )?;
                    }
                }
                c.b[0] = has;
                c.b[1] = coded;
                c.b[2] = two;
            }
            14 => unsafe { say_same_layout(c.p[0], c.p[1])? },
            15 => {
                let idx = c.p[0];
                let mut rsp = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, idx);
                unsafe { call1(2, &mut rsp)? };
                c.p[1] = unsafe { col_final_name_impl(idx)? }.cast_mut().cast();
                c.b[0] = !rsp.p[3].is_null();
                c.i[0] = i64::from(
                    crate::r3_f1_bm_ffi::root::am::sift_col_format_minor
                        .load(core::sync::atomic::Ordering::Relaxed),
                );
            }
            16 => {
                let idx = c.p[0];
                let s_of = |p: *mut c_void| {
                    if p.is_null() {
                        ""
                    } else {
                        unsafe { CStr::from_ptr(p.cast()) }.to_str().unwrap_or("")
                    }
                };
                let (name, head, detail, mc, lib) = (
                    s_of(c.p[1]),
                    s_of(c.p[2]),
                    s_of(c.p[3]),
                    s_of(c.p[4]),
                    s_of(c.p[5]),
                );
                let iref = unsafe { col_index_ref_impl(idx)? };
                let qlit_c = unsafe { ch_str_op(2, iref.cast_mut().cast(), ptr::null_mut(), 0)? };
                let qlit = unsafe { CStr::from_ptr(qlit_c) }.to_str().unwrap_or("");
                let minor = c.i[0] as c_int;
                unsafe {
                    pg_notice(
                        &format!("sift_col index \"{name}\": {head}"),
                        Some(detail),
                        Some(&format!(
                            "Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices({qlit});"
                        )),
                    )?;
                }
                if c.b[0] {
                    unsafe { colb_scope_say_rollup(idx)? };
                }
                if minor >= c.i[3] as c_int && c.b[1] {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{name}\" has a scope: column format minor {minor}, which a library before {lib} cannot read"
                            ),
                            None,
                            Some(
                                "The scope option needs this format: build the index without it for the older library.",
                            ),
                        )?;
                    }
                } else if minor > 0 && c.b[1] {
                    unsafe {
                        pg_notice(
                            &format!(
                                "sift_col index \"{name}\" is column format minor {minor}, which a library before {lib} cannot read"
                            ),
                            Some(&format!(
                                "The choice {mc} writes it; sift.col_format_minor ({}) numbers the formats of 3.x only, up to {}. sift.index_choices({qlit}) says how to turn each choice off.",
                                c.i[1], c.i[2]
                            )),
                            Some(
                                "A superuser can SET sift.col_format_minor = 14 before the build to skip the choices that need it.",
                            ),
                        )?;
                    }
                }
            }
            18 => {
                let fc = c.p[0];
                let mut ra = SiftF1APgReq::sub(0).p(0, fc).b(0, true).b(5, true);
                unsafe { call3(11, &mut ra)? };
                let mut rop = SiftF1APgReq::sub(0).u(0, ra.u32s[0]);
                unsafe { call3(8, &mut rop)? };
                let idx = rop.p[0];
                let im = unsafe { rel_meta_info(idx)? };
                let heap = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)? };
                let qn = unsafe { ch_str_op(1, im.name.cast_mut().cast(), ptr::null_mut(), 0)? };
                c.p[1] = idx;
                c.p[2] = heap;
                c.p[3] = qn.cast_mut().cast();
            }
            19 => {
                let fc = c.p[0];
                let row = unsafe { &*c.p[1].cast::<SiftMsgRowC>() };
                let (val, cost, name) = (c.p[2], c.p[3], c.p[4]);
                let off_s = unsafe { ch_str_op(5, row.off.cast_mut().cast(), name, 0)? };
                let cells: [*const c_char; 9] = [
                    row.choice,
                    row.kind,
                    val.cast(),
                    cost.cast(),
                    row.typical,
                    row.why,
                    off_s,
                    row.id,
                    row.doc,
                ];
                let mut rrsi = SiftF1APgReq::sub(0).p(0, fc).b(5, false);
                // Read resultinfo via `f1_leaf_a2.c` op 1, k=1? Wait: `sift_cpg_ch_op(18)` already initialized SRF,
                // let's read `fcinfo->resultinfo` by calling `f1_leaf_a3.c` op 11 with a tiny flag OR store rsi in `op 18`?
                // Wait: in `choices_driver.rs`, `op 19` passes `fcinfo` in `c.p[0]`, so `f1_leaf_a2.c` op 0, k=1, m=3 expects `ReturnSetInfo *`!
                // Let's fetch `fcinfo->resultinfo` cleanly! Check `f1_leaf_a2.c`: `op == 0, k == 1, m == 2` reads `fcinfo`, let's read `resultinfo` in `m == 2`!
                let _ = &mut rrsi;
                let mut rf = SiftF1APgReq::sub(1).i(1, 2).p(0, fc).b(1, true);
                unsafe { f1a2_try(0, &mut rf)? };
                let mut rp = SiftF1APgReq::sub(1)
                    .i(1, 3)
                    .p(0, rf.p[2])
                    .p(1, cells.as_ptr().cast_mut().cast())
                    .i(2, 9);
                unsafe { f1a2_try(0, &mut rp)? };
            }
            20 => unsafe {
                table_close(c.p[0], ACCESS_SHARE_LOCK)?;
                index_close(c.p[1], ACCESS_SHARE_LOCK)?;
            },
            21 => {
                let fc = c.p[0];
                let mut rarg = SiftF1APgReq::sub(1).i(1, 2).p(0, fc);
                unsafe { f1a2_try(0, &mut rarg)? };
                let mut rsrf = SiftF1APgReq::sub(0).p(0, fc).b(5, true);
                unsafe { call3(11, &mut rsrf)? };
                let mut rm = SiftF1APgReq::sub(1).i(1, 1);
                unsafe { f1a2_try(0, &mut rm)? };
                c.p[1] = rsrf.p[1];
                c.p[2] = rm.p[1];
                c.i[0] = i64::from(rm.i32s[3]);
                c.b[0] = rarg.b[0];
                c.p[3] = if rarg.b[0] {
                    c"".as_ptr().cast_mut().cast()
                } else {
                    rarg.p[1]
                };
            }
            _ => {}
        }
        Ok(())
    })();
    status_from_res(res, eb)
}

/// Public C entrypoint `sift_col_choices_say`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_choices_say(
    heap: *mut c_void,
    index: *mut c_void,
    kinds: c_int,
    build: bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_col_choices_say(heap, index, kinds, build, eb)
        });
    }
}

/// Public PG SQL entrypoint `sift_col_index_choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_index_choices(fcinfo: *mut c_void) -> usize {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_col_index_choices(fcinfo, eb));
    }
    // `PG_RETURN_NULL()` sets `fcinfo->isnull = true` and returns 0; materialized SRF ignores return value.
    0
}

/// Public PG SQL entrypoint `sift_help`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_help(fcinfo: *mut c_void) -> usize {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_help(fcinfo, eb));
    }
    0
}

#[cfg(feature = "testing")]
thread_local! {
    static PEAK_STMT: Cell<i64> = const { Cell::new(0) };
    static PEAK_BASE: Cell<usize> = const { Cell::new(0) };
    static PEAK_MAX: Cell<usize> = const { Cell::new(0) };
    static PEAK_LOGGED: Cell<usize> = const { Cell::new(0) };
}

#[cfg(feature = "testing")]
unsafe fn peak_walk(cx: *mut c_void, top: &mut [(*const c_char, usize); 8]) {
    let mut r = SiftF1APgReq::sub(2).i(1, 2).i(2, 5).p(0, cx);
    unsafe { call1_infallible(2, &mut r) };
    let self_b = r.u64s[0] as usize;
    let nm: *const c_char = r.p[1].cast();
    for i in 0..8 {
        if self_b > top[i].1 {
            for j in (i + 1..8).rev() {
                top[j] = top[j - 1];
            }
            top[i] = (nm, self_b);
            break;
        }
    }
    let mut k = r.p[2];
    while !k.is_null() {
        unsafe { peak_walk(k, top) };
        let mut rk = SiftF1APgReq::sub(2).i(1, 2).i(2, 5).p(0, k);
        unsafe { call1_infallible(2, &mut rk) };
        k = rk.p[3];
    }
}

pub(crate) unsafe fn r3_peak_begin() {
    #[cfg(feature = "testing")]
    {
        let mut r = SiftF1APgReq::sub(2).i(1, 2).i(2, 4);
        unsafe { call1_infallible(2, &mut r) };
        let stmt = r.i64s[0];
        let now = r.u64s[0] as usize;
        let same = PEAK_STMT.with(|s| {
            if s.get() == stmt {
                true
            } else {
                s.set(stmt);
                false
            }
        });
        if same {
            return;
        }
        PEAK_BASE.with(|c| c.set(now));
        PEAK_MAX.with(|c| c.set(now));
        PEAK_LOGGED.with(|c| c.set(now));
        crate::r3_f1_bm_ffi::build::sift_test_col_build_peak_kb.store(0, Ordering::Relaxed);
        crate::r3_f1_bm_ffi::build::sift_test_col_spill_bytes.store(0, Ordering::Relaxed);
        crate::r3_f1_bm_ffi::build::sift_test_col_spill_rows.store(0, Ordering::Relaxed);
        crate::r3_f1_bm_ffi::build::sift_test_col_open_stats[0].store(0, Ordering::Relaxed);
        unsafe {
            sift_test_col_spool_used_rows.store(0, Ordering::Relaxed);
            sift_test_col_spool_est_bytes.store(0, Ordering::Relaxed);
            sift_test_col_spool_ranges.store(0, Ordering::Relaxed);
        }
    }
}

/// Public C/Rust helper `sift_colb_peak_note`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colb_peak_note() {
    #[cfg(feature = "testing")]
    {
        let mut r = SiftF1APgReq::sub(2).i(1, 2).i(2, 4);
        unsafe { call1_infallible(2, &mut r) };
        let now = r.u64s[0] as usize;
        let top_cx = r.p[0];
        let max_prev = PEAK_MAX.with(Cell::get);
        if now <= max_prev {
            return;
        }
        PEAK_MAX.with(|c| c.set(now));
        let base = PEAK_BASE.with(Cell::get);
        crate::r3_f1_bm_ffi::build::sift_test_col_build_peak_kb.store(
            ((now.saturating_sub(base)) / 1024) as i32,
            Ordering::Relaxed,
        );
        if crate::r3_f1_bm_ffi::build::sift_test_col_build_peak_log.load(Ordering::Relaxed)
            && now > PEAK_LOGGED.with(Cell::get) + 1024 * 1024
        {
            PEAK_LOGGED.with(|c| c.set(now));
            let mut top = [(ptr::null(), 0usize); 8];
            unsafe { peak_walk(top_cx, &mut top) };
            let mut buf = String::new();
            for (i, &(nm, sz)) in top.iter().enumerate() {
                if nm.is_null() {
                    break;
                }
                if i > 0 {
                    buf.push_str(", ");
                }
                let s = unsafe { CStr::from_ptr(nm) }.to_str().unwrap_or("");
                buf.push_str(&format!("{s}={}", sz / 1024));
            }
            let cm = cstr_of(&format!(
                "sift_col build peak {} kB: {buf}",
                now.saturating_sub(base) / 1024
            ));
            let mut rl = SiftF1APgReq::sub(1)
                .i(1, 6)
                .p(0, cm.as_ptr().cast_mut().cast())
                .b(0, true);
            unsafe { call1_infallible(2, &mut rl) };
        }
    }
}

pub(crate) use super::pg_par_build::sift_colp_build_impl;
