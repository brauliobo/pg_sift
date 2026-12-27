use super::*;
use crate::common::{
    PG_MAX_ALLOC_SIZE, fmix64, host_alloc_in, host_free_ptr, host_realloc_ptr, pg_f8_cmp,
};
#[cfg(feature = "testing")]
use crate::proj::merge::proj_phase_visit as pred_phase_visit;
use crate::source::predicate_sets::{SIFT_LIKE_MAYBE, SIFT_LIKE_YES};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_abi::SiftErrBuf;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};
#[cfg(not(feature = "testing"))]
#[inline]
fn pred_phase_visit(_which: c_int) {}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_sets_new(cx: *mut HostMemCtx, n: c_int) -> *mut CSiftPredSet {
    unsafe {
        let budget = sift_f2e_pg_pred_budget_default();
        sift_f2_pred_sets_alloc(cx, n, budget)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_sets_alloc(
    cx: *mut HostMemCtx,
    n: c_int,
    budget: usize,
) -> *mut CSiftPredSet {
    unsafe {
        pred_phase_visit(13);
        let count = n.max(1) as usize;
        let ps =
            host_alloc_in(cx, count * size_of::<CSiftPredSet>(), 8, true).cast::<CSiftPredSet>();
        let remaining = host_alloc_in(cx, size_of::<usize>(), 8, false).cast::<usize>();
        if ps.is_null() || remaining.is_null() {
            return ps;
        }
        *remaining = budget;
        for k in 0..n.max(0) as usize {
            (*ps.add(k)).cx = cx;
            (*ps.add(k)).remaining = remaining;
        }
        ps
    }
}
#[derive(Copy, Clone, Eq, PartialEq)]
enum ValKind {
    I64,
    F8,
    Str,
}
#[inline]
fn val_hash(v: &SiftColValue, kind: ValKind) -> u64 {
    unsafe {
        match kind {
            ValKind::I64 => fmix64(v.v.i as u64),
            ValKind::F8 => f8_hash(v.v.f),
            ValKind::Str => str_hash(v.v.s, v.len),
        }
    }
}
#[inline]
fn pred_val_eq(a: &SiftColValue, b: &SiftColValue, kind: ValKind) -> bool {
    unsafe {
        match kind {
            ValKind::I64 => a.v.i == b.v.i,
            ValKind::F8 => pg_f8_cmp(a.v.f, b.v.f) == 0,
            ValKind::Str => sift_f2_str_cmp(a.v.s, a.len, b.v.s, b.len) == 0,
        }
    }
}
fn pred_hash_fill(ps: &mut CSiftPredSet, p: &SiftColPred, kind: ValKind) -> bool {
    unsafe {
        pred_phase_visit(10);
        let nvals = p.nvals.max(0) as usize;
        if nvals == 0 || p.vals.is_null() {
            return true;
        }
        let vals = slice::from_raw_parts(p.vals, nvals);
        let cap_half = ps.mask.div_ceil(2);
        let mut count = 0u32;
        for (j, vj) in vals.iter().enumerate() {
            if vj.isnull {
                continue;
            }
            if kind == ValKind::F8 && vj.v.f.is_nan() {
                ps.has_nan = true;
                continue;
            }
            let mut h = (val_hash(vj, kind) as u32) & ps.mask;
            loop {
                let slot = *ps.slots.add(h as usize);
                if slot == 0 || pred_val_eq(&vals[(slot - 1) as usize], vj, kind) {
                    break;
                }
                h = (h + 1) & ps.mask;
            }
            if *ps.slots.add(h as usize) != 0 {
                continue;
            }
            count += 1;
            if count > cap_half {
                return false;
            }
            *ps.slots.add(h as usize) = (j as u32) + 1;
        }
        true
    }
}
#[cold]
#[inline(never)]
fn pred_set_build(ps: &mut CSiftPredSet, p: &SiftColPred, kind: ValKind) {
    unsafe {
        pred_phase_visit(11);
        ps.built = true;
        if ps.remaining.is_null() {
            return;
        }
        let rem = &mut *ps.remaining;
        let max_cap = (*rem).min(PG_MAX_ALLOC_SIZE) / size_of::<u32>();
        let mut cap = 32usize;
        while cap <= max_cap {
            let bytes = cap * size_of::<u32>();
            ps.mask = (cap - 1) as u32;
            ps.slots = host_alloc_in(ps.cx, bytes, 4, true).cast::<u32>();
            if ps.slots.is_null() {
                return;
            }
            if pred_hash_fill(ps, p, kind) {
                *rem = rem.saturating_sub(bytes);
                return;
            }
            host_free_ptr(ps.slots);
            ps.slots = ptr::null_mut();
            match cap.checked_mul(2) {
                Some(next) => cap = next,
                None => break,
            }
        }
    }
}
#[inline]
pub(crate) fn set_meets_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    let idx = set.partition_point(|&x| x < lo);
    idx < set.len() && set[idx] <= hi
}
fn unique_ints(vals: &mut [i64]) -> usize {
    pred_phase_visit(14);
    vals.sort_unstable();
    let mut n = 0usize;
    for j in 0..vals.len() {
        if n == 0 || vals[j] != vals[n - 1] {
            vals[n] = vals[j];
            n += 1;
        }
    }
    n
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_i64_set(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    n: *mut u32,
) -> *const i64 {
    unsafe {
        pred_phase_visit(12);
        if ps.is_null() || p.is_null() || n.is_null() {
            sift_pg_base::guard::write_opt(n, 0);
            return ptr::null();
        }
        let (psr, pr) = (&mut *ps, &*p);
        if !psr.sorted {
            psr.sorted = true;
            let cap = if psr.remaining.is_null() {
                0
            } else {
                let rem = *psr.remaining;
                let limit = rem.min(PG_MAX_ALLOC_SIZE) / size_of::<i64>();
                (pr.nvals.max(1) as usize).min(limit)
            };
            if cap > 0 && !pr.vals.is_null() && pr.nvals > 0 {
                psr.ivals = host_alloc_in(psr.cx, cap * size_of::<i64>(), 8, false).cast::<i64>();
                if !psr.ivals.is_null() {
                    let vals = slice::from_raw_parts(pr.vals, pr.nvals as usize);
                    let (mut count, mut sorted) = (0usize, 0usize);
                    for vj in vals {
                        if vj.isnull {
                            continue;
                        }
                        let v = vj.v.i;
                        if count == cap && count != sorted {
                            let sl = slice::from_raw_parts_mut(psr.ivals, count);
                            let u = unique_ints(sl);
                            sorted = u;
                            count = u;
                        }
                        if sorted > 0 {
                            let sorted_sl = slice::from_raw_parts(psr.ivals, sorted);
                            if set_meets_i64(sorted_sl, v, v) {
                                continue;
                            }
                        }
                        if count == cap {
                            host_free_ptr(psr.ivals);
                            psr.ivals = ptr::null_mut();
                            break;
                        }
                        *psr.ivals.add(count) = v;
                        count += 1;
                    }
                    if !psr.ivals.is_null() {
                        let sl = slice::from_raw_parts_mut(psr.ivals, count);
                        let uniq = unique_ints(sl);
                        psr.nivals = uniq as u32;
                        let bytes = uniq.max(1) * size_of::<i64>();
                        let shrunk =
                            host_realloc_ptr(psr.ivals.cast::<c_void>(), bytes).cast::<i64>();
                        if !shrunk.is_null() {
                            psr.ivals = shrunk;
                        }
                        *psr.remaining = (*psr.remaining).saturating_sub(bytes);
                    }
                }
            }
        }
        *n = psr.nivals;
        psr.ivals
    }
}
#[inline(always)]
unsafe fn pred_set_contains(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    kind: ValKind,
    is_nan: bool,
    ivals_check: Option<i64>,
    hash: impl FnOnce() -> u64,
    matches: impl Fn(&SiftColValue) -> bool,
) -> bool {
    unsafe {
        let Some(pr) = p.as_ref() else {
            return false;
        };
        if !ps.is_null() {
            let psr = &mut *ps;
            if pr.nvals >= SIFT_PRED_SET_MIN_VALS && !psr.built {
                pred_set_build(psr, pr, kind);
            }
            if let Some(iv) = ivals_check
                && psr.slots.is_null()
                && !psr.ivals.is_null()
            {
                let ivals = slice::from_raw_parts(psr.ivals, psr.nivals as usize);
                return set_meets_i64(ivals, iv, iv);
            }
            if !psr.slots.is_null() {
                if is_nan {
                    return psr.has_nan;
                }
                let mut h = (hash() as u32) & psr.mask;
                loop {
                    let slot = *psr.slots.add(h as usize);
                    if slot == 0 {
                        return false;
                    }
                    if matches(&*pr.vals.add((slot - 1) as usize)) {
                        return true;
                    }
                    h = (h + 1) & psr.mask;
                }
            }
        }
        if pr.nvals <= 0 || pr.vals.is_null() {
            return false;
        }
        let vals = slice::from_raw_parts(pr.vals, pr.nvals as usize);
        vals.iter().any(|vj| !vj.isnull && matches(vj))
    }
}
#[inline(always)]
pub(crate) unsafe fn pred_in_i64_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    v: i64,
) -> bool {
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::I64,
            false,
            Some(v),
            || fmix64(v as u64),
            |vj| vj.v.i == v,
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_in_i64(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    v: i64,
) -> bool {
    unsafe { pred_in_i64_inner(ps, p, v) }
}
pub unsafe fn sift_f2_in_f8(ps: *mut CSiftPredSet, p: *const SiftColPred, v: f64) -> bool {
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::F8,
            v.is_nan(),
            None,
            || f8_hash(v),
            |vj| pg_f8_cmp(v, vj.v.f) == 0,
        )
    }
}
#[inline(always)]
pub(crate) unsafe fn pred_in_str_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::Str,
            false,
            None,
            || str_hash(s, len),
            |vj| sift_f2_str_cmp(s, len, vj.v.s, vj.len) == 0,
        )
    }
}
unsafe fn pred_needle(
    ps: *mut CSiftPredSet,
    p: &SiftColPred,
    fold: bool,
    tmp: &mut CSiftLikeNeedle,
) -> *const CSiftLikeNeedle {
    unsafe {
        let v0 = &*p.vals;
        let pat = v0.v.s.cast::<u8>();
        if !ps.is_null() {
            let psr = &mut *ps;
            if !psr.needle_built {
                sift_like_needle_borrow(ptr::from_mut(&mut psr.needle).cast(), pat, v0.len, fold);
                psr.needle_built = true;
            }
            return &raw const psr.needle;
        }
        sift_like_needle_borrow(ptr::from_mut(tmp).cast(), pat, v0.len, fold);
        tmp
    }
}
pub unsafe extern "C" fn sift_f2_icontains_utf8(
    collid: u32,
    nd: *const CSiftLikeNeedle,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe {
        if nd.is_null() {
            return false;
        }
        let ndr = &*nd;
        if ndr.len == 0 {
            return true;
        }
        sift_f2e_pg_icontains_utf8(
            collid,
            ndr.bytes,
            ndr.len,
            s,
            len,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}
unsafe fn str_contains(ps: *mut CSiftPredSet, p: &SiftColPred, s: *const c_char, len: u32) -> bool {
    unsafe {
        let mut tmp = CSiftLikeNeedle::zeroed();
        let nd = pred_needle(ps, p, false, &mut tmp);
        (*nd).len == 0 || sift_like_find(nd.cast(), s.cast::<u8>(), len as usize) >= 0
    }
}
unsafe fn str_icontains(
    ps: *mut CSiftPredSet,
    p: &SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe {
        let mut tmp = CSiftLikeNeedle::zeroed();
        let nd = pred_needle(ps, p, true, &mut tmp);
        if p.collid == 0
            || sift_f2e_pg_ctype_is_c(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
        {
            return sift_like_find(nd.cast(), s.cast::<u8>(), len as usize) >= 0;
        }
        let lv = sift_like_test(nd.cast(), s.cast::<u8>(), len) as u32;
        if lv != SIFT_LIKE_MAYBE {
            return lv == SIFT_LIKE_YES;
        }
        sift_f2_icontains_utf8(p.collid, nd, s, len)
    }
}
pub unsafe extern "C" fn sift_f2_str_pred(
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe { sift_f2_str_pred_in(ptr::null_mut(), p, s, len) }
}
#[inline(always)]
pub(crate) unsafe fn str_pred_in_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe {
        if p.is_null() {
            return false;
        }
        let pr = &*p;
        match pr.op {
            SIFT_COL_CMP_PREFIX => {
                let v = &*pr.vals;
                if len < v.len {
                    return false;
                }
                if v.len == 0 {
                    return true;
                }
                let (sa, sb) = (
                    slice::from_raw_parts(s.cast::<u8>(), v.len as usize),
                    slice::from_raw_parts(v.v.s.cast::<u8>(), v.len as usize),
                );
                sa == sb
            }
            SIFT_COL_CMP_SUFFIX => {
                let v = &*pr.vals;
                if len < v.len {
                    return false;
                }
                if v.len == 0 {
                    return true;
                }
                let off = (len - v.len) as usize;
                let (sa, sb) = (
                    slice::from_raw_parts(s.cast::<u8>().add(off), v.len as usize),
                    slice::from_raw_parts(v.v.s.cast::<u8>(), v.len as usize),
                );
                sa == sb
            }
            SIFT_COL_CMP_CONTAINS => str_contains(ps, pr, s, len),
            SIFT_COL_CMP_ICONTAINS => str_icontains(ps, pr, s, len),
            SIFT_COL_CMP_NOTCONTAINS => !str_contains(ps, pr, s, len),
            SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                let found = pred_in_str_inner(ps, p, s, len);
                found == (pr.op == SIFT_COL_CMP_IN)
            }
            _ => {
                let v = &*pr.vals;
                cmp_op(pr.op, sift_f2_str_cmp(s, len, v.v.s, v.len))
            }
        }
    }
}
pub unsafe fn sift_f2_str_pred_in(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    unsafe { str_pred_in_inner(ps, p, s, len) }
}
