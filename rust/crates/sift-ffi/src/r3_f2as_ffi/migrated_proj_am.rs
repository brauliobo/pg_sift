#![allow(unused_imports)]
//! Rust port of `f2_agg_pg_f2as_store.c` (store schema/hydrate, `sift_f2_store_ops`
//! vtable methods, `proj/plan_am.c`, `sift_preagg_probe_first_granule`) backed by
//! `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use std::ffi::CString;

use sift_abi::col::{SIFT_COLD_LOSSY, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLTAG_UNSURE,
};
use sift_abi::pg::{BLCKSZ, FLOAT4OID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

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

/* ---- proj/plan_am.c & preagg_probe_first_granule ---- */

#[repr(C)]
struct F2AsProjPickCtx {
    index: *mut c_void,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    matched: bool,
}

#[repr(C)]
struct F2AsProjSrcCtx {
    index: *mut c_void,
    base: *const c_void,
    ledger: *mut c_void,
    ready: bool,
}

pub(crate) unsafe fn f2as_proj_pick_cb_rs(arg: *mut c_void) {
    let ctx = unsafe { &mut *arg.cast::<F2AsProjPickCtx>() };
    let base_rel: *mut c_void = unsafe { rd_off(ctx.base, 0) };
    let base_store: *mut c_void = unsafe { rd_off(ctx.base, 8) };
    let mut h = MaybeUninit::<CSiftAggProjHost>::zeroed();
    let hp = h.as_mut_ptr();
    unsafe {
        (*hp).rel = base_rel;
        (*hp).store = base_store;
        (*hp).derived = ctx.index;
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut rfr = SiftF2AsPgReq::sub(3).p(0, base_rel);
            if f2_op_err(2, &mut rfr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            if rfr.i32s[1] as i8 == RELKIND_INDEX {
                let mut hor = SiftF2AsPgReq::sub(0).i(1, 0).i(2, 2).u(0, rfr.u32s[1]);
                if f2_op_err(2, &mut hor, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                (*hp).heap = hor.p[0];
            }
            let mut gr1 = SiftF2AsPgReq::sub(21).b(1, false).p(0, base_rel);
            let _ = f2_ext_err(9, &mut gr1, eb);
            let bg = gr1.b[0];
            let mut gr2 = SiftF2AsPgReq::sub(21).b(1, false).p(0, ctx.index);
            let _ = f2_ext_err(9, &mut gr2, eb);
            let dg = gr2.b[0];
            let mut ledger = [0u8; 296];
            let mut lr = SiftF2AsPgReq::sub(17)
                .b(1, true)
                .b(2, false)
                .p(0, ctx.index)
                .p(1, ctx.base.cast_mut())
                .p(2, ledger.as_mut_ptr().cast());
            if f2_ext_err(9, &mut lr, eb) == SiftStatus::Ok {
                ctx.matched = lr.b[0];
                if ctx.matched {
                    let (_, ir) = unsafe { f2_rel_fields(ctx.index, false, eb) };
                    *ctx.rest = sift_agg_proj_plan_rest_rows(*hp, ir.p[3].cast(), ctx.all);
                } else {
                    let mut ur = SiftF2AsPgReq::sub(18)
                        .p(0, ctx.index)
                        .p(1, ctx.base.cast_mut())
                        .p(2, ledger.as_mut_ptr().cast());
                    let _ = f2_ext_err(9, &mut ur, eb);
                }
            }
            let mut ugr = SiftF2AsPgReq::sub(21).b(1, true).b(0, dg).p(0, ctx.index);
            let _ = f2_ext_err(9, &mut ugr, eb);
            ugr.b[0] = bg;
            ugr.p[0] = base_rel;
            let _ = f2_ext_err(9, &mut ugr, eb);
            if !(*hp).heap.is_null() {
                let _ = unsafe { f2_rel_close(2, (*hp).heap, 0, eb) };
            }
            super::err_status(eb)
        });
    }
}

pub(crate) unsafe fn f2as_proj_src_cb_rs(arg: *mut c_void) {
    let c = unsafe { &mut *arg.cast::<F2AsProjSrcCtx>() };
    let mut lr = SiftF2AsPgReq::sub(17)
        .b(1, false)
        .b(2, false)
        .p(0, c.index)
        .p(1, c.base.cast_mut())
        .p(2, c.ledger);
    unsafe { pg_rs_call(ptr::null_mut(), |eb| f2_ext_err(9, &mut lr, eb)) };
    c.ready = lr.b[0];
}

unsafe fn f2_rel_index_list(rel: *const c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let (st, rr) = unsafe { f2_ext1(6, 1, rel.cast_mut(), err) };
    if st == SiftStatus::Ok {
        rr.p[1]
    } else {
        ptr::null_mut()
    }
}

pub unsafe fn sift_r3_pg_proj_am_indexes(rel: *const c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut idxs = ptr::null_mut();
    let am = unsafe { (*sift_catalog()).proj_am };
    if !(sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed)
        && unsafe { sift_enable_scan }
        && am != 0)
    {
        return idxs;
    }
    let list = unsafe { f2_rel_index_list(rel, err) };
    for i in 0..unsafe { sift_r3_pg_list_len(list) } {
        let ix = unsafe { sift_r3_pg_list_nth(list, i) };
        let (st, ir) = unsafe { f2_ext1(6, 2, ix, err) };
        if st != SiftStatus::Ok {
            return ptr::null_mut();
        }
        if ir.u32s[1] != am || ir.b[0] {
            continue;
        }
        if ir.b[1] {
            let mut ar = SiftF2AsPgReq::sub(0).p(0, idxs).p(1, ix);
            if unsafe { f2_op_err(1, &mut ar, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            idxs = ar.p[0];
        } else if unsafe { sift_agg_arms_noted() } {
            let mut cand = [0u8; 32];
            unsafe {
                wr_off(cand.as_mut_ptr().cast(), 0, ir.u32s[0]);
                wr_off(cand.as_mut_ptr().cast(), 4, ir.u32s[1]);
                wr_off(cand.as_mut_ptr().cast(), 8, -1 as c_int);
                wr_off(cand.as_mut_ptr().cast(), 16, -1.0f64);
                wr_off(cand.as_mut_ptr().cast(), 24, -1.0f64);
            }
            let mut nr = SiftF2AsPgReq::sub(10).i(1, 0).u(0, ir.u32s[0]);
            let _ = unsafe { f2_ext_err(5, &mut nr, err) };
            let mut rf = SiftF2AsPgReq::sub(22)
                .p(0, cand.as_mut_ptr().cast())
                .p(1, nr.p[1]);
            let _ = unsafe { f2_ext_err(9, &mut rf, err) };
        }
    }
    idxs
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_am_indexes(rel: *const c_void) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_proj_am_indexes(rel, eb);
            super::err_status(eb)
        });
    }
    r
}

