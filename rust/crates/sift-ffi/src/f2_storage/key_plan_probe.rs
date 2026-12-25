//! C-ABI FFI exports for `SiftKeyPlan` probing, span bisecting, and row-bound
//! tightening (`src/col/f2/key/plan.h`), part 2 of 2 (with `key_plan.rs`).

use core::cmp::Ordering;
use core::ptr;
use core::slice;

use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_COLS_MAX, SIFT_KEYCOL_DESC, SiftKeyCol, SiftKeySpec,
};

use crate::f2_storage::key_enc::{SiftKeyValC, sift_key_enc_val};
use crate::f2_storage::key_marks::SiftKeyMarksC;
use crate::f2_storage::key_plan::{
    Bound, SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL, SIFT_KEY_PLAN_RANGES, SIFT_KOP_GE, SIFT_KOP_LE,
    SIFT_KOP_LT, SiftKeyPlanC, SiftMarkRangeC, bound_enc, bound_image, bound_succ, plan_range,
    plan_ranges_mut,
};

unsafe fn km_lo(km: &SiftKeyMarksC, g: u32) -> &[u8] {
    let kb = usize::from(km.key_bytes);
    let stride = kb * if km.has_hi { 2 } else { 1 };
    // SAFETY: `g < km.ngranules` and `km.base` holds `km.ngranules * stride` bytes.
    unsafe { slice::from_raw_parts(km.base.add((g as usize) * stride), kb) }
}

unsafe fn km_hi(km: &SiftKeyMarksC, g: u32) -> Option<&[u8]> {
    if !km.has_hi {
        return None;
    }
    let kb = usize::from(km.key_bytes);
    // SAFETY: `g < km.ngranules` and `hi` follows `lo`.
    Some(unsafe { slice::from_raw_parts(km.base.add((g as usize) * kb * 2 + kb), kb) })
}

unsafe fn below_range(km: &SiftKeyMarksC, g: u32, r: &SiftMarkRangeC) -> bool {
    if !r.has_lo {
        return false;
    }
    let kb = usize::from(km.key_bytes);
    // SAFETY: `g < km.ngranules`.
    let top = if let Some(hi) = unsafe { km_hi(km, g) } {
        hi
    } else if g + 1 >= km.ngranules {
        return false;
    } else {
        // SAFETY: `g + 1 < km.ngranules`.
        unsafe { km_lo(km, g + 1) }
    };
    top < &r.lo[..kb]
}

unsafe fn above_range(km: &SiftKeyMarksC, g: u32, r: &SiftMarkRangeC) -> bool {
    if !r.has_hi {
        return false;
    }
    let kb = usize::from(km.key_bytes);
    // SAFETY: `g < km.ngranules`.
    let lo = unsafe { km_lo(km, g) };
    match lo.cmp(&r.hi[..kb]) {
        Ordering::Greater => true,
        Ordering::Equal => r.hi_exact && km.exact,
        Ordering::Less => false,
    }
}

