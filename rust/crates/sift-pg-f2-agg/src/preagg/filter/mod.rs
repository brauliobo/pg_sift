pub(crate) use crate::leaf::ops::{
    SiftF2ePgBindCondStreamArgs, SiftF2ePgGroupDistCellsProvArgs,
    SiftF2ePgGroupUpdateCellsProvArgs, SiftF2ePgPbSetAggFilterStateArgs,
    SiftF2ePgResidualSampleFracArgs, sift_f2e_pg_bind_cond_stream, sift_f2e_pg_clause_npred,
    sift_f2e_pg_clause_pred_at, sift_f2e_pg_col_def_flags, sift_f2e_pg_fcols_alloc_init,
    sift_f2e_pg_filter_agg_info, sift_f2e_pg_group_dist_cells_prov,
    sift_f2e_pg_group_update_cells_prov, sift_f2e_pg_pb_fcols_info,
    sift_f2e_pg_pb_set_agg_filter_state, sift_f2e_pg_pred_info, sift_f2e_pg_pred_set_val,
    sift_f2e_pg_residual_part_zone_check, sift_f2e_pg_residual_sample_frac,
    sift_f2e_pg_schema_defs,
};
pub(crate) mod stream;
pub(crate) mod zone;
use crate::consts::{ASRC_COND_STREAM, SAGG_SRC_DIM};
use crate::preagg::core::sift_agg_preagg_row_dim;
use crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DATE_DAY};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTNULL, SIFT_COLD_LOSSY,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_NUMERIC,
};
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_IMAGE32, SIFT_PDIM_INT64};
use sift_abi::handles::SiftAggSpec;
use sift_abi::pg::{BYTEAOID, NUMERICOID, UUIDOID};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::abi::SAGG_SRC_ATTR;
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
    pub spec: *const c_void,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub vec: *mut CSiftVec,
    pub valid: *mut u64,
    pub argvec: *mut *mut CSiftVec,
    pub clauses: *mut sift_abi::PgList,
    pub clause_ok: *mut bool,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CFcolInfo {
    pub src: u32,
    pub derive: c_int,
    pub jleaf: c_int,
    pub jmember: c_int,
    pub jtype: bool,
    pub attno: i16,
    pub dim: c_int,
    pub slot: c_int,
    pub typid: u32,
    pub agg_class: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CFilterPredInfo {
    pub op: u32,
    pub kind: u32,
    pub group: c_int,
    pub vec: c_int,
    pub i: i64,
    pub f: f64,
    pub empty_array: bool,
    pub set_empty: bool,
    pub set_has_nan: bool,
    pub set_n: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CFilterAggBindInfo {
    pub agg_kind: u32,
    pub fclause: c_int,
    pub arg_jleaf: c_int,
    pub arg_derive: c_int,
    pub agg_leaf: c_int,
    pub pb_src: u32,
    pub has_cond_streams: bool,
    pub fc: *mut SiftPreaggFcols,
    pub first: *const c_int,
    pub fcol_dim: *mut c_int,
}
#[inline]
unsafe fn sift_agg_preagg_star_ok(spec: *const SiftAggSpec) -> bool {
    unsafe { sift_pg_agg_exec::cube_approx::agg_preagg_star_ok_inner(spec.cast()) }
}
#[inline]
pub(crate) fn sift_cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as i32 as u32) & 63)
}
#[inline]
fn offer_leaf(o: &CSiftF2GranOffer, leaf: c_int) -> c_int {
    if o.phys.is_null() {
        leaf
    } else {
        i32::from(unsafe { *o.phys.add(leaf as usize) })
    }
}
use crate::preagg::cells::dict_code;
#[inline]
fn fcol_dim(spec: *const sift_abi::handles::SiftAggSpec, fc: &CFcolInfo, ndims: c_int) -> bool {
    let scalar_ok = fc.agg_class == SAGG_C_I32
        || (fc.agg_class == SAGG_C_I64 && fc.typid != NUMERICOID)
        || fc.agg_class == SAGG_C_F64
        || fc.agg_class == SAGG_C_BOOL
        || fc.agg_class == SAGG_C_TEXT;
    if fc.derive != 0 {
        return false;
    }
    if fc.src == SAGG_SRC_DIM {
        return unsafe { sift_agg_preagg_star_ok(spec.cast()) }
            && fc.dim >= 0
            && fc.dim < ndims
            && scalar_ok;
    }
    if fc.src != SAGG_SRC_ATTR {
        return false;
    }
    if fc.jleaf > 0 {
        return fc.jmember == 0
            && !fc.jtype
            && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID);
    }
    fc.attno > 0 && (scalar_ok || fc.typid == UUIDOID || fc.typid == BYTEAOID)
}
pub unsafe fn sift_agg_preagg_fcols_cubeable(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    let mut nfcols: c_int = 0;
    let mut nfilters: c_int = 0;
    let mut ndims: c_int = 0;
    unsafe {
        crate::abi_readers::fcol_spec_counts(spec.cast(), &mut nfcols, &mut nfilters, &mut ndims)
    };
    for c in 0..nfcols {
        let mut fc = CFcolInfo::default();
        unsafe { crate::abi_readers::fcol_at(spec.cast(), c, &mut fc) };
        if !fcol_dim(spec.cast(), &fc, ndims) {
            return false;
        }
    }
    true
}
pub(crate) unsafe fn sift_agg_preagg_fcols_begin(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> *mut SiftPreaggFcols {
    unsafe {
        let mut nfcols: c_int = 0;
        let mut nfilters: c_int = 0;
        let mut ndims: c_int = 0;
        crate::abi_readers::fcol_spec_counts(spec.cast(), &mut nfcols, &mut nfilters, &mut ndims);
        if nfilters == 0 {
            return ptr::null_mut();
        }
        let f =
            crate::common::host_alloc_in(ptr::null_mut(), size_of::<SiftPreaggFcols>(), 8, true)
                .cast::<SiftPreaggFcols>();
        if f.is_null() {
            return ptr::null_mut();
        }
        (*f).spec = spec.cast();
        (*f).nfcols = nfcols;
        (*f).nfilters = nfilters;
        if !sift_f2e_pg_fcols_alloc_init(spec, f, SiftErrBuf::uninit_header().as_mut_ptr()) {
            return ptr::null_mut();
        }
        f
    }
}
unsafe fn bind_one_fcol(
    fc: &CFcolInfo,
    first: *const c_int,
    o: &CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
) -> Option<c_int> {
    unsafe {
        if fc.src == SAGG_SRC_DIM {
            return Some(-2);
        }
        let fleaf = if fc.jleaf > 0 {
            fc.jleaf - 1
        } else {
            *first.offset(fc.attno as isize)
        };
        let mut defs = ptr::null();
        let mut ndefs: c_int = 0;
        sift_f2e_pg_schema_defs(o.schema.cast(), &mut defs, &mut ndefs);
        if fleaf < 0 || fleaf >= ndefs {
            return None;
        }
        let d = &*defs.add(fleaf as usize);
        let kind = sift_preagg_dimension_kind(ptr::from_ref(d)) as u8;
        let is_row_dim = sift_agg_preagg_row_dim(d);
        if (cd.flags & SIFT_PCUBE_ELEMENTS) != 0
            || !is_row_dim
            || kind == 0
            || (kind == SIFT_PDIM_INT64 && d.col_type == SIFT_COLT_NUMERIC)
        {
            return None;
        }
        let leaf = offer_leaf(o, fleaf);
        for k in 0..(cd.ndims as usize) {
            if i32::from(cd.dim_leaf[k]) == leaf
                && (cd.dim_kind[k] == kind
                    || (d.col_type == SIFT_COLT_DATE && cd.dim_kind[k] == SIFT_PDIM_DATE_DAY))
            {
                return Some(k as i32);
            }
        }
        None
    }
}
pub(crate) unsafe fn checked_fclause<'a>(
    f: *const SiftPreaggFcols,
    fclause: c_int,
) -> Option<(&'a SiftPreaggFcols, c_int)> {
    unsafe {
        let fr = f.as_ref()?;
        if fclause < 1 || fclause > fr.nfilters {
            return None;
        }
        let fidx = fclause - 1;
        if !*fr.clause_ok.add(fidx as usize) {
            return None;
        }
        Some((fr, fidx))
    }
}
pub unsafe fn sift_agg_preagg_fcols_bind_clause(
    f: *const SiftPreaggFcols,
    first: *const c_int,
    o: *const CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
    fclause: c_int,
    fcol_dim_of: *mut c_int,
) -> bool {
    unsafe {
        let Some((fr, fidx)) = checked_fclause(f, fclause) else {
            return false;
        };
        let npred = sift_f2e_pg_clause_npred(fr.clauses, fidx);
        let mut bound = [0i32; SIFT_CLAUSE_MAX_PREDS];
        let mut vecs = [0i32; SIFT_CLAUSE_MAX_PREDS];
        let (oref, cdref) = (&*o, cd);
        for p in 0..npred {
            let mut pred_ptr = ptr::null();
            let mut _grp: c_int = 0;
            let mut c: c_int = -1;
            sift_f2e_pg_clause_pred_at(fr.clauses, fidx, p, &mut pred_ptr, &mut _grp, &mut c);
            if c < 0 || c >= fr.nfcols {
                return false;
            }
            vecs[p as usize] = c;
            let cur = *fcol_dim_of.add(c as usize);
            if cur != -1 {
                bound[p as usize] = cur;
                continue;
            }
            let mut fc = CFcolInfo::default();
            crate::abi_readers::fcol_at(fr.spec.cast(), c, &mut fc);
            let Some(dim) = bind_one_fcol(&fc, first, oref, cdref) else {
                return false;
            };
            bound[p as usize] = dim;
        }
        for p in 0..npred {
            *fcol_dim_of.add(vecs[p as usize] as usize) = bound[p as usize];
        }
        true
    }
}
pub unsafe fn sift_agg_preagg_bind_cond_agg(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    pb: *const sift_abi::HostPreaggBlock,
    j: c_int,
    out: *mut c_void,
) -> bool {
    unsafe {
        let mut info = CFilterAggBindInfo::default();
        sift_f2e_pg_filter_agg_info(pa, pb, j, &mut info);
        if info.fclause <= 0 || !info.has_cond_streams {
            return false;
        }
        let is_count_star = info.agg_kind == SAGG_COUNT_STAR;
        if !is_count_star
            && info.agg_kind != SAGG_COUNT
            && info.agg_kind != SAGG_SUM
            && info.agg_kind != SAGG_AVG
            && info.agg_kind != SAGG_MIN
            && info.agg_kind != SAGG_MAX
        {
            return false;
        }
        let oref = &*o;
        let leaf = if info.agg_leaf < 0 {
            info.agg_leaf
        } else {
            offer_leaf(oref, info.agg_leaf)
        };
        if !is_count_star && (leaf < 0 || info.arg_jleaf > 0 || info.arg_derive != 0) {
            return false;
        }
        sift_f2e_pg_bind_cond_stream(SiftF2ePgBindCondStreamArgs {
            pa,
            o,
            pb,
            fclause: info.fclause,
            leaf,
            is_count_star,
            out_agg_bind: out,
            err: SiftErrBuf::uninit_header().as_mut_ptr(),
        })
    }
}
pub unsafe fn sift_agg_preagg_bind_agg_filter(
    pa: *const c_void,
    o: *const CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
    pb: *mut sift_abi::HostPreaggBlock,
    j: c_int,
    bound: bool,
    allow_residual: bool,
) -> bool {
    unsafe {
        let mut info = CFilterAggBindInfo::default();
        sift_f2e_pg_filter_agg_info(pa, pb, j, &mut info);
        if bound && info.pb_src == ASRC_COND_STREAM {
            sift_f2e_pg_pb_set_agg_filter_state(SiftF2ePgPbSetAggFilterStateArgs {
                pb,
                j,
                set_has_cond: true,
                set_res_bind: false,
                bit: 0,
                is_eval: false,
                is_res: false,
                mode: SIFT_CELL_AGG_DIRECT,
            });
            return true;
        }
        if info.fclause == 0 {
            sift_f2e_pg_pb_set_agg_filter_state(SiftF2ePgPbSetAggFilterStateArgs {
                pb,
                j,
                set_has_cond: false,
                set_res_bind: false,
                bit: 0,
                is_eval: false,
                is_res: false,
                mode: SIFT_CELL_AGG_DIRECT,
            });
            return bound;
        }
        let bit = 1u64 << ((info.fclause - 1) as u32);
        let bound_fcols = bound
            && !info.fc.is_null()
            && sift_agg_preagg_fcols_bind_clause(
                info.fc,
                info.first,
                o,
                cd,
                info.fclause,
                info.fcol_dim,
            );
        if bound_fcols {
            sift_f2e_pg_pb_set_agg_filter_state(SiftF2ePgPbSetAggFilterStateArgs {
                pb,
                j,
                set_has_cond: false,
                set_res_bind: false,
                bit,
                is_eval: true,
                is_res: false,
                mode: CELL_FILTER,
            });
            return true;
        }
        let schema = (*o).schema.cast();
        let zone_ok = allow_residual
            && !info.fc.is_null()
            && sift_agg_preagg_clause_zone_provable(info.fc, info.first, schema, info.fclause);
        if zone_ok {
            sift_f2e_pg_pb_set_agg_filter_state(SiftF2ePgPbSetAggFilterStateArgs {
                pb,
                j,
                set_has_cond: false,
                set_res_bind: true,
                bit,
                is_eval: false,
                is_res: true,
                mode: CELL_SKIP,
            });
            return true;
        }
        false
    }
}
