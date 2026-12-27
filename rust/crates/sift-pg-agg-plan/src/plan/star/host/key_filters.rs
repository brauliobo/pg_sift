#![allow(unused_imports)]
use super::*;

pub fn star_try_scope_probe(r_u64: u64, d: i32, budget: u64) -> Result<bool, SiftError> {
    // SAFETY: `r_u64` is a valid `CSiftAggStarRun` and `r.x` is valid `CSiftAggExt`.
    let r = unsafe { &mut *(r_u64 as usize as *mut CSiftAggStarRun) };
    let x = unsafe { &*r.x };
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
    let mut src: i32 = -1;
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
    let kexpr = pg_op(5, xd.scope_keys as usize as u64, 0, 0)?;
    if kexpr == 0 || pg_op(9, kexpr, 0, 0)? != TAG_CONST || (pg_op(11, kexpr, 0, 0)? >> 32) != 0 {
        return Ok(false);
    }
    let nm = r.dim[src as usize].nexact as usize;
    // SAFETY: `exact` covers `nm`.
    let members = unsafe { opt_slice(r.dim[src as usize].exact, nm) }.to_vec();
    let mut keep = vec![false; nm];
    let ok = s1_exec_6(
        23,
        [
            r.fact_src as usize as u64,
            u64::from(xd.scope_summary_oid),
            kexpr,
            members.as_ptr() as usize as u64,
            nm as u64,
            keep.as_mut_ptr() as usize as u64,
        ],
        0,
        i64::from(xd.scope_ord),
    )?[0]
        != 0;
    if !ok {
        return Ok(false);
    }
    let mut sh: CSiftStarShape = unsafe { core::mem::zeroed() };
    let _ = s1_exec_6(
        23,
        [
            r.x as usize as u64,
            d as u64,
            budget,
            (&raw mut sh) as usize as u64,
            0,
            0,
        ],
        3,
        0,
    )?;
    // SAFETY: `r.dim[d]` and `sh` valid.
    unsafe { sift_star_dim_init(&mut r.dim[d as usize], &sh) };
    let mut kept = 0u32;
    for i in 0..nm {
        if keep[i] {
            let mut row: CSiftStarRow = unsafe { core::mem::zeroed() };
            row.key_i[0] = members[i];
            let _ = s1_exec_6(
                23,
                [
                    (&raw mut r.dim[d as usize]) as usize as u64,
                    (&raw const row) as usize as u64,
                    0,
                    0,
                    0,
                    0,
                ],
                3,
                4,
            )?;
            kept += 1;
        }
    }
    let _ = s1_exec_6(
        23,
        [(&raw mut r.dim[d as usize]) as usize as u64, 0, 0, 0, 0, 0],
        3,
        2,
    )?;
    r.dim[d as usize].nnull = 0;
    r.pass[d as usize].any_row = kept > 0;
    r.have[d as usize] = true;
    r.pass[d as usize].dirty = false;
    Ok(true)
}

pub fn star_map_impl(r_u64: u64, src: u64) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let r = &mut *(r_u64 as usize as *mut CSiftAggStarRun);
        let ndims = (*r.x).ndims as usize;
        let off_ptr = src as usize as *const u64;
        for d in 0..ndims {
            let (off, tag) = (*off_ptr.add(2 * d), *off_ptr.add(2 * d + 1));
            if tag == 2 {
                if !(r.have[d] && !r.dim[d].lazy.is_null()) {
                    star_free_dim(r, d)?;
                    if r.ps[d].is_null() && !r.css.is_null() {
                        r.ps[d] = s1_exec_6(23, [r_u64, d as u64, 0, 0, 0, 0], 2, 0)?[0] as usize
                            as *mut c_void;
                    }
                    let budget = star_dim_budget_impl(r_u64, d)?;
                    if !star_lazy_try(
                        r.ps[d] as usize as u64,
                        r.x as usize as u64,
                        d as i32,
                        budget,
                        0.0,
                        r.fact_src as usize as u64,
                        r.cx as usize as u64,
                        (&raw mut r.dim[d]) as usize as u64,
                    )? {
                        return Err(SiftError::InvalidParam {
                            msg: "parallel lazy lookup initialization failed".into(),
                        });
                    }
                }
                r.found[d] = ptr::null_mut();
                r.have[d] = true;
                r.shared[d] = false;
            } else {
                star_free_dim(r, d)?;
                r.found[d] = if tag == 1 {
                    s1_exec_6(23, [src + off, r.cx as usize as u64, 0, 0, 0, 0], 5, 2)?[0] as usize
                        as *mut c_void
                } else {
                    ptr::null_mut()
                };
                let is_dim = r.found[d].is_null();
                r.have[d] = is_dim;
                r.shared[d] = is_dim;
                if is_dim {
                    sift_star_dim_flat_map(&mut r.dim[d], (src + off) as usize as *const c_char);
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

pub unsafe extern "C" fn sift_agg_star_shared(r: *const CSiftAggStarRun) -> u32 {
    // SAFETY: valid `r`.
    unsafe { (*r).nshared }
}

pub unsafe extern "C" fn sift_agg_star_key_filters(r: *const CSiftAggStarRun) -> u32 {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters }
}

pub unsafe extern "C" fn sift_agg_star_leaf_reads(r: *const CSiftAggStarRun) -> u64 {
    // SAFETY: valid `r` and `r.x`.
    let (r, ndims) = unsafe { (&*r, (*(*r).x).ndims as usize) };
    let mut total = 0u64;
    for d in 0..ndims {
        total += dim_leaves_reads(r.leaves[d] as usize as u64);
    }
    total
}

pub unsafe extern "C" fn sift_agg_star_cache(
    r: *const CSiftAggStarRun,
    hits: *mut u32,
    built: *mut u32,
) -> bool {
    // SAFETY: valid `r`, `hits`, `built`.
    unsafe {
        *hits = (*r).hits;
        *built = (*r).built;
        (*r).hits + (*r).built > 0
    }
}

pub unsafe extern "C" fn sift_agg_star_add_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters += columns };
}

pub unsafe extern "C" fn sift_agg_star_set_key_filters(r: *mut CSiftAggStarRun, columns: u32) {
    // SAFETY: valid `r`.
    unsafe { (*r).key_filters = columns };
}

pub unsafe fn sift_agg_star_set_budget(r: *mut CSiftAggStarRun, b: *mut c_void) {
    // SAFETY: valid `r`.
    unsafe { (*r).exec_budget = b };
}