unsafe fn first_not_below(km: &SiftKeyMarksC, r: &SiftMarkRangeC) -> u32 {
    let mut lo = 0u32;
    let mut hi = km.ngranules;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < km.ngranules`.
        if unsafe { below_range(km, mid, r) } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

unsafe fn first_above(km: &SiftKeyMarksC, r: &SiftMarkRangeC) -> u32 {
    let mut lo = 0u32;
    let mut hi = km.ngranules;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < km.ngranules`.
        if unsafe { above_range(km, mid, r) } {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// # Safety
/// `km`, `plan`, and `spans` must be valid; `spans` must hold `sift_key_span_capacity` pairs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_spans(
    km: *const SiftKeyMarksC,
    plan: *const SiftKeyPlanC,
    spans: *mut [u32; 2],
) -> i32 {
    if km.is_null() || plan.is_null() || spans.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `km` and `plan`.
    let (k, pl) = unsafe { (&*km, &*plan) };
    if pl.state == SIFT_KEY_PLAN_EMPTY || k.ngranules == 0 {
        return 0;
    }
    if pl.state == SIFT_KEY_PLAN_FULL {
        // SAFETY: `spans` holds at least 1 pair.
        unsafe { *spans = [0, k.ngranules] };
        return 1;
    }
    let mut n = 0usize;
    for i in 0..(pl.n as usize) {
        // SAFETY: `i < pl.n`.
        let r = unsafe { plan_range(pl, i) };
        // SAFETY: `k` is valid.
        let g0 = unsafe { first_not_below(k, r) };
        // SAFETY: `k` is valid.
        let g1 = unsafe { first_above(k, r) };
        if g0 >= g1 {
            continue;
        }
        // SAFETY: `spans` has room for up to `sift_key_span_capacity` entries.
        unsafe {
            if n > 0 && g0 <= (*spans.add(n - 1))[1] {
                let prev = &mut *spans.add(n - 1);
                prev[1] = prev[1].max(g1);
            } else {
                *spans.add(n) = [g0, g1];
                n += 1;
            }
        }
    }
    n as i32
}

unsafe fn lead_range(plan: &SiftKeyPlanC, at: u64, key_bytes: u8) -> SiftMarkRangeC {
    // SAFETY: `plan.lead` is non-null and valid.
    let lead = unsafe { &*plan.lead };
    let n_u64 = plan.n as u64;
    // SAFETY: `(at % n_u64) < plan.n`.
    let tail = unsafe { plan_range(plan, (at % n_u64) as usize) };
    // SAFETY: `(at / n_u64) < lead.nvals`.
    let val = unsafe { *lead.vals.add((at / n_u64) as usize) };
    let v = SiftKeyValC {
        isnull: false,
        i: val,
        f: 0.0,
        p: ptr::null(),
        len: 0,
    };
    let mut p = Bound::default();
    let mut r = SiftMarkRangeC {
        has_lo: true,
        ..SiftMarkRangeC::default()
    };
    let spec = SiftKeySpec {
        ncols: 1,
        key_bytes,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    // SAFETY: `p.b` has `key_bytes <= SIFT_KEY_BYTES_MAX` writable bytes.
    p.len = unsafe {
        sift_key_enc_val(
            &lead.col,
            &v,
            p.b.as_mut_ptr(),
            u32::from(key_bytes),
            &mut p.trunc,
        )
    };
    let plen = p.len as usize;
    let kb = usize::from(key_bytes);
    r.lo[..plen].copy_from_slice(&p.b[..plen]);
    r.lo[plen..kb].copy_from_slice(&tail.lo[..kb - plen]);
    if !p.trunc && tail.has_hi {
        r.hi[..plen].copy_from_slice(&p.b[..plen]);
        r.hi[plen..kb].copy_from_slice(&tail.hi[..kb - plen]);
        r.has_hi = true;
        r.hi_exact = tail.hi_exact;
    } else if bound_succ(&mut p) {
        bound_image(&spec, &p, &mut r.hi);
        r.has_hi = true;
        r.hi_exact = !p.trunc;
    }
    r
}

/// # Safety
/// `km`, `plan`, and `spans` must be valid; `plan.lead` must be non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_marks_list_spans(
    km: *const SiftKeyMarksC,
    plan: *const SiftKeyPlanC,
    spans: *mut [u32; 2],
) -> i32 {
    if km.is_null() || plan.is_null() || spans.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `km`, `plan`, and `plan.lead`.
    let (k, pl) = unsafe { (&*km, &*plan) };
    if pl.lead.is_null() {
        return 0;
    }
    // SAFETY: `pl.lead` is non-null.
    let lead = unsafe { &*pl.lead };
    // SAFETY: `k` is valid.
    let end_g = unsafe { first_above(k, &lead.row) };
    let total = u64::from(lead.nvals) * (pl.n as u64);
    let mut at = 0u64;
    let mut n = 0usize;
    // SAFETY: `k` is valid.
    let start_g = unsafe { first_not_below(k, &lead.row) };
    for g in start_g..end_g {
        let mut lo = at;
        let mut hi = total;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            // SAFETY: `m < total` and `g < k.ngranules`.
            let r = unsafe { lead_range(pl, m, k.key_bytes) };
            // SAFETY: `g < k.ngranules`.
            if unsafe { above_range(k, g, &r) } {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        at = lo;
        if at == total {
            break;
        }
        // SAFETY: `at < total`.
        let r = unsafe { lead_range(pl, at, k.key_bytes) };
        // SAFETY: `g < k.ngranules`.
        if unsafe { below_range(k, g, &r) } {
            continue;
        }
        // SAFETY: `spans` has capacity for `sift_key_span_capacity`.
        unsafe {
            if n == 0 || (*spans.add(n - 1))[1] != g {
                *spans.add(n) = [g, g + 1];
                n += 1;
            } else {
                (*spans.add(n - 1))[1] = g + 1;
            }
        }
    }
    n as i32
}

/// # Safety
/// `plan` must point to a valid `SiftKeyPlanC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_span_capacity(plan: *const SiftKeyPlanC, ngranules: u32) -> u32 {
    let cap = ngranules / 2 + ngranules % 2;
    if plan.is_null() {
        return cap;
    }
    // SAFETY: caller guarantees valid `plan`.
    let pl = unsafe { &*plan };
    if !pl.lead.is_null() {
        cap
    } else {
        cap.min(pl.n.max(1) as u32)
    }
}

fn range_ends_before(r: &SiftMarkRangeC, lo: &[u8]) -> bool {
    if !r.has_hi {
        return false;
    }
    match r.hi[..lo.len()].cmp(lo) {
        Ordering::Less => true,
        Ordering::Equal => r.hi_exact,
        Ordering::Greater => false,
    }
}

/// # Safety
/// `plan` must be valid; `lo` and `hi` must be readable for `key_bytes` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_plan_overlaps(
    plan: *const SiftKeyPlanC,
    lo: *const u8,
    hi: *const u8,
    key_bytes: u8,
) -> bool {
    if plan.is_null() {
        return true;
    }
    // SAFETY: caller guarantees valid `plan`.
    let pl = unsafe { &*plan };
    if pl.state != SIFT_KEY_PLAN_RANGES {
        return pl.state == SIFT_KEY_PLAN_FULL;
    }
    let kb = usize::from(key_bytes);
    // SAFETY: `lo` and `hi` are readable for `kb` bytes.
    let (lo_s, hi_s) = unsafe { (slice::from_raw_parts(lo, kb), slice::from_raw_parts(hi, kb)) };
    let count = if !pl.lead.is_null() {
        // SAFETY: `pl.lead` is non-null.
        u64::from(unsafe { (*pl.lead).nvals }) * (pl.n as u64)
    } else {
        pl.n.max(0) as u64
    };
    let mut a = 0u64;
    let mut b = count;
    if !pl.lead.is_null() {
        while a < b {
            let m = a + (b - a) / 2;
            // SAFETY: `m < count`.
            let r = unsafe { lead_range(pl, m, key_bytes) };
            if range_ends_before(&r, lo_s) {
                a = m + 1;
            } else {
                b = m;
            }
        }
        if a == count {
            return false;
        }
        // SAFETY: `a < count`.
        let r = unsafe { lead_range(pl, a, key_bytes) };
        !r.has_lo || r.lo[..kb] <= *hi_s
    } else {
        while a < b {
            let m = a + (b - a) / 2;
            // SAFETY: `m < pl.n`.
            let r = unsafe { plan_range(pl, m as usize) };
            if range_ends_before(r, lo_s) {
                a = m + 1;
            } else {
                b = m;
            }
        }
        if a == count {
            return false;
        }
        // SAFETY: `a < pl.n`.
        let r = unsafe { plan_range(pl, a as usize) };
        !r.has_lo || r.lo[..kb] <= *hi_s
    }
}

