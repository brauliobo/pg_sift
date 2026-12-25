//! Parallel granule preparation, worker-local hash reduction, cell accumulator computation,
//! and batch scratch buffer reuse (`two_preagg_par.c`).

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::key_buf::{KeyBuf, KeyPart};
use sift_f2_agg::scan::sink_pull::{SVEC_BOOL, SVEC_I32, SVEC_STRVIEW};
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_CNT_STAR,
    STWO_AGG_ELEM_MINMAX, STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG, STWO_AGG_FACT_AVG,
    STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL, two_bin_count_sum,
};
use sift_f2_agg::two_preagg::fold_engine::{
    SAGG_C_F64, SAGG_SUM, SIFT_AGG_FSUM_COUNT_MASK, TwoAcc, TwoAggDesc, finalize_two_cell_acc,
    scale_two_accs,
};
use sift_f2_agg::two_preagg::worker_pool::{
    RawAggAcc, RawTwoKey, ReducedCell, TwoParWorkerState, compute_native_keys_mask,
};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_cells::sift_agg_preagg_try_meas_acc;
use crate::f2e_f2agg_ffi::preagg_dist::sift_agg_preagg_cal_value;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::guard::opt_slice;
use crate::r3_aex_ffi::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_date};
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran;
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CInterval, CMemoryContextCallback, CSiftTwoExtPlan, CTwoCompIndex, CTwoKeyValue, CTwoPartBind,
    CTwoPreaggCtx, TWO_DIST_BINS, TWO_KEY_ATTR, TWO_KEY_CONST, TWO_KEY_DIM, TWO_KEY_MONTH,
    TWO_KEY_SHIFTED_MONTH, TWO_MAX_AGGS, TWO_MAX_DIST, TWO_MAX_KEYS, TWO_MUNIT_MONTH,
    TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_STAR_MAX_DIMS, TWO_SVEC_BOOL, TWO_SVEC_I32,
    TWO_SVEC_STRVIEW, agg_class, cell_day, pag_bins, pag_dist_ref, pag_fact_bins, pag_fact_meas,
    pag_group, pag_measure, two_preagg_cell_fcnt, vstr_make,
};
use crate::r3_f2as_ffi::agg_two_core_ffi::comp::{two_preagg_comp_count, two_preagg_lookup_rows};
use crate::r3_f2as_ffi::agg_two_core_ffi::pg::{
    sift_f2pg_two_acc_combine, sift_f2pg_two_err_op, sift_f2pg_two_exact_float,
};
use crate::r3_f2as_ffi::agg_two_core_ffi::spine::sift_two_put_payload;
use crate::r3_f2as_ffi::agg_two_shared_ffi::cache::{
    TwoSharedComp, TwoSharedDim, TwoSharedDist, TwoSharedSel, two_preagg_month_matches,
};
use crate::r3_f2as_ffi::err_failed;
use sift_abi::ffi::CSiftGranuleDesc;

use super::try_gran::{two_preagg_fold_cells, two_preagg_fold_dist};

pub const TWO_FOLD_GRANULES: usize = 32;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoDistSet {
    pub offset: u32,
    pub count: u32,
}

#[repr(C)]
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
    pub shared_comp: *mut TwoSharedComp,
    pub shared_sel: *mut TwoSharedSel,
    pub gran: CPreaggGran,
    pub gd: CSiftGranuleDesc,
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
    pub reduced: bool,
    pub dist_off: u64,
    pub dist_bytes: *const u8,
    pub acc: *mut CAggAcc,
    pub acc_ok: *mut bool,
    pub lookup: *mut [u32; TWO_STAR_MAX_DIMS],
    pub month_rows: *mut u32,
    pub month_count: *mut u32,
    pub month_stride: u32,
    pub key_mask: u32,
    pub nkeys: i32,
    pub key_valid: *mut u32,
    pub key_ok: *mut bool,
    pub keys: *mut CTwoKeyValue,
    pub shared_dim: [*mut TwoSharedDim; TWO_MAX_KEYS],
    pub sets: *mut TwoDistSet,
    pub values: *mut i64,
    pub nsets: i32,
    pub set_slot: [[i8; TWO_DIST_BINS]; TWO_MAX_DIST],
    pub input: [TwoDistInput; TWO_MAX_DIST * TWO_DIST_BINS],
    pub shared_dist: [*mut TwoSharedDist; TWO_MAX_DIST * TWO_DIST_BINS],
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
    pub nworkers_prepared: i32,
}

