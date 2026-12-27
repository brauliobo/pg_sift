//! C-ABI FFI exports for `SiftKeyPlan` builder (`src/col/f2/key/plan.h`),
//! part 1 of 2 (with `key_plan_probe.rs`), replacing `src/col/f2/key/plan.c`.

use core::cmp::Ordering;
use core::{ptr, slice};

use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_COLS_MAX, SIFT_KEY_VALUE_TAG, SIFT_KEYCOL_DESC, SiftKeyCol,
    SiftKeyKind, SiftKeySpec,
};

use crate::c_host::sift_host_mem_budget_bytes;
use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
use crate::f2::storage::common::{host_palloc, host_repalloc};
use crate::f2::storage::meta::key_enc::{SiftKeyValC, sift_key_enc_val, sift_key_val_cmp};

pub const SIFT_KEY_PLAN_MAX_RANGES: usize = 16;

pub use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_EQ, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LE, SIFT_KEY_PRED_LT,
};
pub(crate) const SIFT_KEY_PRED_BETWEEN: u8 = 6;
pub(crate) use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_IN, SIFT_KEY_PRED_ISNULL, SIFT_KEY_PRED_NOTNULL, SIFT_KEY_PRED_PREFIX,
};

pub use crate::abi::consts::SIFT_KEY_PLAN_RANGES;
pub use crate::f2::storage::abi::SIFT_KEY_PLAN_EMPTY;
pub use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_FULL;

/// C-ABI mirror of `SiftKeyPred` in `src/col/f2/key/plan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyPredC {
    pub col: u8,
    pub op: u8,
    pub nan: bool,
    pub nvals: i32,
    pub vals: *const SiftKeyValC,
}

/// C-ABI mirror of `SiftMarkRange` in `src/col/f2/key/plan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMarkRangeC {
    pub lo: [u8; SIFT_KEY_BYTES_MAX as usize],
    pub hi: [u8; SIFT_KEY_BYTES_MAX as usize],
    pub has_lo: bool,
    pub has_hi: bool,
    pub hi_exact: bool,
}

impl Default for SiftMarkRangeC {
    fn default() -> Self {
        Self {
            lo: [0u8; SIFT_KEY_BYTES_MAX as usize],
            hi: [0u8; SIFT_KEY_BYTES_MAX as usize],
            has_lo: false,
            has_hi: false,
            hi_exact: false,
        }
    }
}

/// C-ABI mirror of `SiftKeyLeadPlan` in `src/col/f2/key/plan.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyLeadPlan {
    pub vals: *const i64,
    pub nvals: u32,
    pub col: SiftKeyCol,
    pub row: SiftMarkRangeC,
}

/// C-ABI mirror of `SiftKeyPlan` in `src/col/f2/key/plan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyPlanC {
    pub state: i32,
    pub n: i32,
    pub range: [SiftMarkRangeC; SIFT_KEY_PLAN_MAX_RANGES],
    pub extra: *mut SiftMarkRangeC,
    pub cap: i32,
    pub lead: *mut SiftKeyLeadPlan,
    pub prefix_cols: i32,
    pub range_col: bool,
}

#[derive(Clone, Default)]
struct ColCon {
    set: Option<Vec<*const SiftKeyValC>>,
    lo: *const SiftKeyValC,
    hi: *const SiftKeyValC,
    lo_incl: bool,
    hi_incl: bool,
    is_null: bool,
    not_null: bool,
    pfx: *const SiftKeyValC,
    npreds: i32,
    nan: bool,
    empty: bool,
}

#[derive(Copy, Clone)]
pub(crate) struct Bound {
    pub(crate) b: [u8; SIFT_KEY_BYTES_MAX as usize],
    pub(crate) len: u32,
    pub(crate) trunc: bool,
}

impl Default for Bound {
    fn default() -> Self {
        Self {
            b: [0u8; SIFT_KEY_BYTES_MAX as usize],
            len: 0,
            trunc: false,
        }
    }
}

fn bound_put(s: &SiftKeySpec, x: &mut Bound, byte: u8) {
    if x.len < u32::from(s.key_bytes) {
        x.b[x.len as usize] = byte;
        x.len += 1;
    } else {
        x.trunc = true;
    }
}

