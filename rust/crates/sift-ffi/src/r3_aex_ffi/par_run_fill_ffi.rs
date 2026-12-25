//! Worker-thread batch fill runners (`grp_fill`, `dist_fill`, `rows_fill`) for
//! `src/agg/par/{threads_pg,threads_pg_ext}.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::par::threads_pack`.

use crate::agg1_exec_ffi::par_rows::SIFT_PAR_ROWS_MAX_KEYS;
use crate::r3_apv_ffi::par_compute::{par_rows_array, par_serial, sift_rs_par_affine_holds};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::agg::SIFT_STR_NULL;

use sift_agg_exec::par::threads_pack::{
    pack_dist_i64_active, pack_fsum_active, pack_minmax_active, pack_rows_i64_key, pack_rows_tids,
    pack_wide_sum_hi,
};

use crate::agg1_exec_ffi::par_derive::{
    CColView, CParLoad, CSiftStrRef, par_fill_int_src, par_fill_str_src, par_str_at,
};
use crate::agg1_exec_ffi::par_distinct::CSiftParDistinctBatch;
use crate::agg1_exec_ffi::par_group_dict::{DICT_FAST_MAX_N, DictBatchHint, set_dict_batch_hint};
use crate::agg1_exec_ffi::par_rows::CSiftParRowsBatch;
use crate::agg1_exec_ffi::{FLOAT8OID, SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_SUM};
use crate::f2d_storage_ffi::granule_abi::CGranuleDict;
use crate::flip5_agg_exec::group_cmp::CSiftArena;
use crate::flip5_agg_exec::par_tseries::{CSiftErr, CSiftParGroupBatch};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::opt_slice;
use crate::r3_aex_ffi::par_run_ffi::{CParShape, par_fill_count_arg, par_fill_sum_pair, par_load};

const PAR_SIGN_FLIP: u64 = 1u64 << 63;

use crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::{sift_pin_slot_job, sift_pin_win_slot};

#[inline]
unsafe fn load_granule_knulls(
    sh: *const CParShape,
    win: *const c_void,
    lo: u32,
    sc: *mut CSiftArena,
    err: *mut CSiftErr,
    want_knulls: bool,
    ld: &mut CParLoad,
    kn_out: &mut *mut u64,
) -> Option<u32> {
    // SAFETY: runs purely on bump arena `sc`; zero PG calls.
    unsafe {
        if !par_load(sh, sift_pin_win_slot(win, lo), sc, err, ld) {
            return None;
        }
        if ld.nact == 0 {
            return Some(0);
        }
        *kn_out = ptr::null_mut();
        if want_knulls {
            let kn = par_rows_array(sc, ld.nact, 8, err).cast::<u64>();
            if kn.is_null() {
                return None;
            }
            ptr::write_bytes(kn, 0, ld.nact as usize);
            *kn_out = kn;
        }
        Some(ld.nact)
    }
}

#[inline]
unsafe fn pack_active_str_col(ld: &CParLoad, cv: &CColView, dst: *mut CSiftStrRef) {
    // SAFETY: `ld.active`, `cv.isnull`, and `dst[..ld.nact]` are valid.
    unsafe {
        let nw = (ld.n as usize).div_ceil(64);
        let mut idx = 0usize;
        for w in 0..nw {
            let mut bits = *ld.active.add(w);
            while bits != 0 {
                let r = w * 64 + (bits.trailing_zeros() as usize);
                bits &= bits - 1;
                *dst.add(idx) = if *cv.isnull.add(r) != 0 {
                    CSiftStrRef {
                        p: ptr::null(),
                        len: SIFT_STR_NULL,
                    }
                } else {
                    par_str_at(ld, cv, r)
                };
                idx += 1;
            }
        }
    }
}

#[inline]
unsafe fn fill_sum_pair_checked(
    shape: &CParShape,
    m: usize,
    ld: &CParLoad,
    sc: *mut CSiftArena,
    why: *const c_char,
    err: *mut CSiftErr,
) -> Option<(*mut u64, *mut u64)> {
    let mut sm: *mut u64 = ptr::null_mut();
    let mut ct: *mut u64 = ptr::null_mut();
    // SAFETY: delegates to `par_fill_sum_pair` with valid arena and error pointers.
    let ok = unsafe { par_fill_sum_pair(&shape.sum_src[m], ld, sc, &mut sm, &mut ct, why, err) };
    ok.then_some((sm, ct))
}