pub(super) unsafe extern "C" fn two_batch_gone(arg: *mut c_void) {
    if !arg.is_null() {
        // SAFETY: `arg` was allocated by `Box::into_raw` in `two_preagg_batch_init`.
        drop(unsafe { Box::from_raw(arg.cast::<TwoPreaggBatchBox>()) });
    }
}

fn fill_two_agg_descs(
    ctx: &CTwoPreaggCtx,
    pb: Option<&CTwoPartBind>,
    out: &mut [TwoAggDesc; TWO_MAX_AGGS],
) -> usize {
    // SAFETY: `ctx.outer_spec`, `ctx.plan`, and optional `ctx.ext` are valid.
    unsafe {
        let na = (*ctx.outer_spec).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
        let pl = &*ctx.plan;
        for j in 0..na {
            let am = &pl.agg[j];
            let oa = &*(*ctx.outer_spec).agg.add(j);
            out[j] = TwoAggDesc {
                src: am.src as u8,
                outer_kind: oa.kind,
                arg_cls: agg_class(oa.arg.typid),
                ecol: am.ecol,
                meas: pb.map_or(-1, |p| p.meas[j]),
                fclause: if ctx.ext.is_null() {
                    0
                } else {
                    (*ctx.ext).agg_fclause[j]
                },
                bin_mask: pb.map_or(0, |p| p.bin_mask[j]),
                rewrite_dist_id: ((pl.rewrite_dist_id >> (j as u32)) & 1) != 0,
            };
        }
        na
    }
}