pub(crate) unsafe fn bound_enc(s: &SiftKeySpec, x: &mut Bound, col: usize, v: *const SiftKeyValC) {
    let kb = u32::from(s.key_bytes);
    if x.len < kb {
        // SAFETY: `x.b[x.len..kb]` is valid writable storage; `v` is valid.
        let written = unsafe {
            sift_key_enc_val(
                &s.cols[col],
                v,
                x.b.as_mut_ptr().add(x.len as usize),
                kb - x.len,
                &mut x.trunc,
            )
        };
        x.len += written;
    } else {
        x.trunc = true;
    }
}

pub(crate) fn bound_succ(x: &mut Bound) -> bool {
    if x.trunc {
        return true;
    }
    while x.len > 0 && x.b[(x.len - 1) as usize] == 0xFF {
        x.len -= 1;
    }
    if x.len == 0 {
        return false;
    }
    x.b[(x.len - 1) as usize] += 1;
    true
}

pub(crate) fn bound_image(s: &SiftKeySpec, x: &Bound, out: &mut [u8; SIFT_KEY_BYTES_MAX as usize]) {
    let kb = usize::from(s.key_bytes);
    out[..kb].fill(0);
    out[..x.len as usize].copy_from_slice(&x.b[..x.len as usize]);
}

unsafe fn cmp_val(c: &SiftKeyCol, a: *const SiftKeyValC, b: *const SiftKeyValC) -> i32 {
    // SAFETY: forwards caller's valid pointers to `sift_key_val_cmp`.
    unsafe { sift_key_val_cmp(c, a, b) }
}

unsafe fn tighten_lo(c: &SiftKeyCol, k: &mut ColCon, v: *const SiftKeyValC, incl: bool) {
    let r = if k.lo.is_null() {
        1
    } else {
        // SAFETY: `k.lo` and `v` are valid `SiftKeyValC` pointers.
        unsafe { cmp_val(c, v, k.lo) }
    };
    if r > 0 || (r == 0 && !incl && k.lo_incl) {
        k.lo = v;
        k.lo_incl = incl;
    }
}

unsafe fn tighten_hi(c: &SiftKeyCol, k: &mut ColCon, v: *const SiftKeyValC, incl: bool) {
    let r = if k.hi.is_null() {
        -1
    } else {
        // SAFETY: `k.hi` and `v` are valid `SiftKeyValC` pointers.
        unsafe { cmp_val(c, v, k.hi) }
    };
    if r < 0 || (r == 0 && !incl && k.hi_incl) {
        k.hi = v;
        k.hi_incl = incl;
    }
}

unsafe fn add_set(c: &SiftKeyCol, k: &mut ColCon, vals: *const SiftKeyValC, n: i32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut vs: Vec<*const SiftKeyValC> = Vec::with_capacity(n.max(0) as usize);
        for i in 0..n.max(0) {
            let p = vals.add(i as usize);
            if !(*p).isnull {
                vs.push(p);
            }
        }
        vs.sort_by(|&a, &b| cmp_val(c, a, b).cmp(&0));
        if let Some(existing) = k.set.as_mut() {
            let mut kept = Vec::with_capacity(existing.len().min(vs.len()));
            let mut j = 0usize;
            for &cur in existing.iter() {
                while j < vs.len() && cmp_val(c, vs[j], cur) < 0 {
                    j += 1;
                }
                if j < vs.len() && cmp_val(c, vs[j], cur) == 0 {
                    kept.push(cur);
                }
            }
            *existing = kept;
        } else {
            let mut dedup: Vec<*const SiftKeyValC> = Vec::with_capacity(vs.len());
            for p in vs {
                let is_new = dedup.last().is_none_or(|&prev| {
                    let cmp = cmp_val(c, prev, p);
                    cmp != 0
                });
                if is_new {
                    dedup.push(p);
                }
            }
            k.set = Some(dedup);
        }
        if k.set.as_ref().is_none_or(Vec::is_empty) {
            k.empty = true;
        }
    }
}

