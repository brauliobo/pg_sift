//! Rust port of direct datum, hybrid scan, preagg cover, two_preagg_ctx, and
//! callback helpers previously in `src/host_pg/f2_agg_pg_f2as.c` / `_ord.c` / `_scan.c` / `_sink.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64};
use sift_abi::pg::DATEOID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::leaf::pg_context::{sift_f2as_pg_mcxt_delete, sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_cur_mcxt, f2_ext1, f2_mcxt_create, f2_mcxt_switch, f2_op_err,
    f2_palloc_aligned, f2_palloc_in, f2_rel_close, f2_rel_fields, f2_rel_open, ptr_off_mut, rd_off,
    sift_f2as_filter_action, sift_f2as_index_info, sift_f2as_rel_info, sift_f2as_slot_action,
    sift_f2as_slot_info, sift_f2as_snapshot, sift_f2as_sort_put, wr_off,
};
use crate::preagg::elem_month::plan::sift_agg_preagg_star_vec_type;
use crate::two::core::spine::{two_preagg_find_month_leaf, two_preagg_joins_ok};
use crate::two::fold::par_batch::two_preagg_batch_init;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::sift_agg_month_unit_stride;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_f2_storage::storage::abi::structs::CSiftF2PartPin;
use sift_pg_f2_storage::storage::common::pg_rs_call;
use sift_pg_f2_storage::storage::cube::scope::sift_scope_router_wants_part;

use crate::common::{
    MemoryContextReset, RecoveryInProgress, sift_agg_key_generic, sift_agg_par_end,
    sift_f2pg_two_sort_stored, two_preagg_batch_flush, two_preagg_close_stored,
    two_preagg_open_stored, two_preagg_try_granule,
};
use crate::consts::{
    SAGG_J_RANGE_SMALL, SIFT_GVIS_SETTLED, SIFT_MUNIT_MONTH, SIFT_PART_ID_ANY, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART, STWO_KEY_CONST,
    STWO_KEY_DERIVE, STWO_KEY_DIM, STWO_KEY_ELEM, STWO_KEY_JEXPR, STWO_KEY_NONE, STWO_KEY_RDIM_PAY,
    STWO_KEY_SPINE,
};
use sift_pg_agg_plan::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};

unsafe extern "C" {
    fn two_preagg_spine_init(ctx: *mut c_void) -> bool;
    fn two_preagg_spine_close(ctx: *mut c_void);
    fn two_preagg_scratch_vec(etype: c_int) -> CSiftVec;
    fn two_preagg_alloc_key_vec(ctx: *mut c_void, i: c_int, typid: u32);
    fn two_preagg_const_keys(ctx: *mut c_void);
    #[cfg(feature = "testing")]
    static mut sift_preagg_read_stats: [u64; 32];
}

