use super::try_gran::{two_preagg_fold_cells, two_preagg_fold_dist};
use crate::preagg::cells::sift_agg_preagg_try_meas_acc;
use crate::preagg::cells::view::PreaggCells;
use crate::preagg::dist::sift_agg_preagg_cal_value;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::core::abi::{
    CInterval, CMemoryContextCallback, CSiftTwoExtPlan, CTwoCompIndex, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx,
    NullSubBinOverride, TWO_DIST_BINS, TWO_KEY_ATTR, TWO_KEY_CONST, TWO_KEY_DIM, TWO_KEY_MONTH, TWO_KEY_SHIFTED_MONTH,
    TWO_MAX_AGGS, TWO_MAX_DIST, TWO_MAX_KEYS, TWO_MUNIT_MONTH, TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_STAR_MAX_DIMS,
    TWO_SVEC_I32, agg_class, cell_day, two_preagg_cell_fcnt,
};
use crate::two::core::comp::{two_preagg_comp_count, two_preagg_lookup_rows};
use crate::two::core::pg::sift_f2pg_two_exact_float;
use crate::two::core::spine::sift_two_put_payload;
use crate::two::shared::cache::{TwoSharedComp, TwoSharedDim, TwoSharedDist, TwoSharedSel, two_preagg_month_matches};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::HostMemCtx;
use sift_abi::acc::{Acc, FoldErr};
use sift_abi::agg::SAGG_AVG;
use sift_f2_agg::key_buf::{KeyBuf, KeyPart};
use sift_f2_agg::preagg::{IntMeasInput, MeasAccResult, try_int_meas_acc};
use sift_f2_agg::scan::sink_pull::{SVEC_BOOL, SVEC_I32, SVEC_STRVIEW};
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_ELEM_MINMAX,
    STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG, STWO_AGG_FACT_AVG, STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL,
    lookup_null_sub_bin_override, two_bin_count_sum,
};
use sift_f2_agg::two_preagg::fold_engine::{
    SAGG_C_F64, SAGG_COUNT_DISTINCT, SAGG_SUM, SIFT_AGG_FSUM_COUNT_MASK, TwoAcc, TwoAggDesc, scale_two_accs,
};
use sift_f2_agg::two_preagg::worker_pool::{
    RawAggAcc, RawTwoKey, ReducedCell, TwoParWorkerState, compute_native_keys_mask,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::sift_agg_acc_combine;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_date};
