use crate::consts::SF1P_NULL;
use crate::engine::preagg_eval::{
    sift_rs_eng_leaf_passes_int, sift_rs_eng_leaf_passes_str_eq, sift_rs_eng_leaf_verdict,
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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn extreme_acc(
    is_float: bool,
    min: bool,
    n: i64,
    imin: i64,
    imax: i64,
    fmin: f64,
    fmax: f64,
    out: &mut AggAccC,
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
    pub cal_passes: unsafe fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> bool,
    pub cal_cell: unsafe fn(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> c_int,
    pub cal_next_cell: unsafe fn(grain: c_int, day: i64) -> i64,
    pub text_bytes: unsafe fn(t: *const c_void, ptr_out: *mut *const u8, len_out: *mut u32),
    pub varstr_cmp:
        unsafe fn(a: *const u8, alen: c_int, b: *const u8, blen: c_int, collid: u32) -> c_int,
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
        sift_rs_eng_leaf_verdict(
            pr.kind,
            pr.op,
            pr.val,
            opt_slice(pr.set, pr.n.max(0) as usize),
            !pr.str_arr.is_null(),
            zr.nvals,
            zr.nnull,
            zr.has_minmax,
            zr.min,
            zr.max,
            zr.overflow,
        )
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
        let key_r = opt_slice(hr.key, hr.ngroups as usize)[r as usize];
        if !pr.str_arr.is_null() {
            let (d, code) = (&*hr.dict, key_r as usize);
            let offs = opt_slice(d.off, code + 2);
            let (off0, off1) = (offs[code], offs[code + 1]);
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
                    &ptrs,
                    &lens,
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
        let ng = hr.ngroups as usize;
        let unit = if typid == DATEOID { 1 } else { USECS_PER_DAY };
        let kr = opt_slice(hr.key, ng)[r as usize];
        let nxt = if hr.grain == SIFT_CAL_DAY {
            kr + 1
        } else {
            let step = if hr.grain == SIFT_CAL_MONTH { 31 } else { 366 };
            (cb.cal_next_cell)(hr.grain, kr + step)
        };
        let mut z = crate::engine::cube_abi::zero_unit_agg();
        z.nvals = i64::from(opt_slice(hr.count, ng)[r as usize]);
        z.has_minmax = true;
        z.min = kr * unit;
        z.max = nxt * unit - 1;
        sift_rs_f1_pred_verdict(pr, &z)
    }
}
pub unsafe fn sift_rs_f1_rollup_kept(
    r: *const SiftSrcRollupC,
    pred: &[SiftF1PredC],
    pdim: &[c_int],
    _npred: c_int,
    t: u32,
    cbs: *const PredHostCbs,
) -> bool {
    unsafe {
        let rr = &*r;
        let nt = rr.ntuples as usize;
        let mut null_group = crate::engine::cube_abi::zero_hist();
        null_group.ngroups = 1;
        null_group.has_null = true;
        for (predicate, &dim) in pred.iter().zip(pdim) {
            let j = dim as usize;
            let isnull = !rr.isnull[j].is_null() && opt_slice(rr.isnull[j], nt)[t as usize] != 0;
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_f1_hist_merge_dist(
    h: *const SiftSrcHistC,
    text: bool,
    vec_len: u32,
    keep_cb: Option<unsafe fn(arg: *const c_void, h: *const SiftSrcHistC, r: u32) -> bool>,
    keep_arg: *const c_void,
    put_i64_cb: unsafe fn(ctx: *mut c_void, pos: u32, val: i64),
    put_str_cb: unsafe fn(ctx: *mut c_void, pos: u32, bytes: *const u8, len: u32),
    flush_cb: unsafe fn(ctx: *mut c_void, n: u16),
    ctx: *mut c_void,
) {
    unsafe {
        let (hr, mut n) = (&*h, 0u32);
        let ng = hr.ngroups as usize;
        let counts = opt_slice(hr.count, ng);
        let keys = opt_slice(hr.key, ng);
        for (ru, (&cnt, &k)) in counts.iter().zip(keys).enumerate() {
            let r = ru as u32;
            if cnt == 0
                || (hr.has_null && r == hr.ngroups - 1)
                || keep_cb.is_some_and(|f| !f(keep_arg, h, r))
            {
                continue;
            }
            if text {
                let d = &*hr.dict;
                let offs = opt_slice(d.off, k as usize + 2);
                let (off0, off1) = (offs[k as usize], offs[k as usize + 1]);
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
        let ng = hr.ngroups as usize;
        let null_group = hr.has_null && r == hr.ngroups.saturating_sub(1);
        let cnt = i64::from(opt_slice(hr.count, ng)[ru]);
        let naggs_u = naggs.max(0) as usize;
        for (g, o) in opt_slice(aggs, naggs_u)
            .iter()
            .zip(opt_slice_mut(out, naggs_u))
        {
            *o = AggAccC::default();
            if !opt_slice(g.f, g.nf.max(0) as usize)
                .iter()
                .all(|f| sift_rs_f1_pred_passes(f, h, r, &*cbs))
            {
                continue;
            }
            let gkind = g.kind as u32;
            if gkind == SAGG_COUNT_STAR {
                o.n = cnt;
            } else if gkind == SAGG_COUNT_DISTINCT {
                continue;
            } else if g.linear {
                let m = g.slot as usize;
                let nn = i64::from(opt_slice(hr.nn[m], ng)[ru]);
                let (sum, lo, hi) = (
                    hr.sum[m].cast::<i128>().add(ru).read_unaligned(),
                    opt_slice(hr.min[m], ng)[ru],
                    opt_slice(hr.max[m], ng)[ru],
                );
                if !sift_f1_line_acc(g.lin, nn, sum, lo, hi, o) {
                    return false;
                }
            } else if g.slot < 0 {
                o.n = if null_group { 0 } else { cnt };
            } else {
                let m = g.slot as usize;
                let nn = i64::from(opt_slice(hr.nn[m], ng)[ru]);
                if gkind == SAGG_COUNT {
                    o.n = nn;
                } else if gkind == SAGG_MIN || gkind == SAGG_MAX {
                    let (imin, imax) = (
                        opt_slice(hr.min[m], ng)[ru],
                        opt_slice(hr.max[m], ng)[ru],
                    );
                    extreme_acc(g.is_float, gkind == SAGG_MIN, nn, imin, imax, 0.0, 0.0, o);
                } else {
                    let isum = if g.is_float {
                        0
                    } else {
                        hr.sum[m].cast::<i128>().add(ru).read_unaligned()
                    };
                    let fsum = if g.is_float {
                        opt_slice(hr.sumf[m], ng)[ru]
                    } else {
                        0.0
                    };
                    sift_f1_sum_acc(g.is_float, nn, isum, fsum, o);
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
        extreme_acc(
            gr.is_float,
            gkind == SAGG_MIN,
            n,
            zr.min,
            zr.max,
            zr.min_f,
            zr.max_f,
            &mut *out,
        );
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
        let ng = hr.ngroups as usize;
        let preds = opt_slice(pred, npred.max(0) as usize);
        let counts = opt_slice(hr.count, ng);
        let keeps = opt_slice_mut(cell_keep, ng);
        for (ru, (&cnt, keep)) in counts.iter().zip(keeps).enumerate() {
            let r = ru as u32;
            let is_null = hr.has_null && r == hr.ngroups.saturating_sub(1);
            let mut v = SF1V_ALL;
            for p in preds {
                if p.leaf == hist_leaf {
                    let pv = if is_null {
                        if sift_rs_f1_pred_passes(p, h, r, &*cbs) {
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
            if v == SF1V_SOME && cnt > 0 {
                return false;
            }
            *keep = v == SF1V_ALL;
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_cube_fold_loop(
    aggs: *const CubeAggFlatC,
    naggs: c_int,
    h: *const SiftSrcHistC,
    cbs: *const PredHostCbs,
    acc: *mut AggAccC,
    vec_len: u32,
    kept_cb: Option<unsafe fn(ctx: *mut c_void, r: u32) -> bool>,
    put_key_cb: Option<unsafe fn(ctx: *mut c_void, r: u32, row: c_int)>,
    flush_cb: unsafe fn(ctx: *mut c_void, n: u16),
    ctx: *mut c_void,
) -> bool {
    unsafe {
        let hr = &*h;
        let naggs_u = naggs.max(0) as usize;
        let counts = opt_slice(hr.count, hr.ngroups as usize);
        for (ru, &cnt) in counts.iter().enumerate() {
            if cnt > 0 && !sift_rs_eng_cube_group_acc(aggs, naggs, h, ru as u32, cbs, acc) {
                return false;
            }
        }
        let mut n = 0u32;
        for (ru, &cnt) in counts.iter().enumerate() {
            let r = ru as u32;
            if cnt == 0 || kept_cb.is_some_and(|f| !f(ctx, r)) {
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_eng_rollup_put(
    r: *const SiftSrcRollupC,
    nkeys: c_int,
    kdim: *const c_int,
    key_text: *const bool,
    kdata: *const *mut c_void,
    kvalid: *mut u64,
    vec_words: usize,
    t: u32,
    row: c_int,
) {
    unsafe {
        let rr = &*r;
        let nkeys_u = nkeys.max(0) as usize;
        let nt = rr.ntuples as usize;
        let (ru, tu) = (row as usize, t as usize);
        let kv = opt_slice_mut(kvalid, nkeys_u * vec_words);
        if row == 0 {
            kv.fill(0);
        }
        let kdims = opt_slice(kdim, nkeys_u);
        let ktext = opt_slice(key_text, nkeys_u);
        let kdata_sl = opt_slice(kdata, nkeys_u);
        for k in 0..nkeys_u {
            let j = kdims[k] as usize;
            if !rr.isnull[j].is_null() && opt_slice(rr.isnull[j], nt)[tu] != 0 {
                continue;
            }
            let v = opt_slice(rr.key[j], nt)[tu];
            kv[k * vec_words + (ru >> 6)] |= 1u64 << (ru & 63);
            if ktext[k] {
                let d = &*rr.dict[j];
                let vu = v as usize;
                let offs = opt_slice(d.off, vu + 2);
                let (off0, off1) = (offs[vu], offs[vu + 1]);
                let sv = SiftStrViewC::make(d.bytes.cast::<u8>().add(off0 as usize), off1 - off0);
                core::ptr::write_unaligned(kdata_sl[k].cast::<SiftStrViewC>().add(ru), sv);
            } else {
                core::ptr::write_unaligned(kdata_sl[k].cast::<i64>().add(ru), v);
            }
        }
    }
}