/* ---- Preagg cover parts, elem_distinct, two_preagg_ctx ---- */

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_preagg_cover_parts(
    heap: *mut HostRel,
    base: *mut c_void,
    snap: *mut sift_abi::HostSnap,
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
    let mut snr = SiftF2AsPgReq::default().p(0, snap);
    if unsafe { sift_f2as_snapshot(&mut snr, err) } != SiftStatus::Ok || snr.b[1] || !snr.b[0] {
        return ptr::null();
    }
    let nstored = unsafe { sift_r3_pg_list_len(stored.cast()) };
    let mut has_part_stored = false;
    for i in 0..nstored {
        let s = unsafe { sift_r3_pg_list_nth(stored.cast(), i) };
        let rej: bool = unsafe { rd_off(s, 7714) };
        let gran: c_int = unsafe { rd_off(s, 376) };
        if !rej && gran == SIFT_PREAGG_PART as i32 {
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
    let cur_cx = f2_cur_mcxt();
    let mut pgr = SiftF2AsPgReq::sub(5).i(1, 0).p(0, base).p(2, cur_cx);
    if unsafe { f2_op_err(4, &mut pgr, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let mut plan = pgr.p[3];
    let mut store = ptr::null_mut();
    if heap == base.cast() {
        let mut sr = SiftF2AsPgReq::sub(2).p(0, base);
        if unsafe { f2_op_err(3, &mut sr, err) } != SiftStatus::Ok {
            return ptr::null();
        }
        store = sr.p[1];
        let mut svr = SiftF2AsPgReq::sub(10)
            .b(0, true)
            .ptrs((base, store, cur_cx))
            .p(4, plan);
        if unsafe { f2_op_err(4, &mut svr, err) } != SiftStatus::Ok {
            return ptr::null();
        }
        plan = svr.p[3];
    }
    let mut vp = [0u8; 24]; // SiftPreaggVisibleParts
    let mut vpr = SiftF2AsPgReq::sub(20).ptrs((heap, base, snap, &raw mut plan, vp.as_mut_ptr()));
    if unsafe { f2_op_err(11, &mut vpr, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let nclean: c_int = unsafe { rd_off(vp.as_ptr(), 16) };
    if nclean <= 0 || plan.is_null() {
        return ptr::null();
    }
    let schema: *mut c_void = if heap == base.cast() {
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
    if crate::common::err_failed(err) {
        return ptr::null();
    }
    let scratch = unsafe { f2_mcxt_create(0, cur_cx, c"sift preagg whole part", err) };
    if crate::common::err_failed(err) {
        return ptr::null();
    }
    let clean_arr: *const *const c_void = unsafe { rd_off(vp.as_ptr(), 0) };
    let bloom_arr: *const u64 = unsafe { rd_off(vp.as_ptr(), 8) };
    let mut nskip = 0;
    for (i, &desc) in unsafe { sift_pg_base::guard::opt_slice(clean_arr, nclean as usize) }
        .iter()
        .enumerate()
    {
        let part_gen: u64 = unsafe { rd_off(desc, 0) };
        if !router.is_null() && !unsafe { sift_scope_router_wants_part(router.cast(), part_gen) } {
            continue;
        }
        let part_cd = unsafe { *bloom_arr.add(i) };
        let mut has_rec = false;
        for j in 0..nstored {
            let s = unsafe { sift_r3_pg_list_nth(stored.cast(), j) };
            let rej: bool = unsafe { rd_off(s, 7714) };
            let gran: c_int = unsafe { rd_off(s, 376) };
            let abloom: u64 = unsafe { rd_off(s, 320) };
            if rej || gran != SIFT_PREAGG_PART as i32 || (part_cd & abloom) != 0 {
                continue;
            }
            let mut ur = SiftF2AsPgReq::sub(21).ptrs((s, desc.cast_mut()));
            if unsafe { f2_op_err(11, &mut ur, err) } != SiftStatus::Ok {
                unsafe { sift_f2as_pg_mcxt_delete(scratch, err) };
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
        unsafe { MemoryContextReset(scratch) };
        let old = unsafe { f2_mcxt_switch(scratch) };
        let mut por = SiftF2AsPgReq::sub(8)
            .b(0, true)
            .u(0, SIFT_PART_ID_ANY)
            .ptrs((
                base,
                desc.cast_mut(),
                if heap == base.cast() {
                    store
                } else {
                    ptr::null_mut()
                },
            ));
        let st = unsafe { f2_op_err(5, &mut por, err) };
        let _ = unsafe { f2_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            unsafe { sift_f2as_pg_mcxt_delete(scratch, err) };
            return ptr::null();
        }
        let mut cd_filter = [0u8; 40];
        unsafe { wr_off(cd_filter.as_mut_ptr(), 8, part_cd) };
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
        let mut fr = SiftF2AsPgReq::default()
            .p(0, fold_fn.cast_mut())
            .p(1, arg)
            .p(2, op);
        if unsafe { sift_f2as_filter_action(&mut fr, err) } != SiftStatus::Ok {
            unsafe { sift_f2as_pg_mcxt_delete(scratch, err) };
            return ptr::null();
        }
        if fr.b[0] {
            unsafe { *skipped.add(nskip as usize) = part_gen };
            nskip += 1;
        }
    }
    unsafe { sift_f2as_pg_mcxt_delete(scratch, err) };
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
    heap: *mut HostRel,
    base: *mut c_void,
    snap: *mut sift_abi::HostSnap,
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
            crate::common::err_status(eb)
        });
    }
    r
}

pub unsafe extern "C" fn sift_agg_preagg_has_elem_distinct(rel: *mut HostRel) -> bool {
    let am = unsafe { (*(crate::host().sift_catalog)()).preagg_am };
    if am == 0 {
        return false;
    }
    let mut found = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut rr = SiftF2AsPgReq::default().p(0, rel);
            if sift_f2as_rel_info(&mut rr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let idxlist = rr.p[1];
            let n = sift_r3_pg_list_len(idxlist.cast());
            for i in 0..n {
                let ix = sift_r3_pg_list_nth(idxlist.cast(), i);
                let mut ir = SiftF2AsPgReq::default().p(0, ix);
                if sift_f2as_index_info(&mut ir, eb) != SiftStatus::Ok {
                    return crate::common::err_status(eb);
                }
                if ir.u32s[1] != am {
                    continue;
                }
                let idx = f2_rel_open(1, ir.u32s[0], 1, eb);
                if idx.is_null() {
                    return crate::common::err_status(eb);
                }
                let (_, rfr) = f2_rel_fields(idx, false, eb);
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
                let _ = f2_rel_close(1, idx, 1, eb);
                if has_dist {
                    found = true;
                    break;
                }
            }
            crate::common::err_status(eb)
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
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stats: *mut c_void,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(ctx.cast::<u8>(), 0, 123_360);
        let inner_ext: *const c_void = rd_off(inner_spec, 6904);
        let elem_gleaf: c_int = rd_off(inner_ext, 10_508);
        let elem_fn: c_int = rd_off(inner_ext, 10_496);
        if elem_gleaf < 0
            || !crate::preagg::elem::dicts::sift_agg_preagg_fn_ok(elem_fn as u32)
            || !sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells(
                outer_group.cast(),
            )
        {
            return false;
        }
        let outer_nkeys: c_int = rd_off(outer_spec, 104);
        let outer_keys: *const c_void = rd_off(outer_spec, 112);
        let month_kidx: c_int = rd_off(plan, 144);
        for i in 0..outer_nkeys.max(0) as usize {
            let ke: c_int = rd_off(plan, 16 + i * 4);
            let kcol = outer_keys.byte_add(i * 44);
            if ke < 0 && (i as c_int) != month_kidx && sift_agg_key_generic(outer_spec, kcol) {
                let kind: u8 = if ext.is_null() {
                    STWO_KEY_NONE
                } else {
                    rd_off(ext, 4268 + i * 20)
                };
                if !matches!(
                    kind,
                    STWO_KEY_JEXPR
                        | STWO_KEY_DERIVE
                        | STWO_KEY_DIM
                        | STWO_KEY_SPINE
                        | STWO_KEY_CONST
                ) {
                    return false;
                }
            }
        }
        let mut uo = SiftF2AsPgReq::sub(8).i(1, nkeys).ptrs((
            u,
            inner_spec.cast_mut(),
            inner_group,
            heap,
            index,
            keys,
            snap,
            stats,
            star,
        ));
        if f2_op_err(12, &mut uo, err) != SiftStatus::Ok {
            return false;
        }
        let where_empty: bool = rd_off(u, 12_371);
        let where_preds: bool = rd_off(u, 12_370);
        let ext_where: *const c_void = rd_off(inner_ext, 11_528);
        if where_empty
            || (!ext_where.is_null() && !where_preds)
            || !two_preagg_joins_ok(ctx.cast(), u.cast(), plan.cast(), ext.cast())
        {
            wr_off(u, 296, ptr::null_mut::<c_void>());
            let mut uc = SiftF2AsPgReq::sub(9).p(0, u);
            let _ = f2_op_err(12, &mut uc, err);
            return false;
        }
        {
            wr_off(ctx, 8, u);
            wr_off(ctx, 16, outer_spec);
            wr_off(ctx, 24, outer_group);
            wr_off(ctx, 32, plan);
            wr_off(ctx, 40, ext);
            wr_off(ctx, 48, inner_spec);
            wr_off(ctx, 6568, shared);
            wr_off(ctx, 72, -1);
            wr_off(ctx, 76, -1);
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
        if !two_preagg_spine_init(ctx) {
            two_preagg_spine_close(ctx);
            wr_off(u, 296, ptr::null_mut::<c_void>());

            let mut uc = SiftF2AsPgReq::sub(9).p(0, u);
            let _ = f2_op_err(12, &mut uc, err);
            return false;
        }
        let npred: c_int = rd_off(u, 43_368);
        if npred > 0 {
            let mut psr = SiftF2AsPgReq::sub(17).i(1, 7).i(2, npred);
            if f2_op_err(12, &mut psr, err) != SiftStatus::Ok {
                return false;
            }
            wr_off(ctx, 2952, psr.p[1]);
        }
        let nel: c_int = rd_off(u, 9300);
        for c in 0..nel.max(0) as usize {
            let etype: c_int = rd_off(u, 9328 + 140 + c * 4);
            let sv = two_preagg_scratch_vec(etype);
            wr_off(ctx, 2976 + c * 64, sv);
        }
        let cur_cx = f2_cur_mcxt();
        let upipe: *const c_void = rd_off(u, 384);
        let rdim: c_int = rd_off(ctx, 72);
        for i in 0..outer_nkeys.max(0) as usize {
            let c: c_int = rd_off(plan, 16 + i * 4);
            let kind: u8 = if ext.is_null() {
                STWO_KEY_NONE
            } else {
                rd_off(ext, 4268 + i * 20)
            };
            let ktypid: u32 = rd_off(outer_keys, i * 44 + 4);
            wr_off(ctx, 520 + i * 4, -1);
            if (i as c_int) == month_kidx
                || (!ext.is_null()
                    && kind != STWO_KEY_NONE
                    && kind != STWO_KEY_ELEM
                    && kind != STWO_KEY_RDIM_PAY)
            {
                two_preagg_alloc_key_vec(ctx, i as c_int, ktypid);
            } else if c < 0 {
                let pay = -1 - c;
                let dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim =
                    rd_off(upipe, 56 + (rdim as usize) * 8);
                let vt = sift_agg_preagg_star_vec_type(dim, pay);
                let rval = f2_palloc_in(ptr::null_mut(), SIFT_VEC_WORDS * 8, true, err);
                let w = sift_gather_width(vt);
                let data = f2_palloc_aligned(
                    cur_cx,
                    SIFT_VEC_LEN * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    0,
                    err,
                );
                if crate::common::err_failed(err) {
                    return false;
                }

                wr_off(ctx, 520 + i * 4, pay);
                wr_off(ctx, 2696 + i * 8, rval);
                let rv = ptr_off_mut(ctx, 648 + i * 64);
                ptr::write_bytes(rv.cast::<u8>(), 0, 64);
                wr_off(rv, 0, data);
                wr_off(rv, 8, rval);
                wr_off(rv, 27, true);
                wr_off(rv, 28, vt);
                wr_off(ctx, 6048 + i * 8, rv);
            } else {
                let ev_type: c_int = rd_off(ctx, 2976 + (c as usize) * 64 + 28);
                if agg_class_i32(ktypid) && ev_type as u32 == SVEC_I64 {
                    two_preagg_alloc_key_vec(ctx, i as c_int, ktypid);
                } else {
                    wr_off(
                        ctx,
                        6048 + i * 8,
                        ptr_off_mut(ctx, 2976 + (c as usize) * 64),
                    );
                }
            }
        }
        two_preagg_const_keys(ctx);
        let dv_data = f2_palloc_aligned(
            cur_cx,
            SIFT_VEC_LEN * 16 + SIFT_VEC_PAD,
            SIFT_VEC_ALIGN,
            0,
            err,
        );
        let nvec = (crate::leaf::scan_setup::sift_f2as_pg_agg_spec_fvec(outer_spec)
            + rd_off::<c_int>(outer_spec, 200))
        .max(1) as usize;
        let naggs: c_int = rd_off(outer_spec, 120);
        let argvec = f2_palloc_in(ptr::null_mut(), nvec * 8, true, err);
        let acc = f2_palloc_in(
            ptr::null_mut(),
            SIFT_VEC_LEN * naggs.max(1) as usize * 32,
            false,
            err,
        );
        let pcx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg part", err);
        let part_cx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg base", err);
        let payload_cx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg payload", err);
        let gcx = f2_mcxt_create(0, cur_cx, c"sift agg two preagg batch", err);
        let gscx = f2_mcxt_create(0, gcx, c"sift agg two preagg granule", err);
        let list_bind = f2_palloc_aligned(cur_cx, 72, 64, 2, err); // MCXT_ALLOC_ZERO == 2? use zeroed manually!
        if crate::common::err_failed(err) {
            return false;
        }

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

        let mut mr = SiftF2AsPgReq::sub(17).i(1, 8).p(0, ptr_off_mut(ctx, 6424));
        if f2_op_err(12, &mut mr, err) != SiftStatus::Ok {
            return false;
        }

        ptr::write_bytes(list_bind.cast::<u8>(), 0, 72);
        wr_off(list_bind, 0, u);
        wr_off(list_bind, 8, ext);
        wr_off(list_bind, 16, gcx);
        wr_off(list_bind, 64, ptr_off_mut(ctx, 6424));
        wr_off(ctx, 20_832, list_bind);

        if !shared.is_null() || !shared_stored.is_null() {
            let mut noted = false;
            let veto: *const c_void = rd_off(inner_spec, 25_968);
            let ns = sift_r3_pg_list_len(shared_stored.cast());
            let mut out_list: *mut c_void = ptr::null_mut();
            let mut sgran = false;
            for i in 0..ns {
                let s = sift_r3_pg_list_nth(shared_stored.cast(), i);
                let sidx: *mut c_void = rd_off(s, 0);
                let (_, rfr) = f2_rel_fields(sidx.cast(), false, err);
                let mut vetoed = false;
                let nv = sift_r3_pg_list_len(veto.cast());
                for vi in 0..nv {
                    let ent = sift_r3_pg_list_nth(veto.cast(), vi);
                    let oid_node = sift_r3_pg_list_nth(ent.cast(), 0);
                    let e_oid: i32 = rd_off(oid_node, 4); // Integer.ival
                    if e_oid as u32 == rfr.u32s[0] {
                        vetoed = true;
                        break;
                    }
                }
                if vetoed {
                    continue;
                }
                let mut ar = SiftF2AsPgReq::sub(0).ptrs((out_list, s));
                if f2_op_err(1, &mut ar, err) != SiftStatus::Ok {
                    return false;
                }
                out_list = ar.p[0];
                let gran: c_int = rd_off(s, 376);
                sgran |= gran == SIFT_PREAGG_GRANULE as i32;
                let att: bool = rd_off(s, 7718);
                if att {
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_read_stats[10] += 1; // stored_reuses at offset 80 = idx 10
                    }
                } else if !noted {
                    let mut nr = SiftF2AsPgReq::sub(23).p(0, s);
                    let _ = f2_op_err(11, &mut nr, err);
                    noted = true;
                }
                wr_off(s, 7718, true);
            }

            wr_off(ctx, 20_744, out_list);
            wr_off(ctx, 20_824, sgran);
            sift_f2pg_two_sort_stored(ctx, err);
            wr_off(ctx, 20_752, true);
        } else {
            two_preagg_open_stored(ctx);
        }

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

        true
    }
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
                crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                    ptr_off_mut(cur, 16),
                    pin.cast(),
                );
            }
        }
        wr_off(arg, 888, 0);
    }
}

pub(crate) unsafe fn f2as_pin_slot_release_rs(arg: *mut c_void) {
    let pin: *mut CSiftF2PartPin = unsafe { rd_off(arg, 24) };
    if !pin.is_null() {
        unsafe {
            crate::leaf::index_access::sift_f2as_pg_pin_slot_detach(
                ptr_off_mut(arg, 32),
                pin.cast(),
            );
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
            let mut r = SiftF2AsPgReq::default().i(1, 0).p(0, put);
            if sift_f2as_slot_action(&mut r, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let (_, sr) = f2_ext1(sift_f2as_slot_info, put, eb);
            let vals = sr.p[2].cast::<usize>();
            let nulls = sr.p[3].cast::<bool>();
            *vals = key as usize;
            *nulls = false;
            r.i32s[1] = 1; // ExecStoreVirtualTuple
            if sift_f2as_slot_action(&mut r, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut tr = SiftF2AsPgReq::default().p(0, sort).p(1, put);
            if sift_f2as_sort_put(&mut tr, eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            r.i32s[1] = 0; // ExecClearTuple
            sift_f2as_slot_action(&mut r, eb)
        });
    }
}