pub(crate) unsafe fn two_preagg_cell_accs(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    comp: &CTwoCompIndex,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    zero_mask: u64,
    exact_float: bool,
    out: *mut CAggAcc,
) -> bool {
    if cd.is_null() || grp.is_null() || out.is_null() {
        return false;
    }
    let mut descs = [TwoAggDesc {
        src: 0,
        outer_kind: 0,
        arg_cls: 0,
        ecol: 0,
        meas: -1,
        fclause: 0,
        bin_mask: 0,
        rewrite_dist_id: false,
    }; TWO_MAX_AGGS];
    let na = fill_two_agg_descs(ctx, Some(pb), &mut descs);
    // SAFETY: `cd`, `grp`, `out`, `ctx.outer_spec` are valid.
    unsafe {
        let cdr = &*cd;
        let grpr = &*grp;
        let fcnt = two_preagg_cell_fcnt(cdr, pb, grp);
        let outs = core::slice::from_raw_parts_mut(out, na);
        let meas_ptr = |m: c_int| {
            if pb.is_list {
                pag_fact_meas(cdr, grp, m)
            } else {
                pag_measure(grp, m)
            }
        };
        for (j, (desc, acc)) in descs[..na].iter().zip(outs.iter_mut()).enumerate() {
            *acc = CAggAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: 0,
            };
            match desc.src {
                STWO_AGG_FACT_COUNT => acc.n = fcnt as i64,
                STWO_AGG_DIM_COUNT => {
                    let d = pb.cdim.get(desc.ecol as usize).copied().unwrap_or(-1);
                    let is_null = d >= 0 && ((grpr.dim_null_mask >> (d as u32)) & 1) != 0;
                    acc.n = if is_null { 0 } else { fcnt as i64 };
                }
                STWO_AGG_FACT_NONNULL => {
                    acc.n = (*meas_ptr(desc.meas)).count_nonnull as i64;
                }
                STWO_AGG_FACT_AVG => {
                    let oa = (*ctx.outer_spec).agg.add(j).cast::<c_void>();
                    if !sift_agg_preagg_try_meas_acc(oa, meas_ptr(desc.meas), acc) {
                        return false;
                    }
                }
                STWO_AGG_ELEM_SUM | STWO_AGG_ELEM_MINMAX => {
                    let oa = (*ctx.outer_spec).agg.add(j).cast::<c_void>();
                    if !sift_agg_preagg_try_meas_acc(oa, pag_measure(grp, desc.meas), acc) {
                        return false;
                    }
                }
                STWO_AGG_ELEM_SUM_AVG => {
                    let fnn = (*meas_ptr(desc.meas)).count_nonnull;
                    let oa = (*ctx.outer_spec).agg.add(j).cast::<c_void>();
                    if !sift_agg_preagg_try_meas_acc(oa, pag_measure(grp, desc.meas), acc) {
                        return false;
                    }
                    if desc.arg_cls == SAGG_C_F64 && !exact_float {
                        acc.n = (((acc.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK)
                            | (fnn & SIFT_AGG_FSUM_COUNT_MASK))
                            as i64;
                    } else {
                        acc.n = fnn as i64;
                    }
                }
                STWO_AGG_ELEM_CNT_STAR => {
                    acc.n = fcnt as i64;
                    acc.v0 = if desc.fclause > 0 {
                        two_preagg_comp_count(pb, comp, grp, j)
                    } else if pb.nn_meas >= 0 {
                        (*pag_measure(grp, pb.nn_meas)).count_nonnull
                    } else {
                        grpr.row_count
                    };
                    acc.v1 = 0;
                }
                STWO_AGG_ELEM_CNT_COL => {
                    acc.n = fcnt as i64;
                    acc.v0 = (*pag_measure(grp, desc.meas)).count_nonnull;
                    acc.v1 = 0;
                }
                STWO_AGG_BIN_COUNT => {
                    let bins = if pb.is_list {
                        &*pag_fact_bins(cdr, grp)
                    } else {
                        &*pag_bins(cdr, grp)
                    };
                    let sum = two_bin_count_sum(bins, desc.bin_mask, fcnt);
                    acc.n = if desc.outer_kind == SAGG_SUM {
                        fcnt as i64
                    } else {
                        sum as i64
                    };
                    acc.v0 = if desc.outer_kind == SAGG_SUM { sum } else { 0 };
                }
                _ => {}
            }
            let mut ta = TwoAcc {
                n: acc.n,
                v0: acc.v0,
                v1: acc.v1,
            };
            let zbit = j < 64 && ((zero_mask >> j) & 1) != 0;
            finalize_two_cell_acc(desc, zbit, &mut ta);
            acc.n = ta.n;
            acc.v0 = ta.v0;
            acc.v1 = ta.v1;
        }
        true
    }
}

pub(crate) unsafe fn two_preagg_scale_accs(
    ctx: &CTwoPreaggCtx,
    acc: *mut CAggAcc,
    mult: u64,
    err: *mut SiftErrBuf,
) {
    let mut descs = [TwoAggDesc {
        src: 0,
        outer_kind: 0,
        arg_cls: 0,
        ecol: 0,
        meas: -1,
        fclause: 0,
        bin_mask: 0,
        rewrite_dist_id: false,
    }; TWO_MAX_AGGS];
    let na = fill_two_agg_descs(ctx, None, &mut descs);
    // SAFETY: `acc` covers `na` entries.
    unsafe {
        let exact_float = sift_f2pg_two_exact_float();
        let ac = core::slice::from_raw_parts_mut(acc, na);
        let mut tvec = [TwoAcc { n: 0, v0: 0, v1: 0 }; TWO_MAX_AGGS];
        for j in 0..na {
            tvec[j] = TwoAcc {
                n: ac[j].n,
                v0: ac[j].v0,
                v1: ac[j].v1,
            };
        }
        if !scale_two_accs(&descs[..na], &mut tvec[..na], exact_float, mult) {
            sift_f2pg_two_err_op(1, ptr::null(), err);
            return;
        }
        for j in 0..na {
            ac[j].n = tvec[j].n;
            ac[j].v0 = tvec[j].v0;
            ac[j].v1 = tvec[j].v1;
        }
    }
}

