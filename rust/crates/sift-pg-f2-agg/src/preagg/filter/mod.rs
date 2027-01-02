pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_bind_cond_stream, sift_f2e_pg_col_def_flags, sift_f2e_pg_fcols_alloc_init,
    sift_f2e_pg_group_dist_cells_prov, sift_f2e_pg_group_update_cells_prov, sift_f2e_pg_residual_part_zone_check,
    sift_f2e_pg_residual_sample_frac,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) mod stream;
pub(crate) mod zone;
use crate::consts::{ASRC_COND_STREAM, SAGG_SRC_DIM};
use crate::preagg::core::sift_agg_preagg_row_dim;
use crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DATE_DAY};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX,
    SAGG_MIN, SAGG_SUM,
};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL, SIFT_COLD_LOSSY, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLT_DATE, SIFT_COLT_NUMERIC,
};
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_IMAGE32, SIFT_PDIM_INT64};
use sift_abi::pg::{BYTEAOID, NUMERICOID, UUIDOID};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::filter_eval::{CSiftClause, CSiftPred};
use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_base::abi::agg_types::CSiftAggCol;
use sift_pg_f2_scope::preagg::path::sift_preagg_dimension_kind;
pub use stream::*;
pub use zone::*;
const CELL_FILTER: u8 = 0;
const SIFT_CELL_AGG_DIRECT: u8 = 1;
const CELL_SKIP: u8 = 2;
use crate::consts::SPO_EQ;
use sift_pg_base::abi::consts::{
    SIFT_CLAUSE_MAX_PREDS, SPK_F64, SPK_INT, SPO_GT, SPO_IN, SPO_IS_NULL, SPO_NE, SPO_NOT_NULL,
};
use sift_pg_f2_storage::consts::{SPO_GE, SPO_LE, SPO_LT};
/// Opaque C struct `SiftPreaggFcols` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftPreaggFcols {
    spec: *const CSiftAggSpec,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub(crate) vec: *mut CSiftVec,
    pub(crate) valid: *mut u64,
    pub(crate) argvec: *mut *mut CSiftVec,
    pub(crate) clauses: *mut CSiftClause,
    pub(crate) clause_ok: *mut bool,
}
use crate::preagg::core::abi::{CPaAggBind, CPartBind, CSiftAggPreagg};
#[inline]
pub(crate) fn sift_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as i32 as u32) & 63)
}
use crate::preagg::cells::dict_code;
#[inline]
fn fcol_dim(star_ok: bool, fc: &CSiftAggCol, ndims: c_int) -> bool {
    let class = agg_class_of_oid(fc.typid);
    let scalar_ok = class == SAGG_C_I32
        || (class == SAGG_C_I64 && fc.typid != NUMERICOID)
        || class == SAGG_C_F64
        || class == SAGG_C_BOOL
        || class == SAGG_C_TEXT;
    if fc.derive != 0 {
        return false;
    }
    if fc.src == SAGG_SRC_DIM {
        return star_ok && fc.dim >= 0 && fc.dim < ndims && scalar_ok;
    }
    if fc.src != SAGG_SRC_ATTR {
        return false;
    }
    if fc.jleaf > 0 {
        return fc.jmember == 0 && !fc.jtype && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID);
    }
    (fc.attno as i16) > 0 && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID)
}
pub fn sift_agg_preagg_fcols_cubeable(plan: &CSiftAggSpec) -> bool {
    let ndims = unsafe { plan.ext.as_ref() }.map_or(0, |e| e.ndims);
    plan.fcol[..plan.nfcols.max(0) as usize].iter().all(|fc| {
        let star = fc.src == SAGG_SRC_DIM && sift_pg_agg_exec::cube_approx::agg_preagg_star_ok_inner(Some(plan));
        fcol_dim(star, fc, ndims)
    })
}
pub(crate) fn sift_agg_preagg_fcols_begin(
    plan: crate::preagg::core::views::AggSpecView<'_>,
) -> Result<Option<ptr::NonNull<SiftPreaggFcols>>, SiftError> {
    unsafe {
        let (nfcols, nfilters) = (plan.nfcols, plan.nfilters);
        if nfilters == 0 {
            return Ok(None);
        }
        let f = alloc_typed::<SiftPreaggFcols>(1, true)?;

        let fr = &mut *f;
        fr.spec = plan.raw();
        fr.nfcols = nfcols;
        fr.nfilters = nfilters;
        sift_f2e_pg_fcols_alloc_init(&*ptr::from_ref(plan.raw()).cast::<sift_abi::handles::SiftAggSpec>(), fr)?;
        Ok(ptr::NonNull::new(f))
    }
}
fn bind_one_fcol(
    fc: &CSiftAggCol,
    first: impl Fn(c_int) -> Option<c_int>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
) -> Option<c_int> {
    {
        if fc.src == SAGG_SRC_DIM {
            return Some(-2);
        }
        let fleaf = if fc.jleaf > 0 { fc.jleaf - 1 } else { first(i32::from(fc.attno as i16))? };
        let d = o.columns().get(usize::try_from(fleaf).ok()?)?;
        let kind = sift_preagg_dimension_kind(ptr::from_ref(d)) as u8;
        let is_row_dim = sift_agg_preagg_row_dim(d);
        if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
            || !is_row_dim
            || kind == 0
            || (kind == SIFT_PDIM_INT64 && d.col_type == SIFT_COLT_NUMERIC)
        {
            return None;
        }
        let leaf = o.leaf(fleaf);
        for k in 0..(cd.ndims as usize) {
            if i32::from(cd.dim_leaf[k]) == leaf
                && (cd.dim_kind[k] == kind || (d.col_type == SIFT_COLT_DATE && cd.dim_kind[k] == SIFT_PDIM_DATE_DAY))
            {
                return Some(k as i32);
            }
        }
        None
    }
}
impl SiftPreaggFcols {
    fn clause(&self, idx: c_int) -> Option<&[CSiftPred]> {
        let i = usize::try_from(idx).ok()?;
        let nf = self.nfilters.max(0) as usize;
        unsafe { (i < nf && opt_slice(self.clause_ok, nf)[i]).then(|| opt_slice(self.clauses, nf)[i].predicates()) }
    }
}
fn bind_clause(
    fr: &SiftPreaggFcols,
    first: impl Fn(c_int) -> Option<c_int>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    preds: &[CSiftPred],
    fcol_dim_of: &mut [c_int],
) -> bool {
    unsafe {
        let mut bound = [0i32; SIFT_CLAUSE_MAX_PREDS];
        for (p, pred) in preds.iter().enumerate() {
            let c = pred.vec;
            if c < 0 || c >= fr.nfcols {
                return false;
            }
            let cur = fcol_dim_of[c as usize];
            let fc = &(*fr.spec).fcol[c as usize];
            bound[p] = if cur != -1 {
                cur
            } else if let Some(dim) = bind_one_fcol(fc, &first, o, cd) {
                dim
            } else {
                return false;
            };
        }
        for (pred, dim) in preds.iter().zip(bound) {
            fcol_dim_of[pred.vec as usize] = dim;
        }
        true
    }
}
pub(crate) fn sift_agg_preagg_bind_cond_agg(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    pb: &CPartBind,
    j: usize,
) -> Result<bool, SiftError> {
    unsafe {
        let a = &(&*pa.spec).calls[j];
        if a.fclause <= 0
            || pb.cond_streams.is_null()
            || pb.ncond_streams <= 0
            || !matches!(a.kind, SAGG_COUNT_STAR | SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX)
        {
            return Ok(false);
        }
        let raw = opt_slice(pa.agg_leaf, j + 1)[j];
        let leaf = if raw < 0 { raw } else { o.leaf(raw) };
        let star = a.kind == SAGG_COUNT_STAR;
        if !star && (leaf < 0 || a.arg.jleaf > 0 || a.arg.derive != 0) {
            return Ok(false);
        }
        sift_f2e_pg_bind_cond_stream(
            pa,
            o,
            &*ptr::from_ref(pb).cast::<sift_abi::HostPreaggBlock>(),
            a.fclause,
            leaf,
            star,
            &mut opt_slice_mut(pb.agg, j + 1)[j],
        )
    }
}
pub(crate) fn sift_agg_preagg_bind_agg_filter(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CPartBind,
    j: usize,
    bound: bool,
    allow_residual: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mode = &mut opt_slice_mut(pb.agg_cell_mode, j + 1)[j];
        let fclause = (&*pa.spec).calls[j].fclause;
        let agg = &mut opt_slice_mut(pb.agg, j + 1)[j];
        if bound && agg.src == ASRC_COND_STREAM {
            pb.has_cond_stream = true;
            *mode = SIFT_CELL_AGG_DIRECT;
            return Ok(true);
        }
        if fclause == 0 {
            *mode = SIFT_CELL_AGG_DIRECT;
            return Ok(bound);
        }
        let Some(fr) = pa.fc.cast::<SiftPreaggFcols>().as_ref() else { return Ok(false) };
        let idx = fclause - 1;
        let Some(preds) = fr.clause(idx) else { return Ok(false) };
        let bit = 1u64 << idx;
        let first =
            |att: i32| (!pa.first.is_null() && att >= 0).then(|| opt_slice(pa.first, att as usize + 1)[att as usize]);
        if bound && bind_clause(fr, first, o, cd, preds, opt_slice_mut(pb.fcol_dim, fr.nfcols as usize)) {
            pb.eval_fclause_mask |= bit;
            *mode = CELL_FILTER;
            return Ok(true);
        }
        if allow_residual && zone::clause_provable(&*fr.spec, first, o.columns(), preds)? {
            *agg = CPaAggBind { src: crate::consts::ASRC_RESIDUAL, idx, leaf: -1, ..Default::default() };
            pb.residual_fclause_mask |= bit;
            *mode = CELL_SKIP;
            return Ok(true);
        }
        Ok(false)
    }
}
