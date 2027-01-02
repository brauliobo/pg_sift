use crate::f2::consts::{SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_GMAP_EXCISED};
use crate::f2::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC, SiftScopeRollupDefC};
use crate::f2::cube::absorbed::{sift_scope_absorbed_delta, sift_scope_absorbed_span_rows};
use crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get;
use crate::scope::store::Phase;
use crate::scope::store::abi::CScopeDimPlan;
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_kept, sift_f2b_hook_cfg_key_order_leaf, sift_f2b_hook_cfg_plain_leaf,
};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, CScopeDimDesc, sift_pg_def_map_key};
use crate::scope::store::dims::p1::DimCandidate;
use crate::scope::store::dims::slot_ent::DimColMetaFfi;
use crate::scope::store::hooks_exec::select_dimensions;
use crate::scope::store::lineage::remap::CSiftLineageGranMap;
pub(crate) use crate::scope::store::pg::{
    sift_pg_col_def_is_present, sift_pg_dims_hold_leaf, sift_pg_mpost_build_layout,
};
use crate::scope::store::pg_leaf::sift_pg_invariant_fail;
use crate::scope::store::prebuilt_lineage::CSiftLineageEvent;
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::syn_rt::CSiftF2ScopeLayout;
use crate::shared::CBuildSharedCodecs;
use core::mem::{offset_of, size_of};
use sift_abi::col::SIFT_COLK_SCALAR;
const SIFT_SCOPE_LAYOUT_DIMS: usize = 8;
const SIFT_SCOPE_LAYOUT_ROLLUPS: usize = 4;
const SIFT_SCOPE_LAYOUT_FLAGS: usize = 3;
const SIFT_SCOPE_LAYOUT_FLAG_LEN: usize = 64;
use crate::f2::scope::common::{SIFT_SDIM_ARR_FLAGS, SIFT_SDIM_DICT, SIFT_SDIM_INT, SIFT_SDIM_KEY_EXISTS};
pub(crate) use crate::scope::store::abi::CScopeBuildSpec;
const _: () = {
    assert!(size_of::<CScopeBuildSpec>() == 2696);
    assert!(offset_of!(CScopeBuildSpec, dim_desc) == 2300);
};
/* ---- 1. lineage_remap hooks ---- */
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_lineage_map_holds(
    ev: &CSiftLineageEvent<'_>,
    gm: &CSiftLineageGranMap,
    absorbed_ptr: &SiftScopeAbsorbedC,
    read_bloom: u64,
) -> bool => {
        let ab = absorbed_ptr;
        let di = (ev.header().flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0
            && read_bloom != 0
            && ev.folded_columns().is_some_and(|columns| columns & read_bloom == 0);
        Phase::LineageMapHolds.visit();
        for (j, op) in ev.old_parts().iter().enumerate() {
            if op.part_gen == gm.old_gen {
                let fd = if di { 0 } else { ev.old_fold().get(j).copied().unwrap_or(0) };
                let d = sift_scope_absorbed_delta(ab, gm.old_gen);
                let dig = if d.is_null() { 0 } else { (*d).digest };
                if fd != dig {
                    return false;
                }
                return if (gm.flags & SIFT_LINEAGE_GMAP_EXCISED) != 0 {
                    op.ndead == sift_scope_absorbed_span_rows(ab, gm.old_gen, 0, u32::MAX)
                } else {
                    (sift_scope_absorbed_span_rows(ab, gm.old_gen, gm.old_granule, gm.ngranules)) == 0
                };
            }
        }
        false
    };
}
/* ---- 2. dims_p1 hooks ---- */
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2b_hook_dims_flag_invariant() -> Result<(), sift_host::SiftError> => { sift_pg_invariant_fail(c"scope dims: flag string missing from canonical dict".as_ptr()) };
}
pub(crate) fn sift_f2b_hook_dims_finalize_apply(
    cfg: &mut CScopeCfgFull,
    spec: &mut CScopeBuildSpec,
    cands: &[DimCandidate],
    rollups: &[[u8; 2]],
) {
    cfg.shape.ndims = cands.len() as u16;
    for (d, cand) in cands.iter().enumerate() {
        let cd = cand.desc;
        let dd = CScopeDimDesc {
            leaf: cd.leaf,
            kind: cd.kind,
            nflag_codes: cd.nflag_codes,
            wide_dict: cd.wide_dict,
            flag_codes: cd.flag_codes,
            pad2: cd.pad,
        };
        cfg.dim_leaf[d] = i32::from(dd.leaf);
        cfg.dim_desc[d] = dd;
        spec.dim_desc[d] = dd;
    }
    for (r, &rp) in rollups.iter().enumerate() {
        cfg.shape.rollup[r] = SiftScopeRollupDefC { nd: 2, dim: [rp[0], rp[1], 0, 0, 0, 0] };
    }
    cfg.shape.nrollups = rollups.len() as u8;
    let any_bin = cfg.shape.bin_meas.to_wire().any();
    cfg.shape.dim_bins = any_bin && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
    crate::scope::store::build_rt::spec_copy_shape(spec, cfg);
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) dims_from_p1(
    st: &CF2Store,
    cd: &CBuildSharedCodecs,
    cfg: &mut CScopeCfgFull,
    excl_leaf: i32,
    spec: &mut CScopeBuildSpec,
    plan: &mut CScopeDimPlan,
) -> Result<bool, sift_host::SiftError> => {
        super::rt::reset_dims(cfg, spec, plan);
        if cfg.explicit_dims {
            return Ok(false);
        }
        if cd.scope_cols.is_null() || cd.ncols != st.ncols {
            return Ok(false);
        }
        if cd.total_rows == 0 {
            crate::scope::store::build_rt::spec_copy_shape(spec, cfg);
            return Ok(true);
        }
        let ncols = st.ncols.max(0) as usize;
        let cols = crate::scope::store::cfg::rt::store_cols(st);
        let key_leaf_s = sift_pg_base::guard::opt_slice(st.spec.key_leaf, ncols);
        let mut cm = Vec::with_capacity(ncols.max(1));
        for (i, d) in cols.iter().take(ncols).enumerate() {
            let has_path = !d.path.is_null() && *d.path != 0;
            let is_jkey = d.parent < 0 && d.kind == SIFT_COLK_SCALAR && has_path && !key_leaf_s.is_empty() && key_leaf_s[i];
            let parent_kind = if d.parent >= 0 { cols[d.parent as usize].kind } else { 0 };
            cm.push(DimColMetaFfi {
                parent: i32::from(d.parent),
                flags: u32::from(d.flags),
                lanes: u16::from(d.lanes),
                lane: u16::from(d.lane),
                parent_kind,
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                is_present: sift_pg_col_def_is_present(core::ptr::from_ref(d).cast()),
                is_map_key: sift_pg_def_map_key(d),
                has_path,
                is_jkey,
                is_key_order: sift_f2b_hook_cfg_key_order_leaf(st, i as i32),
                kept: sift_f2b_hook_cfg_kept(st, cfg.spec.as_ref(), i as i32),
                plain_leaf: sift_f2b_hook_cfg_plain_leaf(d),
                ..DimColMetaFfi::default()
            });
        }
        let raw = select_dimensions(
            &cm,
            sift_pg_base::guard::opt_slice(cd.scope_cols.cast(), ncols),
            sift_pg_base::guard::opt_slice(cd.non_null, ncols),
            cd.total_rows,
            cfg.member_leaf,
            cfg.time_leaf,
            excl_leaf,
        );
        super::p1::finalize_dims(raw, cfg, spec, plan)
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) dims_hold(
    p_ptr: &CScopeParts,
    cfg: &CScopeCfgFull,
    spec: &CScopeBuildSpec,
) -> Result<bool, sift_host::SiftError> => {
        let p = p_ptr;
        let st = p.f2_store();
        let cols = crate::scope::store::cfg::rt::store_cols(st);
        let mut ok = true;
        for d in 0..usize::from(spec.shape.ndims) {
            if !ok {
                break;
            }
            let desc = &spec.dim_desc[d];
            let lf = i32::from(desc.leaf);
            if lf < 0 || lf >= st.ncols || lf == cfg.member_leaf || lf == cfg.time_leaf || lf == p.excl_leaf {
                ok = false;
                break;
            }
            let col = &cols[lf as usize];
            let rs = match desc.kind {
                SIFT_SDIM_INT => sift_pg_dims_hold_leaf(p_ptr, lf, 0, &mut ok),
                SIFT_SDIM_DICT => {
                    let kind = if col.path.is_null() || { *col.path == 0 } { 0 } else { 1 };
                    sift_pg_dims_hold_leaf(p_ptr, lf, kind, &mut ok)
                }
                SIFT_SDIM_KEY_EXISTS => sift_pg_dims_hold_leaf(p_ptr, lf, 2, &mut ok),
                SIFT_SDIM_ARR_FLAGS => {
                    if col.parent < 0 {
                        ok = false;
                        Ok(())
                    } else {
                        let s1 = { sift_pg_dims_hold_leaf(p_ptr, i32::from(col.parent), 1, &mut ok) };
                        if s1.is_ok() && ok { sift_pg_dims_hold_leaf(p_ptr, lf, 1, &mut ok) } else { s1 }
                    }
                }
                _ => Ok(()),
            };
            rs?;
        }
        Ok(ok)
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) dims_layout(
    st: &CF2Store,
    meta: &SiftScopeMetaC,
    out: &mut CSiftF2ScopeLayout,
) -> Result<(), sift_host::SiftError> => {
        out.ndims = 0;
        out.nrollups = 0;
        if meta.ndims_meta == 0 {
            return Ok(());
        }
        let cols = crate::scope::store::cfg::rt::store_cols(st);
        let n = usize::from(meta.ndims_meta).min(SIFT_SCOPE_LAYOUT_DIMS);
        let mut ok = true;
        for d in 0..n {
            let desc = &meta.dim_desc[d];
            let lf = i32::from(desc.leaf);
            if lf < 0 || lf >= st.ncols {
                ok = false;
                break;
            }
            let col = &cols[lf as usize];
            let ld = &mut out.dims[d];
            ld.col = i32::from(col.attno);
            ld.path = if (!col.path.is_null() && { *col.path != 0 }) || col.parent >= 0 { lf + 1 } else { 0 };
            ld.kind = desc.kind;
            ld.nflags = 0;
            ld.flags = [[0; SIFT_SCOPE_LAYOUT_FLAG_LEN]; SIFT_SCOPE_LAYOUT_FLAGS];
            if desc.kind == SIFT_SDIM_ARR_FLAGS {
                let nf = usize::from(desc.nflag_codes).min(SIFT_SCOPE_LAYOUT_FLAGS);
                for b in 0..nf {
                    let flag = sift_rs_f2a_scope_dict_get(meta, desc.flag_codes[b])?;
                    ld.nflags = (b + 1) as u8;
                    if let Some(flag) = flag.filter(|f| f.len() < SIFT_SCOPE_LAYOUT_FLAG_LEN) {
                        ld.flags[b][..flag.len()].copy_from_slice(&flag);
                        ld.flags[b][flag.len()] = 0;
                    }
                }
            }
        }
        if ok {
            out.ndims = n as i32;
            let nr = usize::from(meta.nrollups_meta).min(SIFT_SCOPE_LAYOUT_ROLLUPS);
            out.nrollups = nr as i32;
            for r in 0..nr {
                out.rollups[r].nd = meta.rollup_def[r].nd;
                out.rollups[r].dim.copy_from_slice(&meta.rollup_def[r].dim[..3]);
            }
        }
        Ok(())
    };
}