use sift_pg_agg_exec::{CSiftVec, CSiftVecParts};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub const TWO_FOLD_GRANULES: usize = 32;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoDistSet {
    pub offset: u32,
    pub count: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoDistInput {
    pub cap: u32,
    pub dim: u8,
    pub bin: u8,
}
pub(crate) struct TwoFoldGran {
    pub cx: *mut HostMemCtx,
    pub bind: CTwoPartBind,
    pub comp: CTwoCompIndex,
    pub shared_comp: Option<std::rc::Rc<TwoSharedComp>>,
    pub shared_sel: Option<std::rc::Rc<TwoSharedSel>>,
    pub gran: CPreaggGran,
    pub gd: CGranuleDesc,
    pub g: u32,
    pub nmatch: u32,
    pub matches: *mut u32,
    pub use_month_cells: bool,
    pub has_const_month: bool,
    pub const_month: i64,
    pub pass: *mut bool,
    pub sel: *mut u32,
    pub nsel: u32,
    pub null_sub_zero_mask: *mut u64,
    pub null_sub_overrides: *const NullSubBinOverride,
    pub null_sub_noverrides: u32,
    pub reduced: Result<bool, FoldErr>,
    pub dist_off: u64,
    pub dist_bytes: *const u8,
    pub dist_len: usize,
    pub values_len: usize,
    pub acc: *mut Acc,
    pub acc_ok: *mut bool,
    pub lookup: *mut [u32; TWO_STAR_MAX_DIMS],
    pub month_rows: *mut u32,
    pub month_count: *mut u32,
    pub month_stride: u32,
    pub key_mask: u32,
    pub nkeys: i32,
    pub key_valid: *mut u32,
    pub key_ok: *mut bool,
    pub key_err: Option<SiftError>,
    pub keys: *mut CTwoKeyValue,
    pub shared_dim: [Option<std::rc::Rc<TwoSharedDim>>; TWO_MAX_KEYS],
    pub sets: *mut TwoDistSet,
    pub values: *mut i64,
    pub nsets: i32,
    pub set_slot: [[i8; TWO_DIST_BINS]; TWO_MAX_DIST],
    pub input: [TwoDistInput; TWO_MAX_DIST * TWO_DIST_BINS],
    pub shared_dist: [Option<std::rc::Rc<TwoSharedDist>>; TWO_MAX_DIST * TWO_DIST_BINS],
}
impl TwoFoldGran {
    #[inline]
    pub(crate) fn sel_slice(&self) -> &[u32] {
        // SAFETY: `sel` holds `nsel` selected cell indices.
        unsafe { opt_slice(self.sel, self.nsel as usize) }
    }
}
#[repr(C)]
pub(crate) struct TwoPreaggBatchBox {
    pub(super) cb: CMemoryContextCallback,
    pub ctx: *mut CTwoPreaggCtx,
    pub gran: [*mut TwoFoldGran; TWO_FOLD_GRANULES],
    pub ready: [AtomicU32; TWO_FOLD_GRANULES],
    pub threads: i32,
    pub key_mask: u32,
    pub n: u32,
    pub bytes: u64,
    pub budget: u64,
    pub next: AtomicU32,
    pub pass_buf: *mut bool,
    pub sel_buf: *mut u32,
    pub pass_cap: u32,
    pub can_reduce: bool,
    pub exact_float: bool,
    pub agg_op: [u8; TWO_MAX_AGGS],
    pub agg_nan: [u8; TWO_MAX_AGGS],
    pub key_type: [u8; TWO_MAX_KEYS],
    pub workers: Vec<TwoParWorkerState>,
    pub states: *mut TwoParWorkerState,
    pub nworkers_prepared: i32,
    pub cx_pool: Vec<ptr::NonNull<HostMemCtx>>,
}
pub(super) unsafe extern "C" fn two_batch_gone(arg: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(arg.cast::<TwoPreaggBatchBox>()) };
}
#[inline(always)]
pub(crate) fn two_agg_desc_at(ctx: &CTwoPreaggCtx, pb: Option<&CTwoPartBind>, j: usize) -> TwoAggDesc {
    let pl = ctx.plan();
    let am = &pl.agg[j];
    let outer = ctx.outer_spec();
    let oa = &outer.calls[j];
    TwoAggDesc {
        src: am.src as u8,
        outer_kind: oa.kind,
        arg_cls: agg_class(oa.arg.typid),
        ecol: am.ecol,
        meas: pb.map_or(-1, |p| p.aggs[j].meas),
        fclause: ctx.ext().map_or(0, |e| e.agg_fclause[j]),
        bin_mask: pb.map_or(0, |p| p.aggs[j].bin_mask),
        rewrite_dist_id: ((pl.rewrite_dist_id >> (j as u32)) & 1) != 0,
    }
}
pub(super) const SIFT_PM_SPECIAL_MASK: u32 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 7);

#[inline(always)]
pub(super) fn group_acc_of_f64_sum_finite(hi: f64, lo: f64, n: i64, exact_float: bool, out: &mut Acc) {
    if exact_float {
        *out = Acc { n, v0: (hi + lo).to_bits(), ..Acc::default() };
        return;
    }
    *out = Acc { n, ..Acc::default() };
    out.fsum_put(hi);
    if hi == 0.0 || lo != 0.0 {
        out.fsum_put(lo);
    }
}

