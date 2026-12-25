#![allow(unused_imports)]
//! Rust port of direct datum, hybrid scan, preagg cover, two_preagg_ctx, and
//! callback helpers previously in `src/host_pg/f2_agg_pg_f2as.c` / `_ord.c` / `_scan.c` / `_sink.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{SAGG_C_I32, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64};
use sift_abi::col::{SIFT_COLT_NUMERIC, SIFT_COLTAG_JNULL, SIFT_COLTAG_WIDE_BLOB};
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::pg_bridge_a::{sift_f2as_pg_mcxt_delete, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use super::pg_leaf::CF2Batch;
use super::pg_req::{
    SiftF2AsPgReq, cbs_main, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1, f2_ext2,
    f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_aligned,
    f2_palloc_in, f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open,
    f2_slot_op, f2_type_oid, ptr_off_mut, rd_off, wr_off,
};
use super::trampolines::{
    sift_f2_scan_sink_maybe, sift_f2_scan_survey, sift_f2_store_bind_quals,
    sift_f2_store_compile_quals,
};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants_part;
use crate::f2d_storage_ffi::abi::{CColDef, CColValue};
use crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin;
use crate::f2e_f2agg_ffi::colstat::{sift_agg_vis_init, sift_agg_vis_trusted};
use crate::f2e_f2agg_ffi::preagg_elem_month::plan::sift_agg_preagg_star_vec_type;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_bridge::{sift_f2_scan_set_ext_preds, sift_f2_scan_set_heap_decide};
use crate::flip5_agg_exec::gather::sift_gather_width;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_month_unit_stride;
use crate::r3_core_ffi::core_entry_pg_ops::sift_catalog;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_two_core_ffi::spine::{
    two_preagg_find_month_leaf, two_preagg_joins_ok,
};
use crate::r3_f2as_ffi::agg_two_fold_ffi::par_batch::two_preagg_batch_init;
use crate::r3_f2as_ffi::scan_fetch_part::sift_f2_scan_set_bridge;

const SIFT_PREAGG_PART: c_int = 0;
const SIFT_PREAGG_GRANULE: c_int = 1;
const SIFT_PREAGG_UNIT_WHOLE_PART: c_int = 1;
const SIFT_PREAGG_UNIT_SINGLE_GRAN: c_int = 3;
const SIFT_GVIS_SETTLED: c_int = 1;
const SIFT_PART_ID_ANY: u32 = u32::MAX;
const SIFT_MUNIT_MONTH: c_int = 0;
const SAGG_J_RANGE_SMALL: c_int = 5;
const STWO_KEY_NONE: u8 = 0;
const STWO_KEY_ELEM: u8 = 1;
const STWO_KEY_RDIM_PAY: u8 = 2;
const STWO_KEY_DIM: u8 = 6;
const STWO_KEY_JEXPR: u8 = 7;
const STWO_KEY_DERIVE: u8 = 8;
const STWO_KEY_CONST: u8 = 9;
const STWO_KEY_SPINE: u8 = 10;
const SIFT_VEC_PAD: usize = 64;
const SIFT_VEC_ALIGN: usize = 64;

use crate::f2e_f2agg_ffi::leaf_f2e::g3_two_a::sift_f2pg_two_sort_stored;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn MemoryContextReset(cx: *mut HostMemCtx);
    fn RecoveryInProgress() -> bool;
    fn sift_agg_key_generic(spec: *const c_void, col: *const c_void) -> bool;
    fn two_preagg_spine_init(ctx: *mut c_void) -> bool;
    fn two_preagg_spine_close(ctx: *mut c_void);
    fn two_preagg_scratch_vec(etype: c_int) -> CSiftVec;
    fn two_preagg_alloc_key_vec(ctx: *mut c_void, i: c_int, typid: u32);
    fn two_preagg_const_keys(ctx: *mut c_void);
    fn two_preagg_open_stored(ctx: *mut c_void);
    fn two_preagg_close_stored(ctx: *mut c_void);
    fn two_preagg_try_granule(arg: *mut c_void, o: *const c_void) -> bool;
    fn two_preagg_batch_flush(arg: *mut c_void);
    fn sift_agg_par_end(par: *mut c_void);
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}