pub(super) fn native_keys(ctx: &CTwoPreaggCtx) -> u32 {
    // SAFETY: `ctx.outer_spec`, `ctx.plan`, and optional `ctx.ext` are valid.
    unsafe {
        let nk = (*ctx.outer_spec).nkeys.clamp(0, TWO_MAX_KEYS as c_int) as usize;
        let mut ext_kinds = [0u8; TWO_MAX_KEYS];
        let mut ext_dims = [0i32; TWO_MAX_KEYS];
        if !ctx.ext.is_null() {
            for i in 0..nk {
                ext_kinds[i] = (*ctx.ext).keys[i].kind;
                ext_dims[i] = (*ctx.ext).keys[i].dim;
            }
        }
        let plan = &*ctx.plan;
        compute_native_keys_mask(
            !ctx.ext.is_null(),
            !ctx.ext.is_null() && (*ctx.ext).month_shifted,
            if ctx.ext.is_null() {
                -1
            } else {
                (*ctx.ext).month_iv_pay
            },
            ctx.sp.lookup_expand,
            plan.month_key_idx,
            &plan.key_ecol[..nk],
            &ext_kinds[..nk],
            &ext_dims[..nk],
        )
    }
}

pub(crate) unsafe fn two_preagg_cal_key(
    pb: &CTwoPartBind,
    grp: &CSiftPreaggGroupHdr,
    ext: *const CSiftTwoExtPlan,
    has_const_month: bool,
    const_month: i64,
    shift_iv: *const CInterval,
    out: &mut i64,
) -> bool {
    let d = pb.eb.month_key_dim;
    // SAFETY: `pb.pp` and optional `ext` are valid.
    unsafe {
        let cd = &(*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        if ext.is_null() || (!(*ext).month_shifted && (*ext).month_unit == TWO_MUNIT_MONTH) {
            if has_const_month {
                *out = const_month;
                return true;
            }
            if ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
                return false;
            }
            return sift_agg_preagg_cal_value(
                cd,
                grp,
                d,
                pb.eb.cal_stride,
                pb.eb.cal_typid,
                if pb.eb.cal_stride != 0 {
                    pb.eb.cal_date_source
                } else {
                    true
                },
                false,
                out,
            );
        }
        let e = &*ext;
        let mut d0 = if has_const_month {
            const_month as i32
        } else if ((grp.dim_null_mask >> (d as u32)) & 1) != 0 {
            return false;
        } else {
            let mut val = 0i64;
            let ok = sift_agg_preagg_cal_value(
                cd,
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
            let iv = if !shift_iv.is_null() {
                shift_iv
            } else {
                &raw const e.month_const_iv
            };
            if !sift_agg_shift_date(d0, iv.cast(), &mut d0) {
                return false;
            }
        }
        *out = i64::from(d0);
        true
    }
}

unsafe fn native_attr(
    v: &CSiftVec,
    dict: *const CSiftKeyDict,
    value: i64,
    out: &mut CTwoKeyValue,
) -> bool {
    if v.r#type == TWO_SVEC_STRVIEW {
        // SAFETY: `dict` is valid for string dims.
        let dr = unsafe { &*dict };
        if value < 0 || value >= i64::from(dr.d.n) {
            return false;
        }
        let idx = value as usize;
        // SAFETY: `idx < dr.d.n` so `off[idx]` and `off[idx + 1]` are valid.
        unsafe {
            let o0 = *dr.d.off.add(idx);
            let o1 = *dr.d.off.add(idx + 1);
            *out = vstr_make(dr.d.bytes.cast::<u8>().add(o0 as usize), o1 - o0);
        }
    } else if v.r#type == TWO_SVEC_I32 {
        out.words[0] = (value as i32 as u32) as u64;
    } else if v.r#type == TWO_SVEC_BOOL {
        out.words[0] = u64::from(value != 0);
    } else {
        out.words[0] = value as u64;
    }
    true
}