pub unsafe fn sift_r3_pg_proj_am_base_index(
    rel: *const c_void,
    heap: *mut c_void,
    base: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if base.is_null() || base == heap {
        return ptr::null_mut();
    }
    let mut br = SiftF2AsPgReq::sub(3).p(0, base);
    let mut rr = SiftF2AsPgReq::sub(1).p(0, rel.cast_mut());
    if unsafe { f2_op_err(2, &mut br, err) } != SiftStatus::Ok
        || unsafe { f2_ext_err(6, &mut rr, err) } != SiftStatus::Ok
    {
        return ptr::null_mut();
    }
    let want_oid = br.u32s[0];
    let list = rr.p[1];
    let n = unsafe { sift_r3_pg_list_len(list) };
    for i in 0..n {
        let ix = unsafe { sift_r3_pg_list_nth(list, i) };
        let mut ir = SiftF2AsPgReq::sub(2).p(0, ix);
        if unsafe { f2_ext_err(6, &mut ir, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        if ir.u32s[0] == want_oid && ir.b[1] {
            return ix;
        }
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_am_base_index(
    rel: *const c_void,
    heap: *mut c_void,
    base: *mut c_void,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_proj_am_base_index(rel, heap, base, eb);
            super::err_status(eb)
        });
    }
    r
}

unsafe fn proj_quar_guard(
    idx: *mut c_void,
    cb_slot: usize,
    ctx: *mut c_void,
    why: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> bool {
    let mut gr = SiftF2AsPgReq::sub(19).ps(&[
        idx,
        unsafe { cbs_ext().p[cb_slot] },
        ctx,
        why.as_ptr().cast_mut().cast(),
    ]);
    unsafe { f2_ext_err(9, &mut gr, err) == SiftStatus::Ok && gr.b[0] }
}

pub unsafe fn sift_r3_pg_proj_am_pick(
    idx: *mut c_void,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut qr = SiftF2AsPgReq::sub(24).p(0, idx);
    if unsafe { f2_ext_err(9, &mut qr, err) } != SiftStatus::Ok {
        return false;
    }
    if qr.b[0] {
        let mut pr = SiftF2AsPgReq::sub(23).p(0, idx);
        let _ = unsafe { f2_ext_err(9, &mut pr, err) };
        return false;
    }
    let mut psr = SiftF2AsPgReq::sub(16)
        .p(0, idx)
        .p(1, base.cast_mut())
        .p(2, cols.cast_mut())
        .p(3, spec);
    if unsafe { f2_ext_err(9, &mut psr, err) } != SiftStatus::Ok || !psr.b[0] {
        return false;
    }
    let mut ctx = F2AsProjPickCtx {
        index: idx,
        base,
        cols,
        spec,
        all,
        rest,
        matched: false,
    };
    unsafe {
        proj_quar_guard(
            idx,
            2,
            (&raw mut ctx).cast(),
            c"could not be inspected during planning",
            err,
        ) && ctx.matched
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_am_pick(
    idx: *mut c_void,
    base: *const c_void,
    cols: *const c_void,
    spec: *mut c_void,
    all: f64,
    rest: *mut f64,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_proj_am_pick(idx, base, cols, spec, all, rest, eb);
            super::err_status(eb)
        });
    }
    r
}

pub(crate) unsafe fn f2_proj_am_source_err(
    ctx: *mut c_void,
    src: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let h: *const CSiftAggProjHost = unsafe { rd_off(ctx, 0) };
    let idx = unsafe { (*h).derived };
    let heap = if !unsafe { (*h).heap }.is_null() {
        unsafe { (*h).heap }
    } else {
        unsafe { (*h).rel }
    };
    let mut base = [0u8; 32];
    let mut br = SiftF2AsPgReq::sub(20)
        .p(0, heap)
        .p(1, idx)
        .p(2, unsafe { (*h).rel })
        .p(3, unsafe { (*h).store })
        .p(4, base.as_mut_ptr().cast());
    if unsafe { f2_ext_err(9, &mut br, err) } != SiftStatus::Ok {
        return false;
    }
    let mut ledger = [0u8; 296];
    let mut sc = F2AsProjSrcCtx {
        index: idx,
        base: base.as_ptr().cast(),
        ledger: ledger.as_mut_ptr().cast(),
        ready: false,
    };
    if !unsafe {
        proj_quar_guard(
            idx,
            3,
            (&raw mut sc).cast(),
            c"could not be opened during execution",
            err,
        )
    } || !sc.ready
    {
        return false;
    }
    let ln: c_int = unsafe { rd_off(ledger.as_ptr().cast(), 264) };
    let parts_arr = unsafe {
        f2_palloc_in(
            ptr::null_mut(),
            ln.max(1) as usize * size_of::<CSiftPartDesc>(),
            false,
            err,
        )
    }
    .cast::<CSiftPartDesc>();
    let links_arr = unsafe { f2_palloc_in(ptr::null_mut(), ln.max(1) as usize * 32, false, err) };
    if super::err_failed(err) {
        return false;
    }
    unsafe {
        ptr::write_bytes(src.cast::<u8>(), 0, 408);
        wr_off(src, 0, idx);
        wr_off(src, 344, parts_arr);
        wr_off(src, 344 + 16, links_arr);
    }
    let mut psr = SiftF2AsPgReq::sub(16)
        .p(0, idx)
        .p(1, base.as_mut_ptr().cast())
        .p(2, unsafe { ptr_off_mut(ctx, 8) })
        .p(3, unsafe { ptr_off_mut(src, 72) });
    if unsafe { f2_ext_err(9, &mut psr, err) } != SiftStatus::Ok || !psr.b[0] {
        return false;
    }
    let (_, rfr) = unsafe { f2_rel_fields(idx, false, err) };
    let name_bytes = unsafe { CStr::from_ptr(rfr.p[3].cast::<c_char>()).to_bytes() };
    let copy_n = name_bytes.len().min(63);
    unsafe {
        ptr::copy_nonoverlapping(name_bytes.as_ptr(), src.cast::<u8>().add(8), copy_n);
        *src.cast::<u8>().add(8 + copy_n) = 0;
    }
    let recs: *const u8 = unsafe { rd_off(ledger.as_ptr().cast(), 48) };
    let mut nlinks = 0 as c_int;
    let mut nparts = 0 as c_int;
    for i in 0..ln.max(0) as usize {
        let r = unsafe { recs.add(i * 384).cast::<c_void>() };
        let src_gen: u64 = unsafe { rd_off(r, 0) };
        let der_gen: u64 = unsafe { rd_off(r, 8) };
        let dv_gen: u64 = unsafe { rd_off(r, 16) };
        let ndead: u32 = unsafe { rd_off(r, 24) };
        let rflags: u32 = unsafe { rd_off(r, 28) };
        let ldst = unsafe { ptr_off_mut(links_arr, nlinks as usize * 32) };
        unsafe {
            wr_off(ldst, 0, src_gen);
            wr_off(ldst, 8, der_gen);
            wr_off(ldst, 16, dv_gen);
            wr_off(ldst, 24, ndead);
            wr_off(
                ldst,
                28,
                if (rflags & SIFT_DERIVED_HAS_WHERE_EXC) != 0 {
                    SIFT_PROJLINK_HAS_WHERE_EXC
                } else {
                    0u32
                },
            );
        }
        nlinks += 1;
        if der_gen != 0 {
            unsafe {
                *parts_arr.add(nparts as usize) = rd_off(r, 32);
            }
            nparts += 1;
        }
    }
    unsafe {
        wr_off(src, 344 + 8, nparts);
        wr_off(src, 344 + 24, nlinks);
        if nparts > 1 {
            core::slice::from_raw_parts_mut(parts_arr, nparts as usize).sort_by_key(|d| d.part_gen);
        }
    }
    let cols_n: c_int = unsafe { rd_off(ctx, 8) };
    let used =
        unsafe { f2_palloc_in(ptr::null_mut(), cols_n.max(1) as usize, false, err) }.cast::<bool>();
    if super::err_failed(err) {
        return false;
    }
    let mut pr: *mut c_void = ptr::null_mut();
    let mut pv = SiftF2AsPgReq::sub(10)
        .p(0, rfr.p[2])
        .p(1, (&raw mut pr).cast());
    let _ = unsafe { f2_ext_err(7, &mut pv, err) };
    let base_store: *const c_void = unsafe { rd_off(base.as_ptr().cast(), 8) };
    let base_leaf: *const c_int = unsafe { rd_off(base.as_ptr().cast(), 16) };
    let leaf_attno: *const i16 = unsafe { rd_off(base_store, 200) };
    let mut pbl = 0u64;
    let mut bit = -1;
    loop {
        bit = unsafe { bms_next_member(pr, bit) };
        if bit < 0 {
            break;
        }
        let att_idx = (bit + FIRST_LOW_INVALID_HEAP_ATTNO) as usize;
        let lf = unsafe { *base_leaf.add(att_idx) } as usize;
        pbl |= sift_cd_att_bit(unsafe { *leaf_attno.add(lf) });
    }
    let mut abl = pbl;
    unsafe {
        sift_proj_spec_uses(
            ptr_off_mut(src, 72).cast(),
            ptr_off_mut(ctx, 8).cast(),
            used,
        )
    };
    for i in 0..cols_n.max(0) as usize {
        if unsafe { *used.add(i) } {
            abl |= sift_cd_att_bit(unsafe { *leaf_attno.add(i) });
        }
    }
    let mut kbl = pbl;
    let snkeys: c_int = unsafe { rd_off(src, 72) };
    for k in 0..snkeys.max(0) as usize {
        let kl: i16 = unsafe { rd_off(src, 72 + 4 + k * 6) };
        kbl |= sift_cd_att_bit(unsafe { *leaf_attno.add(kl as usize) });
    }
    unsafe {
        wr_off(src, 376, abl);
        wr_off(src, 384, kbl);
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_am_source(ctx: *mut c_void, src: *mut c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = f2_proj_am_source_err(ctx, src, eb);
            super::err_status(eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_am_explain(
    idx: *mut c_void,
    es: *mut c_void,
    mut used: c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            if used < 0 {
                let mut qr = SiftF2AsPgReq::sub(24).p(0, idx);
                let _ = f2_ext_err(9, &mut qr, eb);
                if qr.b[0] {
                    used = 0;
                }
            }
            if used < 0 {
                let mut gr = SiftF2AsPgReq::sub(21).b(1, false).p(0, idx);
                let _ = f2_ext_err(9, &mut gr, eb);
                let g = gr.b[0];
                let mut ledger = [0u8; 296];
                let mut lr = SiftF2AsPgReq::sub(17)
                    .b(1, false)
                    .b(2, true)
                    .p(0, idx)
                    .p(2, ledger.as_mut_ptr().cast());
                let _ = f2_ext_err(9, &mut lr, eb);
                gr.b[1] = true;
                gr.b[0] = g;
                let _ = f2_ext_err(9, &mut gr, eb);
                let ln: c_int = rd_off(ledger.as_ptr().cast(), 264);
                let recs: *const u8 = rd_off(ledger.as_ptr().cast(), 48);
                used = 0;
                for i in 0..ln.max(0) as usize {
                    let dg: u64 = rd_off(recs.add(i * 384).cast(), 8);
                    if dg != 0 {
                        used += 1;
                    }
                }
            }
            let (_, rfr) = unsafe { f2_rel_fields(idx, false, eb) };
            let mut er = SiftF2AsPgReq::sub(25).i(1, used).p(0, rfr.p[3]).p(1, es);
            f2_ext_err(9, &mut er, eb)
        });
    }
}

unsafe fn f2as_cov_proj_base(
    rel: *mut c_void,
    req: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const c_char {
    let col_am = unsafe { (*sift_catalog()).col_am };
    let v2_major = unsafe { sift_col_v2_ops.major };
    let list = unsafe { f2_rel_index_list(rel, err) };
    for i in 0..unsafe { sift_r3_pg_list_len(list) } {
        let ix = unsafe { sift_r3_pg_list_nth(list, i) };
        let (st, ir) = unsafe { f2_ext1(6, 2, ix, err) };
        if st != SiftStatus::Ok {
            return ptr::null();
        }
        if ir.u32s[1] != col_am || !ir.b[2] || ir.b[0] {
            continue;
        }
        let mut er = SiftF2AsPgReq::sub(8).u(0, ir.u32s[0]);
        if unsafe { f2_op_err(3, &mut er, err) } != SiftStatus::Ok
            || er.i32s[1] != i32::from(v2_major)
        {
            continue;
        }
        let mut at = ptr::null_mut();
        let keys = ir.p[1].cast::<i16>();
        for k in 0..ir.i32s[1].max(0) as usize {
            let kv = i32::from(unsafe { *keys.add(k) });
            if kv > 0 {
                at = unsafe { sift_r3_pg_bms_add(ptr::null_mut(), at, kv, err) };
            }
        }
        if unsafe { bms_is_subset(req, at) } {
            let mut nr = SiftF2AsPgReq::sub(10).i(1, 0).u(0, ir.u32s[0]);
            let _ = unsafe { f2_ext_err(5, &mut nr, err) };
            return nr.p[1].cast();
        }
    }
    ptr::null()
}

pub unsafe fn sift_r3_pg_proj_index_advice(
    root: *mut c_void,
    rel: *mut c_void,
    table: u32,
    err: *mut SiftErrBuf,
) {
    let mut rtr = SiftF2AsPgReq::sub(3).p(0, root);
    let mut relr = SiftF2AsPgReq::sub(1).p(0, rel);
    if unsafe { f2_ext_err(6, &mut rtr, err) } != SiftStatus::Ok
        || unsafe { f2_ext_err(6, &mut relr, err) } != SiftStatus::Ok
    {
        return;
    }
    let qpk = rtr.p[1];
    let npk = unsafe { sift_r3_pg_list_len(qpk) };
    let max_k = unsafe { cbs_ext().i32s[2] };
    if npk > max_k {
        return;
    }
    let mut keys = String::new();
    let mut req: *mut c_void = ptr::null_mut();
    for i in 0..npk {
        let pk = unsafe { sift_r3_pg_list_nth(qpk, i) };
        let mut pkr = SiftF2AsPgReq::sub(4).p(0, pk);
        if unsafe { f2_ext_err(6, &mut pkr, err) } != SiftStatus::Ok {
            return;
        }
        if unsafe { sift_r3_pg_list_len(pkr.p[1]) } != 1 || pkr.p[2].is_null() {
            return;
        }
        let mut vr = SiftF2AsPgReq::sub(0).p(0, pkr.p[2]);
        if unsafe { f2_ext_err(6, &mut vr, err) } != SiftStatus::Ok
            || vr.i32s[1] != 3
            || vr.u32s[0] != relr.u32s[0]
            || vr.i32s[2] <= 0
            || !unsafe { sift_derived_proj_orderable(vr.u32s[2], pkr.u32s[0]) }
        {
            return;
        }
        let mut fr = SiftF2AsPgReq::sub(0).i(1, 9).u(0, vr.u32s[2]);
        if unsafe { f2_ext_err(5, &mut fr, err) } != SiftStatus::Ok || pkr.u32s[1] != fr.u32s[1] {
            return;
        }
        let anr_p = unsafe { f2_cat_name(1, table, vr.i32s[2], ptr::null_mut(), err) };
        let mut anr = SiftF2AsPgReq::default();
        anr.p[1] = anr_p;
        let mut qir = SiftF2AsPgReq::sub(10).i(1, 2).p(0, anr.p[1]);
        let _ = unsafe { f2_ext_err(5, &mut qir, err) };
        let qn = unsafe { CStr::from_ptr(qir.p[1].cast::<c_char>()).to_string_lossy() };
        if !keys.is_empty() {
            keys.push_str(", ");
        }
        keys.push_str(&qn);
        if pkr.b[0] {
            keys.push_str(" DESC");
        }
        keys.push_str(if pkr.b[1] {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        });
        req = unsafe { sift_r3_pg_bms_add(ptr::null_mut(), req, vr.i32s[2], err) };
    }
    if qpk.is_null() && !rtr.p[2].is_null() {
        let bri = relr.p[3];
        let nb = unsafe { sift_r3_pg_list_len(bri) };
        for i in 0..nb {
            let ri = unsafe { sift_r3_pg_list_nth(bri, i) };
            let mut cr = SiftF2AsPgReq::sub(5).p(0, ri);
            let _ = unsafe { f2_ext_err(6, &mut cr, err) };
            let mut ocr = SiftF2AsPgReq::sub(10).p(0, cr.p[1]);
            if unsafe { f2_ext_err(8, &mut ocr, err) } != SiftStatus::Ok || ocr.p[1].is_null() {
                continue;
            }
            let (_, vr) = unsafe { f2_ext1(6, 0, ocr.p[1], err) };
            if vr.u32s[0] != relr.u32s[0]
                || vr.i32s[2] <= 0
                || !unsafe { sift_derived_proj_orderable(vr.u32s[2], vr.u32s[3]) }
            {
                continue;
            }
            let fr_oid = unsafe { f2_type_oid(9, vr.u32s[2], ptr::null_mut(), err) };
            let mut fr = SiftF2AsPgReq::default();
            fr.u32s[1] = fr_oid;
            let sr_st = unsafe { f2_op_strat(ocr.u32s[0], fr.u32s[1], err) };
            let mut sr = SiftF2AsPgReq::default();
            sr.i32s[1] = sr_st;
            if sr.i32s[1] == 0 {
                continue;
            }
            let mut sgl = SiftF2AsPgReq::sub(4).i(1, vr.i32s[2]);
            let _ = unsafe { f2_op_err(1, &mut sgl, err) };
            if !unsafe { f2as_cov_proj_base(rel, sgl.p[0], err) }.is_null()
                || unsafe { get_rel_relam(table) == (*sift_catalog()).tbl_am }
            {
                let anr_p = unsafe { f2_cat_name(1, table, vr.i32s[2], ptr::null_mut(), err) };
                let mut anr = SiftF2AsPgReq::default();
                anr.p[1] = anr_p;
                let mut qir = SiftF2AsPgReq::sub(10).i(1, 2).p(0, anr.p[1]);
                let _ = unsafe { f2_ext_err(5, &mut qir, err) };
                keys.push_str(&unsafe {
                    CStr::from_ptr(qir.p[1].cast::<c_char>()).to_string_lossy()
                });
                req = unsafe { sift_r3_pg_bms_add(ptr::null_mut(), req, vr.i32s[2], err) };
                break;
            }
        }
    }
    if keys.is_empty() {
        return;
    }
    let is_tbl = unsafe { get_rel_relam(table) == (*sift_catalog()).tbl_am };
    let base = if is_tbl {
        ptr::null()
    } else {
        unsafe { f2as_cov_proj_base(rel, req, err) }
    };
    if !is_tbl && base.is_null() {
        return;
    }
    let mut qr = SiftF2AsPgReq::sub(10).i(1, 3).u(0, table);
    let _ = unsafe { f2_ext_err(5, &mut qr, err) };
    let tq = unsafe { CStr::from_ptr(qr.p[1].cast::<c_char>()).to_string_lossy() };
    let base_clause = if !base.is_null() {
        let mut ql = SiftF2AsPgReq::sub(10).i(1, 4).p(0, base.cast_mut().cast());
        let _ = unsafe { f2_ext_err(5, &mut ql, err) };
        format!(", base = {}", unsafe {
            CStr::from_ptr(ql.p[1].cast::<c_char>()).to_string_lossy()
        })
    } else {
        String::new()
    };
    let ddl = CString::new(format!(
        "CREATE INDEX ON {tq} USING sift_proj ({keys}) WITH (include = 'explicit'{base_clause})"
    ))
    .unwrap_or_default();
    let mut adv = SiftF2AsPgReq::sub(26)
        .u(0, table)
        .i64v(0, relr.f64s[0] as i64)
        .p(0, ddl.as_ptr().cast_mut().cast());
    let _ = unsafe { f2_ext_err(9, &mut adv, err) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_index_advice(
    root: *mut c_void,
    rel: *mut c_void,
    table: u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_pg_proj_index_advice(root, rel, table, eb);
            super::err_status(eb)
        });
    }
}
