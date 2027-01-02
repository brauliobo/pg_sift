use crate::common::call_eb;
use crate::leaf::pg::{
    sift_f2as_pg_inj_elem_eval_batch, sift_f2as_pg_inj_pgexpr_inputs, sift_f2as_pg_inj_run_derive,
    sift_f2as_pg_mcxt_delete, sift_r3_pg_mcxt_create,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::two_preagg::{InjKeyCell, InjKeySet, common_grouping_key_mask};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggPipe;
use sift_pg_agg_exec::consts::SIFT_AGG_MAX_DERIVE;
use sift_pg_agg_exec::unnest::plan::CSiftUnEmit;
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW,
};
use sift_pg_agg_exec::{abi::spec::CSiftAggSpec, shared::exec_vexpr_expr_str::CSiftAggCol};
use sift_pg_agg_plan::plan::consts::{SAGG_SRC_ELEM, SVD_PG_EXPR};
use sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_cols;
use sift_pg_f2_storage::consts::SIFT_AGG_MAX_KEYS;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn vstr_make_inline(bytes: &[u8]) -> CSiftStrView {
    let len = bytes.len() as u32;
    let mut raw = [0u8; 16];
    raw[0..4].copy_from_slice(&len.to_ne_bytes());
    if len > 12 {
        raw[4..8].copy_from_slice(&bytes[..4]);
        raw[8..16].copy_from_slice(&(bytes.as_ptr() as usize as u64).to_ne_bytes());
    } else if len > 0 {
        raw[4..4 + bytes.len()].copy_from_slice(bytes);
    }
    unsafe { ptr::read_unaligned(raw.as_ptr().cast::<CSiftStrView>()) }
}
use sift_f2_agg::map_preagg::kmap::canonical_f64_distinct_bits as distinct_f64_bits;
fn mark_slot0_derives(
    spec: &sift_abi::handles::SiftAggSpec,
    col: &CSiftAggCol,
    need: &mut [bool; SIFT_AGG_MAX_DERIVE],
) -> Result<(), SiftError> {
    unsafe {
        let derive: c_int = col.derive;
        if derive == 0 {
            return Ok(());
        }
        let k = (derive - 1) as usize;
        if k >= SIFT_AGG_MAX_DERIVE || need[k] {
            return Ok(());
        }
        need[k] = true;
        let drv = &(*core::ptr::from_ref(spec).cast::<CSiftAggSpec>()).derive[k];
        if drv.kind != SVD_PG_EXPR {
            for i in 0..drv.ncond as usize {
                mark_slot0_derives(spec, &*(&raw const drv.cond[i]).cast(), need)?;
            }
            mark_slot0_derives(spec, &*(&raw const drv.src).cast(), need)
        } else {
            let mut buf: [CSiftAggCol; 32] = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut nin = 0;
            call_eb(|eb| {
                let bytes = sift_pg_base::guard::opt_slice_mut(buf.as_mut_ptr().cast::<u8>(), size_of_val(&buf));
                sift_f2as_pg_inj_pgexpr_inputs(&*spec, drv, bytes, &mut nin, eb);
            })?;
            for i in 0..nin as usize {
                mark_slot0_derives(spec, &*buf.as_ptr().add(i).cast(), need)?;
            }
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_agg_preagg_map_injective(
    spec: &sift_abi::handles::SiftAggSpec,
    em: *mut c_void,
    eev: *mut c_void,
    pipe: *const c_void,
    dict_ptr: &CSiftGranuleDict,
    pcx: Option<&HostMemCtx>,
    keep: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let agg_spec = &*core::ptr::from_ref(spec).cast::<CSiftAggSpec>();
        let nsets = agg_spec.sets.count();
        let common_mask = if nsets > 0 {
            let masks = &agg_spec.sets[..nsets as usize];
            common_grouping_key_mask(masks)
        } else {
            !0u32
        };
        let keys = &*agg_spec.keys;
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
            if sift_pg_agg_plan::plan::bridge::ast_helpers::col_only_elem_slot0_impl(agg_spec, k, false)? {
                kidx[nk] = i;
                nk += 1;
                mark_slot0_derives(spec, &k, &mut need_drv)?;
            }
        }
        let dict = dict_ptr;
        let dict_n = dict.n;
        if dict_n <= 1 {
            return Ok(true);
        }
        let filter_dict = !eev.is_null()
            && (sift_agg_elem_eval_cols(sift_pg_base::pg::borrow::PgRef::from_raw(eev.cast())) & !1u64) == 0;
        if nk == 0 && !filter_dict {
            return Ok(false);
        }
        let cx = call_eb(|eb| {
            sift_r3_pg_mcxt_create(sift_pg_base::pg::mem::context_ptr(pcx), c"sift map preagg inject".as_ptr(), eb)
        })?;
        let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let run_res = (|| -> Result<bool, SiftError> {
            let mut key_set = (nk > 0).then(|| InjKeySet::with_capacity(dict_n as usize, nk));
            let mut row_cells: Vec<InjKeyCell> = Vec::with_capacity(nk);
            let (mut surv_seen, mut inj) = (0u32, true);
            let emit = &*em.cast::<CSiftUnEmit>();
            let slot0 = emit.ncols as usize;
            let (out_arr, outv_arr, out_data_arr, out_valid_arr, bs) =
                (emit.out, emit.outv, emit.out_data, emit.out_valid, emit.obs);
            let key_slot_arr = (&*pipe.cast::<CSiftAggPipe>()).key_slot;
            let nderive = agg_spec.nderive as usize;
            let dict_offs = sift_pg_base::guard::opt_slice(dict.off, dict_n as usize + 1);
            for base in (0..dict_n).step_by(VEC_LEN) {
                if !inj {
                    break;
                }
                let cnt = (VEC_LEN as u32).min(dict_n - base);
                let cnt_u = cnt as usize;
                let sv0 = sift_pg_base::guard::opt_slice(out_data_arr, slot0 + 1)[slot0].cast::<CSiftStrView>();
                let valid0 = sift_pg_base::guard::opt_slice(out_valid_arr, slot0 + 1)[slot0];
                sift_pg_base::guard::opt_slice_mut(out_arr, slot0 + 1)[slot0] = outv_arr.add(slot0);
                sift_pg_base::guard::opt_slice_mut(valid0, VEC_WORDS).fill(u64::MAX);
                let sv0_sl = sift_pg_base::guard::opt_slice_mut(sv0, cnt_u);
                for (r, slot) in sv0_sl.iter_mut().enumerate() {
                    let idx = base as usize + r;
                    let off0 = dict_offs[idx];
                    let off1 = dict_offs[idx + 1];
                    let sptr = dict.bytes.add(off0 as usize);
                    *slot = vstr_make_inline(sift_pg_base::guard::opt_slice(sptr.cast(), (off1 - off0) as usize));
                }
                let v0 = CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                    data: sv0.cast(),
                    valid: valid0,
                    len: cnt as u16,
                    all_valid: true,
                    dense: true,
                    r#type: SVEC_STRVIEW,
                    ..Default::default()
                })?;
                ptr::write(outv_arr.add(slot0), v0);
                let keep_sl = sift_pg_base::guard::opt_slice_mut(keep, VEC_WORDS + 1);
                keep_sl.fill(0);
                if filter_dict {
                    call_eb(|eb| {
                        sift_f2as_pg_inj_elem_eval_batch(
                            &mut *eev.cast::<sift_abi::handles::SiftAggElemEval>(),
                            &v0,
                            cnt,
                            keep_sl,
                            eb,
                        )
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
                            sift_f2as_pg_inj_run_derive(&*spec, &mut *em, k as c_int, cnt, eb);
                        })?;
                    }
                }
                for &ki in kidx.iter().take(nk) {
                    let ks = sift_pg_base::guard::opt_slice(key_slot_arr, ki + 1)[ki] as usize;
                    let vp = sift_pg_base::guard::opt_slice(out_arr, ks + 1)[ks];
                    if (&*vp).ty() == SVEC_DATUM {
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
                                let ks = sift_pg_base::guard::opt_slice(key_slot_arr, ki + 1)[ki] as usize;
                                let v = &*sift_pg_base::guard::opt_slice(out_arr, ks + 1)[ks];
                                let ok = v.all_valid
                                    || ((sift_pg_base::guard::opt_slice(v.valid_mut_ptr(), (r >> 6) + 1)[r >> 6]
                                        >> (r & 63))
                                        & 1)
                                        != 0;
                                if !ok {
                                    row_cells.push(InjKeyCell::Null);
                                } else if v.ty() == SVEC_STRVIEW {
                                    let sv_p: *const CSiftStrView = v.data_mut_ptr().cast();
                                    let sv = sift_pg_base::guard::opt_slice(sv_p, r + 1)[r];
                                    row_cells.push(InjKeyCell::Bytes(sv.as_bytes().to_vec()));
                                } else {
                                    let val = if v.ty() == SVEC_F64 {
                                        distinct_f64_bits(core::ptr::read_unaligned(
                                            v.data_mut_ptr().cast::<u64>().add(r),
                                        ))
                                    } else if v.ty() == SVEC_I32 {
                                        i64::from(core::ptr::read_unaligned(v.data_mut_ptr().cast::<i32>().add(r)))
                                            as u64
                                    } else if v.ty() == SVEC_BOOL {
                                        u64::from(*v.data_mut_ptr().cast::<u8>().add(r))
                                    } else {
                                        core::ptr::read_unaligned(v.data_mut_ptr().cast::<u64>().add(r))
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
    }
}
