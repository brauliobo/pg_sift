use super::*;
use crate::hooks::pg_fields;
use crate::plan::s1::exec::star_leaves;
use crate::plan::views::StarDimView;
use sift_pg_base::zero::FromZeros;
pub fn star_try_scope_probe(
    r_u64: *mut sift_abi::PgNode,
    d: i32,
    budget: u64,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let x = &*r.x;
        let xd = &x.dim[d as usize];
        if xd.scope_summary_oid == 0
            || xd.scope_keys.is_null()
            || xd.nkeys != 1
            || xd.npay != 0
            || !x.on[d as usize].is_null()
            || r.fact_src.is_null()
        {
            return Ok(false);
        }
        let mut src = -1i32;
        for s in 0..(x.ndims as usize) {
            let xs = &x.dim[s];
            if s == (d as usize)
                || !r.have[s]
                || !r.found[s].is_null()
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
        let kexpr = pg_fields::strip(xd.scope_keys as *const _).cast::<sift_abi::PgNode>();
        if kexpr.is_null()
            || pg_fields::tag(kexpr.cast_const()) != TAG_CONST
            || (pg_fields::const_info(kexpr.cast_const()) >> 32) != 0
        {
            return Ok(false);
        }
        let members = StarDimView::new(&r.dim[src as usize]).exact().to_vec();
        let nm = members.len();
        let mut keep = vec![false; nm];
        let ok = star_leaves::scope_probe_members(
            r.fact_src as *mut sift_abi::PgNode,
            u64::from(xd.scope_summary_oid),
            kexpr.cast(),
            members.as_ptr() as *mut sift_abi::PgNode,
            nm as u64,
            keep.as_mut_ptr().cast(),
            i64::from(xd.scope_ord),
        )? != 0;
        if !ok {
            return Ok(false);
        }
        let mut sh: CSiftStarShape = FromZeros::new_zeroed();
        let _ = star_leaves::star_shape_of(r.x.cast(), d as u64, budget, (&raw mut sh).cast())?;
        sift_star_dim_init(&mut r.dim[d as usize], &sh);
        let mut kept = 0u32;
        for i in 0..nm {
            if keep[i] {
                let mut row: CSiftStarRow = FromZeros::new_zeroed();
                row.key_i[0] = members[i];
                let _ = star_leaves::star_dim_add_key(
                    (&raw mut r.dim[d as usize]).cast(),
                    (&raw const row) as *mut sift_abi::PgNode,
                )?;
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
pub fn star_map_impl(r_u64: *mut sift_abi::PgNode, src: u64) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let Some(x) = r.x.as_ref() else {
            return Ok(());
        };
        let ndims = x.ndims.max(0) as usize;
        let offs = crate::guard::opt_slice(crate::pg::u64_const::<u64>(src), ndims * 2);
        for (d, pair) in offs.chunks_exact(2).enumerate() {
            let (off, tag) = (pair[0], pair[1]);
            if tag == 2 {
                if !(r.have[d] && !r.dim[d].lazy.is_null()) {
                    star_free_dim(r, d)?;
                    if r.ps[d].is_null() && !r.css.is_null() {
                        r.ps[d] = (star_leaves::list_ptr(r_u64, d as u64)?).cast();
                    }
                    let budget = star_dim_budget_impl(r_u64, d)?;
                    if !star_lazy_try(
                        r.ps[d].cast(),
                        r.x.cast(),
                        d as i32,
                        budget,
                        0.0,
                        r.fact_src.cast(),
                        r.cx.cast(),
                        (&raw mut r.dim[d]).cast(),
                        false,
                    )? {
                        return Err(SiftError::invalid(
                            "parallel lazy lookup initialization failed",
                        ));
                    }
                }
                r.found[d] = ptr::null_mut();
                r.have[d] = true;
                r.shared[d] = false;
            } else {
                star_free_dim(r, d)?;
                r.found[d] = if tag == 1 {
                    star_leaves::found_flat_map(src + off, r.cx.cast())?.cast()
                } else {
                    ptr::null_mut()
                };
                let is_dim = r.found[d].is_null();
                r.have[d] = is_dim;
                r.shared[d] = is_dim;
                if is_dim {
                    sift_star_dim_flat_map(
                        &mut r.dim[d],
                        crate::pg::u64_const::<c_char>(src + off),
                    );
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
            pushes[d] = star_filters_fact_impl(r_u64, d)?;
        }
        r.passes = 1;
        star_set_pair_empty(r, &pushes)
    }
}
pub unsafe fn sift_agg_star_leaf_reads(r: *const CSiftAggStarRun) -> u64 {
    let (r, ndims) = unsafe { (&*r, (*(*r).x).ndims as usize) };
    let mut total = 0u64;
    for d in 0..ndims {
        total += dim_leaves_reads(r.leaves[d].cast());
    }
    total
}
pub unsafe fn sift_agg_star_cache(
    r: *const CSiftAggStarRun,
    hits: *mut u32,
    built: *mut u32,
) -> bool {
    unsafe {
        *hits = (*r).hits;
        *built = (*r).built;
        (*r).hits + (*r).built > 0
    }
}
pub unsafe extern "C" fn sift_agg_star_set_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    unsafe { (*r).key_filters = columns };
}
pub unsafe fn sift_agg_star_shared(r: *const CSiftAggStarRun) -> u32 {
    unsafe { (*r).nshared }
}
pub unsafe fn sift_agg_star_key_filters(r: *const CSiftAggStarRun) -> u32 {
    unsafe { (*r).key_filters }
}
pub unsafe fn sift_agg_star_add_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    unsafe { (*r).key_filters += columns };
}
pub unsafe fn sift_agg_star_set_budget(r: *mut CSiftAggStarRun, b: *mut sift_abi::PgNode) {
    unsafe { (*r).exec_budget = b.cast() };
}
