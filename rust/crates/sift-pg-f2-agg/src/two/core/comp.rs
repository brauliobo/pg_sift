use super::abi::{
    CMemoryContextCallback, CSiftTwoExtPlan, CTwoPartBind, CTwoPreaggCtx, TWO_COLK_SCALAR, TWO_COLT_DATE,
    TWO_DICT_KIND_STR, TWO_KEY_ATTR, TWO_MAX_AGGS, TWO_MAX_KEYS, TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_SAGG_C_TEXT,
    TWO_STAR_MAX_KEYS, TWO_SVEC_STRVIEW, agg_class,
};
use super::pg::{
    sift_agg_star_dim_try, sift_f2_def_top_key, sift_f2pg_two_col_def_is_wide, sift_f2pg_two_list_expr_type,
    sift_f2pg_two_part_dict_load, sift_f2pg_two_rel_id,
};
use crate::preagg::dist::{
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_zone_const_col_ok, sift_agg_preagg_zone_const_part_ok,
};
use crate::preagg::elem::sift_agg_preagg_find_meas;
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64,
};
use sift_f2_agg::map_preagg::kmap::enum_hash_collision_free;
use sift_f2_agg::preagg::plan_live::{find_dict_str_code, match_companion_dims};
use sift_f2_agg::two_preagg::comp_exec::{TwoGranSet, lookup_common_distinct};
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
pub(super) use sift_pg_agg_plan::plan::consts::SSP_EXACT;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::GranuleOffer;
#[repr(C)]
pub struct TwoGranSetBox {
    cb: CMemoryContextCallback,
    inner: TwoGranSet,
}
unsafe extern "C" fn gran_set_gone(arg: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(arg.cast::<TwoGranSetBox>()) };
}
pub unsafe extern "C" fn two_preagg_gran_set_new(cx: *mut HostMemCtx) -> *mut c_void {
    let mut out = ptr::null_mut();
    sift_pg_base::ffi_catch_keep!((), {
        let bx = Box::new(TwoGranSetBox {
            cb: CMemoryContextCallback { func: Some(gran_set_gone), arg: ptr::null_mut(), next: ptr::null_mut() },
            inner: TwoGranSet::new(),
        });
        let leaked = Box::into_raw(bx);
        unsafe {
            (*leaked).cb.arg = leaked.cast();
            sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(
                cx.as_ref().map_or_else(|| sift_pg_base::pg::mcxt_current(), sift_abi::HostMemCtx::as_ptr),
                (&raw mut (*leaked).cb).cast(),
            )
        };
        out = leaked.cast();
    });
    out
}
crate::scan::pg_safe_fns! {
    pub(crate) gran_set_contains(s: Option<&TwoGranSetBox>, o: &GranuleOffer<'_>) -> bool => {
    {
        let (Some(gs), Some(offer)) = (s, Some(o)) else {
            return false;
        };
        let Some(desc) = offer.desc() else {
            return false;
        };
        let relid = sift_f2pg_two_rel_id(offer.record().rel.as_ref());
        gs.inner.contains(relid, desc.part_gen, offer.gd().is_none(), offer.g())
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_gran_set_add(s: Option<&mut TwoGranSetBox>, o: &GranuleOffer<'_>) => {
    {
        let (Some(gs), Some(offer)) = (s, Some(o)) else {
            return;
        };
        let Some(desc) = offer.desc() else {
            return;
        };
        let relid = sift_f2pg_two_rel_id(offer.record().rel.as_ref());
        let g = if offer.gd().is_none() { u32::MAX } else { offer.g() };
        gs.inner.add(relid, desc.part_gen, g);
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_pair_gran_ok(ctx: &CTwoPreaggCtx, o: &GranuleOffer<'_>) -> bool => {
    let s = ctx.ext().map_or(ptr::null(), |e| e.pair_check_grans as *const u8);
    s.is_null() || { gran_set_contains(s.cast::<TwoGranSetBox>().as_ref(), o) }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_pair_note_gran(ctx: &CTwoPreaggCtx, o: &GranuleOffer<'_>) => {
    {
        two_preagg_gran_set_add(ctx.served.cast::<crate::two::core::comp::TwoGranSetBox>().as_mut(), o);
        if let Some(ext) = ctx.ext.as_ref() {
            two_preagg_gran_set_add(ext.pair_ok_grans.cast::<crate::two::core::comp::TwoGranSetBox>().as_mut(), o);
        }
    }
    };
}
pub(crate) unsafe extern "C" fn two_preagg_gran_set_skip(arg: *mut c_void, o: &GranuleOffer<'_>) -> bool {
    unsafe { gran_set_contains(arg.cast::<TwoGranSetBox>().as_ref(), o) }
}
pub extern "C" fn sift_two_payload_equal(dim: Option<&CSiftStarDim>, left: u32, right: u32, pay_mask: u32) -> bool {
    dim.is_some_and(|dim| StarDimView::new(dim).same_payload(pay_mask, left, right))
}
crate::scan::pg_safe_fns! {
    lookup_common_distinct_dim(dim: &CSiftStarDim, group_pay: u32, common_pay: u32) -> bool => {
    let rows = { dim.rows() };
    lookup_common_distinct(dim.unique_keys, group_pay, common_pay, rows.heads(), rows.links(), |a, b, mask| {
        rows.same_payload(a as usize, b as usize, mask)
    })
    };
}
pub extern "C" fn two_preagg_lookup_distinct_ok(
    star: Option<&sift_abi::handles::SiftAggStarRun>,
    ext: Option<&CSiftTwoExtPlan>,
) -> bool {
    let Some(e) = ext else {
        return false;
    };
    let star = star.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        if e.mapping_entity_dim >= 0 {
            let dim = sift_agg_star_dim_try(star.cast(), e.mapping_entity_dim);
            if dim.is_null() {
                return false;
            }
            if !(*dim).unique_keys {
                return false;
            }
        }
        let mut m = e.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            let dim = sift_agg_star_dim_try(star.cast(), d as c_int);
            if dim.is_null() {
                return false;
            }
            let dr = &*dim;
            if dr.shape.nkeys == 0 && dr.nrows != 1 {
                return false;
            }
            if e.base.rewrite_dist_id != 0
                && dr.shape.nkeys > 0
                && !lookup_common_distinct_dim(dr, e.lookup_group_pay[d], e.lookup_common_pay[d])
            {
                return false;
            }
        }
        true
    }
}
#[inline]
pub(crate) fn has_nn_enum(pb: &CTwoPartBind, cd: &CSiftPreaggCubeDesc) -> bool {
    pb.nn_meas >= 0 && c_int::from(cd.bin_meas) == pb.nn_meas + 1 && (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
}
fn bind_attr_key(
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    typid: u32,
    require_const: bool,
    dim_out: &mut c_int,
    zleaf_out: &mut c_int,
    score_io: Option<&mut c_int>,
) -> Result<bool, sift_host::SiftError> {
    let phys = o.leaf(raw_leaf);
    let is_str = agg_class(typid) == TWO_SAGG_C_TEXT;
    let kind = if is_str { SIFT_PDIM_DICT32 } else { SIFT_PDIM_INT64 };
    let mut d = sift_agg_preagg_find_dim_kind(cd, phys, u32::from(kind));
    if d < 0 && !is_str && typid == TWO_PG_DATEOID && raw_leaf >= 0 {
        if o.columns().get(raw_leaf as usize).is_some_and(|c| c.col_type == TWO_COLT_DATE) {
            d = sift_agg_preagg_find_dim_kind(cd, phys, u32::from(TWO_PDIM_DATE_DAY));
        }
    }
    *dim_out = -1;
    *zleaf_out = -1;
    if d >= 0 {
        *dim_out = d;
        return Ok(true);
    }
    if !is_str {
        let zok = if require_const {
            sift_agg_preagg_zone_const_part_ok(o, raw_leaf, phys)?
        } else {
            sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys)
        };
        if zok {
            if let Some(sc) = score_io {
                *sc += 50;
            }
            *zleaf_out = phys;
            return Ok(true);
        }
    }
    Ok(false)
}
crate::scan::pg_safe_fns! {
    match_companion_cube(ctx: &CTwoPreaggCtx, o: &GranuleOffer<'_>, cd: &CSiftPreaggCubeDesc, cand: &CSiftPreaggCubeDesc, filter_phys: c_int, filter_kind: u8, pb: &mut CTwoPartBind,) -> bool => {
    {
        let cn = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let rn = usize::from(cand.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let Some(fdim) = match_companion_dims(
            cd.flags,
            &cd.dim_leaf[..cn],
            &cd.dim_kind[..cn],
            cand.flags,
            &cand.dim_leaf[..rn],
            &cand.dim_kind[..rn],
            SIFT_PCUBE_KIND,
            filter_phys,
            filter_kind,
            &mut pb.comp_dim_map[..cn],
        ) else {
            pb.comp_filter_dim = -1;
            return false;
        };
        pb.comp_filter_dim = fdim;
        if pb.nn_meas >= 0 {
            let nn_ecol = (&*ctx.ext).elem_notnull_cols.trailing_zeros() as usize;
            let raw = (&*(&*ctx.inner_spec).ext).elem.col_leaf[nn_ecol];
            pb.comp_nn_meas = sift_agg_preagg_find_meas(cand, o.leaf(raw));
            if pb.comp_nn_meas < 0 {
                return false;
            }
        }
        true
    }
    };
}
pub(crate) fn two_preagg_bind_ext_part(
    ctx: &CTwoPreaggCtx,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
    score_io: &mut c_int,
) -> Result<bool, sift_host::SiftError> {
    pb.entity_key.dim = -1;
    pb.entity_key.zleaf = -1;
    pb.nn_meas = -1;
    pb.mapped_zleaf = -1;
    pb.comp_cube = -1;
    pb.comp_filter_dim = -1;
    pb.comp_nn_meas = -1;
    pb.enum_used = false;
    pb.attr_dim = [-1; TWO_MAX_KEYS];
    pb.attr_zleaf = [-1; TWO_MAX_KEYS];
    pb.spine_attr_dim = [-1; TWO_STAR_MAX_KEYS];
    pb.spine_attr_zleaf = [-1; TWO_STAR_MAX_KEYS];
    pb.filter_code = [-1; TWO_MAX_AGGS];
    pb.aggs.iter_mut().for_each(|agg| agg.enum_hash = 0);
    if ctx.ext.is_null() {
        return Ok(true);
    }
    unsafe {
        let (ext, offer, cdr) = (&*ctx.ext, o, cd);
        let inner_elem = &(&*(&*ctx.inner_spec).ext).elem;
        let outer = &*ctx.outer_spec;
        let ux = &*(&*ctx.u).x;
        if ext.mapped_raw_leaf >= 0 && pb.derived.is_null() {
            let raw = ext.mapped_raw_leaf;
            let phys = offer.leaf(raw);
            let Some(col) = offer.columns().get(raw as usize) else {
                return Ok(false);
            };
            let col_p = core::ptr::from_ref(col);
            let mut kname = ptr::null();
            let mut klen: c_int = 0;
            if phys < 0
                || col.parent >= 0
                || col.lane != 0
                || col.kind != TWO_COLK_SCALAR
                || sift_f2pg_two_col_def_is_wide(&*col_p)
                || !sift_f2_def_top_key(col_p.cast(), &mut kname, &mut klen)
            {
                return Ok(false);
            }
            pb.mapped_zleaf = phys;
        }
        if ext.elem_notnull_cols != 0 {
            let nn_ecol = ext.elem_notnull_cols.trailing_zeros() as usize;
            let nn_phys = offer.leaf(inner_elem.col_leaf[nn_ecol]);
            pb.nn_meas = sift_agg_preagg_find_meas(cd, nn_phys);
            if pb.nn_meas < 0 {
                return Ok(false);
            }
        }
        for (i, k) in outer.keys.iter().enumerate() {
            if ext.keys[i].kind == TWO_KEY_ATTR
                && !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.attr_raw_leaf[i],
                    k.typid,
                    true,
                    &mut pb.attr_dim[i],
                    &mut pb.attr_zleaf[i],
                    Some(score_io),
                )?
            {
                return Ok(false);
            }
        }
        for s in 0..(ext.n_spine_keys.max(0) as usize) {
            if ext.spine_keys[s].kind == TWO_KEY_ATTR {
                let typid =
                    sift_f2pg_two_list_expr_type(ext.spine_cell_keys.cast::<sift_abi::PgList>().as_ref(), s as c_int);
                if !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.spine_attr_raw_leaf[s],
                    typid,
                    true,
                    &mut pb.spine_attr_dim[s],
                    &mut pb.spine_attr_zleaf[s],
                    Some(score_io),
                )? {
                    return Ok(false);
                }
            }
        }
        let mut m = ext.lookup_dims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            pb.lookup[d].dim = -1;
            pb.lookup[d].zleaf = -1;
            if ctx.sp.lookup_leaf[d] >= 0
                && !bind_attr_key(
                    o,
                    cd,
                    ctx.sp.lookup_leaf[d],
                    ux.dim[d].ftype[0],
                    true,
                    &mut pb.lookup[d].dim,
                    &mut pb.lookup[d].zleaf,
                    Some(score_io),
                )?
            {
                return Ok(false);
            }
        }
        if ext.mapping_entity_dim >= 0
            && ctx.sp.entity_raw_leaf >= 0
            && !bind_attr_key(
                o,
                cd,
                ctx.sp.entity_raw_leaf,
                ux.dim[ext.mapping_entity_dim as usize].ftype[0],
                ctx.sp.entity_star.is_null(),
                &mut pb.entity_key.dim,
                &mut pb.entity_key.zleaf,
                Some(score_io),
            )?
        {
            return Ok(false);
        }
        if ext.filter_ecol >= 0 {
            let fe = ext.filter_ecol as usize;
            let f_phys = offer.leaf(inner_elem.col_leaf[fe]);
            let is_str = ctx.ev[fe].ty() == TWO_SVEC_STRVIEW;
            let f_kind = if is_str { SIFT_PDIM_DICT32 } else { SIFT_PDIM_INT64 };
            let has_enum = is_str
                && (cdr.flags & SIFT_PCUBE_ELEM_ENUM) != 0
                && (cdr.flags & SIFT_PCUBE_PER_FACT) != 0
                && i32::from(cdr.enum_leaf) == f_phys;
            let pp = &*pb.pp;
            if !has_enum
                || (pb.nn_meas >= 0
                    && (c_int::from(cdr.bin_meas) != pb.nn_meas + 1 || (cdr.flags & SIFT_PCUBE_ELEM_ENUM_NN) == 0))
            {
                for k in 0..(pp.hdr.ncubes as usize) {
                    let cand = &pp.cube[k] as *const _ as *const CSiftPreaggCubeDesc;
                    if match_companion_cube(ctx, offer, cdr, &*cand, f_phys, f_kind, pb) {
                        pb.comp_cube = k as c_int;
                        break;
                    }
                }
            }
            let naggs = outer.calls.len();
            if has_enum && pb.comp_cube < 0 {
                let pd = sift_f2pg_two_part_dict_load(
                    offer.record().rel.cast(),
                    offer.record().part.cast(),
                    f_phys,
                    TWO_DICT_KIND_STR,
                )?;
                let Some(pdr) = pd.as_ref() else { return Ok(false) };
                let offs = opt_slice(pdr.off, (pdr.n as usize) + 1);
                let total = offs.last().copied().unwrap_or(0) as usize;
                let bytes = opt_slice(pdr.bytes, total);
                for j in 0..naggs {
                    if ext.agg_fclause[j] > 0 {
                        if !ctx.sp.filter_is_str[j] {
                            return Ok(false);
                        }
                        let val = opt_slice(ctx.sp.filter_str[j].cast::<u8>(), ctx.sp.filter_len[j] as usize);
                        let Some(th) = enum_hash_collision_free(
                            offs,
                            sift_pg_base::guard::opt_slice(bytes.as_ptr().cast::<u8>(), bytes.len()),
                            val,
                        ) else {
                            return Ok(false);
                        };
                        pb.aggs[j].enum_hash = th;
                    }
                }
                pb.enum_used = true;
                return Ok(true);
            }
            if pb.comp_cube < 0 {
                return Ok(false);
            }
            let pd = if is_str {
                let p = sift_f2pg_two_part_dict_load(
                    offer.record().rel.cast(),
                    offer.record().part.cast(),
                    f_phys,
                    TWO_DICT_KIND_STR,
                )?;
                let Some(dict) = p.as_ref() else { return Ok(false) };
                Some(dict)
            } else {
                None
            };
            pb.comp_is_str = pd.is_some();
            for j in 0..naggs {
                if ext.agg_fclause[j] > 0 {
                    if ctx.sp.filter_is_str[j] != is_str {
                        return Ok(false);
                    }
                    pb.filter_code[j] = if let Some(pdr) = pd {
                        let offs = opt_slice(pdr.off, (pdr.n as usize) + 1);
                        let total = offs.last().copied().unwrap_or(0) as usize;
                        let bytes = opt_slice(pdr.bytes, total);
                        let needle = opt_slice(ctx.sp.filter_str[j].cast::<u8>(), ctx.sp.filter_len[j] as usize);
                        i64::from(find_dict_str_code(
                            offs,
                            sift_pg_base::guard::opt_slice(bytes.as_ptr().cast::<u8>(), bytes.len()),
                            needle,
                        ))
                    } else {
                        ctx.sp.filter_int[j]
                    };
                }
            }
        }
        Ok(true)
    }
}
pub(crate) use super::comp_exec::*;
