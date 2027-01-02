use super::*;
use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::s1::exec::star_leaves;
use crate::plan::views::StarDimView;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::zero::FromZeros;
pub fn star_try_scope_probe(r: &mut CSiftAggStarRun, d: i32, budget: u64) -> Result<bool, SiftError> {
    unsafe {
        let x = r.ext();
        let xd = &x.dim[d as usize];
        if xd.scope_summary_oid == 0
            || xd.scope_keys.is_null()
            || xd.nkeys != 1
            || xd.npay != 0
            || !x.on[d as usize].is_null()
            || r.fact_src().is_null()
        {
            return Ok(false);
        }
        let mut src = -1i32;
        for s in 0..(x.ndims as usize) {
            let xs = &x.dim[s];
            if s == (d as usize)
                || !r.have[s]
                || r.found(s).is_some()
                || !star_shape_emptied_by_dim(xs.mode)
                || xs.nkeys != 1
                || xs.fsrc[0] != xd.fsrc[0]
                || xs.fatt[0] != xd.fatt[0]
                || r.dim[s].exact.is_null()
                || r.dim[s].nexact == 0
                || r.dim[s].shape.kcls[0] != SSC_INT
            {
                continue;
            }
            if src < 0 || r.dim[s].nexact < r.dim[src as usize].nexact {
                src = s as i32;
            }
        }
        if src < 0 {
            return Ok(false);
        }
        let kexpr = pg_fields::strip(planner_node(&xd.scope_keys.cast())).as_ptr().cast::<PgNode>();
        if kexpr.is_null()
            || pg_fields::tag(planner_node(&kexpr.cast())) != TAG_CONST
            || (pg_fields::const_info(planner_node(&kexpr.cast())) >> 32) != 0
        {
            return Ok(false);
        }
        let members = StarDimView::new(&r.dim[src as usize]).exact().to_vec();
        let nm = members.len();
        let mut keep = vec![false; nm];
        let ok = star_leaves::scope_probe_members(
            PgRef::from_raw(r.fact_src() as *mut PgNode),
            u64::from(xd.scope_summary_oid),
            PgRef::from_raw(kexpr.cast()),
            PgRef::from_raw(members.as_ptr() as *mut PgNode),
            nm as u64,
            PgRef::from_raw(keep.as_mut_ptr().cast()),
            i64::from(xd.scope_ord),
        )? != 0;
        if !ok {
            return Ok(false);
        }
        let sh = crate::plan::scope::scan_shell::star_shape(x, d as usize, budget)?;
        sift_star_dim_init(&mut r.dim[d as usize], &sh);
        let mut kept = 0u32;
        for i in 0..nm {
            if keep[i] {
                let mut row: CSiftStarRow = FromZeros::new_zeroed();
                row.key_i[0] = members[i];
                crate::plan::star::exec::star_dim_add_key(&mut r.dim[d as usize], &row);
                kept += 1;
            }
        }
        let _ = star_leaves::star_dim_finish((&raw mut r.dim[d as usize]).cast())?;
        r.dim[d as usize].nnull = 0;
        r.pass[d as usize].any_row = kept > 0;
        r.have[d as usize] = true;
        r.pass[d as usize].dirty = false;
        Ok(true)
    }
}
pub fn star_map_impl(r: &mut CSiftAggStarRun, src: &[core::mem::MaybeUninit<u8>]) -> Result<(), SiftError> {
    unsafe {
        let ndims = r.ext().ndims as usize;
        let header = &src[..ndims * size_of::<[u64; 2]>()];
        for (d, pair) in header.chunks_exact(size_of::<[u64; 2]>()).enumerate() {
            let [off, tag] = pair.as_ptr().cast::<[u64; 2]>().read_unaligned();
            if tag == 2 {
                if !(r.have[d] && !r.dim[d].lazy.is_null()) {
                    star_free_dim(r, d)?;
                    if r.ps(d).is_none() && !r.css().is_null() {
                        let p = star_leaves::list_ptr(r.as_node(), d as u64)?;
                        r.set_ps(d, PgRef::from_raw(p.as_ptr().cast()));
                    }
                    let budget = star_dim_budget_impl(r, d)?;
                    let dim = (&raw mut r.dim[d]).cast();
                    if !star_lazy_try(
                        r.ps(d),
                        PgRef::from_raw(ptr::from_ref(r.ext()).cast()),
                        d as i32,
                        budget,
                        0.0,
                        PgRef::from_raw(r.fact_src().cast()),
                        PgRef::from_raw(r.cx().cast()),
                        PgRef::from_raw(dim),
                        false,
                    )? {
                        return Err(SiftError::invalid("parallel lazy lookup initialization failed"));
                    }
                }
                r.clear_found(d);
                r.have[d] = true;
                r.shared[d] = false;
            } else {
                star_free_dim(r, d)?;
                let found = if tag == 1 {
                    use sift_pg_base::pg::borrow::PgRef;
                    let (Some(data), Some(cx)) =
                        (PgRef::from_raw(src[off as usize..].as_ptr().cast()), PgRef::from_raw(r.cx().cast()))
                    else {
                        return Err(SiftError::invalid("invalid parallel lookup mapping"));
                    };
                    PgRef::from_raw(crate::plan::join::lookup_found::sift_agg_found_flat_map(data, cx))
                } else {
                    None
                };
                r.set_found(d, found);
                let is_dim = r.found(d).is_none();
                r.have[d] = is_dim;
                r.shared[d] = is_dim;
                if is_dim {
                    sift_star_dim_flat_map(&mut r.dim[d], &src[off as usize..]);
                }
            }
        }
        let mut pushes = [false; SIFT_STAR_MAX_DIMS];
        for d in 0..ndims {
            r.pass[d] = StarPassDim {
                part: 0,
                nparts: 1,
                chunk: 0,
                chunk_more: false,
                keyed: false,
                in_keys: false,
                dirty: false,
                any_row: false,
            };
            pushes[d] = star_filters_fact_impl(r, d)?;
        }
        r.passes = 1;
        star_set_pair_empty(r, &pushes)
    }
}
pub fn sift_agg_star_leaf_reads(r: &CSiftAggStarRun) -> u64 {
    let ndims = r.ext().ndims as usize;
    let mut total = 0u64;
    for d in 0..ndims {
        if let Some(lv) = r.leaves_ref(d) {
            total += dim_leaves_reads(lv);
        }
    }
    total
}
pub fn sift_agg_star_cache(r: &CSiftAggStarRun, hits: &mut u32, built: &mut u32) -> bool {
    *hits = r.hits;
    *built = r.built;
    r.hits + r.built > 0
}
pub fn sift_agg_star_shared(r: &CSiftAggStarRun) -> u32 {
    r.nshared
}
pub fn sift_agg_star_key_filters(r: &CSiftAggStarRun) -> u32 {
    r.key_filters
}
pub fn sift_agg_star_add_key_filters(r: &mut CSiftAggStarRun, columns: u32) {
    r.key_filters += columns;
}
pub fn sift_agg_star_set_budget(r: &mut CSiftAggStarRun, b: NodeOpt<'_>) {
    r.set_exec_budget(b);
}