pub(super) fn two_try_meas_acc(
    ctx: &CTwoPreaggCtx,
    j: usize,
    desc: &TwoAggDesc,
    pmr: &crate::preagg::cells::CSiftPreaggMeasure,
    exact_float: bool,
    acc: &mut Acc,
) -> bool {
    unsafe {
        let outer = &*ctx.outer_spec;
        if desc.arg_cls == SAGG_C_F64 {
            if pmr.count_nonnull == 0 {
                *acc = Acc::default();
                return true;
            }
            if (pmr.flags & SIFT_PM_SPECIAL_MASK) == 0 && (desc.outer_kind == SAGG_SUM || desc.outer_kind == SAGG_AVG) {
                let f = pmr.u.f;
                if f.sum_hi.is_finite() && f.sum_lo.is_finite() {
                    group_acc_of_f64_sum_finite(f.sum_hi, f.sum_lo, pmr.count_nonnull as i64, exact_float, acc);
                    return true;
                }
            }
            *acc = Acc::default();

            return sift_agg_preagg_try_meas_acc(&outer.calls[j], pmr, acc);
        }
        let im = pmr.u.i;
        match try_int_meas_acc(
            desc.outer_kind,
            IntMeasInput {
                count_nonnull: pmr.count_nonnull,
                sum_lo: im.sum_lo,
                sum_hi: im.sum_hi,
                min_i: im.min_i,
                max_i: im.max_i,
            },
        ) {
            MeasAccResult::Direct { n, v0, v1 } => {
                *acc = Acc { n, v0, v1, aux: 0 };
                true
            }
            _ => {
                *acc = Acc::default();

                sift_agg_preagg_try_meas_acc(&outer.calls[j], pmr, acc)
            }
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cell_bin_count_sum(
    stored: crate::preagg::cells::view::StoredCell<'_>,
    pb: &CTwoPartBind,
    cell: u32,
    agg_idx: u8,
    bin_mask: u8,
    fcnt: u64,
    overrides: &[NullSubBinOverride],
    bins: &mut Option<[u32; 5]>,
) -> u64 {
    if !overrides.is_empty()
        && let Some(exact) = lookup_null_sub_bin_override(overrides, cell, agg_idx)
    {
        return exact;
    }
    two_bin_count_sum(bins.get_or_insert_with(|| stored.aggregate_bins(pb.is_list)), bin_mask, fcnt)
}
pub(super) fn elem_cnt_star_val(
    pb: &CTwoPartBind,
    comp: &CTwoCompIndex,
    stored: crate::preagg::cells::view::StoredCell<'_>,
    desc: &TwoAggDesc,
    j: usize,
) -> u64 {
    if desc.fclause > 0 {
        two_preagg_comp_count(pb, comp, stored, j)
    } else if pb.nn_meas >= 0 {
        stored.measure(pb.nn_meas).count_nonnull
    } else {
        stored.header().row_count
    }
}

#[inline]
pub(super) fn apply_elem_sum_avg_n(acc: &mut Acc, desc: &TwoAggDesc, exact_float: bool, fnn: u64) {
    acc.n = if desc.arg_cls == SAGG_C_F64 && !exact_float {
        (((acc.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK) | (fnn & SIFT_AGG_FSUM_COUNT_MASK)) as i64
    } else {
        fnn as i64
    };
}

pub(super) enum CellStep {
    Count(u64),
    Sum(u64, bool),
    Meas(Acc),
    Skip,
}

pub(super) struct CellEvalCtx<'a> {
    pub pb: &'a CTwoPartBind,
    pub comp: &'a CTwoCompIndex,
    pub stored: crate::preagg::cells::view::StoredCell<'a>,
    pub cell: u32,
    pub fcnt: u64,
    pub null_sub_overrides: &'a [NullSubBinOverride],
}

impl CellEvalCtx<'_> {
    #[inline]
    pub(super) fn eval_step(
        &self,
        ctx: &CTwoPreaggCtx,
        j: usize,
        desc: &TwoAggDesc,
        exact_float: bool,
        bins_cached: &mut Option<[u32; 5]>,
    ) -> Result<CellStep, ()> {
        let m_agg = |m| self.stored.aggregate_measure(m, self.pb.is_list);
        Ok(match desc.src {
            STWO_AGG_FACT_COUNT => CellStep::Count(self.fcnt),
            STWO_AGG_DIM_COUNT => {
                let d = self.pb.cdim.get(desc.ecol as usize).copied().unwrap_or(-1);
                if d >= 0 && ((self.stored.header().dim_null_mask >> (d as u32)) & 1) != 0 {
                    CellStep::Skip
                } else {
                    CellStep::Count(self.fcnt)
                }
            }
            STWO_AGG_FACT_NONNULL => CellStep::Count(m_agg(desc.meas).count_nonnull),
            STWO_AGG_ELEM_CNT_STAR => CellStep::Sum(elem_cnt_star_val(self.pb, self.comp, self.stored, desc, j), true),
            STWO_AGG_ELEM_CNT_COL => CellStep::Sum(self.stored.measure(desc.meas).count_nonnull, true),
            STWO_AGG_BIN_COUNT => CellStep::Sum(
                cell_bin_count_sum(
                    self.stored,
                    self.pb,
                    self.cell,
                    j as u8,
                    desc.bin_mask,
                    self.fcnt,
                    self.null_sub_overrides,
                    bins_cached,
                ),
                desc.outer_kind == SAGG_SUM,
            ),
            STWO_AGG_FACT_AVG | STWO_AGG_ELEM_SUM | STWO_AGG_ELEM_MINMAX | STWO_AGG_ELEM_SUM_AVG => {
                let pm = if desc.src == STWO_AGG_FACT_AVG { m_agg(desc.meas) } else { self.stored.measure(desc.meas) };
                let mut acc = Acc::default();
                if !two_try_meas_acc(ctx, j, desc, pm, exact_float, &mut acc) {
                    return Err(());
                }
                if desc.src == STWO_AGG_ELEM_SUM_AVG {
                    apply_elem_sum_avg_n(&mut acc, desc, exact_float, m_agg(desc.meas).count_nonnull);
                }
                CellStep::Meas(acc)
            }
            _ => CellStep::Skip,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn two_preagg_cell_accs_with_descs(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    comp: &CTwoCompIndex,
    stored: crate::preagg::cells::view::StoredCell<'_>,
    cell: u32,
    zero_mask: u64,
    null_sub_overrides: &[NullSubBinOverride],
    exact_float: bool,
    zero_unused: bool,
    descs: &[TwoAggDesc],
    outs: &mut [Acc],
) -> bool {
    let fcnt = two_preagg_cell_fcnt(pb, stored);
    let eval = CellEvalCtx { pb, comp, stored, cell, fcnt, null_sub_overrides };
    let mut bins_cached = None;
    for (j, (acc, desc)) in outs.iter_mut().zip(descs.iter()).enumerate() {
        if desc.src == 0 {
            if zero_unused {
                *acc = Acc::default();
            }
            continue;
        }
        let Ok(step) = eval.eval_step(ctx, j, desc, exact_float, &mut bins_cached) else {
            return false;
        };
        *acc = match step {
            CellStep::Count(n) => Acc { n: n as i64, ..Acc::default() },
            CellStep::Sum(sum, is_sum) => Acc {
                n: if is_sum { fcnt as i64 } else { sum as i64 },
                v0: if is_sum { sum } else { 0 },
                ..Acc::default()
            },
            CellStep::Meas(a) => a,
            CellStep::Skip => Acc::default(),
        };
        if desc.rewrite_dist_id && desc.outer_kind == SAGG_COUNT_DISTINCT {
            if j < 64 && ((zero_mask >> j) & 1) != 0 {
                acc.n = 0;
                acc.v0 = 0;
            } else {
                acc.v0 = acc.n as u64;
            }
        }
    }
    true
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_scale_accs(ctx: &CTwoPreaggCtx, ac: &mut [Acc], mult: u64) -> Result<(), SiftError> => {
        let na = (&*ctx.outer_spec).calls.count().clamp(0, TWO_MAX_AGGS as i32) as usize;
        let mut descs = [core::mem::MaybeUninit::<TwoAggDesc>::uninit(); TWO_MAX_AGGS];
        let mut tvec = [core::mem::MaybeUninit::<TwoAcc>::uninit(); TWO_MAX_AGGS];
        let exact_float = sift_f2pg_two_exact_float();

        for j in 0..na {
            descs[j].write(two_agg_desc_at(ctx, None, j));
            tvec[j].write(TwoAcc { n: ac[j].n, v0: ac[j].v0, v1: ac[j].v1 });
        }
        let dp: *const TwoAggDesc = descs.as_ptr().cast();
        let tp: *mut TwoAcc = tvec.as_mut_ptr().cast();
        let (descs_init, tvec_init) = (opt_slice(dp, na), opt_slice_mut(tp, na));
        if !scale_two_accs(descs_init, tvec_init, exact_float, mult) {
            return sift_pg_base::pg::error::pg_try(|eb| {
                sift_pg_f2_storage::storage::leaf::primitives::float_overflow_error(eb)
            });
        }
        for (a, t) in ac.iter_mut().zip(tvec_init) {
            (a.n, a.v0, a.v1) = (t.n, t.v0, t.v1);
        }
        Ok(())
    };
}
pub(super) fn native_keys(ctx: &CTwoPreaggCtx) -> u32 {
    let nk = ctx.outer_spec().keys.count().clamp(0, TWO_MAX_KEYS as i32) as usize;
    let mut ext_kinds = [0u8; TWO_MAX_KEYS];
    let mut ext_dims = [0i32; TWO_MAX_KEYS];
    let ext = ctx.ext();
    if let Some(e) = ext {
        for i in 0..nk {
            ext_kinds[i] = e.keys[i].kind;
            ext_dims[i] = e.keys[i].dim;
        }
    }
    let plan = ctx.plan();
    compute_native_keys_mask(
        ext.is_some(),
        ext.is_some_and(|e| e.month_shifted),
        ext.map_or(-1, |e| e.month_iv_pay),
        ctx.sp.lookup_expand,
        plan.month_key_idx,
        &plan.key_ecol[..nk],
        &ext_kinds[..nk],
        &ext_dims[..nk],
    )
}
pub(crate) fn two_preagg_cal_key(
    pb: &CTwoPartBind,
    grp: &CSiftPreaggGroupHdr,
    ext: Option<&CSiftTwoExtPlan>,
    has_const_month: bool,
    const_month: i64,
    shift_iv: Option<&CInterval>,
    out: &mut i64,
) -> bool {
    let d = pb.eb.month_key_dim;
    unsafe {
        let cd = &(&*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let Some(e) = ext.filter(|e| e.month_shifted || e.month_unit != TWO_MUNIT_MONTH) else {
            if has_const_month {
                *out = const_month;
                return true;
            }
            if ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
                return false;
            }
            return sift_agg_preagg_cal_value(
                &*cd,
                grp,
                d,
                pb.eb.cal_stride,
                pb.eb.cal_typid,
                if pb.eb.cal_stride != 0 { pb.eb.cal_date_source } else { true },
                false,
                out,
            );
        };
        let mut d0 = if has_const_month {
            const_month as i32
        } else if ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
            return false;
        } else {
            let mut val = 0i64;
            let ok = sift_agg_preagg_cal_value(
                &*cd,
                grp,
                d,
                sift_agg_month_unit_stride(e.month_unit),
                TWO_PG_DATEOID,
                true,
                false,
                &mut val,
            );
            if !ok {
                return false;
            }
            val as i32
        };
        if e.month_shifted {
            let iv = shift_iv.unwrap_or(&e.month_const_iv);
            if !sift_agg_shift_date(d0, iv, &mut d0) {
                return false;
            }
        }
        *out = i64::from(d0);
        true
    }
}
fn project_native(ctx: &CTwoPreaggCtx, f: &TwoFoldGran, grp: &CSiftPreaggGroupHdr, c: u32) -> Result<bool, SiftError> {
    let pb = &f.bind;
    unsafe {
        let nc = f.gran.ncells as usize;
        let nk = f.nkeys.max(0) as usize;
        let keys_sl = opt_slice_mut(f.keys, nc * nk);
        let Some(row_dst) = keys_sl.get_mut((c as usize) * nk..(c as usize + 1) * nk) else {
            return Ok(false);
        };
        let lookup_sl = opt_slice(f.lookup, nc);
        let plan = &*ctx.plan;
        let cd = &*(&(&*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc);
        let (mut valid, mut m) = (0u32, f.key_mask);
        for dst in row_dst {
            if m == 0 {
                break;
            }
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let (key, kind) = crate::two::core::abi::resolve_key_kind(ctx, i);
            let v = &*ctx.keyvec[i];
            if let Some(sd) = f.shared_dim[i].as_ref() {
                if !sd.ok {
                    return Ok(false);
                }
                if sd.valid[c as usize] != 0 {
                    *dst = sd.vals[c as usize];
                    valid |= 1u32 << (i as u32);
                }
                continue;
            }
            if kind == TWO_KEY_DIM {
                let Some(kp) = key else {
                    return Ok(false);
                };
                let mut ok = 0u64;
                let mut tmp = CSiftVec::from_parts(CSiftVecParts {
                    data: core::ptr::from_mut(dst).cast(),
                    valid: &raw mut ok,
                    r#type: v.ty(),
                    ..Default::default()
                })?;
                let du = kp.dim as usize;
                let Some(lrow) = lookup_sl.get(c as usize).map(|r| r[du]) else {
                    return Ok(false);
                };
                sift_two_put_payload(ctx.dimension(du), lrow, kp.pay, Some(&mut tmp), 0)?;
                valid |= (ok as u32) << (i as u32);
                continue;
            }
            if kind == TWO_KEY_CONST {
                if ((ctx.sp.const_valid >> (i as u32)) & 1) != 0 {
                    *dst = ctx.sp.const_key[i];
                    valid |= 1u32 << (i as u32);
                }
                continue;
            }
            if kind == TWO_KEY_MONTH || kind == TWO_KEY_SHIFTED_MONTH {
                let mut val = 0i64;
                if two_preagg_cal_key(pb, grp, ctx.ext.as_ref(), f.has_const_month, f.const_month, None, &mut val) {
                    dst.words[0] = if v.ty() == TWO_SVEC_I32 { u64::from(val as u32) } else { val as u64 };
                    valid |= 1u32 << (i as u32);
                }
                continue;
            }
            let dim = if kind == TWO_KEY_ATTR {
                pb.attr_dim[i]
            } else {
                let idx = key.map_or(plan.key_ecol[i], |k| k.idx) as usize;
                pb.cdim[idx]
            };
            let value = if dim >= 0 {
                let du = dim as usize;
                if ((grp.dim_null_mask >> (du as u32)) & 1) != 0 {
                    continue;
                }
                if cd.dim_kind[du] == TWO_PDIM_DATE_DAY { i64::from(cell_day(cd, grp, du)) } else { grp.keys[du] }
            } else {
                if kind != TWO_KEY_ATTR || pb.attr_zleaf[i] < 0 {
                    continue;
                }
                let Some(z) = crate::two::core::abi::zone_at(pb.attr_zones[i], f.g) else {
                    continue;
                };
                if z.nnull == f.gd.nrows as u32 {
                    continue;
                }
                z.lo_bits as i64
            };
            let dict = usize::try_from(dim).ok().and_then(|d| pb.dict.get(d));
            let Some(key) = super::native_attr(v.ty(), dict, value) else { return Ok(false) };
            *dst = key;
            valid |= 1u32 << (i as u32);
        }
        if let Some(kv) = opt_slice_mut(f.key_valid, nc).get_mut(c as usize) {
            *kv = valid;
        }
        Ok(true)
    }
}
crate::scan::pg_safe_fns! {
    pub(super) fold_gran(ctx: &mut CTwoPreaggCtx, f: &TwoFoldGran) -> Result<(), SiftError> => {
        let cd = &(&*f.bind.pp).cube[f.bind.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let o = GranuleOffer::of_granule(f.g, &f.gd);
        ctx.pb = f.bind;
        ctx.comp_ix = f.comp;
        ctx.use_month_cells = f.use_month_cells;
        ctx.has_const_month = f.has_const_month;
        ctx.const_month = f.const_month;
        ctx.has_period_row = false;
        let result = two_preagg_fold_cells(ctx, &o, &*cd, f)
            .and_then(|()| if ctx.pb.has_dist { two_preagg_fold_dist(ctx, &o, &*cd, f, true) } else { Ok(()) });
        ctx.has_period_row = false;
        result
    };
}
crate::scan::pg_safe_fns! {
    str_view_bytes(raw: &RawTwoKey) -> &[u8] => {
    let len = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if len <= 12 {
        return &raw[4..4 + len];
    }
    let p = usize::from_ne_bytes([raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]) as *const u8;
    { opt_slice(p, len) }
    };
}
fn push_two_key(key: &mut KeyBuf, vtype: u8, raw: &RawTwoKey) {
    let word = |b: [u8; 8]| KeyPart::Word(u64::from_ne_bytes(b));
    key.push(match u32::from(vtype) {
        SVEC_I32 => word([raw[0], raw[1], raw[2], raw[3], 0, 0, 0, 0]),
        SVEC_BOOL => KeyPart::Word(u64::from(raw[0] != 0)),
        SVEC_STRVIEW => KeyPart::Bytes(str_view_bytes(raw)),
        _ => word([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]),
    });
}
fn worker_reduce_gran(batch: &TwoPreaggBatchBox, w: &mut TwoParWorkerState, f: &mut TwoFoldGran) {
    unsafe {
        let ctx = &*batch.ctx;
        let outer = &*ctx.outer_spec;
        let nk = outer.keys.len();
        let na = outer.calls.len();
        let (ns, nc) = (f.nsel as usize, f.gran.ncells as usize);
        if ns == 0 {
            return;
        }
        let ktypes = &batch.key_type[..nk];
        let sel_s = opt_slice(f.sel, ns);
        let pass_s = opt_slice(f.pass, nc);
        let aok_s = opt_slice(f.acc_ok, nc);
        let kok_s = opt_slice(f.key_ok, nc);
        let kval_s = opt_slice(f.key_valid, nc);
        let keys_s = {
            let ptr: *const RawTwoKey = f.keys.cast();
            opt_slice(ptr, nc * nk)
        };
        let accs_s = {
            let ptr: *const RawAggAcc = f.acc.cast();
            opt_slice(ptr, nc * na)
        };
        let all_ok = sel_s.iter().all(|&c| {
            let cu = c as usize;
            cu < nc && pass_s[cu] && aok_s[cu] && (nk == 0 || kok_s[cu])
        });
        f.reduced = w.reduce_gran(
            nk,
            na,
            ns,
            all_ok,
            |si, key| {
                let cu = sel_s[si] as usize;
                if !pass_s[cu] {
                    return None;
                }
                let valid = if nk > 0 { kval_s[cu] } else { 0 };
                let keys = if nk > 0 { &keys_s[cu * nk..(cu + 1) * nk] } else { &[] };
                key.push(KeyPart::Word(u64::from(valid)));
                for (i, raw) in keys.iter().enumerate() {
                    if ((valid >> i) & 1) != 0 {
                        push_two_key(key, ktypes[i], raw);
                    }
                }
                Some(ReducedCell { valid, keys, accs: &accs_s[cu * na..(cu + 1) * na] })
            },
            |j, dst, src| {
                sift_agg_acc_combine(
                    u32::from(batch.agg_op[j]),
                    u32::from(batch.agg_nan[j]),
                    &mut *dst.as_mut_ptr().cast::<Acc>(),
                    &*src.as_ptr().cast::<Acc>(),
                )
            },
        );
    }
}
fn prep_gran(ctx: &CTwoPreaggCtx, exact_float: bool, f: &mut TwoFoldGran) {
    unsafe {
        let cd_ptr = &(&*f.bind.pp).cube[f.bind.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let (cd, naggs) = (&*cd_ptr, (&*ctx.outer_spec).calls.len());
        let gd = f.gd;
        let o = GranuleOffer::of_granule(f.g, &gd);
        let mut off = 0u32;
        let mut descs_buf = [core::mem::MaybeUninit::<TwoAggDesc>::uninit(); TWO_MAX_AGGS];
        let na_descs = naggs.min(TWO_MAX_AGGS);
        for j in 0..na_descs {
            descs_buf[j].write(two_agg_desc_at(ctx, Some(&f.bind), j));
        }
        let descs = {
            let ptr: *const TwoAggDesc = descs_buf.as_ptr().cast();
            opt_slice(ptr, na_descs)
        };
        let nc = f.gran.ncells as usize;
        let nsets = f.nsets.max(0) as usize;

        let key_ok_sl = opt_slice_mut(f.key_ok, nc);
        let zmask_sl = opt_slice(f.null_sub_zero_mask, nc);
        let acc_ok_sl = opt_slice_mut(f.acc_ok, nc);
        let acc_sl = opt_slice_mut(f.acc, nc * naggs);
        let sets_sl = opt_slice_mut(f.sets, nc * nsets);
        let lookup_sl = opt_slice_mut(f.lookup, nc);
        let stride = f.month_stride as usize;
        let month_count_sl = opt_slice_mut(f.month_count, nc);
        let month_rows_sl = opt_slice_mut(f.month_rows, nc * stride);
        let pass_sl = opt_slice_mut(f.pass, nc);
        let overrides = opt_slice(f.null_sub_overrides, f.null_sub_noverrides as usize);
        for &c in opt_slice(f.sel, f.nsel as usize) {
            let cu = c as usize;
            let stored = PreaggCells::new(&f.gran, cd).get(c);
            let grp = stored.header();
            let lookup_fail =
                lookup_sl.get_mut(cu).is_some_and(|lk| !two_preagg_lookup_rows(ctx, &f.bind, &o, grp, lk));
            let month_fail = !lookup_fail && !month_count_sl.is_empty() && {
                let out = &mut month_rows_sl[cu * stride..(cu + 1) * stride];
                let n = two_preagg_month_matches(ctx.range_table(), ctx.period_pays(), &f.bind, grp, out);
                month_count_sl[cu] = n.unwrap_or(0);
                n.is_none()
            };
            if lookup_fail || month_fail {
                pass_sl[cu] = false;
                continue;
            }
            if !f.keys.is_null()
                && let Some(ko) = key_ok_sl.get_mut(cu)
            {
                match project_native(ctx, f, grp, c) {
                    Ok(ok) => *ko = ok,
                    Err(e) => {
                        *ko = false;
                        f.key_err = Some(e);
                    }
                }
            }
            let zmask = zmask_sl.get(cu).copied().unwrap_or(0);
            if let Some(ao) = acc_ok_sl.get_mut(cu) {
                *ao = two_preagg_cell_accs_with_descs(
                    ctx,
                    &f.bind,
                    &f.comp,
                    PreaggCells::new(&f.gran, cd).get(c),
                    c,
                    zmask,
                    overrides,
                    exact_float,
                    true,
                    descs,
                    &mut acc_sl[cu * naggs..(cu + 1) * naggs],
                );
            }
            if !f.sets.is_null() {
                for k in 0..nsets {
                    if f.shared_dist[k].is_some() {
                        continue;
                    }
                    let inp = f.input[k];
                    let dref = stored.dist_for_dim(c_int::from(inp.dim), c_int::from(inp.bin));
                    if let Some(set) = sets_sl.get_mut(cu * nsets + k) {
                        crate::two::shared::cache::decode_dist_ref_set(
                            dref,
                            opt_slice(f.dist_bytes, f.dist_len),
                            f.dist_off,
                            inp.cap,
                            opt_slice_mut(f.values.cast::<core::mem::MaybeUninit<i64>>(), f.values_len),
                            set,
                            &mut off,
                        );
                    }
                }
            }
        }
    }
}
crate::scan::pg_safe_fns! {
    pub(super) prep_next(batch: &TwoPreaggBatchBox, state: Option<&mut TwoParWorkerState>) -> bool => {
    let i = batch.next.fetch_add(1, Ordering::AcqRel);
    if i >= batch.n {
        return false;
    }
    {
        let f = &mut *batch.gran[i as usize];
        prep_gran(&*batch.ctx, batch.exact_float, f);
        if let Some(state) = state {
            worker_reduce_gran(batch, state, f);
        }
        batch.ready[i as usize].store(1, Ordering::Release);
    }
    true
    };
}
pub(super) unsafe extern "C" fn batch_worker(worker: c_int, arg: *mut c_void) {
    // SAFETY: `arg` is a live `TwoPreaggBatchBox` and `states` has a state for each prepared worker.
    let (batch, mut state) = unsafe {
        let batch = &*arg.cast::<TwoPreaggBatchBox>();
        let state = (batch.can_reduce && worker < batch.nworkers_prepared)
            .then(|| &mut opt_slice_mut(batch.states, worker as usize + 1)[worker as usize]);
        (batch, state)
    };
    sift_pg_base::ffi_catch_keep!((), while prep_next(batch, state.as_deref_mut()) {});
}
pub(super) unsafe extern "C" fn batch_stop(arg: *mut c_void) {
    let batch = unsafe { &*arg.cast::<TwoPreaggBatchBox>() };
    batch.next.store(batch.n, Ordering::Release);
}
pub(crate) use super::par_batch::*;
