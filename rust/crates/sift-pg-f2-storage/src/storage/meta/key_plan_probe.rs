use crate::f2::storage::meta::key_enc::{SiftKeyValC, c_val_to_wire};
use crate::f2::storage::meta::key_plan::{
    Bound, SIFT_KEY_PLAN_EMPTY, SIFT_KEY_PLAN_FULL, SIFT_KEY_PLAN_RANGES, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_LE,
    SIFT_KEY_PRED_LT, SiftKeyLeadPlan, SiftKeyPlanC, SiftMarkRangeC, bound_enc, bound_image, bound_succ,
};
use core::cmp::Ordering;
use core::mem::MaybeUninit;
use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_COLS_MAX, SIFT_KEYCOL_DESC, SiftKeyCol, SiftKeySpec, SiftKeyVal as WireKeyVal,
    encode_int_key_val,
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
fn write_spans(out: &mut [MaybeUninit<[u32; 2]>], mut ranges: impl Iterator<Item = [u32; 2]>) -> i32 {
    let Some(mut current) = ranges.next() else { return 0 };
    let mut n = 0;
    for [lo, hi] in ranges {
        if lo <= current[1] {
            current[1] = current[1].max(hi);
        } else {
            out[n].write(current);
            n += 1;
            current = [lo, hi];
        }
    }
    out[n].write(current);
    (n + 1) as i32
}
pub fn sift_key_marks_spans(k: &KeyMarks<'_>, plan: Option<&SiftKeyPlanC>, spans: &mut [MaybeUninit<[u32; 2]>]) -> i32 {
    let Some(pl) = plan else { return 0 };
    if pl.state == SIFT_KEY_PLAN_EMPTY || k.ngranules() == 0 {
        return 0;
    }
    if pl.state == SIFT_KEY_PLAN_FULL {
        spans[0].write([0, k.ngranules()]);
        return 1;
    }
    write_spans(
        spans,
        pl.ranges().iter().filter_map(|r| {
            let lo = first_not_below(k, r);
            let hi = first_above(k, r);
            (lo < hi).then_some([lo, hi])
        }),
    )
}
#[inline]
fn lead_range(plan: &SiftKeyPlanC, lead: &SiftKeyLeadPlan, at: u64, key_bytes: u8) -> SiftMarkRangeC {
    let ranges = plan.ranges();
    let (tail, val) = if ranges.len() == 1 {
        (&ranges[0], lead.vals()[at as usize])
    } else {
        let n_u64 = ranges.len() as u64;
        (&ranges[(at % n_u64) as usize], lead.vals()[(at / n_u64) as usize])
    };
    let mut p = Bound::default();
    let mut r = SiftMarkRangeC { has_lo: true, ..SiftMarkRangeC::default() };
    let kb = usize::from(key_bytes);
    if let Some((buf, len)) = encode_int_key_val(&lead.col, val) {
        let n = len.min(kb);
        p.b[..n].copy_from_slice(&buf[..n]);
        p.len = n as u32;
        p.trunc = len > kb;
    } else if let Some((written, trunc)) =
        sift_f2_wire::key_marks::encode_key_val_opt(&lead.col, WireKeyVal::Int(val), &mut p.b[..kb])
    {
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
        let spec = SiftKeySpec { ncols: 1, key_bytes, cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX] };
        bound_image(&spec, &p, &mut r.hi);
        r.has_hi = true;
        r.hi_exact = !p.trunc;
    }
    r
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_key_marks_list_spans(
    k: &KeyMarks<'_>,
    plan: Option<&SiftKeyPlanC>,
    spans: &mut [MaybeUninit<[u32; 2]>],
) -> i32 {
    let Some(pl) = plan else { return 0 };
    let Some(lead) = pl.lead() else { return 0 };
    let total = u64::from(lead.nvals) * pl.n as u64;
    if total == 0 {
        return 0;
    }
    let kb = k.key_bytes();
    let mut at = 0u64;
    let mut cur = lead_range(pl, lead, 0, kb);
    let granules = first_not_below(k, &lead.row)..first_above(k, &lead.row);
    write_spans(
        spans,
        granules
            .map_while(|g| {
                if above_range(k, g, &cur) {
                    at = sift_host::sort::partition_point_u64(at + 1, total, |m| {
                        above_range(k, g, &lead_range(pl, lead, m, kb))
                    });
                    if at >= total {
                        return None;
                    }
                    cur = lead_range(pl, lead, at, kb);
                }
                Some((g, cur))
            })
            .filter_map(|(g, r)| (!below_range(k, g, &r)).then_some([g, g + 1])),
    )
}
#[cfg(feature = "host-pg")]
pub(crate) fn sift_key_span_capacity(plan: Option<&SiftKeyPlanC>, ngranules: u32) -> u32 {
    let cap = ngranules.div_ceil(2);
    plan.filter(|p| p.lead().is_none()).map_or(cap, |p| cap.min(p.n.max(1) as u32))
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
pub fn sift_key_plan_overlaps(pl: &SiftKeyPlanC, lo: &[u8], hi: &[u8]) -> bool {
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
fn key_plan_row_bound(sp: &SiftKeySpec, pl: &mut SiftKeyPlanC, op: i32, vals: &[SiftKeyValC]) {
    if pl.state == SIFT_KEY_PLAN_EMPTY || vals.is_empty() || vals.len() > usize::from(sp.ncols) {
        return;
    }
    let desc = (sp.cols[0].flags & SIFT_KEYCOL_DESC) != 0;
    let incl = op == i32::from(SIFT_KEY_PRED_LE) || op == i32::from(SIFT_KEY_PRED_GE);
    let upper = (op == i32::from(SIFT_KEY_PRED_LT) || op == i32::from(SIFT_KEY_PRED_LE)) != desc;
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
pub unsafe extern "C" fn sift_key_plan_row_bound(
    spec: *const SiftKeySpec,
    plan: *mut SiftKeyPlanC,
    op: i32,
    vals: *const SiftKeyValC,
    n: i32,
) {
    if spec.is_null() || plan.is_null() || vals.is_null() || n < 1 {
        return;
    }
    // SAFETY: caller provides live `spec`, `plan`, and `n` key values.
    let (sp, pl, vals) = unsafe { (&*spec, &mut *plan, sift_pg_base::guard::opt_slice(vals, n as usize)) };
    key_plan_row_bound(sp, pl, op, vals);
}