unsafe fn starts_with(v: *const SiftKeyValC, pfx: *const SiftKeyValC) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (vr, pr) = (&*v, &*pfx);
        if vr.len < pr.len {
            return false;
        }
        if pr.len == 0 {
            return true;
        }
        let (vs, ps) = (
            slice::from_raw_parts(vr.p, pr.len as usize),
            slice::from_raw_parts(pr.p, pr.len as usize),
        );
        vs == ps
    }
}

fn add_pred(s: &SiftKeySpec, k: &mut ColCon, p: &SiftKeyPredC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &s.cols[usize::from(p.col)];
        k.nan = (k.npreds == 0 || k.nan) && p.nan;
        k.npreds += 1;
        match p.op {
            SIFT_KEY_PRED_EQ => {
                add_set(c, k, p.vals, 1);
            }
            SIFT_KEY_PRED_IN => {
                add_set(c, k, p.vals, p.nvals);
            }
            SIFT_KEY_PRED_LT | SIFT_KEY_PRED_LE | SIFT_KEY_PRED_GT | SIFT_KEY_PRED_GE => {
                let v0 = &*p.vals;
                if v0.isnull {
                    k.empty = true;
                } else if p.op == SIFT_KEY_PRED_LT || p.op == SIFT_KEY_PRED_LE {
                    tighten_hi(c, k, p.vals, p.op == SIFT_KEY_PRED_LE);
                } else {
                    tighten_lo(c, k, p.vals, p.op == SIFT_KEY_PRED_GE);
                }
            }
            SIFT_KEY_PRED_BETWEEN => {
                let (v0, v1) = (&*p.vals, &*p.vals.add(1));
                if v0.isnull || v1.isnull {
                    k.empty = true;
                } else {
                    tighten_lo(c, k, p.vals, true);
                    tighten_hi(c, k, p.vals.add(1), true);
                }
            }
            SIFT_KEY_PRED_ISNULL => k.is_null = true,
            SIFT_KEY_PRED_NOTNULL => k.not_null = true,
            SIFT_KEY_PRED_PREFIX if c.kind == SiftKeyKind::Text as u8 => {
                let is_null = (*p.vals).isnull;
                if !is_null {
                    k.pfx = p.vals;
                }
            }
            _ => {}
        }
    }
}

fn settle(c: &SiftKeyCol, k: &mut ColCon) {
    if k.is_null
        && (k.set.is_some() || !k.lo.is_null() || !k.hi.is_null() || k.not_null || !k.pfx.is_null())
    {
        k.empty = true;
    }
    if !k.lo.is_null() && !k.hi.is_null() {
        // SAFETY: `k.lo` and `k.hi` are valid non-null `SiftKeyValC`.
        let r = unsafe { cmp_val(c, k.lo, k.hi) };
        if r > 0 || (r == 0 && !(k.lo_incl && k.hi_incl)) {
            k.empty = true;
        }
    }
    if let Some(set) = k.set.as_mut() {
        let mut kept = Vec::with_capacity(set.len());
        for &v in set.iter() {
            let rl = if k.lo.is_null() {
                1
            } else {
                // SAFETY: `v` and `k.lo` are valid.
                unsafe { cmp_val(c, v, k.lo) }
            };
            let rh = if k.hi.is_null() {
                -1
            } else {
                // SAFETY: `v` and `k.hi` are valid.
                unsafe { cmp_val(c, v, k.hi) }
            };
            // SAFETY: `v` and `k.pfx` are valid text values when non-null.
            let pfx_ok = k.pfx.is_null() || unsafe { starts_with(v, k.pfx) };
            if (rl > 0 || (rl == 0 && k.lo_incl)) && (rh < 0 || (rh == 0 && k.hi_incl)) && pfx_ok {
                kept.push(v);
            }
        }
        *set = kept;
        if set.is_empty() {
            k.empty = true;
        }
    } else if !k.pfx.is_null() && (!k.lo.is_null() || !k.hi.is_null()) {
        // SAFETY: `k.pfx` is valid.
        unsafe { tighten_lo(c, k, k.pfx, true) };
        k.pfx = ptr::null();
    }
}

pub(crate) fn plan_ranges_mut(plan: &mut SiftKeyPlanC) -> *mut SiftMarkRangeC {
    if !plan.extra.is_null() {
        plan.extra
    } else {
        plan.range.as_mut_ptr()
    }
}