/* ---- Preagg cover parts, elem_distinct, two_preagg_ctx ---- */

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_preagg_cover_parts(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    router: *const c_void,
    stored: *mut c_void,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        *skip_out = ptr::null();
        *nskip_out = 0;
    }
    if stored.is_null() {
        return ptr::null();
    }
    let mut snr = SiftF2AsPgReq::sub(2).p(0, snap);
    if unsafe { f2_ext_err(2, &mut snr, err) } != SiftStatus::Ok || snr.b[1] || !snr.b[0] {
        return ptr::null();
    }
    let nstored = unsafe { sift_r3_pg_list_len(stored) };
    let mut has_part_stored = false;
    for i in 0..nstored {
        let s = unsafe { sift_r3_pg_list_nth(stored, i) };
        let rej: bool = unsafe { rd_off(s, 7714) };
        let gran: c_int = unsafe { rd_off(s, 376) };
        if !rej && gran == SIFT_PREAGG_PART {
            has_part_stored = true;
        }
    }
    if !has_part_stored {
        return ptr::null();
    }
    let mut pr = SiftF2AsPgReq::sub(2).p(0, base);
    if unsafe { f2_op_err(4, &mut pr, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    if !unsafe { RecoveryInProgress() } && pr.b[0] {
        let mut fl = SiftF2AsPgReq::sub(0).p(0, base);
        if unsafe { f2_op_err(4, &mut fl, err) } != SiftStatus::Ok {
            return ptr::null();
        }
    }
    if unsafe { f2_op_err(4, &mut pr, err) } != SiftStatus::Ok || pr.b[0] {
        return ptr::null();
    }
    let cur_cx = unsafe { f2_cur_mcxt() };
    let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, base).p(2, cur_cx);
    if unsafe { f2_op_err(4, &mut pgr, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let mut plan = pgr.p[3];
    let mut store = ptr::null_mut();
    if heap == base {
        let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
        if unsafe { f2_op_err(3, &mut sr, err) } != SiftStatus::Ok {
            return ptr::null();
        }
        store = sr.p[1];
        let mut svr = SiftF2AsPgReq::sub(10)
            .b(0, true)
            .p(0, base)
            .p(1, store)
            .p(2, cur_cx)
            .p(4, plan);
        if unsafe { f2_op_err(4, &mut svr, err) } != SiftStatus::Ok {
            return ptr::null();
        }
        plan = svr.p[3];
    }
    let mut vp = [0u8; 24]; // SiftPreaggVisibleParts
    let mut vpr = SiftF2AsPgReq::sub(20)
        .p(0, heap)
        .p(1, base)
        .p(2, snap)
        .p(3, (&raw mut plan).cast())
        .p(4, vp.as_mut_ptr().cast());
    if unsafe { f2_op_err(11, &mut vpr, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let nclean: c_int = unsafe { rd_off(vp.as_ptr().cast(), 16) };
    if nclean <= 0 || plan.is_null() {
        return ptr::null();
    }
    let schema: *mut c_void = if heap == base {
        unsafe { rd_off(store, 136) }
    } else {
        let mut cr = SiftF2AsPgReq::sub(1).b(0, false).p(0, base);
        if unsafe { f2_op_err(3, &mut cr, err) } != SiftStatus::Ok {
            return ptr::null();
        }
        unsafe { rd_off(cr.p[1], 8) }
    };
    let skipped =
        unsafe { f2_palloc_in(ptr::null_mut(), nclean as usize * 8, false, err) }.cast::<u64>();
    if super::err_failed(err) {
        return ptr::null();
    }
    let scratch = unsafe { f2_mcxt_create(0, cur_cx, c"sift preagg whole part", err) };
    if super::err_failed(err) {
        return ptr::null();
    }
    let clean_arr: *const *const c_void = unsafe { rd_off(vp.as_ptr().cast(), 0) };
    let bloom_arr: *const u64 = unsafe { rd_off(vp.as_ptr().cast(), 8) };
    let mut nskip = 0 as c_int;
    for i in 0..nclean as usize {
        let desc = unsafe { *clean_arr.add(i) };
        let part_gen: u64 = unsafe { rd_off(desc, 0) };
        if !router.is_null() && !unsafe { sift_scope_router_wants_part(router.cast(), part_gen) } {
            continue;
        }
        let part_cd = unsafe { *bloom_arr.add(i) };
        let mut has_rec = false;
        for j in 0..nstored {
            let s = unsafe { sift_r3_pg_list_nth(stored, j) };
            let rej: bool = unsafe { rd_off(s, 7714) };
            let gran: c_int = unsafe { rd_off(s, 376) };
            let abloom: u64 = unsafe { rd_off(s, 320) };
            if rej || gran != SIFT_PREAGG_PART || (part_cd & abloom) != 0 {
                continue;
            }
            let mut ur = SiftF2AsPgReq::sub(21).p(0, s).p(1, desc.cast_mut());
            if unsafe { f2_op_err(11, &mut ur, err) } != SiftStatus::Ok {
                unsafe { sift_f2as_pg_mcxt_delete(scratch.cast(), err) };
                return ptr::null();
            }
            if ur.i32s[1] == SIFT_PREAGG_UNIT_WHOLE_PART
                || ur.i32s[1] == SIFT_PREAGG_UNIT_SINGLE_GRAN
            {
                has_rec = true;
                break;
            }
        }
        if !has_rec {
            continue;
        }
        unsafe { MemoryContextReset(scratch.cast()) };
        let old = unsafe { f2_mcxt_switch(scratch) };
        let mut por = SiftF2AsPgReq::sub(8)
            .b(0, true)
            .u(0, SIFT_PART_ID_ANY)
            .p(0, base)
            .p(1, desc.cast_mut())
            .p(2, if heap == base { store } else { ptr::null_mut() });
        let st = unsafe { f2_op_err(5, &mut por, err) };
        let _ = unsafe { f2_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            unsafe { sift_f2as_pg_mcxt_delete(scratch.cast(), err) };
            return ptr::null();
        }
        let mut cd_filter = [0u8; 40];
        unsafe { wr_off(cd_filter.as_mut_ptr().cast(), 8, part_cd) };
        let mut offer = [0u8; 168];
        let op = offer.as_mut_ptr().cast::<c_void>();
        unsafe {
            wr_off(op, 0, base);
            wr_off(op, 8, por.p[3]);
            wr_off(op, 16, desc);
            wr_off(op, 24, schema);
            wr_off(op, 32, 0u32);
            wr_off(
                op,
                120,
                if part_cd != 0 {
                    cd_filter.as_ptr().cast::<c_void>()
                } else {
                    ptr::null()
                },
            );
            wr_off(op, 56, snap);
            wr_off(op, 144, SIFT_GVIS_SETTLED);
        }
        let mut fr = SiftF2AsPgReq::sub(3)
            .p(0, fold_fn.cast_mut())
            .p(1, arg)
            .p(2, op);
        if unsafe { f2_ext_err(10, &mut fr, err) } != SiftStatus::Ok {
            unsafe { sift_f2as_pg_mcxt_delete(scratch.cast(), err) };
            return ptr::null();
        }
        if fr.b[0] {
            unsafe { *skipped.add(nskip as usize) = part_gen };
            nskip += 1;
        }
    }
    unsafe { sift_f2as_pg_mcxt_delete(scratch.cast(), err) };
    if nskip <= 0 {
        return ptr::null();
    }
    unsafe {
        *skip_out = skipped;
        *nskip_out = nskip;
    }
    plan
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_preagg_cover_parts(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    router: *const c_void,
    stored: *mut c_void,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
) -> *const c_void {
    let mut r = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_preagg_cover_parts(
                heap, base, snap, router, stored, skip_out, nskip_out, fold_fn, arg, eb,
            );
            super::err_status(eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_has_elem_distinct(rel: *mut c_void) -> bool {
    let am = unsafe { (*sift_catalog()).preagg_am };
    if am == 0 {
        return false;
    }
    let mut found = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut rr = SiftF2AsPgReq::sub(1).p(0, rel);
            if f2_ext_err(6, &mut rr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let idxlist = rr.p[1];
            let n = sift_r3_pg_list_len(idxlist);
            for i in 0..n {
                let ix = sift_r3_pg_list_nth(idxlist, i);
                let mut ir = SiftF2AsPgReq::sub(2).p(0, ix);
                if f2_ext_err(6, &mut ir, eb) != SiftStatus::Ok {
                    return super::err_status(eb);
                }
                if ir.u32s[1] != am {
                    continue;
                }
                let idx = unsafe { f2_rel_open(1, ir.u32s[0], 1, eb) };
                if idx.is_null() {
                    return super::err_status(eb);
                }
                let (_, rfr) = unsafe { f2_rel_fields(idx, false, eb) };
                let opt = rfr.p[4];
                let mut has_dist = false;
                if !opt.is_null() {
                    let u_off: i32 = rd_off(opt, 56);
                    let m_off: i32 = rd_off(opt, 48);
                    if u_off > 0 && m_off > 0 {
                        let u_str = CStr::from_ptr(opt.cast::<c_char>().add(u_off as usize))
                            .to_string_lossy();
                        let m_str = CStr::from_ptr(opt.cast::<c_char>().add(m_off as usize))
                            .to_string_lossy();
                        if !u_str.eq_ignore_ascii_case("none")
                            && (m_str.contains("distinct") || m_str.contains("DISTINCT"))
                        {
                            has_dist = true;
                        }
                    }
                }
                let _ = unsafe { f2_rel_close(1, idx, 1, eb) };
                if has_dist {
                    found = true;
                    break;
                }
            }
            super::err_status(eb)
        });
    }
    found
}

#[inline]
fn agg_class_i32(typid: u32) -> bool {
    matches!(typid, 21 | 23 | 1082) // INT2OID, INT4OID, DATEOID
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_two_preagg_ctx_init(
    ctx: *mut c_void,
    u: *mut c_void,
    outer_spec: *const c_void,
    outer_group: *mut c_void,
    plan: *const c_void,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { ptr::write_bytes(ctx.cast::<u8>(), 0, 123_360) };
    let inner_ext: *const c_void = unsafe { rd_off(inner_spec, 6904) };
    let elem_gleaf: c_int = unsafe { rd_off(inner_ext, 10_508) };
    let elem_fn: c_int = unsafe { rd_off(inner_ext, 10_496) };
    if elem_gleaf < 0
        || !crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_fn_ok(elem_fn as u32)
        || !unsafe {
            crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells(outer_group.cast())
        }
    {
        return false;
    }
    let outer_nkeys: c_int = unsafe { rd_off(outer_spec, 104) };
    let outer_keys: *const c_void = unsafe { rd_off(outer_spec, 112) };
    let month_kidx: c_int = unsafe { rd_off(plan, 144) };
    for i in 0..outer_nkeys.max(0) as usize {
        let ke: c_int = unsafe { rd_off(plan, 16 + i * 4) };
        let kcol = unsafe { outer_keys.cast::<u8>().add(i * 44).cast::<c_void>() };
        if ke < 0 && (i as c_int) != month_kidx && unsafe { sift_agg_key_generic(outer_spec, kcol) }
        {
            let kind: u8 = if ext.is_null() {
                STWO_KEY_NONE
            } else {
                unsafe { rd_off(ext, 4268 + i * 20) }
            };
            if !matches!(
                kind,
                STWO_KEY_JEXPR | STWO_KEY_DERIVE | STWO_KEY_DIM | STWO_KEY_SPINE | STWO_KEY_CONST
            ) {
                return false;
            }
        }
    }
    let mut uo = SiftF2AsPgReq::sub(8)
        .i(1, nkeys)
        .p(0, u)
        .p(1, inner_spec.cast_mut())
        .p(2, inner_group)
        .p(3, heap)
        .p(4, index)
        .p(5, keys)
        .p(6, snap)
        .p(7, stats)
        .p(8, star);
    if unsafe { f2_op_err(12, &mut uo, err) } != SiftStatus::Ok {
        return false;
    }
    let where_empty: bool = unsafe { rd_off(u, 12_371) };
    let where_preds: bool = unsafe { rd_off(u, 12_370) };
    let ext_where: *const c_void = unsafe { rd_off(inner_ext, 11_528) };
    if where_empty
        || (!ext_where.is_null() && !where_preds)
        || !unsafe { two_preagg_joins_ok(ctx.cast(), u.cast(), plan.cast(), ext.cast()) }
    {
        unsafe { wr_off(u, 296, ptr::null_mut::<c_void>()) };
        let mut uc = SiftF2AsPgReq::sub(9).p(0, u);
        let _ = unsafe { f2_op_err(12, &mut uc, err) };
        return false;
    }
    unsafe {
        wr_off(ctx, 8, u);
        wr_off(ctx, 16, outer_spec);
        wr_off(ctx, 24, outer_group);
        wr_off(ctx, 32, plan);
        wr_off(ctx, 40, ext);
        wr_off(ctx, 48, inner_spec);
        wr_off(ctx, 6568, shared);
        wr_off(ctx, 72, -1 as c_int);
        wr_off(ctx, 76, -1 as c_int);
        let ml = two_preagg_find_month_leaf(u.cast(), ext.cast());
        wr_off(ctx, 80, ml);
        let has_month = !ext.is_null() && rd_off::<bool>(ext, 5072);
        let mshifted = !ext.is_null() && rd_off::<bool>(ext, 5073);
        let munit: c_int = if ext.is_null() { 0 } else { rd_off(ext, 5076) };
        if has_month && (mshifted || munit != SIFT_MUNIT_MONTH) {
            wr_off(ctx, 88, sift_agg_month_unit_stride(munit as u32));
            wr_off(ctx, 96, DATEOID);
            wr_off(ctx, 100, true);
        } else {
            let in_nkeys: c_int = rd_off(inner_spec, 104);
            let in_keys: *const c_void = rd_off(inner_spec, 112);
            let nbins: c_int = rd_off(inner_spec, 5836);
            for i in 0..in_nkeys.max(0) {
                let mut found_b: Option<usize> = None;
                for b in 0..nbins.max(0) as usize {
                    let bk: c_int = rd_off(inner_spec, 5840 + b * 32);
                    if bk == i {
                        found_b = Some(b);
                        break;
                    }
                }
                if let Some(b) = found_b {
                    let stride: i64 = rd_off(inner_spec, 5840 + b * 32 + 8);
                    let dsrc: bool = rd_off(inner_spec, 5840 + b * 32 + 24);
                    let tid: u32 = rd_off(in_keys, (i as usize) * 44 + 4);
                    wr_off(ctx, 88, stride);
                    wr_off(ctx, 96, tid);
                    wr_off(ctx, 100, dsrc);
                    break;
                }
            }
        }
        let ux: *const c_void = rd_off(u, 16);
        let ndims: c_int = rd_off(ux, 0);
        let upipe: *const c_void = rd_off(u, 384);
        let ucols: *const c_void = rd_off(u, 9288);
        for d in 0..ndims.max(0) as usize {
            let mode: c_int = rd_off(ux, 8 + d * 600);
            if mode == SAGG_J_RANGE_SMALL {
                let fslot0: c_int = rd_off(upipe, 508 + d * 32); // SIFT_STAR_MAX_KEYS=8 * 4=32
                let leaf: c_int = rd_off(ucols, (fslot0 as usize) * 104);
                wr_off(ctx, 72, d as c_int);
                wr_off(ctx, 76, leaf);
                break;
            }
        }
    }
    if !unsafe { two_preagg_spine_init(ctx) } {
        unsafe {
            two_preagg_spine_close(ctx);
            wr_off(u, 296, ptr::null_mut::<c_void>());
        }
        let mut uc = SiftF2AsPgReq::sub(9).p(0, u);
        let _ = unsafe { f2_op_err(12, &mut uc, err) };
        return false;
    }
    let npred: c_int = unsafe { rd_off(u, 43_368) };
    if npred > 0 {
        let mut psr = SiftF2AsPgReq::sub(17).i(1, 7).i(2, npred);
        if unsafe { f2_op_err(12, &mut psr, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { wr_off(ctx, 2952, psr.p[1]) };
    }
    let nel: c_int = unsafe { rd_off(u, 9300) };
    for c in 0..nel.max(0) as usize {
        let etype: c_int = unsafe { rd_off(u, 9328 + 140 + c * 4) };
        let sv = unsafe { two_preagg_scratch_vec(etype) };
        unsafe { wr_off(ctx, 2976 + c * 64, sv) };
    }
    let cur_cx = unsafe { f2_cur_mcxt() };
    let upipe: *const c_void = unsafe { rd_off(u, 384) };
    let rdim: c_int = unsafe { rd_off(ctx, 72) };
    for i in 0..outer_nkeys.max(0) as usize {
        let c: c_int = unsafe { rd_off(plan, 16 + i * 4) };
        let kind: u8 = if ext.is_null() {
            STWO_KEY_NONE
        } else {
            unsafe { rd_off(ext, 4268 + i * 20) }
        };
        let ktypid: u32 = unsafe { rd_off(outer_keys, i * 44 + 4) };
        unsafe { wr_off(ctx, 520 + i * 4, -1 as c_int) };
        if (i as c_int) == month_kidx
            || (!ext.is_null()
                && kind != STWO_KEY_NONE
                && kind != STWO_KEY_ELEM
                && kind != STWO_KEY_RDIM_PAY)
        {
            unsafe { two_preagg_alloc_key_vec(ctx, i as c_int, ktypid) };
        } else if c < 0 {
            let pay = -1 - c;
            let dim: *const c_void = unsafe { rd_off(upipe, 56 + (rdim as usize) * 8) };
            let vt = unsafe { sift_agg_preagg_star_vec_type(dim.cast(), pay) };
            let rval = unsafe { f2_palloc_in(ptr::null_mut(), SIFT_VEC_WORDS * 8, true, err) };
            let w = sift_gather_width(vt as u32);
            let data = unsafe {
                f2_palloc_aligned(
                    cur_cx,
                    SIFT_VEC_LEN * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                    err,
                )
            };
            if super::err_failed(err) {
                return false;
            }
            unsafe {
                wr_off(ctx, 520 + i * 4, pay);
                wr_off(ctx, 2696 + i * 8, rval);
                let rv = ptr_off_mut(ctx, 648 + i * 64);
                ptr::write_bytes(rv.cast::<u8>(), 0, 64);
                wr_off(rv, 0, data);
                wr_off(rv, 8, rval);
                wr_off(rv, 27, true);
                wr_off(rv, 28, vt);
                wr_off(ctx, 6048 + i * 8, rv);
            }
        } else {
            let ev_type: c_int = unsafe { rd_off(ctx, 2976 + (c as usize) * 64 + 28) };
            if agg_class_i32(ktypid) && ev_type as u32 == SVEC_I64 {
                unsafe { two_preagg_alloc_key_vec(ctx, i as c_int, ktypid) };
            } else {
                unsafe {
                    wr_off(
                        ctx,
                        6048 + i * 8,
                        ptr_off_mut(ctx, 2976 + (c as usize) * 64),
                    )
                };
            }
        }
    }
    unsafe { two_preagg_const_keys(ctx) };
    let dv_data = unsafe {
        f2_palloc_aligned(
            cur_cx,
            SIFT_VEC_LEN * 16 + SIFT_VEC_PAD,
            SIFT_VEC_ALIGN,
            0,
            err,
        )
    };
    let nvec = (unsafe { super::pg_bridge_a2::sift_f2as_pg_agg_spec_fvec(outer_spec) }
        + unsafe { rd_off::<c_int>(outer_spec, 200) })
    .max(1) as usize;
    let naggs: c_int = unsafe { rd_off(outer_spec, 120) };
    let argvec = unsafe { f2_palloc_in(ptr::null_mut(), nvec * 8, true, err) };
    let acc = unsafe {
        f2_palloc_in(
            ptr::null_mut(),
            SIFT_VEC_LEN * naggs.max(1) as usize * 32,
            false,
            err,
        )
    };
    let pcx = unsafe { f2_mcxt_create(0, cur_cx, c"sift agg two preagg part", err) };
    let part_cx = unsafe { f2_mcxt_create(0, cur_cx, c"sift agg two preagg base", err) };
    let payload_cx = unsafe { f2_mcxt_create(0, cur_cx, c"sift agg two preagg payload", err) };
    let gcx = unsafe { f2_mcxt_create(0, cur_cx, c"sift agg two preagg batch", err) };
    let gscx = unsafe { f2_mcxt_create(0, gcx, c"sift agg two preagg granule", err) };
    let list_bind = unsafe { f2_palloc_aligned(cur_cx, 72, 64, 2, err) }; // MCXT_ALLOC_ZERO == 2? use zeroed manually!
    if super::err_failed(err) {
        return false;
    }
    unsafe {
        let dvp = ptr_off_mut(ctx, 6304);
        ptr::write_bytes(dvp.cast::<u8>(), 0, 64);
        wr_off(dvp, 0, dv_data);
        wr_off(dvp, 26, true);
        wr_off(dvp, 27, true);
        wr_off(ctx, 6368, argvec);
        wr_off(ctx, 6392, acc);
        wr_off(ctx, 6400, pcx);
        wr_off(ctx, 6408, part_cx);
        wr_off(ctx, 6416, payload_cx);
        wr_off(ctx, 6536, gcx);
        wr_off(ctx, 6544, gscx);
        wr_off(u, 43_448, router);
    }
    let mut mr = SiftF2AsPgReq::sub(17)
        .i(1, 8)
        .p(0, unsafe { ptr_off_mut(ctx, 6424) });
    if unsafe { f2_op_err(12, &mut mr, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        ptr::write_bytes(list_bind.cast::<u8>(), 0, 72);
        wr_off(list_bind, 0, u);
        wr_off(list_bind, 8, ext);
        wr_off(list_bind, 16, gcx);
        wr_off(list_bind, 64, ptr_off_mut(ctx, 6424));
        wr_off(ctx, 20_832, list_bind);
    }
    if !shared.is_null() || !shared_stored.is_null() {
        let mut noted = false;
        let veto: *const c_void = unsafe { rd_off(inner_spec, 25_968) };
        let ns = unsafe { sift_r3_pg_list_len(shared_stored) };
        let mut out_list: *mut c_void = ptr::null_mut();
        let mut sgran = false;
        for i in 0..ns {
            let s = unsafe { sift_r3_pg_list_nth(shared_stored, i) };
            let sidx: *mut c_void = unsafe { rd_off(s, 0) };
            let (_, rfr) = unsafe { f2_rel_fields(sidx, false, err) };
            let mut vetoed = false;
            let nv = unsafe { sift_r3_pg_list_len(veto) };
            for vi in 0..nv {
                let ent = unsafe { sift_r3_pg_list_nth(veto, vi) };
                let oid_node = unsafe { sift_r3_pg_list_nth(ent, 0) };
                let e_oid: i32 = unsafe { rd_off(oid_node, 4) }; // Integer.ival
                if e_oid as u32 == rfr.u32s[0] {
                    vetoed = true;
                    break;
                }
            }
            if vetoed {
                continue;
            }
            let mut ar = SiftF2AsPgReq::sub(0).p(0, out_list).p(1, s);
            if unsafe { f2_op_err(1, &mut ar, err) } != SiftStatus::Ok {
                return false;
            }
            out_list = ar.p[0];
            let gran: c_int = unsafe { rd_off(s, 376) };
            sgran |= gran == SIFT_PREAGG_GRANULE;
            let att: bool = unsafe { rd_off(s, 7718) };
            if att {
                #[cfg(feature = "testing")]
                unsafe {
                    sift_preagg_read_stats[10] += 1; // stored_reuses at offset 80 = idx 10
                }
            } else if !noted {
                let mut nr = SiftF2AsPgReq::sub(23).p(0, s);
                let _ = unsafe { f2_op_err(11, &mut nr, err) };
                noted = true;
            }
            unsafe { wr_off(s, 7718, true) };
        }
        unsafe {
            wr_off(ctx, 20_744, out_list);
            wr_off(ctx, 20_824, sgran);
            sift_f2pg_two_sort_stored(ctx.cast(), err);
            wr_off(ctx, 20_752, true);
        }
    } else {
        unsafe { two_preagg_open_stored(ctx) };
    }
    unsafe {
        two_preagg_batch_init(ctx.cast());
        wr_off(
            u,
            43_416,
            two_preagg_try_granule as *const () as *const c_void,
        );
        wr_off(
            u,
            43_424,
            two_preagg_batch_flush as *const () as *const c_void,
        );
        wr_off(u, 43_432, ctx);
    }
    true
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn two_preagg_ctx_init(
    ctx: *mut c_void,
    u: *mut c_void,
    outer_spec: *const c_void,
    outer_group: *mut c_void,
    plan: *const c_void,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut c_void,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_two_preagg_ctx_init(
                ctx,
                u,
                outer_spec,
                outer_group,
                plan,
                ext,
                inner_spec,
                inner_group,
                heap,
                index,
                keys,
                nkeys,
                snap,
                router,
                stats,
                star,
                shared_stored,
                shared,
                eb,
            );
            super::err_status(eb)
        });
    }
    r
}

pub unsafe fn sift_r3_pg_two_preagg_ctx_finish(ctx: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { two_preagg_close_stored(ctx) };
    let mut mr = SiftF2AsPgReq::sub(17)
        .i(1, 9)
        .p(0, unsafe { ptr_off_mut(ctx, 6424) });
    let _ = unsafe { f2_op_err(12, &mut mr, err) };
    for off in [6416usize, 6408, 6400, 6536] {
        let cx: *mut HostMemCtx = unsafe { rd_off(ctx, off) };
        unsafe { sift_f2as_pg_mcxt_delete(cx, err) };
    }
    unsafe {
        two_preagg_spine_close(ctx);
        let u: *mut c_void = rd_off(ctx, 8);
        wr_off(u, 296, ptr::null_mut::<c_void>());
        let mut uc = SiftF2AsPgReq::sub(9).p(0, u);
        let _ = f2_op_err(12, &mut uc, err);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_ctx_finish(ctx: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_pg_two_preagg_ctx_finish(ctx, eb);
            super::err_status(eb)
        });
    }
}

/* ---- C -> Rust callback handlers routed from sift_r3_rs_cb_dispatch ---- */

pub(crate) unsafe fn f2as_ord_release_rs(arg: *mut c_void) {
    unsafe {
        wr_off(arg, 708, false); // os->mat_valid = false
        let ncur: c_int = rd_off(arg, 888);
        let cur_arr: *mut c_void = rd_off(arg, 880);
        for i in 0..ncur.max(0) as usize {
            let cur = ptr_off_mut(cur_arr, i * 608);
            let pin: *mut CSiftF2PartPin = rd_off(cur, 8);
            if !pin.is_null() {
                super::pg_bridge_b::sift_f2as_pg_pin_slot_detach(ptr_off_mut(cur, 16), pin.cast());
            }
        }
        wr_off(arg, 888, 0 as c_int);
    }
}

pub(crate) unsafe fn f2as_pin_slot_release_rs(arg: *mut c_void) {
    let pin: *mut CSiftF2PartPin = unsafe { rd_off(arg, 24) };
    if !pin.is_null() {
        unsafe {
            super::pg_bridge_b::sift_f2as_pg_pin_slot_detach(ptr_off_mut(arg, 32), pin.cast());
        }
    }
}

pub(crate) unsafe fn f2as_table_par_done_rs(arg: *mut c_void) {
    unsafe {
        let par: *mut c_void = rd_off(arg, 5944);
        sift_agg_par_end(par);
        wr_off(arg, 5944, ptr::null_mut::<c_void>());
    }
}

pub(crate) unsafe fn f2as_sort_put_key_rs(s: *mut c_void, key: u64) {
    let put: *mut c_void = unsafe { rd_off(s, 2360) };
    let sort: *mut c_void = unsafe { rd_off(s, 2352) };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut r = SiftF2AsPgReq::sub(5).i(1, 0).p(0, put);
            if f2_ext_err(0, &mut r, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let (_, sr) = unsafe { f2_ext1(0, 10, put, eb) };
            let vals = sr.p[2].cast::<usize>();
            let nulls = sr.p[3].cast::<bool>();
            *vals = key as usize;
            *nulls = false;
            r.i32s[1] = 1; // ExecStoreVirtualTuple
            if f2_ext_err(0, &mut r, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            let mut tr = SiftF2AsPgReq::sub(1).p(0, sort).p(1, put);
            if f2_ext_err(1, &mut tr, eb) != SiftStatus::Ok {
                return super::err_status(eb);
            }
            r.i32s[1] = 0; // ExecClearTuple
            f2_ext_err(0, &mut r, eb)
        });
    }
}

pub(crate) unsafe fn _keep_pin_release_ref() {
    let _ = sift_f2_pin_release;
}
