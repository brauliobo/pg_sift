use crate::common::{err_failed, err_status, finish_out};
use crate::leaf::pg::{
    sift_f2as_pg_inj_elem_eval_batch, sift_f2as_pg_inj_pgexpr_inputs, sift_f2as_pg_inj_run_derive,
    sift_f2as_pg_mcxt_delete, sift_f2as_pg_phase, sift_r3_pg_mcxt_create, sift_r3_pg_mcxt_switch,
};
use crate::leaf::pg_req::{f2_palloc_in, scan};
use crate::leaf::scan_planning::begin_index_morsel;
use crate::map::abi::{CMapAggPipe, CMapUnEmit};
use crate::preagg::ord::{
    SiftR3PgPreaggCoverPartsArgs, SiftR3PgTwoPreaggCtxInitArgs, sift_r3_pg_preagg_cover_parts,
    sift_r3_pg_two_preagg_ctx_finish, sift_r3_pg_two_preagg_ctx_init,
};
use crate::scan::fetch_part::sift_f2_scan_set_scope_router;
use crate::scan::fill::CAggScan;
use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::{InjKeyCell, InjKeySet, common_grouping_key_mask};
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
            ptr::copy_nonoverlapping(p.cast::<u8>(), raw.as_mut_ptr().add(4), 4);
            raw[8..16].copy_from_slice(&(p as usize as u64).to_ne_bytes());
        } else if len > 0 {
            ptr::copy_nonoverlapping(p.cast::<u8>(), raw.as_mut_ptr().add(4), len as usize);
        }
        ptr::read(raw.as_ptr().cast::<CSiftStrView>())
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
        sift_f2_scan_set_scope_router((*s).scan.cast(), router.cast());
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
        if !(*s).scan.is_null() {
            prepare_index_plan(s, router);
            let _ = scan::sift_pg_f2scan_f2_par_plan_stream(
                (*s).scan.cast(),
                emit.cast_mut().cast(),
                arg.cast(),
                bytes as u64,
                err,
            );
        } else if !(*s).unsatisfiable {
            let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_stream(
                (*s).store_scan,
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
        if !(*s).scan.is_null() {
            begin_index_morsel(s, ptr::null(), 0, lookup, arg, err);
        } else {
            let _ = scan::sift_pg_f2scan_f2_store_morsel_stream(
                (*s).store_scan.cast(),
                lookup.cast_mut().cast(),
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
        let is_index = !(*s).scan.is_null();
        if is_index {
            sift_f2_scan_morsel_set_cdview((*s).scan, read_fn, arg);
        } else {
            sift_f2_store_morsel_set_cdview((*s).store_scan.cast(), read_fn.cast_mut(), arg);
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
        if !(*s).scan.is_null() {
            prepare_index_plan(s, router);
            let _ = scan::sift_pg_f2scan_f2_par_plan_build((*s).scan.cast(), out.cast(), err);
        } else if (*s).unsatisfiable {
            let ref_bytes = size_of::<crate::scan::fill::scan::CSiftParPartRef>();
            let refs = f2_palloc_in(ptr::null_mut(), ref_bytes, false, err);
            if !err_failed(err) {
                ptr::write_bytes(out, 0, 1);
                (*out).refs = refs.cast();
                (*out).ref_bytes = ref_bytes;
            }
        } else {
            let _ = crate::proj::host_store::sift_r3_rs_f2_store_par_plan(
                (*s).store_scan,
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
        if !(*s).scan.is_null() {
            begin_index_morsel(s, staged_dead, nstaged, ptr::null(), ptr::null_mut(), err);
        } else {
            let _ = scan::sift_pg_f2scan_f2_store_scan_morsel_begin(
                (*s).store_scan.cast(),
                staged_dead.cast_mut().cast(),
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
    err: *mut SiftErrBuf,
) {
    unsafe {
        let derive: c_int = (*col.cast::<CSiftAggCol>()).derive;
        if derive == 0 {
            return;
        }
        let k = (derive - 1) as usize;
        if k >= SIFT_AGG_MAX_DERIVE || need[k] {
            return;
        }
        need[k] = true;
        let drv = &raw const (*spec.cast::<CSiftAggSpec>()).derive[k];
        let kind: u32 = (*drv).kind;
        if kind != SVD_PG_EXPR {
            let ncond: c_int = (*drv).ncond;
            for i in 0..ncond {
                let cond = (&raw const (*drv).cond[i as usize]).cast();
                mark_slot0_derives(spec, cond, need, err);
                return_on_error!(err);
            }
            let src = (&raw const (*drv).src).cast();
            mark_slot0_derives(spec, src, need, err);
        } else {
            let mut buf: [CSiftAggCol; 32] = core::mem::zeroed();
            let mut nin = 0;
            sift_f2as_pg_inj_pgexpr_inputs(
                spec,
                drv.cast(),
                buf.as_mut_ptr().cast(),
                &mut nin,
                &mut *err,
            );
            return_on_error!(err);
            for i in 0..nin {
                let cptr = buf.as_ptr().add(i as usize).cast();
                mark_slot0_derives(spec, cptr, need, err);
                return_on_error!(err);
            }
        }
    }
}
pub(crate) struct SiftR3RsAggPreaggMapInjectiveArgs<'a0, 'a1> {
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) em: *mut c_void,
    pub(crate) eev: *mut c_void,
    pub(crate) pipe: *const c_void,
    pub(crate) dict_ptr: *const CSiftGranuleDict,
    pub(crate) pcx: *mut HostMemCtx,
    pub(crate) keep: *mut u64,
    pub(crate) out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_rs_agg_preagg_map_injective(
    SiftR3RsAggPreaggMapInjectiveArgs {
        spec,
        em,
        eev,
        pipe,
        dict_ptr,
        pcx,
        keep,
        out,
        err,
    }: SiftR3RsAggPreaggMapInjectiveArgs<'_, '_>,
) -> SiftStatus {
    let agg_spec = spec.cast::<CSiftAggSpec>();

    unsafe {
        let nsets: c_int = (*agg_spec).nsets;
        let common_mask = if nsets > 0 {
            let masks_ptr: *const u32 = (*agg_spec).set_mask;
            let masks = slice::from_raw_parts(masks_ptr, nsets as usize);
            common_grouping_key_mask(masks)
        } else {
            !0u32
        };
        let nkeys: c_int = (*agg_spec).nkeys;
        let keys_base: *const CSiftAggCol = (*agg_spec).key;
        let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
        let mut nk = 0usize;
        let mut need_drv = [false; SIFT_AGG_MAX_DERIVE];
        for i in 0..(nkeys as usize) {
            if nsets != 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            let kptr = keys_base.add(i);
            let drv: c_int = (*kptr).derive;
            let src: u32 = (*kptr).src;
            let slot: c_int = (*kptr).slot;
            if drv == 0 && src == SAGG_SRC_ELEM && slot == 0 {
                return finish_out(out, err, true);
            }
            if sift_agg_col_only_elem_slot0(spec, kptr.cast(), false) {
                kidx[nk] = i;
                nk += 1;
                mark_slot0_derives(spec, kptr.cast(), &mut need_drv, err);
                if err_failed(err) {
                    return finish_out(out, err, false);
                }
            }
        }
        let dict = &*dict_ptr;
        let dict_n = dict.n;
        if dict_n <= 1 {
            return finish_out(out, err, true);
        }
        let filter_dict = !eev.is_null() && (sift_agg_elem_eval_cols(eev.cast()) & !1u64) == 0;
        if nk == 0 && !filter_dict {
            return finish_out(out, err, false);
        }
        let cx = sift_r3_pg_mcxt_create(pcx, c"sift map preagg inject".as_ptr(), err);
        if err_failed(err) {
            return finish_out(out, err, false);
        }
        let old_cx = sift_r3_pg_mcxt_switch(cx);
        let mut key_set = if nk > 0 {
            Some(InjKeySet::with_capacity(dict_n as usize, nk))
        } else {
            None
        };
        let mut row_cells: Vec<InjKeyCell> = Vec::with_capacity(nk);
        let (mut surv_seen, mut inj) = (0u32, true);
        let emit = em.cast::<CMapUnEmit>();
        let slot0: usize = (*emit).ncols as usize;
        let out_arr: *mut *mut CSiftVec = (*emit).out;
        let outv_arr: *mut CSiftVec = (*emit).outv;
        let out_data_arr: *mut *mut c_void = (*emit).out_data;
        let out_valid_arr: *mut *mut u64 = (*emit).out_valid;
        let bs = (*emit).obs;
        let key_slot_arr: *const c_int = (*pipe.cast::<CMapAggPipe>()).key_slot;
        let nderive: c_int = (*agg_spec).nderive;
        let mut base = 0u32;
        while base < dict_n && inj {
            let cnt = (VEC_LEN as u32).min(dict_n - base);
            let sv0 = (*out_data_arr.add(slot0)).cast::<CSiftStrView>();
            let valid0 = *out_valid_arr.add(slot0);
            *out_arr.add(slot0) = outv_arr.add(slot0);
            ptr::write_bytes(valid0, 0xff, VEC_WORDS);
            for r in 0..(cnt as usize) {
                let off0 = *dict.off.add(base as usize + r);
                let off1 = *dict.off.add(base as usize + r + 1);
                let sptr = dict.bytes.add(off0 as usize);
                *sv0.add(r) = vstr_make_inline(sptr, off1 - off0);
            }
            let mut v0 = CSiftVec::default();
            v0.data = sv0.cast();
            v0.valid = valid0;
            v0.len = cnt as u16;
            v0.all_valid = true;
            v0.dense = true;
            v0.r#type = SVEC_STRVIEW;
            ptr::write(outv_arr.add(slot0), v0);
            ptr::write_bytes(keep, 0, VEC_WORDS + 1);
            if filter_dict {
                sift_f2as_pg_inj_elem_eval_batch(eev.cast(), &v0, cnt, keep, err);
                if err_failed(err) {
                    break;
                }
            } else {
                for r in 0..(cnt as usize) {
                    *keep.add(r >> 6) |= 1u64 << (r & 63);
                }
            }
            let nwords = (cnt as usize).div_ceil(64);
            let mut nact = 0u32;
            ptr::write_bytes(bs, 0, 1);
            (*bs).n_raw = cnt as u16;
            let bs_mask = (*bs).mask.as_mut_ptr();
            for (w, &kw) in sift_pg_base::guard::opt_slice(keep, nwords)
                .iter()
                .enumerate()
            {
                *bs_mask.add(w) = kw;
                nact += kw.count_ones();
            }
            (*bs).n_active = nact as u16;
            (*bs).all_active = nact == cnt;
            if nact == 0 {
                base += VEC_LEN as u32;
                continue;
            }
            if nk == 0 {
                surv_seen += nact;
                inj = surv_seen <= 1;
                base += VEC_LEN as u32;
                continue;
            }
            for (k, &need) in need_drv.iter().enumerate().take(nderive as usize) {
                if need {
                    sift_f2as_pg_inj_run_derive(spec, em, k as c_int, cnt, err);
                    if err_failed(err) {
                        break;
                    }
                }
            }
            if err_failed(err) {
                break;
            }
            for &ki in kidx.iter().take(nk) {
                let ks = (*key_slot_arr.add(ki)) as usize;
                let v = &*(*out_arr.add(ks));
                if v.r#type == SVEC_DATUM {
                    inj = false;
                    break;
                }
            }
            if let Some(ref mut set) = key_set {
                for w in 0..nwords {
                    if !inj {
                        break;
                    }
                    let mut bits = *bs_mask.add(w);
                    while bits != 0 && inj {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        row_cells.clear();
                        for &ki in kidx.iter().take(nk) {
                            let ks = (*key_slot_arr.add(ki)) as usize;
                            let v = &*(*out_arr.add(ks));
                            let ok = v.all_valid || ((*v.valid.add(r >> 6) >> (r & 63)) & 1) != 0;
                            if !ok {
                                row_cells.push(InjKeyCell::Null);
                            } else if v.r#type == SVEC_STRVIEW {
                                let sv = *v.data.cast::<CSiftStrView>().add(r);
                                let ptr_b = vstr_bytes_inline(&sv);
                                let bytes = if sv.len == 0 {
                                    &[]
                                } else {
                                    slice::from_raw_parts(ptr_b, sv.len as usize)
                                };
                                row_cells.push(InjKeyCell::Bytes(bytes.to_vec()));
                            } else {
                                let val = if v.r#type == SVEC_F64 {
                                    distinct_f64_bits(*v.data.cast::<f64>().add(r))
                                } else if v.r#type == SVEC_I32 {
                                    i64::from(*v.data.cast::<i32>().add(r)) as u64
                                } else if v.r#type == SVEC_BOOL {
                                    u64::from(*v.data.cast::<u8>().add(r))
                                } else {
                                    *v.data.cast::<u64>().add(r)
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
            base += VEC_LEN as u32;
        }
        sift_r3_pg_mcxt_switch(old_cx);
        sift_f2as_pg_mcxt_delete(cx, err);
        finish_out(out, err, inj)
    }
}
#[derive(Debug)]
pub struct SiftR3RsPreaggCoverPartsArgs<'a0> {
    pub heap: *mut HostRel,
    pub base: *mut c_void,
    pub snap: *mut HostSnap,
    pub router: *const c_void,
    pub stored: *mut sift_abi::PgList,
    pub skip_out: *mut *const u64,
    pub nskip_out: *mut c_int,
    pub fold_fn: *const c_void,
    pub arg: *mut c_void,
    pub out: &'a0 mut *const c_void,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_rs_preagg_cover_parts(
    SiftR3RsPreaggCoverPartsArgs {
        heap,
        base,
        snap,
        router,
        stored,
        skip_out,
        nskip_out,
        fold_fn,
        arg,
        out,
        err,
    }: SiftR3RsPreaggCoverPartsArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = {
            *skip_out = ptr::null();
            *nskip_out = 0;
            if stored.is_null() {
                ptr::null()
            } else {
                sift_r3_pg_preagg_cover_parts(SiftR3PgPreaggCoverPartsArgs {
                    heap,
                    base: base.cast(),
                    snap,
                    router,
                    stored: stored.cast(),
                    skip_out,
                    nskip_out,
                    fold_fn,
                    arg,
                    err,
                })
            }
        };
        finish_out(out, err, res)
    }
}
pub unsafe fn sift_r3_rs_two_preagg_ctx_finish(
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_pg_two_preagg_ctx_finish(ctx, err) };
    err_status(err)
}
#[derive(Debug)]
pub struct SiftR3RsTwoPreaggCtxInitArgs<'a0> {
    pub ctx: *mut c_void,
    pub u: *mut c_void,
    pub outer_spec: *const c_void,
    pub outer_group: *mut c_void,
    pub plan: *const sift_abi::handles::Plan,
    pub ext: *const c_void,
    pub inner_spec: *const c_void,
    pub inner_group: *mut c_void,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub keys: *mut c_void,
    pub nkeys: c_int,
    pub snap: *mut HostSnap,
    pub router: *const c_void,
    pub stats: *mut sift_abi::handles::SiftAggScanStats,
    pub star: *mut c_void,
    pub shared_stored: *mut c_void,
    pub shared: *mut c_void,
    pub out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_rs_two_preagg_ctx_init(
    SiftR3RsTwoPreaggCtxInitArgs {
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
        out,
        err,
    }: SiftR3RsTwoPreaggCtxInitArgs<'_>,
) -> SiftStatus {
    unsafe {
        let res = sift_r3_pg_two_preagg_ctx_init(SiftR3PgTwoPreaggCtxInitArgs {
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
        });
        finish_out(out, err, res)
    }
}