pub(crate) fn plan_range(plan: &SiftKeyPlanC, i: usize) -> &SiftMarkRangeC {
    if !plan.extra.is_null() {
        // SAFETY: `plan.extra` holds at least `plan.n` entries.
        unsafe { &*plan.extra.add(i) }
    } else {
        &plan.range[i]
    }
}

fn emit(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, lo: Option<&Bound>, hi: Option<&Bound>) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let limit = if plan.extra.is_null() {
            SIFT_KEY_PLAN_MAX_RANGES as i32
        } else {
            plan.cap
        };
        if plan.n >= SIFT_KEY_PLAN_MAX_RANGES as i32 && plan.n == limit {
            let new_cap = plan.n * 2;
            let bytes = (new_cap as usize) * core::mem::size_of::<SiftMarkRangeC>();
            let next = if plan.extra.is_null() {
                let p = host_palloc(bytes, false).cast::<SiftMarkRangeC>();
                if !p.is_null() {
                    ptr::copy_nonoverlapping(plan.range.as_ptr(), p, SIFT_KEY_PLAN_MAX_RANGES);
                }
                p
            } else {
                host_repalloc(plan.extra.cast(), bytes).cast::<SiftMarkRangeC>()
            };
            if next.is_null() {
                return;
            }
            plan.extra = next;
            plan.cap = new_cap;
        }
        let mut r = SiftMarkRangeC::default();
        if let Some(l) = lo {
            r.has_lo = true;
            bound_image(s, l, &mut r.lo);
        }
        if let Some(h) = hi {
            r.has_hi = true;
            r.hi_exact = !h.trunc;
            bound_image(s, h, &mut r.hi);
        }
        let kb = usize::from(s.key_bytes);
        if r.has_lo && r.has_hi && r.hi_exact && r.lo[..kb] >= r.hi[..kb] {
            return;
        }

        ptr::write(plan_ranges_mut(plan).add(plan.n as usize), r);

        plan.n += 1;
    }
}

fn emit_prefix(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, p: &Bound) {
    if p.trunc {
        emit(s, plan, Some(p), Some(p));
    } else {
        let mut hi = *p;
        let has_hi = bound_succ(&mut hi);
        emit(s, plan, Some(p), if has_hi { Some(&hi) } else { None });
    }
}

fn emit_null(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, prefix: &Bound, col: usize) {
    let mut p = *prefix;
    let null_val = SiftKeyValC {
        isnull: true,
        i: 0,
        f: 0.0,
        p: ptr::null(),
        len: 0,
    };
    // SAFETY: `null_val` is valid.
    unsafe {
        bound_enc(s, &mut p, col, &null_val);
        emit_prefix(s, plan, &p);
    }
}

fn emit_range(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, prefix: &Bound, col: usize, k: &ColCon) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let c = &s.cols[col];
        let desc = (c.flags & SIFT_KEYCOL_DESC) != 0;
        let mut lo = *prefix;
        let mut hi = *prefix;
        let mut have_hi = true;
        let vlow = if desc { k.hi } else { k.lo };
        let vhigh = if desc { k.lo } else { k.hi };
        let low_incl = if desc { k.hi_incl } else { k.lo_incl };
        let high_incl = if desc { k.lo_incl } else { k.hi_incl };

        if prefix.trunc {
            emit(s, plan, Some(prefix), Some(prefix));
            return;
        }
        if !k.pfx.is_null() {
            let plen = (*k.pfx).len;
            let cap = (plen as usize) * 2 + 8;
            let mut tmp = vec![0u8; cap];
            let n = sift_key_enc_val(c, k.pfx, tmp.as_mut_ptr(), cap as u32, ptr::null_mut());
            for &byte in tmp.iter().take(n.saturating_sub(2) as usize) {
                bound_put(s, &mut lo, byte);
            }
            emit_prefix(s, plan, &lo);
            return;
        }
        if k.nan {
            emit_null(s, plan, prefix, col);
        }
        if !vlow.is_null() {
            bound_enc(s, &mut lo, col, vlow);
            if !low_incl && !bound_succ(&mut lo) {
                return;
            }
        } else {
            bound_put(s, &mut lo, SIFT_KEY_VALUE_TAG);
        }
        if !vhigh.is_null() {
            bound_enc(s, &mut hi, col, vhigh);
            if high_incl {
                have_hi = bound_succ(&mut hi);
            }
        } else {
            bound_put(s, &mut hi, 0x02);
        }
        emit(s, plan, Some(&lo), if have_hi { Some(&hi) } else { None });
    }
}