unsafe fn project_native(
    ctx: &CTwoPreaggCtx,
    f: &mut TwoFoldGran,
    grp: &CSiftPreaggGroupHdr,
    c: u32,
) -> bool {
    let pb = &f.bind;
    // SAFETY: `f.keys`, `f.key_valid`, `ctx.keyvec`, `pb.pp` are valid.
    unsafe {
        let mut dst = f.keys.add((c as usize) * (f.nkeys as usize));
        let mut valid = 0u32;
        let mut m = f.key_mask;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let (key, kind) = crate::r3_f2as_ffi::agg_two_core_ffi::abi::resolve_key_kind(ctx, i);
            let v = &*ctx.keyvec[i];
            if !f.shared_dim[i].is_null() {
                let sd = &*f.shared_dim[i];
                if !sd.ok {
                    return false;
                }
                if sd.valid[c as usize] != 0 {
                    *dst = sd.vals[c as usize];
                    valid |= 1u32 << (i as u32);
                }
                dst = dst.add(1);
                continue;
            }
            if kind == TWO_KEY_DIM {
                let kp = key.unwrap();
                let mut ok = 0u64;
                let mut tmp: CSiftVec = core::mem::zeroed();
                tmp.data = dst.cast::<c_void>();
                tmp.valid = &raw mut ok;
                tmp.r#type = v.r#type;
                let du = kp.dim as usize;
                let lrow = (*f.lookup.add(c as usize))[du];
                sift_two_put_payload((*(*ctx.u).pipe).dim[du], lrow, kp.pay, &raw mut tmp, 0);
                valid |= (ok as u32) << (i as u32);
                dst = dst.add(1);
                continue;
            }
            if kind == TWO_KEY_CONST {
                if ((ctx.sp.const_valid >> (i as u32)) & 1) != 0 {
                    *dst = ctx.sp.const_key[i];
                    valid |= 1u32 << (i as u32);
                }
                dst = dst.add(1);
                continue;
            }
            if kind == TWO_KEY_MONTH || kind == TWO_KEY_SHIFTED_MONTH {
                let mut val = 0i64;
                if two_preagg_cal_key(
                    pb,
                    grp,
                    ctx.ext,
                    f.has_const_month,
                    f.const_month,
                    ptr::null(),
                    &mut val,
                ) {
                    if v.r#type == TWO_SVEC_I32 {
                        (*dst).words[0] = (val as i32 as u32) as u64;
                    } else {
                        (*dst).words[0] = val as u64;
                    }
                    valid |= 1u32 << (i as u32);
                }
                dst = dst.add(1);
                continue;
            }
            let dim = if kind == TWO_KEY_ATTR {
                pb.attr_dim[i]
            } else {
                let idx = key.map_or((*ctx.plan).key_ecol[i], |k| k.idx) as usize;
                pb.cdim[idx]
            };
            let value = if dim >= 0 {
                let du = dim as usize;
                if ((grp.dim_null_mask >> (du as u32)) & 1) != 0 {
                    dst = dst.add(1);
                    continue;
                }
                let cd =
                    &*(&(*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc);
                if cd.dim_kind[du] == TWO_PDIM_DATE_DAY {
                    i64::from(cell_day(cd, grp, du))
                } else {
                    grp.keys[du]
                }
            } else {
                if kind != TWO_KEY_ATTR || pb.attr_zleaf[i] < 0 {
                    dst = dst.add(1);
                    continue;
                }
                let z = &*pb.attr_zones[i].add(f.g as usize);
                if z.nnull == f.gd.nrows as u32 {
                    dst = dst.add(1);
                    continue;
                }
                z.lo_bits as i64
            };
            let dict_ptr = if dim >= 0 {
                &raw const pb.dict[dim as usize]
            } else {
                ptr::null()
            };
            if !native_attr(v, dict_ptr, value, &mut *dst) {
                return false;
            }
            valid |= 1u32 << (i as u32);
            dst = dst.add(1);
        }
        *f.key_valid.add(c as usize) = valid;
        true
    }
}

