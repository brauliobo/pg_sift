use crate::consts::SF1P_NULL;
use crate::engine::preagg_eval::{
    SiftRsEngLeafVerdictArgs, sift_rs_eng_leaf_passes_int, sift_rs_eng_leaf_passes_str_eq,
    sift_rs_eng_leaf_verdict,
};
use crate::engine::{
    SF1O_EQ, SF1O_NE, SF1V_ALL, SF1V_NONE, SIFT_CAL_DAY, SIFT_CAL_MONTH, sift_rs_eng_cmp_holds,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::pg::{DATEOID, USECS_PER_DAY};
const SF1P_AND: c_int = 4;
const SF1P_OR: c_int = 5;
const SF1P_CAL: c_int = 6;
const SF1P_ANY: c_int = 3;
pub use crate::abi::ws::SiftStrViewC;
use crate::consts::SF1V_SOME;
pub use sift_pg_base::abi::sift_types::CAggAcc as AggAccC;
use sift_pg_base::guard::opt_slice;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CubeAggFlatC {
    pub kind: c_int,
    pub slot: c_int,
    pub leaf: c_int,
    pub is_float: bool,
    pub linear: bool,
    pub sketch: bool,
    pub _pad0: u8,
    pub nf: c_int,
    pub f: *const SiftF1PredC,
    pub lin: *const c_void,
}
use crate::engine::pg::preagg_pred::{sift_f1_line_acc, sift_f1_sum_acc};
#[derive(Debug)]
pub struct ExtremeAccArgs<'a0> {
    pub is_float: bool,
    pub min: bool,
    pub n: i64,
    pub imin: i64,
    pub imax: i64,
    pub fmin: f64,
    pub fmax: f64,
    pub out: &'a0 mut AggAccC,
}
#[inline]
pub fn extreme_acc(
    ExtremeAccArgs {
        is_float,
        min,
        n,
        imin,
        imax,
        fmin,
        fmax,
        out,
    }: ExtremeAccArgs<'_>,
) {
    out.n = n;
    if n == 0 {
        return;
    }
    out.v0 = if is_float {
        (if min { fmin } else { fmax }).to_bits()
    } else {
        (if min { imin } else { imax }) as u64
    };
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1PredC {
    pub kind: c_int,
    pub leaf: c_int,
    pub op: c_int,
    pub _pad0: c_int,
    pub val: i64,
    pub n: c_int,
    pub _pad1: c_int,
    pub set: *const i64,
    pub str_arr: *const *const c_void,
    pub collid: u32,
    pub _pad2: u32,
    pub kid: *const SiftF1PredC,
    pub cal: *mut c_void,
}
sift_pg_base::from_zeros!(SiftF1PredC);
pub use crate::abi::ws::SiftSrcUnitAggC;
#[inline]
fn i128_from_words(w: [u64; 2]) -> i128 {
    ((w[1] as i128) << 64) | (w[0] as u128 as i128)
}
pub use crate::abi::ws::{SiftSrcHistC, SiftSrcRollupC};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct PredHostCbs {
    pub cal_passes: unsafe extern "C" fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> bool,
    pub cal_cell: unsafe extern "C" fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> c_int,
    pub cal_next_cell: unsafe extern "C" fn(grain: c_int, day: i64) -> i64,
    pub text_bytes:
        unsafe extern "C" fn(t: *const c_void, ptr_out: *mut *const u8, len_out: *mut u32),
    pub varstr_cmp: unsafe extern "C" fn(
        a: *const u8,
        alen: c_int,
        b: *const u8,
        blen: c_int,
        collid: u32,
    ) -> c_int,
}
pub unsafe fn sift_rs_f1_pred_verdict(pr: &SiftF1PredC, z: &SiftSrcUnitAggC) -> c_int {
    unsafe {
        if pr.kind == SF1P_AND || pr.kind == SF1P_OR {
            let mut v = if pr.kind == SF1P_AND {
                SF1V_ALL
            } else {
                SF1V_NONE
            };
            for child in opt_slice(pr.kid, pr.n.max(0) as usize) {
                let k = sift_rs_f1_pred_verdict(child, z);
                v = if pr.kind == SF1P_AND {
                    v.min(k)
                } else {
                    v.max(k)
                };
            }
            return v;
        }
        let zr = z;
        sift_rs_eng_leaf_verdict(SiftRsEngLeafVerdictArgs {
            kind: pr.kind,
            op: pr.op,
            val: pr.val,
            set: opt_slice(pr.set, pr.n.max(0) as usize),
            has_str: !pr.str_arr.is_null(),
            nvals: zr.nvals,
            nnull: zr.nnull,
            has_minmax: zr.has_minmax,
            zmin: zr.min,
            zmax: zr.max,
            overflow: zr.overflow,
        })
    }
}
pub unsafe fn sift_rs_f1_pred_passes(
    p: &SiftF1PredC,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: &PredHostCbs,
) -> bool {
    unsafe {
        let (pr, cb) = (p, cbs);
        if pr.kind == SF1P_AND || pr.kind == SF1P_OR {
            let want_or = pr.kind == SF1P_OR;
            for child in opt_slice(pr.kid, pr.n.max(0) as usize) {
                if sift_rs_f1_pred_passes(child, h, r, cbs) == want_or {
                    return want_or;
                }
            }
            return !want_or;
        }
        if pr.kind == SF1P_CAL {
            return (cb.cal_passes)(pr.cal, h, r);
        }
        let hr = &*h;
        if hr.has_null && r == hr.ngroups.saturating_sub(1) {
            return pr.kind == SF1P_NULL;
        }
        let key_r = *hr.key.add(r as usize);
        if !pr.str_arr.is_null() {
            let (d, code) = (&*hr.dict, key_r as usize);
            let (off0, off1) = (*d.off.add(code), *d.off.add(code + 1));
            let val_p = d.bytes.cast::<u8>().add(off0 as usize);
            let val_len = off1 - off0;
            if pr.kind == SF1P_ANY || pr.op == SF1O_EQ || pr.op == SF1O_NE {
                let n = pr.n.max(0) as usize;
                let mut ptrs = Vec::with_capacity(n);
                let mut lens = Vec::with_capacity(n);
                for &value in opt_slice(pr.str_arr, n) {
                    let (mut sp, mut sl) = (ptr::null(), 0u32);
                    (cb.text_bytes)(value, &mut sp, &mut sl);
                    ptrs.push(sp);
                    lens.push(sl);
                }
                return sift_rs_eng_leaf_passes_str_eq(
                    pr.kind,
                    pr.op,
                    opt_slice(ptrs.as_ptr(), pr.n.max(0) as usize),
                    opt_slice(lens.as_ptr(), pr.n.max(0) as usize),
                    pr.n,
                    opt_slice(val_p, val_len as usize),
                );
            }
            let (mut sp, mut sl) = (ptr::null(), 0u32);
            (cb.text_bytes)(*pr.str_arr, &mut sp, &mut sl);
            let cmp = (cb.varstr_cmp)(val_p, val_len as i32, sp, sl as i32, pr.collid);
            return sift_rs_eng_cmp_holds(pr.op, cmp);
        }
        sift_rs_eng_leaf_passes_int(
            pr.kind,
            pr.op,
            pr.val,
            opt_slice(pr.set, pr.n.max(0) as usize),
            false,
            key_r,
        )
    }
}
pub unsafe fn sift_rs_f1_pred_cell(
    p: *const SiftF1PredC,
    typid: u32,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: &PredHostCbs,
) -> c_int {
    unsafe {
        let (pr, cb) = (&*p, cbs);
        if pr.kind == SF1P_CAL {
            return (cb.cal_cell)(pr.cal, h, r);
        }
        let hr = &*h;
        let unit = if typid == DATEOID { 1 } else { USECS_PER_DAY };
        let kr = *hr.key.add(r as usize);
        let nxt = if hr.grain == SIFT_CAL_DAY {
            kr + 1
        } else {
            let step = if hr.grain == SIFT_CAL_MONTH { 31 } else { 366 };
            (cb.cal_next_cell)(hr.grain, kr + step)
        };
        let mut z = crate::engine::cube_abi::zero_unit_agg();
        z.nvals = i64::from(*hr.count.add(r as usize));
        z.has_minmax = true;
        z.min = kr * unit;
        z.max = nxt * unit - 1;
        sift_rs_f1_pred_verdict(&*p, &z)
    }
}
pub unsafe fn sift_rs_f1_rollup_kept(
    r: *const SiftSrcRollupC,
    pred: &[SiftF1PredC],
    pdim: &[c_int],
    npred: c_int,
    t: u32,
    cbs: *const PredHostCbs,
) -> bool {
    unsafe {
        let rr = &*r;
        let mut null_group = crate::engine::cube_abi::zero_hist();
        null_group.ngroups = 1;
        null_group.has_null = true;
        let _n = npred.max(0) as usize;
        for (predicate, &dim) in pred.iter().zip(pdim) {
            let j = dim as usize;
            let isnull = !rr.isnull[j].is_null() && *rr.isnull[j].add(t as usize) != 0;
            let ok = if isnull {
                sift_rs_f1_pred_passes(predicate, &null_group, 0, &*cbs)
            } else {
                let values = SiftSrcHistC {
                    ngroups: rr.ntuples,
                    has_null: false,
                    key: rr.key[j],
                    dict: rr.dict[j],
                    ..crate::engine::cube_abi::zero_hist()
                };
                sift_rs_f1_pred_passes(predicate, &values, t, &*cbs)
            };
            if !ok {
                return false;
            }
        }
        true
    }
}
pub struct SiftRsF1HistMergeDistArgs {
    pub h: *const SiftSrcHistC,
    pub text: bool,
    pub vec_len: u32,
    pub keep_cb:
        Option<unsafe extern "C" fn(arg: *const c_void, h: *const SiftSrcHistC, r: u32) -> bool>,
    pub keep_arg: *const c_void,
    pub put_i64_cb: unsafe fn(ctx: *mut c_void, pos: u32, val: i64),
    pub put_str_cb: unsafe extern "C" fn(ctx: *mut c_void, pos: u32, bytes: *const u8, len: u32),
    pub flush_cb: unsafe fn(ctx: *mut c_void, n: u16),
    pub ctx: *mut c_void,
}
impl core::fmt::Debug for SiftRsF1HistMergeDistArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsF1HistMergeDistArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_f1_hist_merge_dist(
    SiftRsF1HistMergeDistArgs {
        h,
        text,
        vec_len,
        keep_cb,
        keep_arg,
        put_i64_cb,
        put_str_cb,
        flush_cb,
        ctx,
    }: SiftRsF1HistMergeDistArgs,
) {
    unsafe {
        let (hr, mut n) = (&*h, 0u32);
        for r in 0..hr.ngroups {
            if *hr.count.add(r as usize) == 0
                || (hr.has_null && r == hr.ngroups - 1)
                || keep_cb.is_some_and(|f| !f(keep_arg, h, r))
            {
                continue;
            }
            let k = *hr.key.add(r as usize);
            if text {
                let d = &*hr.dict;
                let (off0, off1) = (*d.off.add(k as usize), *d.off.add((k as usize) + 1));
                put_str_cb(ctx, n, d.bytes.cast::<u8>().add(off0 as usize), off1 - off0);
            } else {
                put_i64_cb(ctx, n, k);
            }
            n += 1;
            if n == vec_len {
                flush_cb(ctx, n as u16);
                n = 0;
            }
        }
        if n > 0 {
            flush_cb(ctx, n as u16);
        }
    }
}
pub unsafe fn sift_rs_eng_cube_group_acc(
    aggs: *const CubeAggFlatC,
    naggs: c_int,
    h: *const SiftSrcHistC,
    r: u32,
    cbs: *const PredHostCbs,
    out: *mut AggAccC,
) -> bool {
    unsafe {
        let (hr, ru) = (&*h, r as usize);
        let null_group = hr.has_null && r == hr.ngroups.saturating_sub(1);
        let cnt = i64::from(*hr.count.add(ru));
        for (j, g) in sift_pg_base::guard::opt_slice(aggs, naggs.max(0) as usize)
            .iter()
            .enumerate()
        {
            let o = out.add(j);
            *o = AggAccC::default();
            if !opt_slice(g.f, g.nf.max(0) as usize)
                .iter()
                .all(|f| sift_rs_f1_pred_passes(f, h, r, &*cbs))
            {
                continue;
            }
            let gkind = g.kind as u32;
            if gkind == SAGG_COUNT_STAR {
                (*o).n = cnt;
            } else if gkind == SAGG_COUNT_DISTINCT {
                continue;
            } else if g.linear {
                let m = g.slot as usize;
                let nn = i64::from(*hr.nn[m].add(ru));
                let (sum, lo, hi) = (
                    hr.sum[m].cast::<i128>().add(ru).read_unaligned(),
                    *hr.min[m].add(ru),
                    *hr.max[m].add(ru),
                );
                if !sift_f1_line_acc(g.lin, nn, sum, lo, hi, o) {
                    return false;
                }
            } else if g.slot < 0 {
                (*o).n = if null_group { 0 } else { cnt };
            } else {
                let m = g.slot as usize;
                let nn = i64::from(*hr.nn[m].add(ru));
                if gkind == SAGG_COUNT {
                    (*o).n = nn;
                } else if gkind == SAGG_MIN || gkind == SAGG_MAX {
                    let (imin, imax) = (*hr.min[m].add(ru), *hr.max[m].add(ru));
                    extreme_acc(ExtremeAccArgs {
                        is_float: g.is_float,
                        min: gkind == SAGG_MIN,
                        n: nn,
                        imin,
                        imax,
                        fmin: 0.0,
                        fmax: 0.0,
                        out: &mut *o,
                    });
                } else {
                    let isum = if g.is_float {
                        0
                    } else {
                        hr.sum[m].cast::<i128>().add(ru).read_unaligned()
                    };
                    let fsum = if g.is_float { *hr.sumf[m].add(ru) } else { 0.0 };
                    sift_f1_sum_acc(g.is_float, nn, isum, fsum, &mut *o);
                }
            }
        }
        true
    }
}
pub unsafe fn sift_rs_eng_cube_global_acc(
    gr: &CubeAggFlatC,
    zr: &SiftSrcUnitAggC,
    nrow: i64,
    out: *mut AggAccC,
) -> bool {
    unsafe {
        if zr.nvals != nrow || zr.loose {
            return false;
        }
        let n = zr.nvals - zr.nnull;
        if gr.linear {
            return (n == 0 || (zr.has_sums && zr.has_minmax))
                && sift_f1_line_acc(gr.lin, n, i128_from_words(zr.sum), zr.min, zr.max, out);
        }
        let gkind = gr.kind as u32;
        if gkind == SAGG_COUNT {
            (*out).n = n;
            return true;
        }
        if gkind == SAGG_SUM || gkind == SAGG_AVG {
            if n > 0 && !gr.is_float && !zr.has_sums {
                return false;
            }
            sift_f1_sum_acc(gr.is_float, n, i128_from_words(zr.sum), zr.sum_f, &mut *out);
            return true;
        }
        if n > 0 && !zr.has_minmax {
            return false;
        }
        extreme_acc(ExtremeAccArgs {
            is_float: gr.is_float,
            min: gkind == SAGG_MIN,
            n,
            imin: zr.min,
            imax: zr.max,
            fmin: zr.min_f,
            fmax: zr.max_f,
            out: &mut *out,
        });
        true
    }
}
pub unsafe fn sift_rs_eng_cube_cal_keep(
    h: *const SiftSrcHistC,
    pred: *const SiftF1PredC,
    npred: c_int,
    hist_leaf: c_int,
    cal_type: u32,
    cbs: *const PredHostCbs,
    cell_keep: *mut bool,
) -> bool {
    unsafe {
        let hr = &*h;
        for r in 0..hr.ngroups {
            let is_null = hr.has_null && r == hr.ngroups.saturating_sub(1);
            let mut v = SF1V_ALL;
            for i in 0..(npred.max(0) as usize) {
                let p = pred.add(i);
                if (*p).leaf == hist_leaf {
                    let pv = if is_null {
                        if sift_rs_f1_pred_passes(&*p, h, r, &*cbs) {
                            SF1V_ALL
                        } else {
                            SF1V_NONE
                        }
                    } else {
                        sift_rs_f1_pred_cell(p, cal_type, h, r, &*cbs)
                    };
                    v = v.min(pv);
                }
            }
            if v == SF1V_SOME && *hr.count.add(r as usize) > 0 {
                return false;
            }
            *cell_keep.add(r as usize) = v == SF1V_ALL;
        }
        true
    }
}
pub struct SiftRsEngCubeFoldLoopArgs {
    pub aggs: *const CubeAggFlatC,
    pub naggs: c_int,
    pub h: *const SiftSrcHistC,
    pub cbs: *const PredHostCbs,
    pub acc: *mut AggAccC,
    pub vec_len: u32,
    pub kept_cb: Option<unsafe extern "C" fn(ctx: *mut c_void, r: u32) -> bool>,
    pub put_key_cb: Option<unsafe extern "C" fn(ctx: *mut c_void, r: u32, row: c_int)>,
    pub flush_cb: unsafe extern "C" fn(ctx: *mut c_void, n: u16),
    pub ctx: *mut c_void,
}
impl core::fmt::Debug for SiftRsEngCubeFoldLoopArgs {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsEngCubeFoldLoopArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_eng_cube_fold_loop(
    SiftRsEngCubeFoldLoopArgs {
        aggs,
        naggs,
        h,
        cbs,
        acc,
        vec_len,
        kept_cb,
        put_key_cb,
        flush_cb,
        ctx,
    }: SiftRsEngCubeFoldLoopArgs,
) -> bool {
    unsafe {
        let hr = &*h;
        let naggs_u = naggs.max(0) as usize;
        for r in 0..hr.ngroups {
            if *hr.count.add(r as usize) > 0
                && !sift_rs_eng_cube_group_acc(aggs, naggs, h, r, cbs, acc)
            {
                return false;
            }
        }
        let mut n = 0u32;
        for r in 0..hr.ngroups {
            if *hr.count.add(r as usize) == 0 || kept_cb.is_some_and(|f| !f(ctx, r)) {
                continue;
            }
            if let Some(put) = put_key_cb {
                put(ctx, r, n as i32);
            }
            sift_rs_eng_cube_group_acc(aggs, naggs, h, r, cbs, acc.add((n as usize) * naggs_u));
            n += 1;
            if n == vec_len {
                flush_cb(ctx, n as u16);
                n = 0;
            }
        }
        if n > 0 {
            flush_cb(ctx, n as u16);
        }
        true
    }
}
#[derive(Debug)]
pub struct SiftRsEngRollupPutArgs {
    pub r: *const SiftSrcRollupC,
    pub nkeys: c_int,
    pub kdim: *const c_int,
    pub key_text: *const bool,
    pub kdata: *const *mut c_void,
    pub kvalid: *mut u64,
    pub vec_words: usize,
    pub t: u32,
    pub row: c_int,
}
pub unsafe fn sift_rs_eng_rollup_put(
    SiftRsEngRollupPutArgs {
        r,
        nkeys,
        kdim,
        key_text,
        kdata,
        kvalid,
        vec_words,
        t,
        row,
    }: SiftRsEngRollupPutArgs,
) {
    unsafe {
        let rr = &*r;
        let nkeys_u = nkeys.max(0) as usize;
        let (ru, tu) = (row as usize, t as usize);
        if row == 0 {
            for i in 0..(nkeys_u * vec_words) {
                *kvalid.add(i) = 0;
            }
        }
        for k in 0..nkeys_u {
            let j = (*kdim.add(k)) as usize;
            if !rr.isnull[j].is_null() && *rr.isnull[j].add(tu) != 0 {
                continue;
            }
            let v = *rr.key[j].add(tu);
            *kvalid.add(k * vec_words + (ru >> 6)) |= 1u64 << (ru & 63);
            if *key_text.add(k) {
                let d = &*rr.dict[j];
                let vu = v as usize;
                let (off0, off1) = (*d.off.add(vu), *d.off.add(vu + 1));
                let sv = SiftStrViewC::make(d.bytes.cast::<u8>().add(off0 as usize), off1 - off0);
                let dst = (*kdata.add(k)).cast::<SiftStrViewC>();
                *dst.add(ru) = sv;
            } else {
                let dst = (*kdata.add(k)).cast::<i64>();
                *dst.add(ru) = v;
            }
        }
    }
}
