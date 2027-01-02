use crate::abi::src::SiftColSourceC;
use crate::abi::ws::cseg_zone;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::src_zone::SiftColPruneC;
use crate::scan::prune_point::{
    scan_prune_group_tids_impl, scan_prune_places_impl, scan_prune_point_impl, scan_prune_range_tids_impl,
    scan_prune_set_tids_impl, scan_window_empty,
};
use crate::scan::source::seg_test_impl;
use crate::scan::{
    COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_RANGE, COL_TEST_NOT_SET, COL_TEST_RANGE, COL_TEST_SET, ColCursor,
    PruneRange, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINT_TIDS, SIFT_COLO_POINTS, SiftColZoneTestC, cseg_gorder_grouped_by,
    cseg_point_count, cseg_prune_full_try, cseg_prune_sets_try, cseg_set_kinds,
};

use crate::seg::segment::Segment;
use crate::store_run::widescan::{sift_colw_is_wide_pred, sift_rs_colw_prune};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_host::SiftError;

const SIG_TEST_NVALS: c_int = 64;
#[derive(Clone, Copy)]
struct ColumnRange {
    first: usize,
    col: c_int,
    lo: i64,
    hi: i64,
    multiple: bool,
}
type Bounds = Option<(i64, i64)>;
fn bounds(t: &SiftCTestC) -> Bounds {
    (t.kind == COL_TEST_RANGE).then_some((t.lo, t.hi))
}
fn range_cols(ncols: usize, preds: &[SiftColPredC], ranges: &[Bounds]) -> Vec<ColumnRange> {
    if ranges.iter().all(Option::is_none) {
        return Vec::new();
    }
    let mut slots = vec![None::<usize>; ncols];
    let mut cols = Vec::<ColumnRange>::new();
    for (first, (p, &range)) in preds.iter().zip(ranges).enumerate() {
        let Some((lo, hi)) = range else { continue };
        let col = p.col as usize;
        if let Some(at) = slots[col] {
            let r = &mut cols[at];
            r.lo = r.lo.max(lo);
            r.hi = r.hi.min(hi);
            r.multiple = true;
        } else {
            slots[col] = Some(cols.len());
            cols.push(ColumnRange { first, col: p.col, lo, hi, multiple: false });
        }
    }
    cols
}
fn prune_groups(
    src: &mut SiftColSourceC,
    c: &mut ColCursor,
    preds: &[SiftColPredC],
    ranges: &[Bounds],
    cols: &[ColumnRange],
    keep: &mut [u64],
) -> Result<Vec<bool>, SiftError> {
    let mut done = vec![false; preds.len()];
    for r in cols {
        for (e, (p, range)) in preds.iter().zip(ranges).enumerate() {
            let Some((lo, hi)) = *range else { continue };
            if done[e] || lo != hi || p.col == r.col || !cseg_gorder_grouped_by(c.segment(), r.col, p.col) {
                continue;
            }
            if scan_prune_group_tids_impl(src, c, r.first as i32, r.col, p.col, lo, r.lo, r.hi, keep)? {
                done[e] = true;
                for (pred, used) in preds.iter().zip(&mut done) {
                    *used |= pred.col == r.col;
                }
                break;
            }
        }
    }
    Ok(done)
}
pub(super) unsafe fn prune_test(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    p: &SiftColPredC,
    cache: Option<usize>,
) -> Result<SiftCTestC, SiftError> {
    let def = &seg.columns()[p.col as usize];
    let mut t = SiftCTestC::default();
    unsafe {
        if def.store == SIFT_COLS_STR {
            seg_test_impl(src, seg, def, p, &mut t)?;
        } else if let Some(i) = cache.filter(|_| p.nvals >= SIG_TEST_NVALS) {
            let sigcx = src.sigcx_ref().map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr);
            let slot = &mut src.sig.preds[i].test;
            if let Some(test) = *slot {
                t = test;
            } else {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sigcx);
                crate::scan::filter::make_test_impl(&mut src.cnt.tests_made, def, None, p, &mut t)?;
                *slot = Some(SiftCTestC { pred: ptr::null(), ..t });
            }
            t.pred = p;
        } else {
            crate::scan::filter::make_test_impl(&mut src.cnt.tests_made, def, None, p, &mut t)?;
        }
    }
    Ok(t)
}
#[inline]
fn is_key_test(t: &SiftCTestC) -> bool {
    !t.chain
        && matches!(
            t.kind,
            COL_TEST_NONE | COL_TEST_NON_NULL | COL_TEST_RANGE | COL_TEST_NOT_RANGE | COL_TEST_SET | COL_TEST_NOT_SET
        )
}
unsafe fn prune_set_meets(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    preds: &[SiftColPredC],
    keep: &mut [u64],
    pr: &mut PruneRange<'_>,
    sig: bool,
) -> Result<(), SiftError> {
    unsafe {
        let cols = seg.columns();
        for i in 0..preds.len() {
            if scan_window_empty(keep, pr) {
                break;
            }
            let pi = &preds[i];
            let def = &cols[pi.col as usize];
            if def.store != SIFT_COLS_INT || sift_colw_is_wide_pred(def, pi) {
                continue;
            }
            let mut t = prune_test(src, seg, pi, sig.then_some(i))?;
            if t.kind != COL_TEST_SET || t.chain {
                continue;
            }
            let mut vals = crate::guard::opt_slice(t.set, t.nset as usize).to_vec();
            for j in 0..preds.len() {
                if vals.is_empty() {
                    break;
                }
                if j == i {
                    continue;
                }
                let pj = &preds[j];
                if pj.col != pi.col || sift_colw_is_wide_pred(def, pj) {
                    continue;
                }
                let u = prune_test(src, seg, pj, sig.then_some(j))?;
                if !is_key_test(&u) {
                    continue;
                }
                vals.retain(|&v| crate::core::ctest::key_matches(&u, v));
            }
            if vals.len() < t.nset as usize {
                t.kind = if vals.is_empty() { COL_TEST_NONE } else { COL_TEST_SET };
                t.set = vals.as_ptr();
                t.nset = vals.len() as u32;
                if !vals.is_empty() {
                    t.lo = vals[0];
                    t.hi = vals[vals.len() - 1];
                }
                t.fold_valid = false;
                cseg_prune_full_try(seg, pi.col, &t, keep, pr, true)?;
            }
        }
        Ok(())
    }
}
unsafe fn prune_preds(
    src: &mut SiftColSourceC,
    seg: Segment<'_>,
    preds: &[SiftColPredC],
    keep: &mut [u64],
    pr: &mut PruneRange<'_>,
    mut top: Option<&mut ColCursor>,
    sig: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut ranges = vec![None; preds.len()];
        let mut late = vec![false; preds.len()];
        let mut sets = vec![None; preds.len()];
        let (cols, flags) = (seg.columns(), src.flags);
        if let Some(cursor) = top.as_deref_mut() {
            cursor.others = preds.len() > 1;
            cursor.rhint = u32::MAX;
        }
        for pass in 0..2 {
            if pass == 1
                && preds.len() > 1
                && let Some(cursor) = top.as_deref_mut()
                && (flags & SIFT_COLO_POINT_TIDS) != 0
                && (flags & SIFT_COLO_POINT_ROWS) == 0
            {
                let mut first: c_int = -1;
                let mut keys = false;
                for i in 0..preds.len() {
                    let pi = &preds[i];
                    let def = &cols[pi.col as usize];
                    if ranges[i].is_some() || sift_colw_is_wide_pred(def, pi) || cseg_point_count(seg, pi.col) == 0 {
                        continue;
                    }
                    if first < 0 {
                        first = pi.col;
                    }
                    keys |= pi.col != first;
                    if def.store == SIFT_COLS_STR {
                        continue;
                    }
                    let t = prune_test(src, seg, pi, sig.then_some(i))?;
                    ranges[i] = bounds(&t);
                }
                if keys {
                    for r in range_cols(cols.len(), preds, &ranges) {
                        let count = crate::seg::gorder::scan::gorder_count(seg, r.col, false, false, r.lo, r.hi)?;
                        cursor.rhint = cursor.rhint.min(count);
                    }
                }
            }
            for i in 0..preds.len() {
                let pi = &preds[i];
                let def = &cols[pi.col as usize];
                let has_pt = top.is_some() && cseg_point_count(seg, pi.col) > 0;
                if has_pt != (pass == 1) {
                    continue;
                }
                if scan_window_empty(keep, pr) {
                    break;
                }
                if sift_colw_is_wide_pred(def, pi) {
                    sift_rs_colw_prune(seg, pi, keep)?;
                    continue;
                }
                if pass == 1
                    && def.store == SIFT_COLS_STR
                    && let Some(cursor) = top.as_deref_mut()
                    && scan_prune_places_impl(src, cursor, i as i32, pi.col, pi, keep)?
                {
                    continue;
                }
                let t = prune_test(src, seg, pi, sig.then_some(i))?;
                let pt_done = if pass == 1
                    && let Some(cursor) = top.as_deref_mut()
                {
                    scan_prune_point_impl(src, seg, cursor, i as i32, pi.col, &t, keep)?
                } else {
                    false
                };
                if !pt_done {
                    late[i] = preds.len() > 1 && cseg_set_kinds(seg, pi.col) != 0;
                    cseg_prune_full_try(seg, pi.col, &t, keep, pr, !late[i])?;
                }
                ranges[i] = bounds(&t);
                if t.kind == COL_TEST_SET && pass == 0 {
                    sets[i] = Some(crate::guard::opt_slice(t.set, t.nset as usize).to_vec());
                }
            }
        }
        for (i, &is_late) in late.iter().enumerate().take(preds.len()) {
            if !is_late {
                continue;
            }
            if scan_window_empty(keep, pr) {
                break;
            }
            let pi = &preds[i];
            let t = prune_test(src, seg, pi, sig.then_some(i))?;
            cseg_prune_full_try(seg, pi.col, &t, keep, pr, true)?;
        }
        let combined = range_cols(cols.len(), preds, &ranges);
        let done = top.as_deref_mut().map(|c| prune_groups(src, c, preds, &ranges, &combined, keep)).transpose()?;
        for r in combined {
            if scan_window_empty(keep, pr) {
                break;
            }
            if r.multiple && r.lo <= r.hi {
                let t = SiftCTestC { kind: COL_TEST_RANGE, lo: r.lo, hi: r.hi, ..Default::default() };
                cseg_prune_sets_try(seg, r.col, &t, keep, pr)?;
            }
            if let (Some(cursor), Some(done)) = (top.as_deref_mut(), &done)
                && !done[r.first]
            {
                scan_prune_range_tids_impl(src, cursor, r.first as i32, r.col, r.lo, r.hi, keep)?;
            }
        }
        prune_set_meets(src, seg, preds, keep, pr, sig)?;
        if let Some(cursor) = top.as_deref_mut() {
            for i in 0..preds.len() {
                let Some(set) = &sets[i] else { continue };
                if scan_window_empty(keep, pr) {
                    break;
                }
                let icol = preds[i].col;
                let _ = scan_prune_set_tids_impl(src, cursor, i as i32, icol, set, keep)?;
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy)]
pub(in crate::scan) struct Pruning<'a> {
    preds: &'a [SiftColPredC],
    kids: &'a [SiftColPruneC],
    any: bool,
}
impl<'a> Pruning<'a> {
    /// # Safety
    /// All nested predicates, values and child arrays remain readable for the scan.
    pub(in crate::scan) unsafe fn new(preds: &'a [SiftColPredC], kids: &'a [SiftColPruneC]) -> Self {
        Self { preds, kids, any: false }
    }
    fn children(self) -> impl Iterator<Item = Self> {
        // SAFETY: the tree is borrowed together at scan begin.
        self.kids.iter().map(|z| unsafe {
            Self {
                preds: crate::guard::opt_slice(z.preds, z.npreds.max(0) as usize),
                kids: crate::guard::opt_slice(z.kids, z.nkids.max(0) as usize),
                any: z.any,
            }
        })
    }
    /// # Safety
    /// The cursor and segment belong to this source, with its scan arena active.
    unsafe fn apply(
        self,
        src: &mut SiftColSourceC,
        seg: Segment<'_>,
        keep: &mut [u64],
        pr: &mut PruneRange<'_>,
        top: Option<&mut ColCursor>,
        cached: bool,
    ) -> Result<(), SiftError> {
        // SAFETY: the tree holds the scan predicates for every segment.
        unsafe { prune_preds(src, seg, self.preds, keep, pr, top, cached)? };
        if self.any {
            let mut any = vec![0; keep.len()];
            let mut kid = vec![0; keep.len()];
            for child in self.children() {
                kid.copy_from_slice(keep);
                unsafe { child.apply(src, seg, &mut kid, pr, None, false)? };
                for (dst, word) in any.iter_mut().zip(&kid) {
                    *dst |= word;
                }
            }
            keep.copy_from_slice(&any);
        } else {
            for child in self.children() {
                unsafe { child.apply(src, seg, keep, pr, None, false)? };
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub(crate) struct PredicateKey {
    col: c_int,
    op: c_int,
    collid: u32,
    exc_pass: bool,
    values: Vec<SiftColValueC>,
    text: Option<Vec<Box<[u8]>>>,
    test: Option<SiftCTestC>,
}
impl PredicateKey {
    pub(super) unsafe fn capture(p: &SiftColPredC, store: u8) -> Self {
        let values = unsafe { crate::guard::opt_slice(p.vals, p.nvals.max(0) as usize) };
        let text = (!matches!(store, SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8))
            .then(|| values.iter().map(|v| Box::from(unsafe { v.str_bytes() })).collect());
        Self { col: p.col, op: p.op, collid: p.collid, exc_pass: p.exc_pass, values: values.to_vec(), text, test: None }
    }
    pub(super) unsafe fn matches(&self, p: &SiftColPredC) -> bool {
        if self.col != p.col
            || self.op != p.op
            || self.collid != p.collid
            || self.exc_pass != p.exc_pass
            || self.values.len() != p.nvals as usize
        {
            return false;
        }
        let values = unsafe { crate::guard::opt_slice(p.vals, self.values.len()) };
        self.values.iter().zip(values).enumerate().all(|(i, (x, y))| {
            x.len == y.len
                && x.lo == y.lo
                && x.isnull == y.isnull
                && x.overflow == y.overflow
                && x.tag == y.tag
                && match &self.text {
                    Some(text) if y.len > 0 => text[i].as_ref() == unsafe { y.str_bytes() },
                    _ => x.v == y.v,
                }
        })
    }
}
#[derive(Debug, Default)]
pub(crate) struct ZoneKey {
    any: bool,
    preds: Vec<PredicateKey>,
    kids: Vec<ZoneKey>,
}

impl ZoneKey {
    fn capture(z: Pruning<'_>, cols: &[SiftColDef]) -> Self {
        Self {
            any: z.any,
            preds: z.preds.iter().map(|p| unsafe { PredicateKey::capture(p, cols[p.col as usize].store) }).collect(),
            kids: z.children().map(|kid| Self::capture(kid, cols)).collect(),
        }
    }
    fn matches(&self, z: Pruning<'_>) -> bool {
        self.any == z.any
            && self.preds.len() == z.preds.len()
            && self.kids.len() == z.kids.len()
            && self.preds.iter().zip(z.preds).all(|(key, p)| unsafe { key.matches(p) })
            && self.kids.iter().zip(z.children()).all(|(key, kid)| key.matches(kid))
    }
}
mod seg;
pub use seg::*;