pub(super) unsafe fn fold_gran(ctx: &mut CTwoPreaggCtx, f: &TwoFoldGran, err: *mut SiftErrBuf) {
    // SAFETY: `f.bind.pp` is valid.
    unsafe {
        let cd = &(*f.bind.pp).cube[f.bind.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let mut o: CSiftF2GranOffer = core::mem::zeroed();
        o.g = f.g;
        o.gd = (&raw const f.gd).cast();
        ctx.pb = f.bind;
        ctx.comp_ix = f.comp;
        ctx.use_month_cells = f.use_month_cells;
        ctx.has_const_month = f.has_const_month;
        ctx.const_month = f.const_month;
        ctx.has_period_row = false;
        two_preagg_fold_cells(ctx, &o, cd, f, err);
        if !err_failed(err) && ctx.pb.has_dist {
            two_preagg_fold_dist(ctx, &o, cd, f, err);
        }
        ctx.has_period_row = false;
    }
}

unsafe fn str_view_bytes(raw: &RawTwoKey) -> &[u8] {
    let len = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if len <= 12 {
        return &raw[4..4 + len];
    }
    let p = usize::from_ne_bytes([
        raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
    ]) as *const u8;
    // SAFETY: `SiftStrView` long pointer is valid for granule lifetime.
    unsafe { opt_slice(p, len) }
}

unsafe fn push_two_key(key: &mut KeyBuf, vtype: u8, raw: &RawTwoKey) {
    let word = |b: [u8; 8]| KeyPart::Word(u64::from_ne_bytes(b));
    key.push(match u32::from(vtype) {
        SVEC_I32 => word([raw[0], raw[1], raw[2], raw[3], 0, 0, 0, 0]),
        SVEC_BOOL => KeyPart::Word(u64::from(raw[0] != 0)),
        // SAFETY: forwarded caller contract.
        SVEC_STRVIEW => KeyPart::Bytes(unsafe { str_view_bytes(raw) }),
        _ => word([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]),
    });
}

unsafe fn worker_reduce_gran(batch: &TwoPreaggBatchBox, worker_idx: usize, f: &mut TwoFoldGran) {
    // SAFETY: each worker exclusively accesses `batch.workers[worker_idx]`; all buffers valid.
    unsafe {
        let ctx = &*batch.ctx;
        let nk = (*ctx.outer_spec).nkeys.max(0) as usize;
        let na = (*ctx.outer_spec).naggs.max(0) as usize;
        let ns = f.nsel as usize;
        let nc = f.gran.ncells as usize;
        if ns == 0 || worker_idx >= batch.workers.len() {
            return;
        }
        let w: &mut TwoParWorkerState = &mut *(batch.workers.as_ptr().add(worker_idx) as *mut _);
        let ktypes = &batch.key_type[..nk];
        let sel_s = opt_slice(f.sel, ns);
        let pass_s = opt_slice(f.pass, nc);
        let aok_s = opt_slice(f.acc_ok, nc);
        let kok_s = opt_slice(f.key_ok, nc);
        let kval_s = opt_slice(f.key_valid, nc);
        let keys_s = opt_slice(f.keys.cast::<RawTwoKey>(), nc * nk);
        let accs_s = opt_slice(f.acc.cast::<RawAggAcc>(), nc * na);
        let all_ok = sel_s.iter().all(|&c| {
            let cu = c as usize;
            cu < nc && pass_s[cu] && aok_s[cu] && (nk == 0 || kok_s[cu])
        });
        let ok = w.reduce_gran(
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
                let keys = if nk > 0 {
                    &keys_s[cu * nk..(cu + 1) * nk]
                } else {
                    &[]
                };
                key.push(KeyPart::Word(u64::from(valid)));
                for (i, raw) in keys.iter().enumerate() {
                    if ((valid >> i) & 1) != 0 {
                        push_two_key(key, ktypes[i], raw);
                    }
                }
                Some(ReducedCell {
                    valid,
                    keys,
                    accs: &accs_s[cu * na..(cu + 1) * na],
                })
            },
            |j, dst, src| {
                sift_f2pg_two_acc_combine(
                    batch.agg_op[j],
                    batch.agg_nan[j],
                    dst.as_mut_ptr().cast::<CAggAcc>(),
                    src.as_ptr().cast::<CAggAcc>(),
                );
            },
        );
        if ok {
            f.reduced = true;
        }
    }
}