fn mark_range_cmp(x: &SiftMarkRangeC, y: &SiftMarkRangeC) -> Ordering {
    x.has_lo.cmp(&y.has_lo).then_with(|| {
        if x.has_lo {
            x.lo.cmp(&y.lo)
        } else {
            Ordering::Equal
        }
    })
}

fn order_ranges(plan: &mut SiftKeyPlanC) {
    if plan.n <= 0 {
        return;
    }
    // SAFETY: `plan_ranges_mut(plan)` holds `plan.n` initialized `SiftMarkRangeC`.
    let ranges = unsafe { slice::from_raw_parts_mut(plan_ranges_mut(plan), plan.n as usize) };
    ranges.sort_by(mark_range_cmp);
    let mut n = 0usize;
    for i in 0..ranges.len() {
        let cur = ranges[i];
        if n == 0 || (ranges[n - 1].has_hi && cur.has_lo && ranges[n - 1].hi < cur.lo) {
            ranges[n] = cur;
            n += 1;
            continue;
        }
        let prev = &mut ranges[n - 1];
        if !prev.has_hi {
            continue;
        }
        let end_cmp = prev.hi.cmp(&cur.hi);
        if !cur.has_hi || end_cmp == Ordering::Less {
            prev.hi = cur.hi;
            prev.has_hi = cur.has_hi;
            prev.hi_exact = cur.hi_exact;
        } else if end_cmp == Ordering::Equal {
            prev.hi_exact &= cur.hi_exact;
        }
    }
    plan.n = n as i32;
}

fn has_range(k: &ColCon) -> bool {
    !k.lo.is_null() || !k.hi.is_null() || k.not_null || !k.pfx.is_null()
}

fn range_depth(spec: &SiftKeySpec, con: &[ColCon], first: usize) -> usize {
    // SAFETY: `sift_host_mem_budget_bytes(1, 1, 1)` returns `work_mem * 1024` (infallible).
    let wm_bytes = unsafe { sift_host_mem_budget_bytes(1, 1, 1) };
    let budget = PG_MAX_ALLOC_SIZE.min(wm_bytes) / (2 * core::mem::size_of::<SiftMarkRangeC>());
    let mut count = 1usize;
    let mut col = first;
    while col < usize::from(spec.ncols) {
        if con[col].is_null {
            col += 1;
            continue;
        }
        let nset = con[col].set.as_ref().map_or(0, Vec::len);
        if nset == 0 || (count > 1 && nset > budget / count) {
            break;
        }
        count *= nset;
        col += 1;
    }
    col
}

fn emit_ranges(
    spec: &SiftKeySpec,
    plan: &mut SiftKeyPlanC,
    con: &[ColCon],
    mut prefix: Bound,
    col: usize,
    depth: usize,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if col == usize::from(spec.ncols) || prefix.trunc {
            emit_prefix(spec, plan, &prefix);
            return;
        }
        let k = &con[col];
        if col == depth {
            if let Some(set) = k.set.as_ref()
                && !set.is_empty()
            {
                let hull = ColCon {
                    lo: set[0],
                    hi: set[set.len() - 1],
                    lo_incl: true,
                    hi_incl: true,
                    ..ColCon::default()
                };
                emit_range(spec, plan, &prefix, col, &hull);
            } else if has_range(k) {
                emit_range(spec, plan, &prefix, col, k);
            } else {
                emit_prefix(spec, plan, &prefix);
            }
        } else if k.is_null {
            let null_val = SiftKeyValC {
                isnull: true,
                i: 0,
                f: 0.0,
                p: ptr::null(),
                len: 0,
            };

            bound_enc(spec, &mut prefix, col, &null_val);
            emit_ranges(spec, plan, con, prefix, col + 1, depth);
        } else if let Some(set) = k.set.as_ref() {
            for &val_ptr in set {
                let mut point = prefix;

                bound_enc(spec, &mut point, col, val_ptr);
                emit_ranges(spec, plan, con, point, col + 1, depth);
            }
        }
    }
}

