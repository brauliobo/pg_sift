use super::bind::{cal_value_inner, vqual_cell_verdict};
use super::*;
use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::core::views::{PredSetView, PredView, ValidRef};
use crate::preagg::elem::range::{MatchRows, PeriodMatch, match_periods};
use crate::preagg::elem::{CSiftPreaggPredBind, cell_preds_pass_inner, dim_passes_inner, sift_agg_preagg_find_dim};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::pred::CSiftPredSet;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_exec::shared::plan::abi_star::CSiftStarDim;

use sift_pg_agg_plan::plan::star::push::star_push;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::abi::consts::SSP_EXACT;
use sift_pg_base::c::sift_host_limit_get;
use sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx;
use sift_pg_base::pg::mem::{alloc_typed, palloc_aligned_in_checked};
use sift_pg_f2_storage::consts::SIFT_POINT_MAX_VALUES;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone, ZoneVerdict};
fn vq_pred_col_ok(o: &GranuleOffer<'_>, pbind: &CSiftPreaggPredBind, dim: c_int, col: c_int) -> bool {
    unsafe {
        let phys = o.leaf(col);
        if dim < 0 || phys < 0 {
            return false;
        }
        if o.gd().is_some() {
            return !sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, o.g(), phys);
        }
        let ng = o.ngranules();
        for g in 0..ng {
            if sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, phys) {
                return false;
            }
        }
        true
    }
}
fn vq_preds_ok(o: &GranuleOffer<'_>, pbind: &CSiftPreaggPredBind, eb: &CSiftPreaggElemBind) -> bool {
    unsafe {
        if eb.vq.is_null() {
            return true;
        }
        let vqr = &*eb.vq;
        for k in 0..vqr.nexcl.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            if !vq_pred_col_ok(o, pbind, eb.excl_dim[k], vqr.excl[k].col) {
                return false;
            }
        }
        for k in 0..vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize {
            if !vq_pred_col_ok(o, pbind, eb.dpred_dim[k], vqr.dpred[k].leaf) {
                return false;
            }
        }
        true
    }
}
/// How the stored cells of a granule answer: which filters each cell still has to pass, and what they all share.
#[derive(Copy, Clone, Debug, Default)]
pub struct CellMode {
    pub vq_cells: bool,
    pub month_cells: bool,
    pub const_month: Option<i64>,
    pub nmatch: u32,
    /// No row of the granule passes.
    pub pruned: bool,
}
/// `None` when the stored cells of the granule cannot answer.
///
/// # Safety
/// `cx` is valid and outlives `rows` and the zones that `pbind` and `eb` keep; the offer describes an open part.
pub(crate) fn cell_mode(
    or: &GranuleOffer<'_>,
    cx: Option<&HostMemCtx>,
    cube: &CSiftPreaggCubeDesc,
    rdim: Option<StarDimView<'_>>,
    range_leaf: c_int,
    month_leaf: c_int,
    distinct: Option<&[c_int]>,
    pbind: &mut CSiftPreaggPredBind,
    eb: &mut CSiftPreaggElemBind,
    rows: &mut MatchRows,
) -> Result<Option<CellMode>, SiftError> {
    unsafe {
        let mut mode = CellMode { nmatch: 1, ..CellMode::default() };
        if let Some(vq) = eb.vq.as_ref()
            && !vq.always_true
            && !eb.vq_implied
        {
            if or.gd().is_none() {
                let ng = or.ngranules();
                if eb.vq_month_dim < 0 || (0..ng).any(|g| sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, g, vq.leaf)) {
                    return Ok(None);
                }
                mode.vq_cells = true;
            } else {
                let exc = sift_f2_exc_has(pbind.exc.cast(), pbind.nexc, or.g(), vq.leaf);
                if !eb.vq_zones_done {
                    eb.vq_zones = sift_agg_preagg_read_zones(or, vq.leaf)?.map_or(core::ptr::null(), <[_]>::as_ptr);
                    eb.vq_zones_done = true;
                }
                let zone = sift_pg_base::guard::some_slice(eb.vq_zones, (*or.record().part).hdr().ngranules as usize)
                    .and_then(|zones| zones.get(or.g() as usize));
                match sift_agg_preagg_vqual_zone(vq, zone, exc) {
                    ZoneVerdict::ZNone => return Ok(Some(CellMode { pruned: true, ..mode })),
                    ZoneVerdict::ZMaybe if eb.vq_month_dim < 0 => return Ok(None),
                    ZoneVerdict::ZMaybe => mode.vq_cells = true,
                    ZoneVerdict::ZAll => {}
                }
            }
        }
        if !vq_preds_ok(or, pbind, eb) {
            return Ok(None);
        }
        if !sift_agg_preagg_elem_cal_ok(or, month_leaf, pbind, eb, &mut mode.const_month)? {
            return Ok(None);
        }
        if let Some(dim) = rdim {
            let date = eb.range_month_dim;
            match match_periods(or, cx, dim, range_leaf, cube, date, pbind, distinct, rows)? {
                None => return Ok(None),
                Some(PeriodMatch::Rows(n)) => (mode.nmatch, mode.pruned) = (n, n == 0),
                Some(PeriodMatch::PerCell) => (mode.nmatch, mode.month_cells) = (0, true),
            }
        }
        Ok(Some(mode))
    }
}
pub fn sift_agg_preagg_dim_keys_ok(dim: &CSiftStarDim, fslots: &[c_int], slot: c_int) -> bool {
    use sift_pg_agg_plan::plan::abi::star::SSC_INT;
    let n = dim.shape.nkeys as usize;
    n > 0
        && n <= fslots.len()
        && dim.shape.kcls[..n].iter().all(|&k| k == SSC_INT)
        && fslots[1..n].iter().all(|&s| s == slot)
}
pub fn sift_agg_preagg_dim_filter_ok(
    dim: &CSiftStarDim,
    raw_leaf: c_int,
    preds: &[SiftColPred],
    allow_eq: bool,
    fdims: &mut [CSiftPreaggFilterDim],
    nfdims: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        for pr in preds {
            if pr.col == raw_leaf
                && (pr.op == SIFT_COL_CMP_IN || (allow_eq && pr.op == SIFT_COL_CMP_EQ))
                && sift_f2_unnest_in_dim_keys(Some(pr), ptr::from_ref(dim).cast())
            {
                return Ok(true);
            }
        }
        let Some(out) = fdims.get_mut(*nfdims as usize) else { return Ok(false) };
        let push = star_push(dim, 0)?;
        if dim.shape.null_safe != 0
            || push.kind != SSP_EXACT
            || i64::from(push.nkeys) <= sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES)
        {
            return Ok(false);
        }
        *out = CSiftPreaggFilterDim { dim: ptr::from_ref(dim).cast(), raw_leaf };
        *nfdims += 1;
        Ok(true)
    }
}
pub fn sift_agg_preagg_elem_bind_fdims(
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    fdims: &[CSiftPreaggFilterDim],
    eb: &mut CSiftPreaggElemBind,
) -> bool {
    eb.fdims = fdims.as_ptr();
    eb.nfdims = fdims.len() as c_int;
    for (i, f) in fdims.iter().enumerate() {
        let phys = o.leaf(f.raw_leaf);
        let fd = if phys >= 0 { sift_agg_preagg_find_dim(cd, phys) } else { -1 };
        if fd < 0 {
            return false;
        }
        eb.fdim_cube[i] = fd;
    }
    true
}
type ElemBindRef<'a> = ValidRef<'a, CSiftPreaggElemBind>;
#[cold]
fn elem_cell_vq_passes(
    cd: &CSiftPreaggCubeDesc,
    dicts: &[CSiftKeyDict],
    gr: &CSiftPreaggGroupHdr,
    ebr: ElemBindRef<'_>,
    use_vq_cells: bool,
) -> Result<bool, SiftError> {
    let ebr = ebr.0;
    Ok(unsafe {
        let vqr = &*ebr.vq;
        let nexcl = vqr.nexcl;
        if nexcl > 0 {
            for k in 0..(nexcl as usize).min(SIFT_PREAGG_VQUAL_MAX_SPANS) {
                let d = ebr.excl_dim[k];
                if d >= 0 {
                    let ps = if ebr.excl_psets.is_null() { ptr::null_mut() } else { ebr.excl_psets.add(k) };
                    if !dim_passes_inner(
                        cd,
                        dicts,
                        gr,
                        d,
                        PredView::new(&vqr.excl[k]),
                        ps.as_mut().map(|s| PredSetView::new(s)),
                    )? {
                        return Ok(false);
                    }
                }
            }
        }
        let ndpred = vqr.ndpred.clamp(0, SIFT_PREAGG_VQUAL_MAX_SPANS as c_int) as usize;
        if ndpred > 0 {
            for k in 0..ndpred {
                let d = ebr.dpred_dim[k];
                if d < 0 {
                    continue;
                }
                let du = d as usize;
                let mask = &mut *ebr.dpred_masks.add(k);
                let dict_ptr = &raw const (dicts[du]).d;
                if mask.dict != dict_ptr {
                    let owner = &*sift_r3_host_mcxt_chunk_ctx(ebr.dpred_masks.cast());
                    *mask = sift_agg_preagg_dpred_eval_mask(&vqr.dpred[k], &*dict_ptr, owner)?;
                }
                if ((gr.dim_null_mask >> du) & 1) != 0 {
                    if !mask.null_pass {
                        return Ok(false);
                    }
                } else {
                    let dn = (*dict_ptr).n;
                    let key = gr.keys[du];
                    if (key as u64) >= u64::from(dn.min(mask.n)) || mask.bits.is_null() {
                        return Ok(false);
                    }
                    let code = key as u32;
                    let word = *mask.bits.add((code >> 6) as usize);
                    if ((word >> (code & 63)) & 1) == 0 {
                        return Ok(false);
                    }
                }
            }
        }
        if use_vq_cells {
            if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                return Ok(false);
            }
            if vqual_cell_verdict(vqr, cd, gr, ebr.vq_month_dim) != ZoneVerdict::ZAll {
                return Ok(false);
            }
        }
        true
    })
}
pub(crate) struct CellFilter<'a> {
    preds: &'a [SiftColPred],
    dicts: &'a [CSiftKeyDict],
    pbind: &'a CSiftPreaggPredBind,
    eb: &'a CSiftPreaggElemBind,
    psets: &'a mut [CSiftPredSet],
    key_dim: c_int,
    is_per_fact: bool,
    use_vq_cells: bool,
}
impl<'a> CellFilter<'a> {
    fn from_parts(
        preds: &'a [SiftColPred],
        dicts: &'a [CSiftKeyDict],
        pbind: &'a CSiftPreaggPredBind,
        eb: &'a CSiftPreaggElemBind,
        psets: &'a mut [CSiftPredSet],
        opts: (c_int, bool, bool),
    ) -> Self {
        Self { preds, dicts, pbind, eb, psets, key_dim: opts.0, is_per_fact: opts.1, use_vq_cells: opts.2 }
    }
    pub(crate) unsafe fn mapped(m: &'a crate::map::abi::CMapPreagg<'_>, preds: &'a [SiftColPred]) -> Self {
        let psets = unsafe { sift_pg_base::guard::opt_slice_mut(m.psets.cast(), preds.len()) };
        Self::from_parts(
            preds,
            &m.pb.dict,
            &m.pb.pbind,
            &m.pb.eb,
            psets,
            (m.pb.key_dim, m.pb.is_per_fact, m.use_vq_cells),
        )
    }
    pub(crate) unsafe fn two(ctx: &'a crate::two::core::abi::CTwoPreaggCtx, preds: &'a [SiftColPred]) -> Self {
        let psets = unsafe { sift_pg_base::guard::opt_slice_mut(ctx.psets.cast(), preds.len()) };
        Self::from_parts(
            preds,
            &ctx.pb.dict,
            &ctx.pb.pbind,
            &ctx.pb.eb,
            psets,
            (ctx.pb.key_dim, ctx.pb.is_list, ctx.use_vq_cells),
        )
    }
    pub(crate) fn passes(&mut self, o: &GranuleOffer<'_>, cell: StoredCell<'_>) -> Result<bool, SiftError> {
        self.check(o, cell, self.use_vq_cells)
    }
    fn check(&mut self, o: &GranuleOffer<'_>, cell: StoredCell<'_>, use_vq_cells: bool) -> Result<bool, SiftError> {
        Ok(unsafe {
            let (gr, cd, pbr, ebr) = (cell.header(), cell.cube(), self.pbind, self.eb);
            let (is_per_fact, key_dim, preds, dicts) = (self.is_per_fact, self.key_dim, self.preds, self.dicts);
            if is_per_fact {
                if cell.fact_count() == 0 {
                    return Ok(false);
                }
            } else if key_dim >= 0 && ((gr.dim_null_mask >> (key_dim as u32)) & 1) != 0 {
                return Ok(false);
            }
            if pbr.nf_dim >= 0 {
                let nf_idx = pbr.nf_dim as usize;
                if pbr.nf_want > 1 || (gr.keys[nf_idx] != 0) != (pbr.nf_want == 1) {
                    return Ok(false);
                }
            }
            let nfdims = ebr.nfdims;
            if nfdims > 0 {
                for i in 0..(nfdims as usize).min(SIFT_STAR_MAX_DIMS) {
                    let fd = ebr.fdim_cube[i];
                    if fd < 0 || ((gr.dim_null_mask >> (fd as u32)) & 1) != 0 {
                        return Ok(false);
                    }
                    let fdim = (*ebr.fdims.add(i)).dim;
                    if !fdim
                        .cast::<sift_pg_agg_abi::plan_star::CSiftStarDim>()
                        .as_ref()
                        .map(StarDimView::new)
                        .is_some_and(|dim| crate::map::dim::dim_has(dim, gr.keys[fd as usize]))
                    {
                        return Ok(false);
                    }
                }
            }
            if !preds.is_empty()
                && !cell_preds_pass_inner(
                    o,
                    preds,
                    cd,
                    dicts,
                    gr,
                    sift_pg_base::guard::opt_slice(ebr.pred_dim, preds.len()),
                    self.psets,
                )?
            {
                return Ok(false);
            }
            if !ebr.vq.is_null() {
                return elem_cell_vq_passes(cd, dicts, gr, ElemBindRef::new(ebr), use_vq_cells);
            }
            true
        })
    }
    pub(crate) fn verify(
        &mut self,
        o: &GranuleOffer<'_>,
        cells: PreaggCells<'_>,
        check_month_tz: bool,
    ) -> Result<bool, SiftError> {
        Ok(unsafe {
            if !self.use_vq_cells && !check_month_tz {
                return Ok(true);
            }
            let (cd, ebr) = (cells.cube(), self.eb);
            let mut last_ok_cal_key = None;
            for cell in cells.iter() {
                let gr = cell.header();
                if gr.row_count == 0 || !self.check(o, cell, false)? {
                    continue;
                }
                if self.use_vq_cells && !ebr.vq.is_null() {
                    if ebr.vq_month_dim < 0 || ((gr.dim_null_mask >> (ebr.vq_month_dim as u32)) & 1) != 0 {
                        continue;
                    }
                    let mv = vqual_cell_verdict(&*ebr.vq, cd, gr, ebr.vq_month_dim);
                    if mv == ZoneVerdict::ZMaybe {
                        return Ok(false);
                    }
                    if mv != ZoneVerdict::ZAll {
                        continue;
                    }
                }
                if check_month_tz
                    && ebr.month_key_dim >= 0
                    && ((gr.dim_null_mask >> (ebr.month_key_dim as u32)) & 1) == 0
                {
                    let cal_key = gr.keys[ebr.month_key_dim as usize];
                    if last_ok_cal_key != Some(cal_key) {
                        let mut dummy = 0i64;
                        let date_src = if ebr.cal_stride != 0 { ebr.cal_date_source } else { true };
                        if !cal_value_inner(
                            cd,
                            gr,
                            ebr.month_key_dim,
                            ebr.cal_stride,
                            ebr.cal_typid,
                            date_src,
                            true,
                            &mut dummy,
                        ) {
                            return Ok(false);
                        }
                        last_ok_cal_key = Some(cal_key);
                    }
                }
            }
            true
        })
    }
}
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct DistValues(pub(crate) *mut i64);
sift_pg_base::from_zeros!(DistValues);
impl DistValues {
    pub(crate) fn grow(&mut self, cx: &HostMemCtx, cap: &mut u32, need: u32) -> Result<(), SiftError> {
        if need > *cap {
            self.0 = if self.0.is_null() {
                sift_pg_base::pg::mem::alloc_typed_in(cx.as_ptr(), need as usize, false)?
            } else {
                unsafe { sift_pg_base::pg::gateway::repalloc_checked(self.0.cast(), need as usize * size_of::<i64>())? }
                    .cast()
            };
            *cap = need;
        }
        Ok(())
    }
}
/// The start of the period that a cell is grouped by, or `None` when it has none.
pub(crate) fn cell_period_start(cell: StoredCell<'_>, eb: &CSiftPreaggElemBind) -> Option<i64> {
    let dim = eb.month_key_dim;
    if dim < 0 || cell.is_null(dim) {
        return None;
    }
    let date_source = eb.cal_stride == 0 || eb.cal_date_source;
    let mut start = 0;
    let known =
        cal_value_inner(cell.cube(), cell.header(), dim, eb.cal_stride, eb.cal_typid, date_source, false, &mut start);
    known.then_some(start)
}
pub fn sift_agg_preagg_pred_bind_alloc(
    pbr: &mut CSiftPreaggPredBind,
    npred: c_int,
    zones: bool,
) -> Result<(), SiftError> {
    let n = npred.max(1) as usize;
    pbr.pred_nf_dim = alloc_typed::<c_int>(n, false)?;
    pbr.pred_nf_want = palloc_aligned_in_checked(ptr::null_mut(), n, 1, false)?.cast::<u8>();
    if zones {
        pbr.pred_zones = alloc_typed::<*const SiftZone>(n, true)?;
        pbr.pred_zones_done = palloc_aligned_in_checked(ptr::null_mut(), n, 1, true)?.cast::<bool>();
    }
    Ok(())
}