/// Worker-thread `grp_fill` implementation (`src/agg/par/threads_pg.c`).
///
/// # Safety
/// All pointers must be valid for the active worker granule.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_grp_fill(
    sp: *const CSiftAggSpec,
    sh: *const CParShape,
    win: *const c_void,
    lo: u32,
    sc: *mut CSiftArena,
    out: *mut CSiftParGroupBatch,
    rows_out: *mut u64,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: runs purely on bump arena `sc`; zero PG calls.
    unsafe {
        let spec = &*sp;
        let shape = &*sh;
        let o = &mut *out;
        let mut ld = core::mem::MaybeUninit::<CParLoad>::zeroed().assume_init();
        let mut kn: *mut u64 = ptr::null_mut();
        let Some(nact) =
            load_granule_knulls(sh, win, lo, sc, err, shape.gs.has_knulls, &mut ld, &mut kn)
        else {
            return false;
        };
        if nact == 0 {
            return true;
        }
        // Fast path for single-text-key GROUP BY over a partition dictionary:
        // pass the raw `dcode` and `f64` arrays directly to `group_phase1` without
        // materializing per-row string refs or 4-word `FSum` structs.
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
                let dict = &*cv_key.dict.cast::<CGranuleDict>();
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
                    set_dict_batch_hint(DictBatchHint {
                        dict_n: dict.n,
                        dict_off: dict.off,
                        dict_bytes: dict.bytes.cast::<u8>(),
                        n: ld.n,
                        active: ld.active,
                        dcode: cv_key.dcode,
                        key_isnull: cv_key.isnull,
                        fvals,
                        f_isnull,
                        has_fsum,
                    });
                    *rows_out += u64::from(nact);
                    o.n = nact;
                    return true;
                }
            }
        }
        for j in 0..(shape.nk.max(0) as usize) {
            if ((shape.gs.strs >> j) & 1) != 0 {
                let s =
                    par_rows_array(sc, nact, size_of::<CSiftStrRef>(), err).cast::<CSiftStrRef>();
                if s.is_null() {
                    return false;
                }
                par_fill_str_src(
                    ptr::addr_of!(shape.key_src[j]).cast(),
                    ptr::addr_of!(ld).cast(),
                    s,
                );
                o.str_cols[j] = s.cast();
            } else {
                let k = par_rows_array(sc, nact, 8, err).cast::<u64>();
                if k.is_null() {
                    return false;
                }
                if !par_fill_int_src(
                    ptr::addr_of!(shape.key_src[j]).cast(),
                    ptr::addr_of!(ld).cast(),
                    PAR_SIGN_FLIP,
                    k,
                    kn,
                    j as c_int,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ) {
                    return par_serial(err, c"a key with no value".as_ptr());
                }
                o.key[j] = k;
            }
        }
        if shape.gs.has_knulls {
            o.key[shape.nk as usize] = kn;
        }
        if spec.affine && !sift_rs_par_affine_holds(spec.aff_lo, spec.aff_hi, o.key[0], kn, nact) {
            return par_serial(
                err,
                c"a first key out of the range of the keys elided".as_ptr(),
            );
        }
        let aggs = opt_slice(spec.agg, spec.naggs.max(0) as usize);
        let nw = (ld.n as usize).div_ceil(64);
        let act_s = slice::from_raw_parts(ld.active, nw);
        let mut m = 0usize;
        for a in aggs {
            if a.kind == SAGG_COUNT_STAR {
                continue;
            }
            if a.kind == SAGG_COUNT {
                if !par_fill_count_arg(&shape.sum_src[m], &ld, sc, &mut o.arg[m], err) {
                    return false;
                }
                m += 1;
            } else if (a.kind == SAGG_SUM || a.kind == SAGG_AVG)
                && ((shape.gs.float_sums >> m) & 1) != 0
            {
                let cv = &*ld.cv.add(shape.sum_src[m].at as usize);
                let mut ws = [ptr::null_mut::<u64>(); 4];
                for (k, wslot) in ws.iter_mut().enumerate() {
                    *wslot = par_rows_array(sc, nact, 8, err).cast::<u64>();
                    if wslot.is_null() {
                        return false;
                    }
                    o.arg[m + k] = *wslot;
                }
                pack_fsum_active(
                    ld.n,
                    act_s,
                    slice::from_raw_parts(cv.isnull.cast::<bool>(), ld.n as usize),
                    slice::from_raw_parts(cv.f, ld.n as usize),
                    slice::from_raw_parts_mut(ws[0], nact as usize),
                    slice::from_raw_parts_mut(ws[1], nact as usize),
                    slice::from_raw_parts_mut(ws[2], nact as usize),
                    slice::from_raw_parts_mut(ws[3], nact as usize),
                );
                m += 4;
            } else if a.kind == SAGG_SUM || a.kind == SAGG_AVG {
                let Some((sm, ct)) = fill_sum_pair_checked(
                    shape,
                    m,
                    &ld,
                    sc,
                    c"an argument with no value".as_ptr(),
                    err,
                ) else {
                    return false;
                };
                o.arg[m] = sm;
                if ((shape.gs.wide_sums >> m) & 1) != 0 {
                    let hi = par_rows_array(sc, nact, 8, err).cast::<u64>();
                    if hi.is_null() {
                        return false;
                    }
                    pack_wide_sum_hi(
                        slice::from_raw_parts(sm, nact as usize),
                        slice::from_raw_parts_mut(hi, nact as usize),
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
                let hs = par_rows_array(sc, nact, 8, err).cast::<u64>();
                let vl = par_rows_array(sc, nact, 8, err).cast::<u64>();
                if hs.is_null() || vl.is_null() {
                    return false;
                }
                let f8 = a.arg.typid == FLOAT8OID;
                pack_minmax_active(
                    ld.n,
                    act_s,
                    slice::from_raw_parts(cv.isnull.cast::<bool>(), ld.n as usize),
                    (!f8).then(|| slice::from_raw_parts(cv.i, ld.n as usize)),
                    f8.then(|| slice::from_raw_parts(cv.f, ld.n as usize)),
                    slice::from_raw_parts_mut(hs, nact as usize),
                    slice::from_raw_parts_mut(vl, nact as usize),
                );
                o.arg[m] = hs;
                o.arg[m + 1] = vl;
                m += 2;
            }
        }
        *rows_out += nact as u64;
        o.n = nact;
        true
    }
}

