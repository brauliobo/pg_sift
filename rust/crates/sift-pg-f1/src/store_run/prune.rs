use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    SCV_I32, SCV_I64, SIFT_SRC_MAX_BOUNDS, SIFT_SRC_MAX_SETS, SSN_ISNULL, SiftF1RangeC, SiftF1ScanC, SiftSrcBoundC,
    rd_begin_try, sift_col_set_bound, sift_srcfold_nranges, sift_srcfold_nsets, srcfold_bounds_try, srcfold_range_try,
};
use crate::common::invariant_err;
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::SiftSrcLeafC;
use crate::reader::sift_f1_idx_colsource;
use core::ffi::c_int;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
fn int_leaf<'a>(s: &SiftF1SrcC<'a>, slot: c_int) -> Option<&'a SiftSrcLeafC> {
    let leaf = s.column_leaf(slot as usize)?;
    (!leaf.wide && matches!(leaf.vtype, SCV_I32 | SCV_I64)).then_some(leaf)
}
fn bound_entry(cx: McxtRef<'_>, leaf: c_int, b: &SiftSrcBoundC, in_set: bool) -> Result<SiftSrcPruneC, SiftError> {
    if in_set && b.isnull {
        return Ok(SiftSrcPruneC { leaf, nulltest: SSN_ISNULL, ..Default::default() });
    }
    let mut entry = SiftSrcPruneC {
        leaf,
        lo: if b.has_lo { b.lo } else { i64::MIN },
        hi: if b.has_hi { b.hi } else { i64::MAX },
        ..Default::default()
    };
    if !in_set {
        entry.nvals = b.nvals;
        entry.vals = b.vals;
    }
    if entry.nvals == 0 && b.has_lo && b.has_hi && b.lo == b.hi {
        entry.nvals = 1;
        entry.vals = cx.alloc(b.lo)?;
    }
    Ok(entry)
}
fn set_entry(s: &SiftF1SrcC<'_>, cx: McxtRef<'_>, set: c_int) -> Result<Option<SiftSrcPruneC>, SiftError> {
    unsafe {
        let nranges = sift_srcfold_nranges(s.quals().as_ptr().cast(), set);
        if nranges <= 0 {
            return Ok(None);
        }
        let kids = cx.alloc_zeroed_slice::<SiftSrcPruneC>(nranges as usize)?;
        for (i, kid) in kids.iter_mut().enumerate() {
            let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = FromZeros::new_zeroed();
            let nb = srcfold_range_try(&*s.quals().as_ptr().cast(), set, i as c_int, &mut bounds)?;
            if nb <= 0 {
                return Ok(None);
            }
            let ands = cx.alloc_zeroed_slice::<SiftSrcPruneC>(nb as usize)?;
            let mut n = 0;
            for b in bounds.iter().take(ands.len()) {
                if let Some(l) = int_leaf(s, b.slot) {
                    ands[n] = bound_entry(cx, l.id, b, true)?;
                    n += 1;
                }
            }
            *kid = match n {
                0 => return Ok(None),
                1 => ands[0],
                _ => SiftSrcPruneC { nkids: n as c_int, kids: ands.as_ptr(), ..Default::default() },
            };
        }
        Ok(Some(SiftSrcPruneC { any: true, nkids: nranges, kids: kids.as_ptr(), ..Default::default() }))
    }
}
fn bind_bound(s: &SiftF1SrcC<'_>, scan: &SiftF1ScanC) {
    unsafe {
        let lay = s.layout();
        for l in lay.leaves() {
            if l.attno == scan.bound_att
                && l.parent < 0
                && l.path.is_null()
                && !l.lossy
                && !l.wide
                && l.scale == 0
                && (l.vtype == SCV_I32 || l.vtype == SCV_I64)
            {
                if let Some(src) = PgRef::from_raw(s.source().as_ptr().cast()) {
                    sift_col_set_bound(&mut *sift_f1_idx_colsource(src), l.id, &*scan.bound.cast());
                }
                return;
            }
        }
    }
}
pub(crate) fn f1_src_prune_begin_impl(sp: &mut SiftF1SrcC<'_>, scan: &SiftF1ScanC) -> Result<(), SiftError> {
    unsafe {
        let cx = sp.memory();
        let src = sp.reader_source()?;
        let src_v = PgRef::from_raw(src.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing reader"))?;
        let nsb = sift_pg_base::pg::pg_try_call(|| (sp.reader().ops().nsb)(src_v))?;
        let cap = SIFT_SRC_MAX_BOUNDS + SIFT_SRC_MAX_SETS + scan.nprunes.max(0) as usize;
        let prune = cx.alloc_zeroed_slice::<SiftSrcPruneC>(cap)?;
        let mut np = 0;
        if sp.quals().is_some() {
            let mut bounds: [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS] = FromZeros::new_zeroed();
            let nb = srcfold_bounds_try(&*sp.quals().as_ptr().cast(), &mut bounds)?;
            for b in bounds.iter().take(nb.max(0) as usize) {
                if let Some(l) = int_leaf(sp, b.slot) {
                    prune[np] = bound_entry(cx, l.id, b, false)?;
                    np += 1;
                }
            }
            for i in 0..sift_srcfold_nsets(sp.quals().as_ptr().cast()) {
                if let Some(entry) = set_entry(sp, cx, i)? {
                    prune[np] = entry;
                    np += 1;
                }
            }
        }
        if !sp.r#in.is_table {
            let extra = opt_slice(scan.prunes, scan.nprunes.max(0) as usize);
            prune[np..np + extra.len()].copy_from_slice(extra);
            np += extra.len();
            if !scan.bound.is_null() {
                bind_bound(sp, scan);
            }
        }
        sp.set_prune(&prune[..np]);
        let (sb_lo, sb_hi) = if scan.range.is_null() {
            (0, nsb)
        } else {
            let r = &*scan.range;
            (r.sb_lo, r.sb_hi.min(nsb))
        };
        rd_begin_try(sp.reader(), src, sb_lo, sb_hi, sp.pruning())
    }
}
pub(crate) fn f1_source_range_impl(
    sp: &SiftF1SrcC<'_>,
    range: &SiftF1RangeC,
    cube: Option<&sift_abi::handles::SiftF1UnitSink>,
) -> Result<(), SiftError> {
    unsafe {
        if range.view != sp.view().as_ptr().cast_const()
            || cube.map_or(core::ptr::null(), core::ptr::from_ref) != sp.cube().as_ptr().cast_const()
            || sp.in_unit
        {
            let indexoid = sp.r#in.indexoid;
            return Err(invariant_err(format!(
                "a Format 1 source of relation {indexoid} begins a range of another view or sink, or before its last range ended"
            )));
        }
        let src = sp.reader_source()?;
        let src_v = PgRef::from_raw(src.as_ptr().cast()).ok_or_else(|| SiftError::invariant("missing reader"))?;
        let nsb = sift_pg_base::pg::pg_try_call(|| (sp.reader().ops().nsb)(src_v))?;
        rd_begin_try(sp.reader(), src, range.sb_lo, range.sb_hi.min(nsb), sp.pruning())
    }
}
