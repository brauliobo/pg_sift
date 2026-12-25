#![allow(unused_imports)]
//! Rust port of `f2_agg_pg_f2as_store.c` (store schema/hydrate, `sift_f2_store_ops`
//! vtable methods, `proj/plan_am.c`, `sift_preagg_probe_first_granule`) backed by
//! `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use std::ffi::CString;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLTAG_UNSURE,
};
use sift_abi::pg::{BLCKSZ, FLOAT4OID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub use super::migrated_qual_ops::*;
use super::pg_bridge_a::{
    sift_f2as_pg_mcxt_delete, sift_r3_pg_bms_add, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use super::pg_req::{
    SiftF2AsPgReq, cbs_ext, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1, f2_ext2,
    f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in,
    f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid,
    ptr_off_mut, rd_off, wr_off,
};
use super::trampolines::sift_agg_proj_plan_rest_rows;
use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::f2_derived_compact_ffi::derived::sift_proj_spec_uses;
use crate::f2_storage::store::sift_f2_leaf_is_path;
use crate::f2d_storage_ffi::abi::{CColDef, CGranuleDesc};
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftPartDesc};
use crate::f2d_storage_ffi::f2_ops_api::sift_col_v2_ops;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::{sift_f2_def_hint, sift_f2_def_kind};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftAggProjHost;
use crate::r3_agv_ffi::misc::sift_enable_agg;
use crate::r3_core_ffi::core_entry_pg_ops::sift_catalog;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::store_schema_ops::{sift_f2_attr_lossless_str, sift_f2_store_attr_leaves};
use crate::r3_tbl2_ffi::table_am_router::sift_tbl_is_f2_oid;

const RELKIND_RELATION: i8 = b'r' as i8;
const RELKIND_INDEX: i8 = b'i' as i8;
const RELKIND_MATVIEW: i8 = b'm' as i8;
const SIFT_FORMAT2_MAJOR: c_int = 2;
const SIFT_CHINT_NUM64: u8 = 1;
const SIFT_CCM_NONE: u8 = 1;
const SIFT_CCM_LAYER: u8 = 2;
const SIFT_DERIVED_HAS_WHERE_EXC: u32 = 2;
const SIFT_PROJLINK_HAS_WHERE_EXC: u32 = 2;
const SIFT_PART_ID_ANY: u32 = u32::MAX;
const SIFT_GVIS_SETTLED: c_int = 1;
const FIRST_LOW_INVALID_HEAP_ATTNO: c_int = -8;
const ERRCODE_INVALID_PARAMETER_VALUE: i32 = 0x0202_0082; // MAKE_SQLSTATE('2','2','0','2','3')
const ERRCODE_UNDEFINED_COLUMN: i32 = 0x0407_0382; // MAKE_SQLSTATE('4','2','7','0','3')

unsafe extern "C" {
    static sift_enable_scan: bool;
    fn pfree(ptr: *mut c_void);
    fn bms_next_member(b: *const c_void, prev: c_int) -> c_int;
    fn bms_is_subset(a: *const c_void, b: *const c_void) -> bool;
    fn get_rel_relkind(relid: u32) -> c_char;
    fn sift_col_index_stale(relid: u32) -> bool;
    fn sift_agg_arms_noted() -> bool;
    fn sift_derived_proj_orderable(typid: u32, collid: u32) -> bool;
    fn get_rel_relam(relid: u32) -> u32;
}

#[inline]
fn sift_cd_att_bit(att: i16) -> u64 {
    1u64 << ((att as u32) & 63)
}

pub use super::migrated_proj_am::*;
/* ---- store/schema.c direct PG functions ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_num64_cell(
    d: usize,
    sc: u8,
    cx: *mut HostMemCtx,
    c: *mut CSiftCell,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let old = f2_mcxt_switch(cx.cast());
            let mut nr = SiftF2AsPgReq::sub(15).u64v(0, d as u64);
            if f2_ext_err(4, &mut nr, eb) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return super::err_status(eb);
            }
            let num_d = nr.u64s[0];
            let mut kr = SiftF2AsPgReq::sub(3).i(1, i32::from(sc)).u64v(0, d as u64);
            if f2_ext_err(4, &mut kr, eb) != SiftStatus::Ok {
                let _ = f2_mcxt_switch(old);
                return super::err_status(eb);
            }
            if kr.b[0] {
                (*c).i = kr.i64s[0];
            } else {
                let mut vr = SiftF2AsPgReq::sub(8).u64v(0, num_d);
                let _ = f2_ext_err(4, &mut vr, eb);
                (*c).xp = num_d as usize as *const c_char;
                (*c).xplen = vr.u32s[1];
                (*c).isnull = true;
                (*c).tag = SIFT_COLTAG_UNSURE;
            }
            let _ = f2_mcxt_switch(old);
            super::err_status(eb)
        });
    }
}

pub unsafe fn sift_r3_pg_store_num64_datum(k: i64, sc: u8, err: *mut SiftErrBuf) -> u64 {
    let mut r = SiftF2AsPgReq::sub(2).i(1, i32::from(sc)).i64v(0, k);
    if unsafe { f2_ext_err(4, &mut r, err) } != SiftStatus::Ok {
        return 0;
    }
    r.u64s[0]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_num64_datum(k: i64, sc: u8) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            out = sift_r3_pg_store_num64_datum(k, sc, eb) as usize;
            super::err_status(eb)
        });
    }
    out
}

pub(crate) unsafe fn sift_r3_rs_num64_exc_datum_inner(
    p: *const c_char,
    len: u32,
    cx: *mut c_void,
    out: *mut u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dst = f2_palloc_in(cx, len as usize, false, eb);
        if !super::err_failed(eb) {
            if len > 0 {
                ptr::copy_nonoverlapping(p.cast::<u8>(), dst.cast::<u8>(), len as usize);
            }
            if !out.is_null() {
                *out = dst as usize as u64;
            }
        }
        super::err_status(eb)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_num64_exception_datum(
    p: *const c_char,
    len: u32,
    cx: *mut HostMemCtx,
) -> usize {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_rs_num64_exc_datum_inner(p, len, cx.cast(), &mut out, eb)
        });
    }
    out as usize
}

pub(crate) unsafe fn sift_r3_rs_store_scopes_inner(
    rel: *mut c_void,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
            let mut rfr = SiftF2AsPgReq::sub(3).p(0, rel);
            if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let relid = rfr.u32s[0];
            let rname = CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_string_lossy();
            let scope_opt: *const c_char = rd_off(s, 64);
            let mut pr = SiftF2AsPgReq::sub(0).p(0, scope_opt.cast_mut().cast());
            if f2_ext_err(9, &mut pr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let all = pr.p[2];
            if all.is_null() {
                let serr = if !pr.p[1].is_null() {
                    CStr::from_ptr(pr.p[1].cast::<c_char>()).to_string_lossy()
                } else {
                    std::borrow::Cow::Borrowed("invalid scope")
                };
                let msg =
                    CString::new(format!("scope of table \"{rname}\": {serr}")).unwrap_or_default();
                let mut er = SiftF2AsPgReq::sub(0)
                    .i(1, ERRCODE_INVALID_PARAMETER_VALUE)
                    .p(0, msg.as_ptr().cast_mut().cast());
                return f2_ext_err(10, &mut er, eb);
            }
            let n: c_int = rd_off(all, 0);
            let cx: *mut c_void = rd_off(s, 24);
            let scopes = f2_palloc_in(cx, n.max(1) as usize * 16, true, eb);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            wr_off(s, 328, scopes);
            let natts: c_int = rd_off(s, 184);
            let att_first: *const c_int = rd_off(s, 192);
            let tc0: i16 = rd_off(s, 500);
            for i in 0..n.max(0) as usize {
                let sp: *mut c_void = rd_off(all, 8 + i * 8);
                let fk: *const c_char = rd_off(sp, 8);
                let att = if fk.is_null() {
                    0
                } else {
                    let mut ar = SiftF2AsPgReq::sub(9).u(0, relid).p(0, fk.cast_mut().cast());
                    let _ = f2_ext_err(5, &mut ar, eb);
                    ar.i32s[1]
                };
                let member = if att > 0 && att <= natts {
                    *att_first.add(att as usize)
                } else {
                    -1
                };
                if member < 0 {
                    let fks = if fk.is_null() {
                        std::borrow::Cow::Borrowed("")
                    } else {
                        CStr::from_ptr(fk).to_string_lossy()
                    };
                    let msg = CString::new(format!(
                        "scope of table \"{rname}\" names the column \"{fks}\", which it does not have"
                    ))
                    .unwrap_or_default();
                    return super::pg_req::f2_err_msg(ERRCODE_UNDEFINED_COLUMN, &msg, eb);
                }
                let dst = ptr_off_mut(scopes, i * 16);
                wr_off(dst, 0, sp);
                wr_off(dst, 8, member);
                wr_off(dst, 12, i32::from(tc0) - 1);
            }
            wr_off(s, 320, n);
            super::err_status(eb)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_scopes(rel: *mut c_void, s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_store_scopes_inner(rel, s, eb));
    }
}

pub(crate) unsafe fn sift_r3_rs_store_hydrate_inner(
    rel: *mut c_void,
    s: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
            let mut rfr = SiftF2AsPgReq::sub(3).p(0, rel);
            if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let desc = rfr.p[1];
            let rname = CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_string_lossy();
            let ncols: c_int = rd_off(s, 180);
            let natts: c_int = rd_off(s, 184);
            let cx: *mut c_void = rd_off(s, 24);
            let defs = f2_palloc_in(
                ptr::null_mut(),
                ncols.max(1) as usize * size_of::<CColDef>(),
                true,
                eb,
            )
            .cast::<CColDef>();
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            let path_def: *const CColDef = rd_off(s, 168);
            let leaf_attno: *const i16 = rd_off(s, 200);
            let hints: *const u8 = rd_off(s, 216);
            let kinds: *const c_int = rd_off(s, 208);
            let scales: *const u8 = rd_off(s, 224);
            for c in 0..ncols.max(0) as usize {
                if sift_f2_leaf_is_path(s.cast(), c as c_int) {
                    *defs.add(c) = *path_def.add(c);
                    continue;
                }
                let la = *leaf_attno.add(c);
                let mut ar = SiftF2AsPgReq::sub(11).i(1, i32::from(la) - 1).p(0, desc);
                if f2_ext_err(0, &mut ar, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                let mut typ = if *hints.add(c) == SIFT_CHINT_NUM64 {
                    SIFT_COLT_NUMERIC
                } else {
                    let br_oid = unsafe { f2_type_oid(0, ar.u32s[0], ptr::null_mut(), eb) };
                    let mut br = SiftF2AsPgReq::default();
                    br.u32s[1] = br_oid;
                    let mut tr = SiftF2AsPgReq::sub(11).u(0, br.u32s[1]);
                    let _ = f2_ext_err(5, &mut tr, eb);
                    tr.u32s[1] as u8
                };
                let kc = *kinds.add(c) as u32;
                if kc != SIFT_CELL_F8 && (typ == SIFT_COLT_FLOAT4 || typ == SIFT_COLT_FLOAT8) {
                    typ = SIFT_COLT_OTHER;
                }
                let st = if kc == SIFT_CELL_INT {
                    SIFT_COLS_INT
                } else if kc == SIFT_CELL_F8 {
                    if ar.u32s[0] == FLOAT4OID {
                        SIFT_COLS_F4
                    } else {
                        SIFT_COLS_F8
                    }
                } else {
                    SIFT_COLS_STR
                };
                let sr_p = unsafe { f2_pstrdup(ptr::null_mut(), ar.p[1], eb) };
                let mut sr = SiftF2AsPgReq::default();
                sr.p[1] = sr_p;
                let flags = if kc == SIFT_CELL_STR && !sift_f2_attr_lossless_str(s.cast(), ar.p[2])
                {
                    SIFT_COLD_LOSSY
                } else {
                    0
                };
                *defs.add(c) = CColDef {
                    id: c as i16,
                    parent: -1,
                    kind: SIFT_COLK_SCALAR,
                    store: st,
                    flags,
                    attno: la,
                    r#type: typ,
                    _pad0: [0; 5],
                    path: c"".as_ptr(),
                    scale: *scales.add(c),
                    lanes: 0,
                    lane: 0,
                    _pad1: [0; 5],
                    name: sr.p[1].cast(),
                };
            }
            let mut scr = SiftF2AsPgReq::sub(1).i(1, ncols).p(0, cx).p(1, defs.cast());
            if f2_ext_err(9, &mut scr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let schema = scr.p[2].cast::<CSiftColSchema>();
            wr_off(s, 136, schema);
            let cp = f2_palloc_in(cx, 8, true, eb);
            let pol = f2_palloc_in(cx, ncols.max(1) as usize * 8, false, eb);
            let names = f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 8, false, eb)
                .cast::<*const c_char>();
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            wr_off(cp, 0, pol);
            for c in 0..ncols.max(0) as usize {
                *names.add(c) = (*(*schema).cols.add(c)).name;
            }
            let mut cc_def = [0u8; 8];
            let mut ccr = SiftF2AsPgReq::sub(2)
                .i(1, ncols)
                .p(0, rd_off(s, 56))
                .p(1, names.cast())
                .p(2, pol)
                .p(3, cc_def.as_mut_ptr().cast());
            let st_cc = f2_ext_err(9, &mut ccr, eb);
            pfree(names.cast());
            if st_cc != SiftStatus::Ok {
                return super::err_status(eb);
            }
            if !ccr.p[4].is_null() {
                let cerr = CStr::from_ptr(ccr.p[4].cast::<c_char>()).to_string_lossy();
                let msg = CString::new(format!("compression of table \"{rname}\": {cerr}"))
                    .unwrap_or_default();
                let mut er = SiftF2AsPgReq::sub(0)
                    .i(1, ERRCODE_INVALID_PARAMETER_VALUE)
                    .p(0, msg.as_ptr().cast_mut().cast());
                return f2_ext_err(10, &mut er, eb);
            }
            wr_off(s, 368, cp);
            let mode = cc_def[0];
            let alg = cc_def[1];
            let calg: i8 = if mode == SIFT_CCM_NONE {
                -1
            } else if mode == SIFT_CCM_LAYER {
                alg as i8
            } else {
                0
            };
            wr_off(s, 508, calg);
            let sk_opt: *const c_char = rd_off(s, 88);
            if !sk_opt.is_null() && *sk_opt != 0 {
                let sp = f2_palloc_in(cx, 2052, true, eb);
                if super::err_failed(eb) {
                    return super::err_status(eb);
                }
                let mut kr = SiftF2AsPgReq::sub(3)
                    .p(0, rel)
                    .p(1, rd_off(s, 192))
                    .p(2, sk_opt.cast_mut().cast())
                    .p(3, sp);
                if f2_ext_err(9, &mut kr, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                wr_off(s, 384, sp);
                wr_off(s, 520, sp);
            }
            let skip_opt: *const c_char = rd_off(s, 96);
            if !skip_opt.is_null() && *skip_opt != 0 {
                let sp = f2_palloc_in(cx, 16, true, eb);
                let decl = f2_palloc_in(cx, ncols.max(1) as usize, true, eb).cast::<u8>();
                let mut sdr = SiftF2AsPgReq::sub(8)
                    .p(0, cx)
                    .p(2, skip_opt.cast_mut().cast());
                let _ = f2_op_err(0, &mut sdr, eb);
                if super::err_failed(eb) {
                    return super::err_status(eb);
                }
                wr_off(sp, 0, sdr.p[1]);
                wr_off(sp, 8, decl);
                let att_first: *const c_int = rd_off(s, 192);
                let mut p = skip_opt.cast::<u8>();
                let mut any = false;
                while *p != 0 {
                    while (*p).is_ascii_whitespace() || *p == b',' {
                        p = p.add(1);
                    }
                    if *p == 0 {
                        break;
                    }
                    let (ns, nl) = if *p == b'"' {
                        p = p.add(1);
                        let start = p;
                        while *p != 0 && *p != b'"' {
                            p = p.add(1);
                        }
                        let len = p.offset_from(start) as usize;
                        if *p == b'"' {
                            p = p.add(1);
                        }
                        (start, len)
                    } else {
                        let start = p;
                        while *p != 0 && *p != b':' && *p != b',' && !(*p).is_ascii_whitespace() {
                            p = p.add(1);
                        }
                        (start, p.offset_from(start) as usize)
                    };
                    let mut p_mut = p.cast::<c_char>();
                    let mut tr = SiftF2AsPgReq::sub(4).p(0, (&raw mut p_mut).cast());
                    let _ = f2_ext_err(9, &mut tr, eb);
                    p = p_mut.cast::<u8>();
                    let fl = tr.u32s[0] as u8;
                    if fl == 0 || nl == 0 {
                        continue;
                    }
                    let needle = core::slice::from_raw_parts(ns, nl);
                    let mut td_n = 0;
                    if natts > 0 {
                        let (_, ar0) = unsafe { f2_attr_info(desc, 0, eb) };
                        td_n = ar0.i32s[5];
                    }
                    for a in 1..=td_n {
                        let (_, ar) = unsafe { f2_attr_info(desc, a - 1, eb) };
                        if !ar.b[1] && *att_first.add(a as usize) >= 0 {
                            let an = CStr::from_ptr(ar.p[1].cast::<c_char>()).to_bytes();
                            if an == needle {
                                *decl.add(*att_first.add(a as usize) as usize) |= fl;
                                any = true;
                                break;
                            }
                        }
                    }
                }
                wr_off(s, 376, sp);
                if any {
                    wr_off(s, 528, decl);
                }
            }
            let paths_opt: *const c_char = rd_off(s, 48);
            if !paths_opt.is_null() && *paths_opt != 0 {
                let sh = f2_palloc_in(cx, 16, true, eb);
                let mut sdr = SiftF2AsPgReq::sub(8)
                    .p(0, cx)
                    .p(2, paths_opt.cast_mut().cast());
                let _ = f2_op_err(0, &mut sdr, eb);
                if super::err_failed(eb) {
                    return super::err_status(eb);
                }
                wr_off(sh, 0, sdr.p[1]);
                wr_off(sh, 8, CStr::from_ptr(paths_opt).to_bytes() == b"auto");
                wr_off(s, 144, sh);
            }
            let opf = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
            let eq = f2_palloc_in(cx, (natts as usize + 1) * 4, true, eb).cast::<u32>();
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            wr_off(s, 392, opf);
            wr_off(s, 400, eq);
            let att_first: *const c_int = rd_off(s, 192);
            for a in 1..=natts.max(0) as usize {
                if *att_first.add(a) < 0 {
                    continue;
                }
                let (_, ar) = unsafe { f2_attr_info(desc, (a - 1) as c_int, eb) };
                let mut ocr = SiftF2AsPgReq::sub(0).i(1, 8).u(0, ar.u32s[0]);
                let _ = f2_ext_err(5, &mut ocr, eb);
                let oc = ocr.u32s[1];
                if oc != 0 {
                    ocr.i32s[1] = 5; // get_opclass_family
                    ocr.u32s[0] = oc;
                    let _ = f2_ext_err(5, &mut ocr, eb);
                    let fam = ocr.u32s[1];
                    ocr.i32s[1] = 6; // get_opclass_input_type
                    ocr.u32s[0] = oc;
                    let _ = f2_ext_err(5, &mut ocr, eb);
                    let inp = ocr.u32s[1];
                    let mut mr = SiftF2AsPgReq::sub(3).u(0, fam).u(1, inp).u(2, inp).i(1, 3);
                    let _ = f2_ext_err(5, &mut mr, eb);
                    *opf.add(a) = fam;
                    *eq.add(a) = mr.u32s[3];
                }
            }
            super::err_status(eb)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_hydrate(rel: *mut c_void, s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_r3_rs_store_hydrate_inner(rel, s, eb));
    }
}

/* ---- SiftStoreOps vtable Rust implementations ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_owns_rel(relid: u32, is_table: bool) -> bool {
    let rk = unsafe { get_rel_relkind(relid) } as i8;
    if is_table {
        (rk == RELKIND_RELATION || rk == RELKIND_MATVIEW) && unsafe { sift_tbl_is_f2_oid(relid) }
    } else if rk == RELKIND_INDEX {
        let mut r = SiftF2AsPgReq::sub(8).u(0, relid);
        unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(3, &mut r, eb)) };
        r.i32s[1] == SIFT_FORMAT2_MAJOR && !unsafe { sift_col_index_stale(relid) }
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_schema(
    relid: u32,
    is_table: bool,
    out: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let Some((rel, st)) = super::pg_req::f2_open_and_op3(relid, 2, eb) else {
                return super::err_status(eb);
            };
            let paths_ptr: *const c_void = rd_off(st, 152);
            let paths = if !is_table || paths_ptr.is_null() {
                true
            } else {
                let mut pr = SiftF2AsPgReq::sub(9).p(0, rel).p(1, st);
                let _ = f2_op_err(3, &mut pr, eb);
                pr.b[0]
            };
            let schema: *const CSiftColSchema = rd_off(st, 136);
            let ncols = (*schema).ncols;
            let st_ncols: c_int = rd_off(st, 180);
            let natts: c_int = rd_off(st, 184);
            let nleaves =
                f2_palloc_in(ptr::null_mut(), (natts as usize + 1) * 4, true, eb).cast::<c_int>();
            let kinds =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize * 4, false, eb).cast::<c_int>();
            let hints =
                f2_palloc_in(ptr::null_mut(), ncols.max(1) as usize, false, eb).cast::<u8>();
            let mut cr = SiftF2AsPgReq::sub(1).i(1, 0).i(2, 0).p(0, rel);
            let _ = f2_op_err(2, &mut cr, eb);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            let path_first: *const c_int = rd_off(st, 160);
            for a in 1..=natts.max(0) as usize {
                *nleaves.add(a) = if !paths && *path_first.add(a) >= 0 {
                    1
                } else {
                    sift_f2_store_attr_leaves(st.cast(), a as c_int)
                };
            }
            let st_kinds: *const c_int = rd_off(st, 208);
            let st_hints: *const u8 = rd_off(st, 216);
            for c in 0..ncols.max(0) as usize {
                let cd = (*schema).cols.add(c);
                *kinds.add(c) = if (c as c_int) < st_ncols {
                    *st_kinds.add(c)
                } else {
                    sift_f2_def_kind(cd.cast()) as c_int
                };
                *hints.add(c) = if (c as c_int) < st_ncols {
                    *st_hints.add(c)
                } else {
                    sift_f2_def_hint(cd.cast())
                };
            }
            let af_src: *const u8 = rd_off(st, 192);
            let af_bytes = (natts as usize + 1) * 4;
            let af_dst = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            ptr::copy_nonoverlapping(af_src, af_dst.cast::<u8>(), af_bytes);
            let opf_src: *const u8 = rd_off(st, 392);
            let opf_dst = if !opf_src.is_null() {
                let d = f2_palloc_in(ptr::null_mut(), af_bytes, false, eb);
                if !super::err_failed(eb) {
                    ptr::copy_nonoverlapping(opf_src, d.cast::<u8>(), af_bytes);
                }
                d
            } else {
                ptr::null_mut()
            };
            ptr::write_bytes(out.cast::<u8>(), 0, 64);
            wr_off(out, 0, natts);
            wr_off(out, 4, is_table);
            wr_off(out, 5, rd_off::<bool>(st, 274));
            wr_off(out, 16, schema);
            wr_off(out, 24, af_dst);
            wr_off(out, 32, nleaves);
            wr_off(out, 40, opf_dst);
            wr_off(out, 48, kinds);
            wr_off(out, 56, hints);
            super::err_status(eb)
        });
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_card_leaf(relid: u32, col: c_int) -> c_int {
    let mut lf = -1;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut mr = SiftF2AsPgReq::sub(10).u(0, relid);
            if f2_op_err(3, &mut mr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let ir = unsafe { f2_rel_open(1, mr.u32s[0], 1, eb) };
            if ir.is_null() {
                return super::err_status(eb);
            }
            let mut cr = SiftF2AsPgReq::sub(1).p(0, ir);
            if f2_op_err(3, &mut cr, eb) == SiftStatus::Ok {
                let r_rel = cr.p[1];
                let natts: c_int = rd_off(r_rel, 132);
                if col >= 0 && col < natts {
                    let first: *const c_int = rd_off(r_rel, 704);
                    lf = *first.add((col + 1) as usize);
                }
            }
            f2_rel_close(1, ir, 0, eb)
        });
    }
    lf
}

#[repr(C)]
#[derive(Copy, Clone)]
struct F2AsStatsMemo {
    key: u64,
    inval: u64,
    cid: u32,
    _pad: u32,
    stats: [u8; 40],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_stats(relid: u32, is_table: bool, out: *mut c_void) -> bool {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut hr = SiftF2AsPgReq::sub(13).u64v(0, size_of::<F2AsStatsMemo>() as u64);
            if f2_op_err(4, &mut hr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let cx = hr.p[0];
            let ht = hr.p[1];
            let mut inval = 0u64;
            let mut cid = 0u32;
            if !ht.is_null() {
                let mut fr = SiftF2AsPgReq::sub(14).p(0, ht).u(0, relid).b(0, is_table);
                if f2_op_err(4, &mut fr, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                inval = fr.u64s[0];
                cid = fr.u32s[1];
                if !fr.p[1].is_null() {
                    let e = &*fr.p[1].cast::<F2AsStatsMemo>();
                    if e.inval == inval && e.cid == cid {
                        ptr::copy_nonoverlapping(e.stats.as_ptr(), out.cast::<u8>(), 40);
                        return SiftStatus::Ok;
                    }
                }
            }
            let rel = unsafe { f2_rel_open(0, relid, 1, eb) };
            if rel.is_null() {
                return super::err_status(eb);
            }
            let mut synr = SiftF2AsPgReq::sub(12).p(0, rel);
            if f2_op_err(4, &mut synr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let mut af = 0.0f64;
            let live = if synr.b[0] {
                synr.u64s[0] as f64
            } else {
                let mut pr = SiftF2AsPgReq::sub(5).i(1, 1).p(0, rel);
                if f2_op_err(4, &mut pr, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                let mut pl = pr.p[3];
                if !is_table {
                    let mut tr = SiftF2AsPgReq::sub(8)
                        .p(0, rel)
                        .p(1, (&raw mut pl).cast())
                        .p(2, if !cx.is_null() { cx } else { f2_cur_mcxt() });
                    let _ = f2_op_err(4, &mut tr, eb);
                    af = tr.f64s[0];
                }
                let tr: u64 = rd_off(pl, 32);
                let td: u64 = rd_off(pl, 40);
                (tr - td.min(tr)) as f64
            };
            let mut rfr = SiftF2AsPgReq::sub(3).b(0, true).p(0, rel);
            let _ = f2_op_err(2, &mut rfr, eb);
            let mut av = 1.0f64;
            if !is_table {
                let mut hor = SiftF2AsPgReq::sub(0).i(1, 1).i(2, 0).u(0, rfr.u32s[1]);
                if f2_op_err(2, &mut hor, eb) == SiftStatus::Ok {
                    let hr_rel = hor.p[0];
                    let (_, hrf) = unsafe { f2_rel_fields(hr_rel, false, eb) };
                    av = if hrf.u32s[2] > 0 {
                        (f64::from(hrf.u32s[3]) / f64::from(hrf.u32s[2])).min(1.0)
                    } else {
                        0.0
                    };
                    let _ = unsafe { f2_rel_close(0, hr_rel, 1, eb) };
                }
            }
            ptr::write_bytes(out.cast::<u8>(), 0, 40);
            wr_off(out, 0, live);
            wr_off(out, 8, rfr.u64s[0] * BLCKSZ as u64);
            wr_off(out, 16, av);
            wr_off(out, 32, af);
            let _ = unsafe { f2_rel_close(0, rel, 1, eb) };
            if !ht.is_null() {
                let mut mk = 0u64;
                let mut er = SiftF2AsPgReq::sub(15)
                    .p(0, ht)
                    .u(0, relid)
                    .b(0, is_table)
                    .p(2, (&raw mut mk).cast());
                if f2_op_err(4, &mut er, eb) == SiftStatus::Ok && !er.p[1].is_null() {
                    let e = &mut *er.p[1].cast::<F2AsStatsMemo>();
                    e.key = mk;
                    e.inval = inval;
                    e.cid = cid;
                    ptr::copy_nonoverlapping(out.cast::<u8>(), e.stats.as_mut_ptr(), 40);
                }
            }
            super::err_status(eb)
        });
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_open(
    es: *mut c_void,
    in_p: *const c_void,
    q: *const c_void,
    s: bool,
) -> *mut c_void {
    let is_table: bool = unsafe { rd_off(in_p, 4) };
    let mut r = SiftF2AsPgReq::sub(13)
        .b(0, is_table)
        .b(1, s)
        .p(0, es)
        .p(1, in_p.cast_mut())
        .p(2, q.cast_mut());
    unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_op_err(11, &mut r, eb)) };
    r.p[3]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_f2_cached_open(relid: u32) -> bool {
    let mut c = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let rel = unsafe { f2_rel_open(0, relid, 1, eb) };
            if rel.is_null() {
                return super::err_status(eb);
            }
            let mut cr = SiftF2AsPgReq::sub(9).p(0, rel);
            if f2_op_err(4, &mut cr, eb) == SiftStatus::Ok {
                c = cr.b[0];
            }
            f2_rel_close(0, rel, 1, eb)
        });
    }
    c
}
