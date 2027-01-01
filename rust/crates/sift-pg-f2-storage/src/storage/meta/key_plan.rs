use crate::c::sift_host_mem_budget_bytes;
use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
use crate::f2::storage::common::{host_palloc, host_repalloc};
use crate::f2::storage::meta::key_enc::{SiftKeyValC, c_val_to_wire};
use core::cmp::Ordering;
use core::mem::MaybeUninit;
use core::ptr;
use sift_f2_wire::key_marks::enc::{
    SIFT_KEY_BYTES_MAX, SIFT_KEY_COLS_MAX, SIFT_KEY_VALUE_TAG, SIFT_KEYCOL_DESC, SiftKeyCol, SiftKeyKind, SiftKeySpec,
    SiftKeyVal as WireKeyVal, encode_key_val, key_val_cmp,
};
pub const SIFT_KEY_PLAN_MAX_RANGES: usize = 16;
pub use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_EQ, SIFT_KEY_PRED_GE, SIFT_KEY_PRED_GT, SIFT_KEY_PRED_LE, SIFT_KEY_PRED_LT,
};
pub(crate) const SIFT_KEY_PRED_BETWEEN: u8 = 6;
pub use crate::abi::consts::SIFT_KEY_PLAN_RANGES;
pub use crate::f2::storage::abi::SIFT_KEY_PLAN_EMPTY;
pub use crate::f2::storage::abi::consts::SIFT_KEY_PLAN_FULL;
pub(crate) use crate::f2::storage::abi::consts::{
    SIFT_KEY_PRED_IN, SIFT_KEY_PRED_ISNULL, SIFT_KEY_PRED_NOTNULL, SIFT_KEY_PRED_PREFIX,
};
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
    vals: *const i64,
    pub nvals: u32,
    pub col: SiftKeyCol,
    pub row: SiftMarkRangeC,
}
impl SiftKeyLeadPlan {
    pub(crate) fn vals(&self) -> &[i64] {
        // SAFETY: `vals` and `nvals` are set only by `sift_key_plan_build_in`.
        unsafe { sift_pg_base::guard::opt_slice(self.vals, self.nvals as usize) }
    }
}
/// C-ABI mirror of `SiftKeyPlan` in `src/col/f2/key/plan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKeyPlanC {
    pub state: i32,
    pub n: i32,
    pub range: [SiftMarkRangeC; SIFT_KEY_PLAN_MAX_RANGES],
    extra: *mut SiftMarkRangeC,
    pub cap: i32,
    lead: *mut SiftKeyLeadPlan,
    pub prefix_cols: i32,
    pub range_col: bool,
}
impl SiftKeyPlanC {
    pub(crate) fn ranges(&self) -> &[SiftMarkRangeC] {
        let len = self.n.max(0) as usize;
        // SAFETY: `extra` holds at least `self.n` initialized ranges allocated by `push_range`.
        if !self.extra.is_null() {
            unsafe { sift_pg_base::guard::opt_slice(self.extra, len) }
        } else {
            &self.range[..len.min(SIFT_KEY_PLAN_MAX_RANGES)]
        }
    }
    pub(crate) fn ranges_mut(&mut self) -> &mut [SiftMarkRangeC] {
        let len = self.n.max(0) as usize;
        // SAFETY: as in `ranges`.
        if !self.extra.is_null() {
            unsafe { sift_pg_base::guard::opt_slice_mut(self.extra, len) }
        } else {
            &mut self.range[..len.min(SIFT_KEY_PLAN_MAX_RANGES)]
        }
    }
    pub(crate) fn lead(&self) -> Option<&SiftKeyLeadPlan> {
        // SAFETY: `lead` is null or allocated by `sift_key_plan_build_in`.
        unsafe { self.lead.as_ref() }
    }
    pub(crate) fn lead_mut(&mut self) -> Option<&mut SiftKeyLeadPlan> {
        // SAFETY: as in `lead`.
        unsafe { self.lead.as_mut() }
    }
    fn push_range(&mut self, r: SiftMarkRangeC) {
        let limit = if self.extra.is_null() { SIFT_KEY_PLAN_MAX_RANGES as i32 } else { self.cap };
        if self.n >= SIFT_KEY_PLAN_MAX_RANGES as i32 && self.n == limit {
            let new_cap = self.n * 2;
            let bytes = (new_cap as usize) * core::mem::size_of::<SiftMarkRangeC>();
            // SAFETY: `extra` is either null or previously allocated via `host_palloc`/`host_repalloc`.
            let next = unsafe {
                if self.extra.is_null() {
                    let p = host_palloc(bytes, false).cast::<SiftMarkRangeC>();
                    if !p.is_null() {
                        sift_pg_base::guard::copy_opt(self.range.as_ptr(), p, SIFT_KEY_PLAN_MAX_RANGES);
                    }
                    p
                } else {
                    host_repalloc(self.extra.cast(), bytes).cast::<SiftMarkRangeC>()
                }
            };
            if next.is_null() {
                return;
            }
            self.extra = next;
            self.cap = new_cap;
        }
        let idx = self.n as usize;
        if !self.extra.is_null() {
            // SAFETY: `idx < self.cap` after the growth check above.
            unsafe { ptr::write(self.extra.add(idx), r) };
        } else {
            self.range[idx] = r;
        }
        self.n += 1;
    }
}
#[derive(Clone, Default)]
struct ColCon<'a> {
    set: Option<Vec<WireKeyVal<'a>>>,
    lo: Option<WireKeyVal<'a>>,
    hi: Option<WireKeyVal<'a>>,
    lo_incl: bool,
    hi_incl: bool,
    is_null: bool,
    not_null: bool,
    pfx: Option<&'a [u8]>,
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
        Self { b: [0u8; SIFT_KEY_BYTES_MAX as usize], len: 0, trunc: false }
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
pub(crate) fn bound_enc(s: &SiftKeySpec, x: &mut Bound, col: usize, v: WireKeyVal<'_>) {
    let kb = u32::from(s.key_bytes);
    if x.len < kb {
        if let Ok((written, trunc)) = encode_key_val(&s.cols[col], v, &mut x.b[x.len as usize..kb as usize]) {
            x.len += written as u32;
            x.trunc |= trunc;
        }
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
fn tighten_lo<'a>(c: &SiftKeyCol, k: &mut ColCon<'a>, v: WireKeyVal<'a>, incl: bool) {
    let r = k.lo.map_or(Ordering::Greater, |lo| key_val_cmp(c, v, lo));
    if r == Ordering::Greater || (r == Ordering::Equal && !incl && k.lo_incl) {
        k.lo = Some(v);
        k.lo_incl = incl;
    }
}
fn tighten_hi<'a>(c: &SiftKeyCol, k: &mut ColCon<'a>, v: WireKeyVal<'a>, incl: bool) {
    let r = k.hi.map_or(Ordering::Less, |hi| key_val_cmp(c, v, hi));
    if r == Ordering::Less || (r == Ordering::Equal && !incl && k.hi_incl) {
        k.hi = Some(v);
        k.hi_incl = incl;
    }
}
fn add_set<'a>(c: &SiftKeyCol, k: &mut ColCon<'a>, vals: &[WireKeyVal<'a>]) {
    let mut vs: Vec<WireKeyVal<'a>> = vals.iter().copied().filter(|v| !matches!(v, WireKeyVal::Null)).collect();
    sift_host::sort::sort_by(&mut vs[..], &mut |&a, &b| key_val_cmp(c, a, b));
    if let Some(existing) = k.set.as_mut() {
        let mut kept = Vec::with_capacity(existing.len().min(vs.len()));
        let mut rem = vs.as_slice();
        for &cur in existing.iter() {
            let skip = rem.iter().take_while(|&&v| key_val_cmp(c, v, cur) == Ordering::Less).count();
            rem = &rem[skip..];
            if rem.first().is_some_and(|&v| key_val_cmp(c, v, cur) == Ordering::Equal) {
                kept.push(cur);
            }
        }
        *existing = kept;
    } else {
        let mut dedup: Vec<WireKeyVal<'a>> = Vec::with_capacity(vs.len());
        for v in vs {
            if dedup.last().is_none_or(|&prev| key_val_cmp(c, prev, v) != Ordering::Equal) {
                dedup.push(v);
            }
        }
        k.set = Some(dedup);
    }
    if k.set.as_ref().is_none_or(Vec::is_empty) {
        k.empty = true;
    }
}
fn add_pred<'a>(s: &SiftKeySpec, k: &mut ColCon<'a>, col: u8, op: u8, nan: bool, vals: &[WireKeyVal<'a>]) {
    let c = &s.cols[usize::from(col)];
    k.nan = (k.npreds == 0 || k.nan) && nan;
    k.npreds += 1;
    match op {
        SIFT_KEY_PRED_EQ => add_set(c, k, &vals[..1.min(vals.len())]),
        SIFT_KEY_PRED_IN => add_set(c, k, vals),
        SIFT_KEY_PRED_LT | SIFT_KEY_PRED_LE | SIFT_KEY_PRED_GT | SIFT_KEY_PRED_GE => match vals.first().copied() {
            Some(WireKeyVal::Null) => k.empty = true,
            Some(v0) if op == SIFT_KEY_PRED_LT || op == SIFT_KEY_PRED_LE => {
                tighten_hi(c, k, v0, op == SIFT_KEY_PRED_LE)
            }
            Some(v0) => tighten_lo(c, k, v0, op == SIFT_KEY_PRED_GE),
            None => {}
        },
        SIFT_KEY_PRED_BETWEEN => match vals {
            [WireKeyVal::Null, ..] | [_, WireKeyVal::Null, ..] => k.empty = true,
            [v0, v1, ..] => {
                tighten_lo(c, k, *v0, true);
                tighten_hi(c, k, *v1, true);
            }
            _ => {}
        },
        SIFT_KEY_PRED_ISNULL => k.is_null = true,
        SIFT_KEY_PRED_NOTNULL => k.not_null = true,
        SIFT_KEY_PRED_PREFIX if c.kind == SiftKeyKind::Text as u8 => {
            if let Some(WireKeyVal::Bytes(b)) = vals.first().copied() {
                k.pfx = Some(b);
            }
        }
        _ => {}
    }
}
fn settle<'a>(c: &SiftKeyCol, k: &mut ColCon<'a>) {
    if k.is_null && (k.set.is_some() || k.lo.is_some() || k.hi.is_some() || k.not_null || k.pfx.is_some()) {
        k.empty = true;
    }
    if let (Some(lo), Some(hi)) = (k.lo, k.hi) {
        let r = key_val_cmp(c, lo, hi);
        if r == Ordering::Greater || (r == Ordering::Equal && !(k.lo_incl && k.hi_incl)) {
            k.empty = true;
        }
    }
    if let Some(set) = k.set.as_mut() {
        let mut kept = Vec::with_capacity(set.len());
        for &v in set.iter() {
            let rl = k.lo.map_or(Ordering::Greater, |lo| key_val_cmp(c, v, lo));
            let rh = k.hi.map_or(Ordering::Less, |hi| key_val_cmp(c, v, hi));
            let pfx_ok = k.pfx.is_none_or(|pfx| matches!(v, WireKeyVal::Bytes(b) if b.starts_with(pfx)));
            if (rl == Ordering::Greater || (rl == Ordering::Equal && k.lo_incl))
                && (rh == Ordering::Less || (rh == Ordering::Equal && k.hi_incl))
                && pfx_ok
            {
                kept.push(v);
            }
        }
        *set = kept;
        if set.is_empty() {
            k.empty = true;
        }
    } else if let Some(pfx) = k.pfx
        && (k.lo.is_some() || k.hi.is_some())
    {
        tighten_lo(c, k, WireKeyVal::Bytes(pfx), true);
        k.pfx = None;
    }
}
fn emit(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, lo: Option<&Bound>, hi: Option<&Bound>) {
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
    plan.push_range(r);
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
    bound_enc(s, &mut p, col, WireKeyVal::Null);
    emit_prefix(s, plan, &p);
}
fn emit_range(s: &SiftKeySpec, plan: &mut SiftKeyPlanC, prefix: &Bound, col: usize, k: &ColCon<'_>) {
    let c = &s.cols[col];
    let desc = (c.flags & SIFT_KEYCOL_DESC) != 0;
    let (mut lo, mut hi, mut have_hi) = (*prefix, *prefix, true);
    let (vlow, vhigh) = if desc { (k.hi, k.lo) } else { (k.lo, k.hi) };
    let (low_incl, high_incl) = if desc { (k.hi_incl, k.lo_incl) } else { (k.lo_incl, k.hi_incl) };
    if prefix.trunc {
        emit(s, plan, Some(prefix), Some(prefix));
        return;
    }
    if let Some(pfx) = k.pfx {
        let mut tmp = vec![0u8; pfx.len() * 2 + 8];
        let n = encode_key_val(c, WireKeyVal::Bytes(pfx), &mut tmp).map_or(0, |(n, _)| n);
        for &byte in tmp.iter().take(n.saturating_sub(2)) {
            bound_put(s, &mut lo, byte);
        }
        emit_prefix(s, plan, &lo);
        return;
    }
    if k.nan {
        emit_null(s, plan, prefix, col);
    }
    if let Some(v) = vlow {
        bound_enc(s, &mut lo, col, v);
        if !low_incl && !bound_succ(&mut lo) {
            return;
        }
    } else {
        bound_put(s, &mut lo, SIFT_KEY_VALUE_TAG);
    }
    if let Some(v) = vhigh {
        bound_enc(s, &mut hi, col, v);
        if high_incl {
            have_hi = bound_succ(&mut hi);
        }
    } else {
        bound_put(s, &mut hi, 0x02);
    }
    emit(s, plan, Some(&lo), if have_hi { Some(&hi) } else { None });
}
fn mark_range_cmp(x: &SiftMarkRangeC, y: &SiftMarkRangeC) -> Ordering {
    x.has_lo.cmp(&y.has_lo).then_with(|| if x.has_lo { x.lo.cmp(&y.lo) } else { Ordering::Equal })
}
fn order_ranges(plan: &mut SiftKeyPlanC) {
    if plan.n <= 0 {
        return;
    }
    let ranges = plan.ranges_mut();
    sift_host::sort::sort_by(ranges, &mut mark_range_cmp);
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
fn has_range(k: &ColCon<'_>) -> bool {
    k.lo.is_some() || k.hi.is_some() || k.not_null || k.pfx.is_some()
}
fn range_depth(spec: &SiftKeySpec, con: &[ColCon<'_>], first: usize) -> usize {
    let wm_bytes = unsafe { sift_host_mem_budget_bytes(sift_pg_base::abi::consts::SIFT_BUDGET_HASH_MEM as u8, 1, 1) };
    let budget = PG_MAX_ALLOC_SIZE.min(wm_bytes) / (2 * core::mem::size_of::<SiftMarkRangeC>());
    let (mut count, mut col) = (1usize, first);
    for c_idx in first..usize::from(spec.ncols) {
        if !con[c_idx].is_null {
            let nset = con[c_idx].set.as_ref().map_or(0, Vec::len);
            if nset == 0 || (count > 1 && nset > budget / count) {
                break;
            }
            count *= nset;
        }
        col = c_idx + 1;
    }
    col
}
fn emit_ranges(
    spec: &SiftKeySpec,
    plan: &mut SiftKeyPlanC,
    con: &[ColCon<'_>],
    mut prefix: Bound,
    col: usize,
    depth: usize,
) {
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
                lo: Some(set[0]),
                hi: Some(set[set.len() - 1]),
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
        bound_enc(spec, &mut prefix, col, WireKeyVal::Null);
        emit_ranges(spec, plan, con, prefix, col + 1, depth);
    } else if let Some(set) = k.set.as_ref() {
        for &val in set {
            let mut point = prefix;
            bound_enc(spec, &mut point, col, val);
            emit_ranges(spec, plan, con, point, col + 1, depth);
        }
    }
}
unsafe fn build_ranges<'a>(
    spec: &SiftKeySpec,
    preds: &[SiftKeyPredC],
    first: usize,
    output: &'a mut MaybeUninit<SiftKeyPlanC>,
) -> &'a mut SiftKeyPlanC {
    let plan = output.write(SiftKeyPlanC {
        state: SIFT_KEY_PLAN_EMPTY,
        n: 0,
        range: [SiftMarkRangeC::default(); SIFT_KEY_PLAN_MAX_RANGES],
        extra: ptr::null_mut(),
        cap: 0,
        lead: ptr::null_mut(),
        prefix_cols: 0,
        range_col: false,
    });
    let mut con = vec![ColCon::default(); SIFT_KEY_COLS_MAX + 1];
    let ncols = usize::from(spec.ncols);
    let mut wire = Vec::new();
    for p in preds {
        let col_idx = usize::from(p.col);
        if col_idx >= ncols {
            continue;
        }
        let cnt = match p.op {
            SIFT_KEY_PRED_IN => p.nvals.max(0) as usize,
            SIFT_KEY_PRED_BETWEEN => 2,
            SIFT_KEY_PRED_ISNULL | SIFT_KEY_PRED_NOTNULL => 0,
            _ => usize::from(!p.vals.is_null()),
        };
        wire.clear();
        unsafe {
            for v in sift_pg_base::guard::opt_slice(p.vals, cnt) {
                if let Some(wv) = c_val_to_wire(&spec.cols[col_idx], v) {
                    wire.push(wv);
                }
            }
        }
        add_pred(spec, &mut con[col_idx], p.col, p.op, p.nan, &wire);
    }
    for (col, item) in con.iter_mut().enumerate().take(ncols) {
        settle(&spec.cols[col], item);
    }
    if con[..ncols].iter().any(|c| c.empty) {
        return plan;
    }
    let depth = range_depth(spec, &con, first);
    plan.prefix_cols = depth as i32;
    plan.range_col =
        depth < ncols && (con[depth].set.as_ref().is_some_and(|s| !s.is_empty()) || has_range(&con[depth]));
    if depth == 0 && !plan.range_col {
        plan.state = SIFT_KEY_PLAN_FULL;
    } else {
        emit_ranges(spec, plan, &con, Bound::default(), first, depth);
        if plan.n > 0 {
            plan.state = SIFT_KEY_PLAN_RANGES;
        }
        order_ranges(plan);
    }
    plan
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_key_plan_build_in(
    spec: *const SiftKeySpec,
    preds: *const SiftKeyPredC,
    npreds: i32,
    vals: *const i64,
    nvals: u32,
    plan: *mut SiftKeyPlanC,
) {
    unsafe {
        if spec.is_null() || plan.is_null() {
            return;
        }
        let sp = &*spec;
        let mut tail = *sp;
        let mut prefix = [0u8; SIFT_KEY_BYTES_MAX as usize];
        let lead_len = encode_key_val(&sp.cols[0], WireKeyVal::Int(0), &mut prefix[..usize::from(tail.key_bytes)])
            .map_or(0, |(n, _)| n);
        tail.key_bytes = tail.key_bytes.saturating_sub(lead_len as u8);
        let preds = sift_pg_base::guard::opt_slice(preds, npreds.max(0) as usize);
        let pl = build_ranges(&tail, preds, 1, &mut *plan.cast());
        if pl.state == SIFT_KEY_PLAN_RANGES {
            let lp = host_palloc(core::mem::size_of::<SiftKeyLeadPlan>(), true).cast::<SiftKeyLeadPlan>();
            if !lp.is_null() {
                ptr::write(lp, SiftKeyLeadPlan { vals, nvals, col: sp.cols[0], row: SiftMarkRangeC::default() });
                pl.lead = lp;
            }
        }
    }
}
pub unsafe extern "C" fn sift_key_plan_build(
    spec: *const SiftKeySpec,
    preds: *const SiftKeyPredC,
    npreds: i32,
    plan: *mut SiftKeyPlanC,
) {
    if spec.is_null() || plan.is_null() {
        return;
    }
    unsafe {
        build_ranges(&*spec, sift_pg_base::guard::opt_slice(preds, npreds.max(0) as usize), 0, &mut *plan.cast());
    }
}