/// Worker-thread `dist_fill` implementation (`src/agg/par/threads_pg_ext.c`).
///
/// # Safety
/// All pointers must be valid for the active worker granule.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_par_dist_fill(
    sp: *const CSiftAggSpec,
    sh: *const CParShape,
    win: *const c_void,
    lo: u32,
    sc: *mut CSiftArena,
    b: *mut CSiftParDistinctBatch,
    rows_out: *mut u64,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: runs purely on bump arena `sc`; zero PG calls.
    unsafe {
        let spec = &*sp;
        let shape = &*sh;
        let out = &mut *b;
        let mut ld = core::mem::MaybeUninit::<CParLoad>::zeroed().assume_init();
        let mut kn: *mut u64 = ptr::null_mut();
        let Some(nact) =
            load_granule_knulls(sh, win, lo, sc, err, shape.dist_knulls, &mut ld, &mut kn)
        else {
            return false;
        };
        if nact == 0 {
            return true;
        }
        let mut wd = 0usize;
        for i in 0..(shape.nk.max(0) as usize) {
            let elem_sz = if shape.ktext[i] {
                size_of::<CSiftStrRef>()
            } else {
                8
            };
            let buf = par_rows_array(sc, nact, elem_sz, err);
            if buf.is_null() {
                return false;
            }
            if shape.ktext[i] {
                par_fill_str_src(
                    ptr::addr_of!(shape.key_src[i]).cast(),
                    ptr::addr_of!(ld).cast(),
                    buf.cast(),
                );
                out.kstr = buf.cast();
            } else {
                let mut sn = false;
                if !par_fill_int_src(
                    ptr::addr_of!(shape.key_src[i]).cast(),
                    ptr::addr_of!(ld).cast(),
                    0,
                    buf.cast(),
                    kn,
                    i as c_int,
                    ptr::null_mut(),
                    &mut sn,
                ) {
                    return par_serial(err, c"a timestamp with no field to extract".as_ptr());
                }
                if sn && kn.is_null() {
                    return par_serial(
                        err,
                        c"a NULL integer key when max key slots are full".as_ptr(),
                    );
                }
                out.key[wd] = buf.cast();
                wd += 1;
            }
        }
        if shape.dist_knulls {
            out.key[wd] = kn;
        }
        let aggs = opt_slice(spec.agg, spec.naggs.max(0) as usize);
        let mut m = 0usize;
        for a in aggs {
            if a.kind == SAGG_COUNT {
                if !par_fill_count_arg(&shape.sum_src[m], &ld, sc, &mut out.sum[m], err) {
                    return false;
                }
                m += 1;
            } else if a.kind == SAGG_SUM || a.kind == SAGG_AVG {
                let msg = c"a timestamp with no field to extract".as_ptr();
                let Some((sm, ct)) = fill_sum_pair_checked(shape, m, &ld, sc, msg, err) else {
                    return false;
                };
                out.sum[m] = sm;
                out.sum[m + 1] = ct;
                m += 2;
            }
        }
        for k in 0..(shape.ds.nmm as usize) {
            let cv = &*ld.cv.add(shape.mm_at[k] as usize);
            let s = par_rows_array(sc, nact, size_of::<CSiftStrRef>(), err).cast::<CSiftStrRef>();
            if s.is_null() {
                return false;
            }
            pack_active_str_col(&ld, cv, s);
            out.mm[k] = s;
        }
        if !shape.ds.novalue {
            let cv = &*ld.cv.add(shape.val_at as usize);
            if shape.ds.vstr {
                let s =
                    par_rows_array(sc, nact, size_of::<CSiftStrRef>(), err).cast::<CSiftStrRef>();
                if s.is_null() {
                    return false;
                }
                pack_active_str_col(&ld, cv, s);
                out.vstr = s;
            } else {
                let v = par_rows_array(sc, nact, 8, err).cast::<u64>();
                let nl = par_rows_array(sc, nact, 1, err).cast::<u8>();
                if v.is_null() || nl.is_null() {
                    return false;
                }
                let nw = (ld.n as usize).div_ceil(64);
                pack_dist_i64_active(
                    ld.n,
                    slice::from_raw_parts(ld.active, nw),
                    slice::from_raw_parts(cv.isnull.cast::<bool>(), ld.n as usize),
                    slice::from_raw_parts(cv.i, ld.n as usize),
                    slice::from_raw_parts_mut(v, nact as usize),
                    slice::from_raw_parts_mut(nl, nact as usize),
                );
                out.val = v;
                out.vnull = nl;
            }
        }
        *rows_out += nact as u64;
        out.n = nact;
        true
    }
}

