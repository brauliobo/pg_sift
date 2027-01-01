use crate::f2::storage::meta::key_enc::{SiftKeyValC, c_val_to_wire};
use crate::f2::storage::meta::key_plan::{
    Bound, SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL, SIFT_KEY_PLAN_RANGES, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_LE,
    SIFT_KEY_PRED_LT, SiftKeyLeadPlan, SiftKeyPlanC, SiftMarkRangeC, bound_enc, bound_image, bound_succ,
};
use core::cmp::Ordering;
use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_COLS_MAX, SIFT_KEYCOL_DESC, SiftKeyCol, SiftKeySpec, SiftKeyVal as WireKeyVal,
    encode_key_val,
};
use sift_f2_wire::key_marks::reader::KeyMarks;
fn below_range(km: &KeyMarks<'_>, g: u32, r: &SiftMarkRangeC) -> bool {
    let next = || (g + 1 < km.ngranules()).then(|| km.lo(g + 1));
    r.has_lo && km.hi(g).or_else(next).is_some_and(|top| top < &r.lo[..top.len()])
}
fn above_range(km: &KeyMarks<'_>, g: u32, r: &SiftMarkRangeC) -> bool {
    if !r.has_hi {
        return false;
    }
    let lo = km.lo(g);
    match lo.cmp(&r.hi[..lo.len()]) {
        Ordering::Greater => true,
        Ordering::Equal => r.hi_exact && km.is_exact(),
        Ordering::Less => false,
    }
}
fn first_not_below(km: &KeyMarks<'_>, r: &SiftMarkRangeC) -> u32 {
    sift_host::sort::partition_point_usize(0, km.ngranules() as usize, |mid| below_range(km, mid as u32, r)) as u32
}
fn first_above(km: &KeyMarks<'_>, r: &SiftMarkRangeC) -> u32 {
    sift_host::sort::partition_point_usize(0, km.ngranules() as usize, |mid| !above_range(km, mid as u32, r)) as u32
}
pub unsafe fn sift_key_marks_spans(k: &KeyMarks<'_>, plan: *const SiftKeyPlanC, spans: *mut [u32; 2]) -> i32 {
    unsafe {
        if plan.is_null() || spans.is_null() {
            return 0;
        }
        let pl = &*plan;
        if pl.state == SIFT_KEY_PLAN_EMPTY || k.ngranules() == 0 {
            return 0;
        }
        if pl.state == SIFT_KEY_PLAN_FULL {
            *spans = [0, k.ngranules()];
            return 1;
        }
        let mut n = 0usize;
        for r in pl.ranges() {
            let g0 = first_not_below(k, r);
            let g1 = first_above(k, r);
            if g0 >= g1 {
                continue;
            }
            if n > 0 && g0 <= (*spans.add(n - 1))[1] {
                let prev = &mut *spans.add(n - 1);
                prev[1] = prev[1].max(g1);
            } else {
                *spans.add(n) = [g0, g1];
                n += 1;
            }
        }
        n as i32
    }
}
fn lead_range(plan: &SiftKeyPlanC, lead: &SiftKeyLeadPlan, at: u64, key_bytes: u8) -> SiftMarkRangeC {
    let ranges = plan.ranges();
    let n_u64 = ranges.len() as u64;
    let tail = &ranges[(at % n_u64) as usize];
    let val = lead.vals()[(at / n_u64) as usize];
    let mut p = Bound::default();
    let mut r = SiftMarkRangeC { has_lo: true, ..SiftMarkRangeC::default() };
    let spec = SiftKeySpec { ncols: 1, key_bytes, cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX] };
    let kb = usize::from(key_bytes);
    if let Ok((written, trunc)) = encode_key_val(&lead.col, WireKeyVal::Int(val), &mut p.b[..kb]) {
        p.len = written as u32;
        p.trunc = trunc;
    }
    let plen = p.len as usize;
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_marks_list_spans(
    k: &KeyMarks<'_>,
    plan: *const SiftKeyPlanC,
    spans: *mut [u32; 2],
) -> i32 {
    unsafe {
        if plan.is_null() || spans.is_null() {
            return 0;
        }
        let pl = &*plan;
        let Some(lead) = pl.lead() else {
            return 0;
        };
        let end_g = first_above(k, &lead.row);
        let total = u64::from(lead.nvals) * (pl.n as u64);
        let (mut at, mut n) = (0u64, 0usize);
        let start_g = first_not_below(k, &lead.row);
        for g in start_g..end_g {
            at = sift_host::sort::partition_point_u64(at, total, |m| {
                let r = lead_range(pl, lead, m, k.key_bytes());
                above_range(k, g, &r)
            });
            if at == total {
                break;
            }
            let r = lead_range(pl, lead, at, k.key_bytes());
            if below_range(k, g, &r) {
                continue;
            }
            if n == 0 || (*spans.add(n - 1))[1] != g {
                *spans.add(n) = [g, g + 1];
                n += 1;
            } else {
                (*spans.add(n - 1))[1] = g + 1;
            }
        }
        n as i32
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_span_capacity(plan: *const SiftKeyPlanC, ngranules: u32) -> u32 {
    let cap = ngranules / 2 + ngranules % 2;
    if plan.is_null() {
        return cap;
    }
    let pl = unsafe { &*plan };
    if pl.lead().is_some() { cap } else { cap.min(pl.n.max(1) as u32) }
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
pub unsafe fn sift_key_plan_overlaps(plan: *const SiftKeyPlanC, lo: &[u8], hi: &[u8]) -> bool {
    unsafe {
        if plan.is_null() {
            return true;
        }
        let pl = &*plan;
        if pl.state != SIFT_KEY_PLAN_RANGES {
            return pl.state == SIFT_KEY_PLAN_FULL;
        }
        let (kb, key_bytes) = (hi.len(), hi.len() as u8);
        if let Some(lead) = pl.lead() {
            let count = u64::from(lead.nvals) * (pl.n as u64);
            let a = sift_host::sort::partition_point_u64(0, count, |m| {
                let r = lead_range(pl, lead, m, key_bytes);
                range_ends_before(&r, lo)
            });
            if a == count {
                return false;
            }
            let r = lead_range(pl, lead, a, key_bytes);
            !r.has_lo || r.lo[..kb] <= *hi
        } else {
            let ranges = pl.ranges();
            let a = sift_host::sort::partition_point_usize(0, ranges.len(), |m| range_ends_before(&ranges[m], lo));
            a < ranges.len() && (!ranges[a].has_lo || ranges[a].lo[..kb] <= *hi)
        }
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
pub unsafe extern "C" fn sift_key_plan_row_bound(
    spec: *const SiftKeySpec,
    plan: *mut SiftKeyPlanC,
    op: i32,
    vals: *const SiftKeyValC,
    n: i32,
) {
    unsafe {
        if spec.is_null() || plan.is_null() || vals.is_null() {
            return;
        }
        let (sp, pl) = (&*spec, &mut *plan);
        if pl.state == SIFT_KEY_PLAN_EMPTY || n < 1 || n > i32::from(sp.ncols) {
            return;
        }
        let desc = (sp.cols[0].flags & SIFT_KEYCOL_DESC) != 0;
        let incl = op == i32::from(SIFT_KEY_PRED_LE) || op == i32::from(SIFT_KEY_PRED_GE);
        let upper = (op == i32::from(SIFT_KEY_PRED_LT) || op == i32::from(SIFT_KEY_PRED_LE)) != desc;
        let vals = sift_pg_base::guard::opt_slice(vals, n as usize);
        for (k, v) in vals.iter().enumerate() {
            if v.isnull || ((sp.cols[k].flags & SIFT_KEYCOL_DESC) != 0) != desc {
                return;
            }
        }
        let mut p = Bound::default();
        for (k, v) in vals.iter().enumerate() {
            if let Some(wv) = c_val_to_wire(&sp.cols[k], v) {
                bound_enc(sp, &mut p, k, wv);
            }
        }
        if upper == incl && !bound_succ(&mut p) {
            if !upper {
                pl.state = SIFT_KEY_PLAN_EMPTY;
            }
            return;
        }
        let (lo_opt, hi_opt) = if upper { (None, Some(&p)) } else { (Some(&p), None) };
        if let Some(lead) = pl.lead_mut() {
            let r = &mut lead.row;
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
        let ranges = pl.ranges_mut();
        for i in 0..ranges.len() {
            let mut r = ranges[i];
            range_tighten(sp, &mut r, lo_opt, hi_opt);
            if !(r.has_lo && r.has_hi && r.hi_exact && r.lo >= r.hi) {
                ranges[kept] = r;
                kept += 1;
            }
        }
        pl.n = kept as i32;
        pl.state = if kept == 0 { SIFT_KEY_PLAN_EMPTY } else { SIFT_KEY_PLAN_RANGES };
    }
}