unsafe fn prep_gran(ctx: &CTwoPreaggCtx, exact_float: bool, f: &mut TwoFoldGran) {
    // SAFETY: runs on worker or main thread with zero PG throwing calls; all buffers preallocated.
    unsafe {
        let cd_ptr =
            &(*f.bind.pp).cube[f.bind.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let cd = &*cd_ptr;
        let naggs = (*ctx.outer_spec).naggs as usize;
        let mut o: CSiftF2GranOffer = core::mem::zeroed();
        o.g = f.g;
        o.gd = (&raw const f.gd).cast();
        let mut off = 0u32;
        for si in 0..(f.nsel as usize) {
            let c = *f.sel.add(si);
            let grp_p = pag_group(cd, f.gran.cells, c);
            let grp = &*grp_p;
            let lookup_fail = !f.lookup.is_null()
                && !two_preagg_lookup_rows(ctx, &f.bind, &o, grp, &mut *f.lookup.add(c as usize));
            let month_fail = !lookup_fail
                && !f.month_count.is_null()
                && !two_preagg_month_matches(
                    ctx,
                    &f.bind,
                    grp_p,
                    f.month_rows.add((c as usize) * (f.month_stride as usize)),
                    f.month_count.add(c as usize),
                );
            if lookup_fail || month_fail {
                *f.pass.add(c as usize) = false;
                continue;
            }
            if !f.keys.is_null() {
                *f.key_ok.add(c as usize) = project_native(ctx, f, grp, c);
            }
            let zmask = if f.null_sub_zero_mask.is_null() {
                0
            } else {
                *f.null_sub_zero_mask.add(c as usize)
            };
            *f.acc_ok.add(c as usize) = two_preagg_cell_accs(
                ctx,
                &f.bind,
                &f.comp,
                cd_ptr,
                grp_p,
                zmask,
                exact_float,
                f.acc.add((c as usize) * naggs),
            );
            if !f.sets.is_null() {
                for k in 0..(f.nsets as usize) {
                    if !f.shared_dist[k].is_null() {
                        continue;
                    }
                    let inp = f.input[k];
                    let dref =
                        &*pag_dist_ref(cd, grp_p, c_int::from(inp.dim), c_int::from(inp.bin));
                    let set = &mut *f.sets.add((c as usize) * (f.nsets as usize) + k);
                    crate::r3_f2as_ffi::agg_two_shared_ffi::cache::decode_dist_ref_set(
                        dref,
                        f.dist_bytes,
                        f.dist_off,
                        inp.cap,
                        f.values,
                        set,
                        &mut off,
                    );
                }
            }
        }
    }
}

pub(super) unsafe fn prep_next(batch: &TwoPreaggBatchBox, worker_idx: i32) -> bool {
    let i = batch.next.fetch_add(1, Ordering::AcqRel);
    if i >= batch.n {
        return false;
    }
    // SAFETY: `batch.gran[i]` is uniquely claimed by this thread via `fetch_add`.
    unsafe {
        let f = &mut *batch.gran[i as usize];
        prep_gran(&*batch.ctx, batch.exact_float, f);
        if worker_idx >= 0 {
            worker_reduce_gran(batch, worker_idx as usize, f);
        }
        batch.ready[i as usize].store(1, Ordering::Release);
    }
    true
}

pub(super) unsafe extern "C" fn batch_worker(worker: c_int, arg: *mut c_void) {
    // SAFETY: `arg` points to the live `TwoPreaggBatchBox` for the duration of the pool run.
    let batch = unsafe { &*arg.cast::<TwoPreaggBatchBox>() };
    let wi = if batch.can_reduce && worker < batch.nworkers_prepared {
        worker
    } else {
        -1
    };
    while unsafe { prep_next(batch, wi) } {}
}

pub(super) unsafe extern "C" fn batch_stop(arg: *mut c_void) {
    // SAFETY: `arg` points to the live `TwoPreaggBatchBox`.
    let batch = unsafe { &*arg.cast::<TwoPreaggBatchBox>() };
    batch.next.store(batch.n, Ordering::Release);
}

pub(crate) use super::par_batch::*;
