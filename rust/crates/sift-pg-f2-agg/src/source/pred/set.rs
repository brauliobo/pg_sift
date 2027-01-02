use super::*;
use crate::common::{PG_MAX_ALLOC_SIZE, fmix64, host_free_ptr, pg_f8_cmp};
#[cfg(feature = "testing")]
use crate::proj::merge::proj_phase_visit as pred_phase_visit;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::sorted::set_meets_i64;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue};
#[cfg(not(feature = "testing"))]
#[inline]
fn pred_phase_visit(_which: c_int) {}
pub unsafe extern "C" fn sift_f2_pred_sets_new(cx: *mut HostMemCtx, n: c_int) -> *mut CSiftPredSet {
    unsafe { sift_f2_pred_sets_alloc(cx.as_ref(), n, sift_f2e_pg_pred_budget_default()) }
}
pub extern "C" fn sift_f2_pred_sets_alloc(cx: Option<&HostMemCtx>, n: c_int, budget: usize) -> *mut CSiftPredSet {
    unsafe {
        let cx_ptr = sift_pg_base::pg::mem::context_ptr(cx);
        let result = (|| -> Result<*mut CSiftPredSet, sift_host::SiftError> {
            Ok({
                pred_phase_visit(13);
                let count = n.max(1) as usize;
                let ps = alloc_typed_in::<CSiftPredSet>(cx_ptr, count, true)?;
                let remaining = alloc_typed_in::<usize>(cx_ptr, 1, false)?;

                *remaining = budget;
                for k in 0..n.max(0) as usize {
                    (*ps.add(k)).cx = cx_ptr;
                    (*ps.add(k)).remaining = remaining;
                }
                ps
            })
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
#[derive(Copy, Clone, Eq, PartialEq)]
enum ValKind {
    I64,
    F8,
    Str,
}
#[inline]
fn string_value(v: &SiftColValue) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(v.v.s.cast(), v.len as usize) }
}
fn val_hash(v: &SiftColValue, kind: ValKind) -> u64 {
    unsafe {
        match kind {
            ValKind::I64 => fmix64(v.v.i as u64),
            ValKind::F8 => f8_hash(v.v.f),
            ValKind::Str => str_hash(string_value(v)),
        }
    }
}
#[inline]
fn pred_val_eq(a: &SiftColValue, b: &SiftColValue, kind: ValKind) -> bool {
    unsafe {
        match kind {
            ValKind::I64 => a.v.i == b.v.i,
            ValKind::F8 => pg_f8_cmp(a.v.f, b.v.f) == 0,
            ValKind::Str => string_value(a) == string_value(b),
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
        let vals = sift_pg_base::guard::opt_slice(p.vals, nvals);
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
fn pred_set_build(ps: &mut CSiftPredSet, p: &SiftColPred, kind: ValKind) -> Result<(), sift_host::SiftError> {
    unsafe {
        pred_phase_visit(11);
        ps.built = true;
        if ps.remaining.is_null() {
            return Ok(());
        }
        let rem = &mut *ps.remaining;
        let max_cap = (*rem).min(PG_MAX_ALLOC_SIZE) / size_of::<u32>();
        for shift in 5..usize::BITS {
            let cap = 1usize << shift;
            if cap > max_cap {
                break;
            }
            let bytes = cap * size_of::<u32>();
            ps.mask = (cap - 1) as u32;
            ps.slots = palloc_aligned_in_checked(ps.cx, bytes, 4, true)?.cast::<u32>();

            if pred_hash_fill(ps, p, kind) {
                *rem = rem.saturating_sub(bytes);
                return Ok(());
            }
            host_free_ptr(ps.slots);
            ps.slots = ptr::null_mut();
        }
    };
    Ok(())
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
pub unsafe extern "C" fn sift_f2_pred_i64_set(ps: *mut CSiftPredSet, p: *const SiftColPred, n: *mut u32) -> *const i64 {
    unsafe {
        let result = (|| -> Result<*const i64, sift_host::SiftError> {
            Ok({
                pred_phase_visit(12);
                if ps.is_null() || p.is_null() || n.is_null() {
                    sift_pg_base::guard::write_opt(n, 0);
                    return Ok(ptr::null());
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
                        psr.ivals = alloc_typed_in::<i64>(psr.cx, cap, false)?;

                        let vals = sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize);
                        let (mut count, mut sorted) = (0usize, 0usize);
                        for vj in vals {
                            if vj.isnull {
                                continue;
                            }
                            let v = vj.v.i;
                            if count == cap && count != sorted {
                                let sl = sift_pg_base::guard::opt_slice_mut(psr.ivals, count);
                                let u = unique_ints(sl);
                                sorted = u;
                                count = u;
                            }
                            if sorted > 0 {
                                let sorted_sl = sift_pg_base::guard::opt_slice(psr.ivals, sorted);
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
                            let sl = sift_pg_base::guard::opt_slice_mut(psr.ivals, count);
                            let uniq = unique_ints(sl);
                            psr.nivals = uniq as u32;
                            let bytes = uniq.max(1) * size_of::<i64>();
                            let shrunk = repalloc_checked(psr.ivals.cast(), bytes)?.cast::<i64>();

                            psr.ivals = shrunk;

                            *psr.remaining = (*psr.remaining).saturating_sub(bytes);
                        }
                    }
                }
                *n = psr.nivals;
                psr.ivals
            })
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
use crate::preagg::core::views::{PredSetView, PredView};
#[inline(always)]
fn pred_set_contains(
    ps: Option<PredSetView<'_>>,
    pr: PredView<'_>,
    kind: ValKind,
    is_nan: bool,
    ivals_check: Option<i64>,
    hash: impl FnOnce() -> u64,
    matches: impl Fn(&SiftColValue) -> bool,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        if let Some(psr) = ps {
            let psr = psr.into_raw();
            if pr.nvals >= SIFT_PRED_SET_MIN_VALS && !psr.built {
                pred_set_build(psr, pr.raw(), kind)?;
            }
            if let Some(iv) = ivals_check
                && psr.slots.is_null()
                && !psr.ivals.is_null()
            {
                let ivals = sift_pg_base::guard::opt_slice(psr.ivals, psr.nivals as usize);
                return Ok(set_meets_i64(ivals, iv, iv));
            }
            if !psr.slots.is_null() {
                if is_nan {
                    return Ok(psr.has_nan);
                }
                let mut h = (hash() as u32) & psr.mask;
                loop {
                    let slot = *psr.slots.add(h as usize);
                    if slot == 0 {
                        return Ok(false);
                    }
                    if matches(&*pr.vals.add((slot - 1) as usize)) {
                        return Ok(true);
                    }
                    h = (h + 1) & psr.mask;
                }
            }
        }
        if pr.nvals <= 0 || pr.vals.is_null() {
            return Ok(false);
        }
        let vals = sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize);
        vals.iter().any(|vj| !vj.isnull && matches(vj))
    })
}
#[inline(always)]
pub(crate) fn pred_in_i64_inner(
    ps: Option<PredSetView<'_>>,
    p: PredView<'_>,
    v: i64,
) -> Result<bool, sift_host::SiftError> {
    pred_set_contains(ps, p, ValKind::I64, false, Some(v), || fmix64(v as u64), |vj| unsafe { vj.v.i } == v)
}
pub extern "C" fn sift_f2_in_i64(ps: Option<&mut CSiftPredSet>, p: Option<&SiftColPred>, v: i64) -> bool {
    unsafe {
        let Some(pr) = p else {
            return false;
        };
        sift_pg_base::pg::error::callback_result(pred_in_i64_inner(
            ps.map(|s| PredSetView::new(s)),
            PredView::new(pr),
            v,
        ))
    }
}
pub(crate) fn sift_f2_in_f8(
    ps: Option<PredSetView<'_>>,
    p: Option<PredView<'_>>,
    v: f64,
) -> Result<bool, sift_host::SiftError> {
    let Some(pr) = p else {
        return Ok(false);
    };
    pred_set_contains(ps, pr, ValKind::F8, v.is_nan(), None, || f8_hash(v), |vj| pg_f8_cmp(v, unsafe { vj.v.f }) == 0)
}
#[inline(always)]
pub(crate) fn pred_in_str_inner(
    ps: Option<PredSetView<'_>>,
    p: PredView<'_>,
    bytes: &[u8],
) -> Result<bool, sift_host::SiftError> {
    pred_set_contains(ps, p, ValKind::Str, false, None, || str_hash(bytes), |vj| bytes == string_value(vj))
}
fn pred_needle<'a>(
    ps: Option<PredSetView<'a>>,
    p: PredView<'a>,
    fold: bool,
) -> sift_pg_core::shred::SiftLikeNeedle<'a> {
    use sift_pg_core::shred::SiftLikeNeedle;
    unsafe {
        let v = &*p.vals;
        let (pat, len) = (v.v.s.cast::<u8>(), v.len);
        let build = || SiftLikeNeedle::from_raw(pat, len, fold);
        let Some(ps) = ps else { return build() };
        let ps = ps.into_raw();
        if !ps.needle_built || ps.needle.as_ptr() != pat || ps.needle.len() != len as usize || ps.needle.fold != fold {
            ps.needle = *build().as_abi();
            ps.needle_built = true;
        }
        ps.needle.view()
    }
}
pub unsafe fn sift_f2_icontains_utf8(collid: u32, nd: *const CSiftLikeNeedle, s: *const c_char, len: u32) -> bool {
    unsafe {
        let Some(ndr) = nd.as_ref() else {
            return false;
        };
        if ndr.is_empty() {
            return true;
        }
        run_pg_res(false, || {
            call_eb(|eb| sift_f2e_pg_icontains_utf8(collid, ndr.as_ptr(), ndr.len() as u32, s, len, eb))
        })
    }
}
fn str_contains(ps: Option<PredSetView<'_>>, p: PredView<'_>, bytes: &[u8]) -> bool {
    let nd = pred_needle(ps, p, false);
    nd.find(bytes).is_some()
}
fn str_icontains(ps: Option<PredSetView<'_>>, p: PredView<'_>, bytes: &[u8]) -> bool {
    unsafe {
        let nd = pred_needle(ps, p, true);
        if p.collid == 0 || run_pg_res(false, || ctype_is_c(p.collid)) {
            return nd.find(bytes).is_some();
        }
        let lv = nd.test(bytes);
        if lv != SiftLikeVerdict::Maybe {
            return lv == SiftLikeVerdict::Yes;
        }
        sift_f2_icontains_utf8(p.collid, nd.as_abi(), bytes.as_ptr().cast(), bytes.len() as u32)
    }
}
pub unsafe fn sift_f2_str_pred(p: *const SiftColPred, s: *const c_char, len: u32) -> bool {
    unsafe {
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
        sift_pg_base::pg::error::callback_result(sift_f2_str_pred_in(None, p.as_ref().map(|r| PredView::new(r)), bytes))
    }
}
#[inline(always)]
pub(crate) fn str_pred_in_inner(
    ps: Option<PredSetView<'_>>,
    p: Option<PredView<'_>>,
    bytes: &[u8],
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        let Some(pr) = p else {
            return Ok(false);
        };
        match pr.op {
            SIFT_COL_CMP_PREFIX => bytes.starts_with(string_value(&*pr.vals)),
            SIFT_COL_CMP_SUFFIX => bytes.ends_with(string_value(&*pr.vals)),
            SIFT_COL_CMP_CONTAINS => str_contains(ps, pr, bytes),
            SIFT_COL_CMP_ICONTAINS => str_icontains(ps, pr, bytes),
            SIFT_COL_CMP_NOTCONTAINS => !str_contains(ps, pr, bytes),
            SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                let found = pred_in_str_inner(ps, pr, bytes)?;
                found == (pr.op == SIFT_COL_CMP_IN)
            }
            _ => {
                let v = &*pr.vals;
                Compare::from_op(pr.op).is_some_and(|cmp| cmp.holds(sift_f2_str_cmp(bytes, string_value(v))))
            }
        }
    })
}
pub(crate) use self::str_pred_in_inner as sift_f2_str_pred_in;
