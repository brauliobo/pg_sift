use crate::f2::scope::common::{SIFT_SCOPE_DIMS_CAP, SIFT_SDIM_DICT, SIFT_SDIM_INT};
use crate::scope::store::cfg::structs::{
    CGranuleView, CScopeCfgFull, sift_pg_granule_ints, sift_pg_granule_strs,
    sift_pg_granule_tags_exact, sift_pg_slot_phys_direct,
};
use crate::scope::store::list::cube::{SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use sift_f2_cube::list_cube_dim::{
    SLCD_KIND_INT, SLCD_KIND_TEXT, SiftScopeListCubeDimDesc, SlcDimVal,
};
use sift_pg_f2_storage::storage::cube::list::RsListCubeBuilder;

pub(crate) struct SlcDimConfig {
    pub(crate) descs: Vec<SiftScopeListCubeDimDesc>,
}

impl SlcDimConfig {
    pub(crate) fn detect(cfg: &CScopeCfgFull, enabled: bool) -> Option<Self> {
        if !enabled {
            return None;
        }
        let ndims = usize::from(cfg.shape.ndims).min(SIFT_SCOPE_DIMS_CAP);
        if ndims == 0 {
            return None;
        }
        let mut descs = Vec::with_capacity(ndims);
        for d in 0..ndims {
            let desc = &cfg.dim_desc[d];
            if desc.leaf < 0 {
                continue;
            }
            let dim_kind = match desc.kind {
                SIFT_SDIM_INT => SLCD_KIND_INT,
                SIFT_SDIM_DICT => SLCD_KIND_TEXT,
                _ => continue,
            };
            descs.push(SiftScopeListCubeDimDesc {
                dim_idx: d as u8,
                dim_kind,
                complete: 1,
                pad: 0,
                leaf: i32::from(desc.leaf),
            });
        }
        if descs.is_empty() {
            None
        } else {
            Some(Self { descs })
        }
    }

    pub(crate) fn configure_builder(&self, b: &mut RsListCubeBuilder) {
        if let Some(bld) = b.inner_mut() {
            bld.configure_dims(&self.descs);
        }
    }
}

enum GranuleDimCol {
    Int {
        dim_idx: u8,
        vals: Vec<i64>,
        nulls: Vec<bool>,
    },
    Text {
        dim_idx: u8,
        arena: Vec<u8>,
        spans: Vec<Option<(usize, usize)>>,
    },
}

pub(crate) struct GranuleDimValues {
    cols: Vec<GranuleDimCol>,
}

impl GranuleDimValues {
    pub(crate) fn read_granule_dims(
        cfg: &SlcDimConfig,
        b: &mut RsListCubeBuilder,
        p_ptr: *mut CScopeParts,
        s_ptr: *mut CScopeSlot,
        v: &CGranuleView,
        nr: usize,
    ) -> Result<Self, sift_host::SiftError> {
        let mut cols = Vec::with_capacity(cfg.descs.len());
        unsafe {
            for d in &cfg.descs {
                let mut phys = -1i32;
                sift_pg_slot_phys_direct(p_ptr, s_ptr.cast(), d.leaf, false, &mut phys)?;
                if phys < 0 {
                    if let Some(bld) = b.inner_mut() {
                        bld.invalidate_dim(d.dim_idx);
                    }
                    continue;
                }
                let col = if d.dim_kind == SLCD_KIND_INT {
                    let mut vals = vec![0i64; nr];
                    let mut nulls = vec![false; nr];
                    sift_pg_granule_ints(v, phys, vals.as_mut_ptr(), nulls.as_mut_ptr())?;
                    GranuleDimCol::Int {
                        dim_idx: d.dim_idx,
                        vals,
                        nulls,
                    }
                } else {
                    let mut cells: Vec<CSiftStrCell> =
                        vec![sift_pg_base::zero::FromZeros::new_zeroed(); nr];
                    sift_pg_granule_strs(v, phys, cells.as_mut_ptr())?;
                    let mut arena = Vec::new();
                    let mut spans = Vec::with_capacity(nr);
                    for cell in cells {
                        if cell.isnull {
                            spans.push(None);
                        } else if cell.len == 0 || cell.p.is_null() {
                            spans.push(Some((0, 0)));
                        } else {
                            let s = sift_pg_base::guard::opt_slice(
                                cell.p.cast::<u8>(),
                                cell.len as usize,
                            );
                            let off = arena.len();
                            arena.extend_from_slice(s);
                            spans.push(Some((off, arena.len())));
                        }
                    }
                    GranuleDimCol::Text {
                        dim_idx: d.dim_idx,
                        arena,
                        spans,
                    }
                };
                if !sift_pg_granule_tags_exact(v, phys, nr as u32)? {
                    if let Some(bld) = b.inner_mut() {
                        bld.invalidate_dim(d.dim_idx);
                    }
                    continue;
                }
                cols.push(col);
            }
        }
        Ok(Self { cols })
    }

    pub(crate) fn add_fact_with_dims(
        &self,
        b: &mut RsListCubeBuilder,
        gi: u8,
        sk: i64,
        member_id: i64,
        day: i32,
        row: usize,
        elem_strs: &[[Option<&[u8]>; SIFT_SLC_MAX_STR]],
        elem_vals: &[[Option<f64>; SIFT_SLC_MAX_VAL]],
    ) {
        let Some(bld) = b.inner_mut() else {
            return;
        };
        let mut dim_vals: Vec<(u8, SlcDimVal<'_>)> = Vec::with_capacity(self.cols.len());
        for col in &self.cols {
            match col {
                GranuleDimCol::Int {
                    dim_idx,
                    vals,
                    nulls,
                } => {
                    let opt = if nulls[row] { None } else { Some(vals[row]) };
                    dim_vals.push((*dim_idx, SlcDimVal::Int(opt)));
                }
                GranuleDimCol::Text {
                    dim_idx,
                    arena,
                    spans,
                } => {
                    let opt = spans[row].map(|(s, e)| &arena[s..e]);
                    dim_vals.push((*dim_idx, SlcDimVal::Text(opt)));
                }
            }
        }
        bld.add_fact_with_dims(gi, sk, member_id, day, elem_strs, elem_vals, &dim_vals);
    }
}
