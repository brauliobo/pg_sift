use crate::common::{call_eb, err_failed, err_status, finish_out, result_to_status};
use crate::leaf::pg::{
    sift_f2as_pg_inj_elem_eval_batch, sift_f2as_pg_inj_pgexpr_inputs, sift_f2as_pg_inj_run_derive,
    sift_f2as_pg_mcxt_delete, sift_f2as_pg_phase, sift_r3_pg_mcxt_create,
};
use crate::leaf::pg_req::{f2_palloc_in, scan};
use crate::leaf::scan_planning::begin_index_morsel;
use crate::map::abi::{CMapAggPipe, CMapUnEmit};
use crate::preagg::ord::{
    sift_r3_pg_preagg_cover_parts, sift_r3_pg_two_preagg_ctx_finish, sift_r3_pg_two_preagg_ctx_init,
};
use crate::scan::fetch_part::sift_f2_scan_set_scope_router;
use crate::scan::fill::CAggScan;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::{InjKeyCell, InjKeySet, common_grouping_key_mask};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::par::CSiftParPlan;
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32,
    SVEC_STRVIEW,
};
use sift_pg_agg_exec::{abi::spec::CSiftAggSpec, shared::exec_vexpr_expr_str::CSiftAggCol};
use sift_pg_agg_plan::plan::consts::{SAGG_SRC_ELEM, SVD_PG_EXPR};
use sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_cols;
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;
use sift_pg_f2_storage::storage::root::scan::par::sift_f2_scan_morsel_set_cdview;
use sift_pg_f2_storage::storage::store::scan::sift_f2_store_morsel_set_cdview;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
unsafe fn sift_agg_col_only_elem_slot0(
    spec: *const sift_abi::handles::SiftAggSpec,
    col: *const c_void,
    allow_dim: bool,
) -> bool {
    unsafe {
        sift_pg_agg_plan::plan::bridge::ast_helpers::sift_agg_col_only_elem_slot0(
            spec.cast(),
            col.cast(),
            allow_dim,
        )
    }
}
#[inline]
unsafe fn vstr_make_inline(p: *const c_char, len: u32) -> CSiftStrView {
    unsafe {
        let mut raw = [0u8; 16];
        raw[0..4].copy_from_slice(&len.to_ne_bytes());
        if len > 12 {
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), raw.as_mut_ptr().add(4), 4);
            raw[8..16].copy_from_slice(&(p as usize as u64).to_ne_bytes());
        } else if len > 0 {
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), raw.as_mut_ptr().add(4), len as usize);
        }
        ptr::read_unaligned(raw.as_ptr().cast::<CSiftStrView>())
    }
}
#[inline]
fn vstr_bytes_inline(sv: &CSiftStrView) -> *const u8 {
    unsafe {
        let base = ptr::from_ref(sv).cast::<u8>();
        if sv.len <= 12 {
            base.add(4)
        } else {
            ptr::read(base.add(8).cast::<*const u8>())
        }
    }
}
#[inline]
fn distinct_f64_bits(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else if v == 0.0 {
        0
    } else {
        v.to_bits()
    }
}
unsafe fn prepare_index_plan(s: *mut CAggScan, router: *const c_void) {
    unsafe {
        crate::scan::fill::scan::run::set_router_visibility(s, router.cast());
        sift_f2_scan_set_scope_router((&*s).scan.cast(), router.cast());
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_plan_stream(
    s: *mut CAggScan,
    router: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(0);
        let sr = &*s;
        if !sr.scan.is_null() {
            prepare_index_plan(s, router);
            let emit_m = emit.cast_mut();
            let _ = scan::sift_pg_f2scan_f2_par_plan_stream(
                sr.scan.cast(),
                emit_m.cast(),
                arg.cast(),
                bytes as u64,
                err,
            );
        } else if !sr.unsatisfiable {
            let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_stream(
                sr.store_scan,
                bytes,
                emit,
                arg,
                ptr::null_mut(),
                err,
            );
        }
    }
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_morsel_stream(
    s: *mut CAggScan,
    lookup: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(1);
        let sr = &*s;
        if !sr.scan.is_null() {
            begin_index_morsel(s, ptr::null(), 0, lookup, arg, err);
        } else {
            let lookup_m = lookup.cast_mut();
            let _ = scan::sift_pg_f2scan_f2_store_morsel_stream(
                sr.store_scan.cast(),
                lookup_m.cast(),
                arg.cast(),
                err,
            );
        }
    }
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_morsel_set_cdview(
    s: *mut CAggScan,
    read_fn: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(2);
        let sr = &*s;
        if !sr.scan.is_null() {
            sift_f2_scan_morsel_set_cdview(sr.scan, read_fn, arg);
        } else {
            sift_f2_store_morsel_set_cdview(sr.store_scan.cast(), read_fn.cast_mut(), arg);
        }
    }
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_plan(
    s: *mut CAggScan,
    router: *const c_void,
    out: *mut CSiftParPlan,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(3);
        let sr = &*s;
        if !sr.scan.is_null() {
            prepare_index_plan(s, router);
            let _ = scan::sift_pg_f2scan_f2_par_plan_build(sr.scan.cast(), out.cast(), err);
        } else if sr.unsatisfiable {
            let ref_bytes = size_of::<crate::scan::fill::scan::CSiftParPartRef>();
            let refs = f2_palloc_in(ptr::null_mut(), ref_bytes, false, err);
            if !err_failed(err) {
                sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftParPlan>())
                    .fill(0);
                let out_r = &mut *out;
                out_r.refs = refs.cast();
                out_r.ref_bytes = ref_bytes;
            }
        } else {
            let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_plan(
                sr.store_scan,
                out.cast(),
                err,
            );
        }
    }
    err_status(err)
}
pub(crate) unsafe fn sift_r3_rs_agg_scan_morsel_begin(
    s: *mut CAggScan,
    staged_dead: *const u64,
    nstaged: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2as_pg_phase(4);
        let sr = &*s;
        if !sr.scan.is_null() {
            begin_index_morsel(s, staged_dead, nstaged, ptr::null(), ptr::null_mut(), err);
        } else {
            let sd_m = staged_dead.cast_mut();
            let _ = scan::sift_pg_f2scan_f2_store_scan_morsel_begin(
                sr.store_scan.cast(),
                sd_m.cast(),
                err,
            );
        }
    }
    err_status(err)
}
unsafe fn mark_slot0_derives(
    spec: *const sift_abi::handles::SiftAggSpec,
    col: *const c_void,
    need: &mut [bool; SIFT_AGG_MAX_DERIVE],
) -> Result<(), SiftError> {
    unsafe {
        let derive: c_int = (*col.cast::<CSiftAggCol>()).derive;
        if derive == 0 {
            return Ok(());
        }
        let k = (derive - 1) as usize;
        if k >= SIFT_AGG_MAX_DERIVE || need[k] {
            return Ok(());
        }
        need[k] = true;
        let drv = &(*spec.cast::<CSiftAggSpec>()).derive[k];
        if drv.kind != SVD_PG_EXPR {
            for i in 0..drv.ncond as usize {
                mark_slot0_derives(spec, (&raw const drv.cond[i]).cast(), need)?;
            }
            mark_slot0_derives(spec, (&raw const drv.src).cast(), need)
        } else {
            let mut buf: [CSiftAggCol; 32] = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut nin = 0;
            call_eb(|eb| {
                sift_f2as_pg_inj_pgexpr_inputs(
                    spec,
                    ptr::from_ref(drv).cast(),
                    buf.as_mut_ptr().cast(),
                    &mut nin,
                    &mut *eb,
                );
            })?;
            for i in 0..nin as usize {
                mark_slot0_derives(spec, buf.as_ptr().add(i).cast(), need)?;
            }
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_preagg_map_injective(
    spec: *const sift_abi::handles::SiftAggSpec,
    em: *mut c_void,
    eev: *mut c_void,
    pipe: *const c_void,
    dict_ptr: *const CSiftGranuleDict,
    pcx: *mut HostMemCtx,
    keep: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<bool, SiftError> {
            let agg_spec = &*spec.cast::<CSiftAggSpec>();
            let nsets = agg_spec.nsets;
            let common_mask = if nsets > 0 {
                let masks = sift_pg_base::guard::opt_slice(agg_spec.set_mask, nsets as usize);
                common_grouping_key_mask(masks)
            } else {
                !0u32
            };
            let keys = sift_pg_base::guard::opt_slice(agg_spec.key, agg_spec.nkeys.max(0) as usize);
            let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
            let mut nk = 0usize;
            let mut need_drv = [false; SIFT_AGG_MAX_DERIVE];
            for (i, k) in keys.iter().enumerate() {
                if nsets != 0 && ((common_mask >> i) & 1) == 0 {
                    continue;
                }
                if k.derive == 0 && k.src == SAGG_SRC_ELEM && k.slot == 0 {
                    return Ok(true);
                }
                if sift_agg_col_only_elem_slot0(spec, ptr::from_ref(k).cast(), false) {
                    kidx[nk] = i;
                    nk += 1;
                    mark_slot0_derives(spec, ptr::from_ref(k).cast(), &mut need_drv)?;
                }
            }
            let dict = &*dict_ptr;
            let dict_n = dict.n;
            if dict_n <= 1 {
                return Ok(true);
            }
            let filter_dict = !eev.is_null() && (sift_agg_elem_eval_cols(eev.cast()) & !1u64) == 0;
            if nk == 0 && !filter_dict {
                return Ok(false);
            }
            let cx = call_eb(|eb| {
                sift_r3_pg_mcxt_create(pcx, c"sift map preagg inject".as_ptr(), &mut *eb)
            })?;
            let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let run_res = (|| -> Result<bool, SiftError> {
                let mut key_set = (nk > 0).then(|| InjKeySet::with_capacity(dict_n as usize, nk));
                let mut row_cells: Vec<InjKeyCell> = Vec::with_capacity(nk);
                let (mut surv_seen, mut inj) = (0u32, true);
                let emit = &*em.cast::<CMapUnEmit>();
                let slot0 = emit.ncols as usize;
                let (out_arr, outv_arr, out_data_arr, out_valid_arr, bs) =
                    (emit.out, emit.outv, emit.out_data, emit.out_valid, emit.obs);
                let key_slot_arr = (&*pipe.cast::<CMapAggPipe>()).key_slot;
                let nderive = agg_spec.nderive as usize;
                let dict_offs = sift_pg_base::guard::opt_slice(dict.off, dict_n as usize + 1);
                for base in (0..dict_n).step_by(VEC_LEN) {
                    if !inj {
                        break;
                    }
                    let cnt = (VEC_LEN as u32).min(dict_n - base);
                    let cnt_u = cnt as usize;
                    let sv0 = sift_pg_base::guard::opt_slice(out_data_arr, slot0 + 1)[slot0]
                        .cast::<CSiftStrView>();
                    let valid0 = sift_pg_base::guard::opt_slice(out_valid_arr, slot0 + 1)[slot0];
                    sift_pg_base::guard::opt_slice_mut(out_arr, slot0 + 1)[slot0] =
                        outv_arr.add(slot0);
                    sift_pg_base::guard::opt_slice_mut(valid0, VEC_WORDS).fill(u64::MAX);
                    let sv0_sl = sift_pg_base::guard::opt_slice_mut(sv0, cnt_u);
                    for (r, slot) in sv0_sl.iter_mut().enumerate() {
                        let idx = base as usize + r;
                        let off0 = dict_offs[idx];
                        let off1 = dict_offs[idx + 1];
                        let sptr = dict.bytes.add(off0 as usize);
                        *slot = vstr_make_inline(sptr, off1 - off0);
                    }
                    let v0 = CSiftVec {
                        data: sv0.cast(),
                        valid: valid0,
                        len: cnt as u16,
                        all_valid: true,
                        dense: true,
                        r#type: SVEC_STRVIEW,
                        ..Default::default()
                    };
                    ptr::write(outv_arr.add(slot0), v0);
                    let keep_sl = sift_pg_base::guard::opt_slice_mut(keep, VEC_WORDS + 1);
                    keep_sl.fill(0);
                    if filter_dict {
                        call_eb(|eb| {
                            sift_f2as_pg_inj_elem_eval_batch(eev.cast(), &v0, cnt, keep, eb)
                        })?;
                    } else {
                        for r in 0..cnt_u {
                            keep_sl[r >> 6] |= 1u64 << (r & 63);
                        }
                    }
                    let nwords = cnt_u.div_ceil(64);
                    let mut nact = 0u32;
                    let bsr = &mut *bs;
                    *bsr = sift_pg_base::zero::FromZeros::new_zeroed();
                    bsr.n_raw = cnt as u16;
                    for (w, &kw) in keep_sl.iter().take(nwords).enumerate() {
                        bsr.mask[w] = kw;
                        nact += kw.count_ones();
                    }
                    bsr.n_active = nact as u16;
                    bsr.all_active = nact == cnt;
                    if nact == 0 {
                        continue;
                    }
                    if nk == 0 {
                        surv_seen += nact;
                        inj = surv_seen <= 1;
                        continue;
                    }
                    for (k, &need) in need_drv.iter().enumerate().take(nderive) {
                        if need {
                            call_eb(|eb| {
                                sift_f2as_pg_inj_run_derive(spec, em, k as c_int, cnt, eb);
                            })?;
                        }
                    }
                    for &ki in kidx.iter().take(nk) {
                        let ks = sift_pg_base::guard::opt_slice(key_slot_arr, ki + 1)[ki] as usize;
                        let vp = sift_pg_base::guard::opt_slice(out_arr, ks + 1)[ks];
                        if (&*vp).r#type == SVEC_DATUM {
                            inj = false;
                            break;
                        }
                    }
                    if let Some(ref mut set) = key_set {
                        for w in 0..nwords {
                            if !inj {
                                break;
                            }
                            let mut bits = bsr.mask[w];
                            while bits != 0 && inj {
                                let r = w * 64 + bits.trailing_zeros() as usize;
                                bits &= bits - 1;
                                row_cells.clear();
                                for &ki in kidx.iter().take(nk) {
                                    let ks = sift_pg_base::guard::opt_slice(key_slot_arr, ki + 1)
                                        [ki] as usize;
                                    let v = &*sift_pg_base::guard::opt_slice(out_arr, ks + 1)[ks];
                                    let ok = v.all_valid
                                        || ((sift_pg_base::guard::opt_slice(
                                            v.valid,
                                            (r >> 6) + 1,
                                        )[r >> 6]
                                            >> (r & 63))
                                            & 1)
                                            != 0;
                                    if !ok {
                                        row_cells.push(InjKeyCell::Null);
                                    } else if v.r#type == SVEC_STRVIEW {
                                        let sv_p: *const CSiftStrView = v.data.cast();
                                        let sv = sift_pg_base::guard::opt_slice(sv_p, r + 1)[r];
                                        let ptr_b = vstr_bytes_inline(&sv);
                                        let bytes = if sv.len == 0 {
                                            &[]
                                        } else {
                                            sift_pg_base::guard::opt_slice(ptr_b, sv.len as usize)
                                        };
                                        row_cells.push(InjKeyCell::Bytes(bytes.to_vec()));
                                    } else {
                                        let val = if v.r#type == SVEC_F64 {
                                            distinct_f64_bits(core::ptr::read_unaligned(
                                                v.data.cast::<f64>().add(r),
                                            ))
                                        } else if v.r#type == SVEC_I32 {
                                            i64::from(core::ptr::read_unaligned(
                                                v.data.cast::<i32>().add(r),
                                            )) as u64
                                        } else if v.r#type == SVEC_BOOL {
                                            u64::from(*v.data.cast::<u8>().add(r))
                                        } else {
                                            core::ptr::read_unaligned(v.data.cast::<u64>().add(r))
                                        };
                                        row_cells.push(InjKeyCell::Scalar(val));
                                    }
                                }
                                if !set.insert(&row_cells) {
                                    inj = false;
                                }
                            }
                        }
                    }
                }
                Ok(inj)
            })();
            drop(_old_cx_mcxt);
            let del_res = call_eb(|eb| sift_f2as_pg_mcxt_delete(cx, eb));
            run_res.and_then(|inj| del_res.map(|()| inj))
        })();
        match res {
            Ok(inj) => finish_out(out, err, inj),
            Err(e) => result_to_status(err, Err(e)),
        }
    }
}
pub unsafe fn sift_r3_rs_preagg_cover_parts(
    heap: *mut HostRel,
    base: *mut c_void,
    snap: *mut HostSnap,
    router: *const c_void,
    stored: *mut sift_abi::PgList,
    skip_out: *mut *const u64,
    nskip_out: *mut c_int,
    fold_fn: *const c_void,
    arg: *mut c_void,
    out: &mut *const c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let res = {
            *skip_out = ptr::null();
            *nskip_out = 0;
            if stored.is_null() {
                ptr::null()
            } else {
                sift_r3_pg_preagg_cover_parts(
                    heap,
                    base.cast(),
                    snap,
                    router,
                    stored.cast(),
                    skip_out,
                    nskip_out,
                    fold_fn,
                    arg,
                    err,
                )
            }
        };
        crate::common::write_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_two_preagg_ctx_finish(ctx: *mut c_void, err: *mut SiftErrBuf) {
    unsafe { sift_r3_pg_two_preagg_ctx_finish(ctx, err) };
}
pub unsafe fn sift_r3_rs_two_preagg_ctx_init(
    ctx: *mut c_void,
    u: *mut c_void,
    outer_spec: *const c_void,
    outer_group: *mut c_void,
    plan: *const sift_abi::handles::Plan,
    ext: *const c_void,
    inner_spec: *const c_void,
    inner_group: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut HostSnap,
    router: *const c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    star: *mut c_void,
    shared_stored: *mut c_void,
    shared: *mut c_void,
    out: &mut bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let res = sift_r3_pg_two_preagg_ctx_init(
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
            err,
        );
        crate::common::write_out(out, err, res)
    }
}
