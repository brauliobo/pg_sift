use crate::abi::spec::CSiftAggSpec;
use crate::consts::{FLOAT8OID, SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_SUM};
use crate::group::cmp::CSiftArena;
use crate::host::{par_rows_array, par_serial, sift_rs_par_affine_holds};
use crate::par::derive::{CColView, CParLoad, CSiftStrRef, fill_strs_impl, par_fill_int_src, par_str_at};
use crate::par::distinct::CSiftParDistinctBatch;
use crate::par::group_dict::{DICT_FAST_MAX_N, DictBatchHint, ParDictRef, set_dict_batch_hint};
use crate::par::rows::{CSiftParRowsBatch, SIFT_PAR_ROWS_MAX_KEYS};
use crate::par::run::{CParShape, par_fill_count_arg, par_fill_sum_pair, par_load};
use crate::par::tseries::{CSiftErr, CSiftParGroupBatch};
use core::ffi::CStr;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use sift_abi::agg::SIFT_STR_NULL;
use sift_agg_exec::par::threads_pack::{
    pack_dist_i64_active, pack_fsum_active, pack_minmax_active, pack_rows_i64_key, pack_rows_tids, pack_wide_sum_hi,
};
use sift_pg_base::pg::borrow::PgRef;
const PAR_SIGN_FLIP: u64 = 1u64 << 63;
use crate::host::sift_pin_slot_job;
#[inline]
fn load_granule_knulls(
    sh: &CParShape,
    sl: super::run::PinSlot<'_>,
    sc: &mut CSiftArena,
    err: &mut CSiftErr,
    want_knulls: bool,
    ld: &mut CParLoad,
) -> Option<(u32, *mut u64)> {
    unsafe {
        if !par_load(sh, sl, sc, err, ld) {
            return None;
        }
        if ld.nact == 0 {
            return Some((0, ptr::null_mut()));
        }
        let mut kn = ptr::null_mut();
        if want_knulls {
            kn = par_rows_array(&mut *sc, ld.nact, 8, PgRef::from_raw(err)).cast::<u64>();
            if kn.is_null() {
                return None;
            }
            sift_pg_base::guard::opt_slice_mut(kn, ld.nact as usize).fill(0);
        }
        Some((ld.nact, kn))
    }
}
#[inline]
fn pack_active_str_col(ld: &CParLoad, cv: &CColView, dst: &mut [CSiftStrRef]) {
    unsafe {
        let nw = (ld.n as usize).div_ceil(64);
        let mut idx = 0usize;
        for w in 0..nw {
            let mut bits = *ld.active.add(w);
            while bits != 0 {
                let r = w * 64 + (bits.trailing_zeros() as usize);
                bits &= bits - 1;
                dst[idx] = if *cv.isnull.add(r) != 0 {
                    CSiftStrRef { p: ptr::null(), len: SIFT_STR_NULL }
                } else {
                    par_str_at(ld, cv, r)
                };
                idx += 1;
            }
        }
    }
}
#[inline]
fn fill_sum_pair_checked(
    shape: &CParShape,
    m: usize,
    ld: &CParLoad,
    sc: &mut CSiftArena,
    why: &CStr,
    err: &mut CSiftErr,
) -> Option<(*mut u64, *mut u64)> {
    par_fill_sum_pair(&shape.sum_src[m], ld, sc, why, err)
}
pub fn sift_rs_par_grp_fill(
    spec: &CSiftAggSpec,
    shape: &CParShape,
    sl: super::run::PinSlot<'_>,
    sc: &mut CSiftArena,
    o: &mut CSiftParGroupBatch,
    rows_out: &AtomicU64,
    err: &mut CSiftErr,
) -> bool {
    unsafe {
        let mut ld = CParLoad::default();
        let Some((nact, kn)) = load_granule_knulls(shape, sl, sc, err, shape.gs.has_knulls, &mut ld) else {
            return false;
        };
        if nact == 0 {
            return true;
        }
        if shape.nk == 1
            && shape.gs.strs == 1
            && !shape.gs.has_knulls
            && shape.gs.topk == 0
            && !spec.affine
            && shape.key_src[0].d.is_null()
            && (shape.gs.nsum == 0 || (shape.gs.nsum == 4 && shape.gs.float_sums == 1))
        {
            let cv_key = &*ld.cv.add(shape.key_src[0].at as usize);
            if !cv_key.dcode.is_null() && !cv_key.dict.is_null() {
                let dict = &*cv_key.dict;
                let has_fsum = shape.gs.nsum == 4;
                let (fvals, f_isnull, f_ok) = if has_fsum {
                    let cv_f = &*ld.cv.add(shape.sum_src[0].at as usize);
                    (cv_f.f, cv_f.isnull, !cv_f.f.is_null())
                } else {
                    (ptr::null(), ptr::null(), true)
                };
                if f_ok
                    && dict.part
                    && dict.n > 0
                    && dict.n <= DICT_FAST_MAX_N
                    && !dict.off.is_null()
                    && !dict.bytes.is_null()
                {
                    let dict_ref = ParDictRef::new(dict.n, dict.off, dict.bytes.cast::<u8>());
                    let mut hint = DictBatchHint::new(dict_ref, ld.n, ld.active, cv_key.dcode, cv_key.isnull);
                    if has_fsum {
                        hint = hint.with_fsum(fvals, f_isnull);
                    }
                    set_dict_batch_hint(hint);
                    rows_out.fetch_add(u64::from(nact), Relaxed);
                    o.n = nact;
                    return true;
                }
            }
        }
        for j in 0..(shape.nk.max(0) as usize) {
            if ((shape.gs.strs >> j) & 1) != 0 {
                let s = par_rows_array(&mut *sc, nact, size_of::<CSiftStrRef>(), PgRef::from_raw(err))
                    .cast::<CSiftStrRef>();
                if s.is_null() {
                    return false;
                }
                fill_strs_impl(&shape.key_src[j], &ld, crate::guard::opt_slice_mut(s.cast(), nact as usize), true);
                o.str_vals[j] = s;
            } else {
                let k = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                if k.is_null() {
                    return false;
                }
                if par_fill_int_src(
                    &shape.key_src[j],
                    &ld,
                    PAR_SIGN_FLIP,
                    crate::guard::opt_slice_mut(k, nact as usize),
                    (!kn.is_null()).then(|| crate::guard::opt_slice_mut(kn, nact as usize)),
                    j as u32,
                    None,
                )
                .is_none()
                {
                    return par_serial(PgRef::from_raw(err), c"a key with no value");
                }
                o.key[j] = k;
            }
        }
        if shape.gs.has_knulls {
            o.key[shape.nk as usize] = kn;
        }
        if spec.affine
            && !sift_rs_par_affine_holds(
                spec.aff_lo,
                spec.aff_hi,
                crate::guard::opt_slice(o.key[0], nact as usize),
                (!kn.is_null()).then(|| crate::guard::opt_slice(kn, nact as usize)),
            )
        {
            return par_serial(PgRef::from_raw(err), c"a first key out of the range of the keys elided");
        }
        let aggs = &*spec.calls;
        let nw = (ld.n as usize).div_ceil(64);
        let act_s = crate::guard::opt_slice(ld.active, nw);
        let mut m = 0usize;
        for a in aggs {
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            if a.kind == SAGG_COUNT {
                let Some(cnt) = par_fill_count_arg(&shape.sum_src[m], &ld, sc, err) else {
                    return false;
                };
                o.arg[m] = cnt;
                m += 1;
            } else if (a.kind == SAGG_SUM || a.kind == SAGG_AVG) && ((shape.gs.float_sums >> m) & 1) != 0 {
                let cv = &*ld.cv.add(shape.sum_src[m].at as usize);
                let mut ws = [ptr::null_mut::<u64>(); 4];
                for (k, wslot) in ws.iter_mut().enumerate() {
                    *wslot = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                    if wslot.is_null() {
                        return false;
                    }
                    o.arg[m + k] = *wslot;
                }
                let [w0, w1, w2, w3] = ws.map(|word| crate::guard::opt_slice_mut(word, nact as usize));
                pack_fsum_active(
                    ld.n,
                    act_s,
                    crate::guard::opt_slice(cv.isnull.cast::<bool>(), ld.n as usize),
                    crate::guard::opt_slice(cv.f, ld.n as usize),
                    w0,
                    w1,
                    w2,
                    w3,
                );
                m += 4;
            } else if a.kind == SAGG_SUM || a.kind == SAGG_AVG {
                let Some((sm, ct)) = fill_sum_pair_checked(shape, m, &ld, sc, c"an argument with no value", err) else {
                    return false;
                };
                o.arg[m] = sm;
                if ((shape.gs.wide_sums >> m) & 1) != 0 {
                    let hi = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                    if hi.is_null() {
                        return false;
                    }
                    pack_wide_sum_hi(
                        crate::guard::opt_slice(sm, nact as usize),
                        crate::guard::opt_slice_mut(hi, nact as usize),
                    );
                    o.arg[m + 1] = hi;
                    o.arg[m + 2] = ct;
                    m += 3;
                } else {
                    o.arg[m + 1] = ct;
                    m += 2;
                }
            } else {
                let cv = &*ld.cv.add(shape.sum_src[m].at as usize);
                let hs = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                let vl = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                if hs.is_null() || vl.is_null() {
                    return false;
                }
                let f8 = a.arg.typid == FLOAT8OID;
                pack_minmax_active(
                    ld.n,
                    act_s,
                    crate::guard::opt_slice(cv.isnull.cast::<bool>(), ld.n as usize),
                    (!f8).then(|| crate::guard::opt_slice(cv.i, ld.n as usize)),
                    f8.then(|| crate::guard::opt_slice(cv.f, ld.n as usize)),
                    crate::guard::opt_slice_mut(hs, nact as usize),
                    crate::guard::opt_slice_mut(vl, nact as usize),
                );
                o.arg[m] = hs;
                o.arg[m + 1] = vl;
                m += 2;
            }
        }
        rows_out.fetch_add(u64::from(nact), Relaxed);
        o.n = nact;
        true
    }
}
pub fn sift_rs_par_dist_fill(
    spec: &CSiftAggSpec,
    shape: &CParShape,
    sl: super::run::PinSlot<'_>,
    sc: &mut CSiftArena,
    out: &mut CSiftParDistinctBatch,
    rows_out: &AtomicU64,
    err: &mut CSiftErr,
) -> bool {
    unsafe {
        let mut ld = CParLoad::default();
        let Some((nact, kn)) = load_granule_knulls(shape, sl, sc, err, shape.dist_knulls, &mut ld) else {
            return false;
        };
        if nact == 0 {
            return true;
        }
        let mut wd = 0usize;
        for i in 0..(shape.nk.max(0) as usize) {
            let elem_sz = if shape.ktext[i] { size_of::<CSiftStrRef>() } else { 8 };
            let buf = par_rows_array(&mut *sc, nact, elem_sz, PgRef::from_raw(err));
            if buf.is_null() {
                return false;
            }
            if shape.ktext[i] {
                fill_strs_impl(&shape.key_src[i], &ld, crate::guard::opt_slice_mut(buf.cast(), nact as usize), true);
                out.kstr = buf.cast();
            } else {
                let Some(sn) = par_fill_int_src(
                    &shape.key_src[i],
                    &ld,
                    0,
                    crate::guard::opt_slice_mut(buf.cast(), nact as usize),
                    (!kn.is_null()).then(|| crate::guard::opt_slice_mut(kn, nact as usize)),
                    i as u32,
                    None,
                ) else {
                    return par_serial(PgRef::from_raw(err), c"a timestamp with no field to extract");
                };
                if sn && kn.is_null() {
                    return par_serial(PgRef::from_raw(err), c"a NULL integer key when max key slots are full");
                }
                out.key[wd] = buf.cast();
                wd += 1;
            }
        }
        if shape.dist_knulls {
            out.key[wd] = kn;
        }
        let aggs = &*spec.calls;
        let mut m = 0usize;
        for a in aggs {
            if a.kind == SAGG_COUNT {
                let Some(cnt) = par_fill_count_arg(&shape.sum_src[m], &ld, sc, err) else {
                    return false;
                };
                out.sum[m] = cnt;
                m += 1;
            } else if a.kind == SAGG_SUM || a.kind == SAGG_AVG {
                let Some((sm, ct)) =
                    fill_sum_pair_checked(shape, m, &ld, sc, c"a timestamp with no field to extract", err)
                else {
                    return false;
                };
                out.sum[m] = sm;
                out.sum[m + 1] = ct;
                m += 2;
            }
        }
        for k in 0..(shape.ds.nmm as usize) {
            let cv = &*ld.cv.add(shape.mm_at[k] as usize);
            let s =
                par_rows_array(&mut *sc, nact, size_of::<CSiftStrRef>(), PgRef::from_raw(err)).cast::<CSiftStrRef>();
            if s.is_null() {
                return false;
            }
            pack_active_str_col(&ld, cv, sift_pg_base::guard::opt_slice_mut(s, nact as usize));
            out.mm[k] = s;
        }
        if !shape.ds.novalue {
            let cv = &*ld.cv.add(shape.val_at as usize);
            if shape.ds.vstr {
                let s = par_rows_array(&mut *sc, nact, size_of::<CSiftStrRef>(), PgRef::from_raw(err))
                    .cast::<CSiftStrRef>();
                if s.is_null() {
                    return false;
                }
                pack_active_str_col(&ld, cv, sift_pg_base::guard::opt_slice_mut(s, nact as usize));
                out.vstr = s;
            } else {
                let v = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
                let nl = par_rows_array(&mut *sc, nact, 1, PgRef::from_raw(err)).cast::<u8>();
                if v.is_null() || nl.is_null() {
                    return false;
                }
                let nw = (ld.n as usize).div_ceil(64);
                pack_dist_i64_active(
                    ld.n,
                    crate::guard::opt_slice(ld.active, nw),
                    crate::guard::opt_slice(cv.isnull.cast::<bool>(), ld.n as usize),
                    crate::guard::opt_slice(cv.i, ld.n as usize),
                    crate::guard::opt_slice_mut(v, nact as usize),
                    crate::guard::opt_slice_mut(nl, nact as usize),
                );
                out.val = v;
                out.vnull = nl;
            }
        }
        rows_out.fetch_add(u64::from(nact), Relaxed);
        out.n = nact;
        true
    }
}
pub fn sift_rs_par_rows_fill(
    shape: &CParShape,
    sl: super::run::PinSlot<'_>,
    sc: &mut CSiftArena,
    out: &mut CSiftParRowsBatch,
    rows_out: &AtomicU64,
    err: &mut CSiftErr,
) -> bool {
    unsafe {
        let nk = shape.rs.nkeys as usize;
        let mut ld: CParLoad = sift_pg_base::zero::FromZeros::new_zeroed();
        if !par_load(shape, sl, sc, err, &mut ld) {
            return false;
        }
        if ld.nact == 0 {
            return true;
        }
        let nact = ld.nact;
        let tid = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast::<u64>();
        if tid.is_null() {
            return false;
        }
        let mut key_ptrs = [ptr::null_mut::<i64>(); SIFT_PAR_ROWS_MAX_KEYS];
        let mut nul_ptrs = [ptr::null_mut::<bool>(); SIFT_PAR_ROWS_MAX_KEYS];
        let mut str_ptrs = [ptr::null_mut::<CSiftStrRef>(); SIFT_PAR_ROWS_MAX_KEYS];
        for j in 0..nk {
            if shape.rs.is_str[j] {
                str_ptrs[j] = par_rows_array(&mut *sc, nact, size_of::<CSiftStrRef>(), PgRef::from_raw(err)).cast();
                if str_ptrs[j].is_null() {
                    return false;
                }
            } else {
                key_ptrs[j] = par_rows_array(&mut *sc, nact, 8, PgRef::from_raw(err)).cast();
                nul_ptrs[j] = par_rows_array(&mut *sc, nact, 1, PgRef::from_raw(err)).cast();
                if key_ptrs[j].is_null() || nul_ptrs[j].is_null() {
                    return false;
                }
            }
        }
        let nw = (ld.n as usize).div_ceil(64);
        let act_s = crate::guard::opt_slice(ld.active, nw);
        pack_rows_tids(
            ld.n,
            act_s,
            sift_pin_slot_job(&*sl.as_ptr().cast()),
            crate::guard::opt_slice_mut(tid, nact as usize),
        );
        for j in 0..nk {
            let cv = &*ld.cv.add(shape.rkey_at[j] as usize);
            if shape.rs.is_str[j] {
                pack_active_str_col(&ld, cv, sift_pg_base::guard::opt_slice_mut(str_ptrs[j], nact as usize));
            } else {
                pack_rows_i64_key(
                    ld.n,
                    act_s,
                    crate::guard::opt_slice(cv.isnull.cast::<bool>(), ld.n as usize),
                    crate::guard::opt_slice(cv.i, ld.n as usize),
                    crate::guard::opt_slice_mut(key_ptrs[j], nact as usize),
                    crate::guard::opt_slice_mut(nul_ptrs[j], nact as usize),
                );
            }
        }
        rows_out.fetch_add(u64::from(nact), Relaxed);
        let o = &mut *out;
        o.n = nact;
        o.tid = tid;
        for j in 0..nk {
            o.key[j] = key_ptrs[j];
            o.isnull[j] = nul_ptrs[j].cast();
            o.str_vals[j] = str_ptrs[j];
        }
        true
    }
}