/// Worker-thread `rows_fill` implementation (`src/agg/par/threads_pg_ext.c`).
///
/// # Safety
/// All pointers must be valid for the active worker granule.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_par_rows_fill(
    sh: *const CParShape,
    win: *const c_void,
    lo: u32,
    sc: *mut CSiftArena,
    out: *mut CSiftParRowsBatch,
    rows_out: *mut u64,
    err: *mut CSiftErr,
) -> bool {
    // SAFETY: runs purely on bump arena `sc`; zero PG calls.
    unsafe {
        let shape = &*sh;
        let sl = sift_pin_win_slot(win, lo);
        let nk = shape.rs.nkeys as usize;
        let mut ld = core::mem::MaybeUninit::<CParLoad>::zeroed().assume_init();
        if !par_load(sh, sl, sc, err, &mut ld) {
            return false;
        }
        if ld.nact == 0 {
            return true;
        }
        let nact = ld.nact;
        let tid = par_rows_array(sc, nact, 8, err).cast::<u64>();
        if tid.is_null() {
            return false;
        }
        let mut key_ptrs = [ptr::null_mut::<i64>(); SIFT_PAR_ROWS_MAX_KEYS];
        let mut nul_ptrs = [ptr::null_mut::<bool>(); SIFT_PAR_ROWS_MAX_KEYS];
        let mut str_ptrs = [ptr::null_mut::<CSiftStrRef>(); SIFT_PAR_ROWS_MAX_KEYS];
        for j in 0..nk {
            if shape.rs.is_str[j] {
                str_ptrs[j] = par_rows_array(sc, nact, size_of::<CSiftStrRef>(), err).cast();
                if str_ptrs[j].is_null() {
                    return false;
                }
            } else {
                key_ptrs[j] = par_rows_array(sc, nact, 8, err).cast();
                nul_ptrs[j] = par_rows_array(sc, nact, 1, err).cast();
                if key_ptrs[j].is_null() || nul_ptrs[j].is_null() {
                    return false;
                }
            }
        }
        let nw = (ld.n as usize).div_ceil(64);
        let act_s = slice::from_raw_parts(ld.active, nw);
        pack_rows_tids(
            ld.n,
            act_s,
            sift_pin_slot_job(sl),
            slice::from_raw_parts_mut(tid, nact as usize),
        );
        for j in 0..nk {
            let cv = &*ld.cv.add(shape.rkey_at[j] as usize);
            if shape.rs.is_str[j] {
                pack_active_str_col(&ld, cv, str_ptrs[j]);
            } else {
                pack_rows_i64_key(
                    ld.n,
                    act_s,
                    slice::from_raw_parts(cv.isnull.cast::<bool>(), ld.n as usize),
                    slice::from_raw_parts(cv.i, ld.n as usize),
                    slice::from_raw_parts_mut(key_ptrs[j], nact as usize),
                    slice::from_raw_parts_mut(nul_ptrs[j], nact as usize),
                );
            }
        }
        *rows_out += nact as u64;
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