fn range_tighten(s: &SiftKeySpec, r: &mut SiftMarkRangeC, lo: Option<&Bound>, hi: Option<&Bound>) {
    let mut img = [0u8; SIFT_KEY_BYTES_MAX as usize];
    if let Some(l) = lo {
        bound_image(s, l, &mut img);
        if !r.has_lo || img > r.lo {
            r.lo = img;
            r.has_lo = true;
        }
    }
    if let Some(h) = hi {
        bound_image(s, h, &mut img);
        if !r.has_hi || img < r.hi {
            r.hi = img;
            r.has_hi = true;
            r.hi_exact = !h.trunc;
        } else if img == r.hi {
            r.hi_exact &= !h.trunc;
        }
    }
}

/// # Safety
/// `spec` and `plan` must be valid; `vals` must hold `n` valid entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_plan_row_bound(
    spec: *const SiftKeySpec,
    plan: *mut SiftKeyPlanC,
    op: i32,
    vals: *const SiftKeyValC,
    n: i32,
) {
    if spec.is_null() || plan.is_null() || vals.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `spec` and `plan`.
    let (sp, pl) = unsafe { (&*spec, &mut *plan) };
    if pl.state == SIFT_KEY_PLAN_EMPTY || n < 1 || n > i32::from(sp.ncols) {
        return;
    }
    let desc = (sp.cols[0].flags & SIFT_KEYCOL_DESC) != 0;
    let incl = op == i32::from(SIFT_KOP_LE) || op == i32::from(SIFT_KOP_GE);
    let upper = (op == i32::from(SIFT_KOP_LT) || op == i32::from(SIFT_KOP_LE)) != desc;
    for k in 0..(n as usize) {
        // SAFETY: `vals` holds `n` entries.
        let v = unsafe { &*vals.add(k) };
        if v.isnull || ((sp.cols[k].flags & SIFT_KEYCOL_DESC) != 0) != desc {
            return;
        }
    }
    let mut p = Bound::default();
    for k in 0..(n as usize) {
        // SAFETY: `vals.add(k)` is valid.
        unsafe { bound_enc(sp, &mut p, k, vals.add(k)) };
    }
    if upper == incl && !bound_succ(&mut p) {
        if !upper {
            pl.state = SIFT_KEY_PLAN_EMPTY;
        }
        return;
    }
    let (lo_opt, hi_opt) = if upper {
        (None, Some(&p))
    } else {
        (Some(&p), None)
    };
    if !pl.lead.is_null() {
        // SAFETY: `pl.lead` is non-null.
        let r = unsafe { &mut (*pl.lead).row };
        range_tighten(sp, r, lo_opt, hi_opt);
        if r.has_lo && r.has_hi && r.hi_exact && r.lo >= r.hi {
            pl.state = SIFT_KEY_PLAN_EMPTY;
        }
        return;
    }
    if pl.state == SIFT_KEY_PLAN_FULL {
        pl.state = SIFT_KEY_PLAN_RANGES;
        pl.n = 1;
        pl.range[0] = SiftMarkRangeC::default();
    }
    let mut kept = 0usize;
    let count = pl.n.max(0) as usize;
    // SAFETY: `plan_ranges_mut(pl)` holds `count` entries.
    let ranges = unsafe { slice::from_raw_parts_mut(plan_ranges_mut(pl), count) };
    for i in 0..count {
        let mut r = ranges[i];
        range_tighten(sp, &mut r, lo_opt, hi_opt);
        if !(r.has_lo && r.has_hi && r.hi_exact && r.lo >= r.hi) {
            ranges[kept] = r;
            kept += 1;
        }
    }
    pl.n = kept as i32;
    pl.state = if kept == 0 {
        SIFT_KEY_PLAN_EMPTY
    } else {
        SIFT_KEY_PLAN_RANGES
    };
}