unsafe fn build_ranges(
    spec: &SiftKeySpec,
    preds: *const SiftKeyPredC,
    npreds: i32,
    first: usize,
    plan: &mut SiftKeyPlanC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *plan = SiftKeyPlanC {
            state: SIFT_KEY_PLAN_EMPTY,
            n: 0,
            range: [SiftMarkRangeC::default(); SIFT_KEY_PLAN_MAX_RANGES],
            extra: ptr::null_mut(),
            cap: 0,
            lead: ptr::null_mut(),
            prefix_cols: 0,
            range_col: false,
        };
        let mut con = vec![ColCon::default(); SIFT_KEY_COLS_MAX + 1];
        let ncols = usize::from(spec.ncols);
        if npreds > 0 && !preds.is_null() {
            for p in sift_pg_base::guard::opt_slice(preds, npreds as usize) {
                if usize::from(p.col) < ncols {
                    add_pred(spec, &mut con[usize::from(p.col)], p);
                }
            }
        }
        for (col, item) in con.iter_mut().enumerate().take(ncols) {
            settle(&spec.cols[col], item);
        }
        if con[..ncols].iter().any(|c| c.empty) {
            return;
        }
        let depth = range_depth(spec, &con, first);
        plan.prefix_cols = depth as i32;
        plan.range_col = depth < ncols
            && (con[depth].set.as_ref().is_some_and(|s| !s.is_empty()) || has_range(&con[depth]));
        if depth == 0 && !plan.range_col {
            plan.state = SIFT_KEY_PLAN_FULL;
        } else {
            emit_ranges(spec, plan, &con, Bound::default(), first, depth);
            if plan.n > 0 {
                plan.state = SIFT_KEY_PLAN_RANGES;
            }
            order_ranges(plan);
        }
    }
}

/// # Safety
/// `spec` and `plan` must be valid; `preds` valid for `npreds` when `npreds > 0`;
/// `vals` valid for `nvals` entries (lifetime outlives `plan`).
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_plan_build_in(
    spec: *const SiftKeySpec,
    preds: *const SiftKeyPredC,
    npreds: i32,
    vals: *const i64,
    nvals: u32,
    plan: *mut SiftKeyPlanC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if spec.is_null() || plan.is_null() {
            return;
        }
        let (sp, pl) = (&*spec, &mut *plan);
        let mut tail = *sp;
        let mut prefix = [0u8; SIFT_KEY_BYTES_MAX as usize];
        let zero_val = SiftKeyValC {
            isnull: false,
            i: 0,
            f: 0.0,
            p: ptr::null(),
            len: 0,
        };
        let lead_len = sift_key_enc_val(
            &sp.cols[0],
            &zero_val,
            prefix.as_mut_ptr(),
            u32::from(tail.key_bytes),
            ptr::null_mut(),
        );
        tail.key_bytes = tail.key_bytes.saturating_sub(lead_len as u8);
        build_ranges(&tail, preds, npreds, 1, pl);
        if pl.state == SIFT_KEY_PLAN_RANGES {
            let lp = host_palloc(core::mem::size_of::<SiftKeyLeadPlan>(), true)
                .cast::<SiftKeyLeadPlan>();
            if !lp.is_null() {
                ptr::write(
                    lp,
                    SiftKeyLeadPlan {
                        vals,
                        nvals,
                        col: sp.cols[0],
                        row: SiftMarkRangeC::default(),
                    },
                );

                pl.lead = lp;
            }
        }
    }
}

/// # Safety
/// `spec` and `plan` must be valid; `preds` valid for `npreds` when `npreds > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_key_plan_build(
    spec: *const SiftKeySpec,
    preds: *const SiftKeyPredC,
    npreds: i32,
    plan: *mut SiftKeyPlanC,
) {
    if spec.is_null() || plan.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `spec` and `plan`.
    unsafe { build_ranges(&*spec, preds, npreds, 0, &mut *plan) };
}
