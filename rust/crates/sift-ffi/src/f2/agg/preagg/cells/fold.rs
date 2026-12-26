use core::ffi::{c_int, c_void};
use core::ptr;

use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_core::exec::{CSiftGranuleDict, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use crate::f2::agg::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::f2::agg::preagg::filter::sift_agg_preagg_fcols_gather_star;
use crate::f2::agg::source::totals::CAggAcc;

use super::acc::{
    DistSetVec, cell_acc, cells_flush, dist_flush, dist_put_val, kb_put, kb_reset, merge_dist,
    read_dist,
};
use super::*;
use sift_abi::SiftErrBuf;

struct StarFoldStage {
    kdata: [[i64; VEC_LEN]; SIFT_STAR_MAX_KEYS],
    kvalid: [[u64; VEC_WORDS]; SIFT_STAR_MAX_KEYS],
    active: [u64; VEC_WORDS],
}

impl Default for StarFoldStage {
    fn default() -> Self {
        Self {
            kdata: [[0; VEC_LEN]; SIFT_STAR_MAX_KEYS],
            kvalid: [[0; VEC_WORDS]; SIFT_STAR_MAX_KEYS],
            active: [0; VEC_WORDS],
        }
    }
}

struct StarFoldCtx<'a> {
    pa: *mut c_void,
    pb: *const c_void,
    v: &'a CPreaggCellsView,
    cd: &'a CSiftPreaggCubeDesc,
    cells: *const c_int,
    acc: *const CAggAcc,
    sets: &'a [Option<usize>],
    dist_pool: &'a [DistSetVec],
    dims: [*const c_void; SIFT_STAR_MAX_DIMS],
    ndims: usize,
    naggs: usize,
    out_acc: Vec<CAggAcc>,
    stages: Vec<StarFoldStage>,
}

unsafe fn kb_gather_star(
    ctx: &StarFoldCtx<'_>,
    dim_rows: &[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS],
    row_map: Option<&[u16]>,
    n: u16,
) {
    let mut gathered = [0u32; VEC_LEN];
    let nu = n as usize;
    for i in 0..(ctx.v.nkeys as usize) {
        // SAFETY: `i < nkeys`.
        if unsafe { *ctx.v.key_dim.add(i) } != -2 {
            continue;
        }
        let mut dim: c_int = 0;
        let mut slot: c_int = 0;
        // SAFETY: extracts star key dim/slot.
        unsafe {
            crate::f2::agg::abi_readers::cells_star_key_info(
                ctx.pa, i as c_int, &mut dim, &mut slot,
            )
        };
        let src_ptr = if let Some(rm) = row_map {
            for r in 0..nu {
                gathered[r] = dim_rows[dim as usize][rm[r] as usize];
            }
            gathered.as_ptr()
        } else {
            dim_rows[dim as usize].as_ptr()
        };
        // SAFETY: clears valid bitmap and gathers star key column.
        unsafe {
            ptr::write_bytes((*ctx.v.kb_valid.add(i)).as_mut_ptr(), 0, VEC_WORDS);
            let is_str = *ctx.v.key_type.add(i) == SVEC_STRVIEW;
            crate::f2::agg::abi_readers::star_gather_col(
                ctx.dims[dim as usize],
                slot,
                is_str,
                src_ptr,
                n,
                *ctx.v.kb_data.add(i),
                (*ctx.v.kb_valid.add(i)).as_mut_ptr(),
            );
            *ctx.v.kb_any_null.add(i) = true;
        }
    }
    if ctx.v.eval_fclause_mask != 0 {
        if let Some(rm) = row_map {
            let mut rows_buf = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
            for d in 0..ctx.ndims {
                for r in 0..nu {
                    rows_buf[d][r] = dim_rows[d][rm[r] as usize];
                }
            }
            // SAFETY: gathers star FILTER columns.
            unsafe {
                sift_agg_preagg_fcols_gather_star(
                    ctx.v.fc,
                    ctx.pb,
                    ctx.dims.as_ptr(),
                    rows_buf.as_ptr(),
                    n,
                );
            }
        } else {
            // SAFETY: gathers star FILTER columns.
            unsafe {
                sift_agg_preagg_fcols_gather_star(
                    ctx.v.fc,
                    ctx.pb,
                    ctx.dims.as_ptr(),
                    dim_rows.as_ptr(),
                    n,
                );
            }
        }
    }
}

unsafe fn merge_dist_star(
    ctx: &StarFoldCtx<'_>,
    j: c_int,
    sets: &DistSetVec,
    n: u16,
    cell_idx: &[c_int],
    dim_rows: &[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS],
) {
    let mut ai = CCellsAggInfo::default();
    // SAFETY: `j < naggs`.
    unsafe { sift_f2e_pg_cells_agg_info(ctx.pa, ctx.pb, j, &mut ai) };
    let kd = if ai.src == ASRC_DIM_DIST {
        // SAFETY: `ai.idx` is valid.
        unsafe { ctx.v.dict.add(ai.idx as usize) }
    } else {
        // SAFETY: `j < naggs`.
        unsafe { ctx.v.dist_dict.add(j as usize) }
    };
    let dtype = if ai.arg_typid == UUIDOID {
        SVEC_UUID
    } else if preagg_dict_dim(ai.dist_kind) {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    };
    let mut row_map = [0u16; VEC_LEN];
    // SAFETY: initializes `dvec` and resets `kb`.
    unsafe {
        *ctx.v.dvec = crate::f2::agg::common::make_sift_vec(
            ctx.v.ddata,
            ptr::null_mut(),
            0,
            false,
            true,
            dtype,
            ptr::null(),
        );
        kb_reset(ctx.v, ctx.pb);
    }
    for (m, &cell_val) in cell_idx.iter().enumerate().take(n as usize) {
        let ci = cell_val as usize;
        // SAFETY: interrupt check.
        if unsafe { crate::c_host::sift_host_interrupt_pending() } {
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            let _ = unsafe {
                crate::c_host::sift_host_check_interrupts(
                    sift_abi::SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
        }
        // SAFETY: `ci` indexes `ctx.cells`.
        let gcell = unsafe { *ctx.cells.add(ci) } as u32;
        // SAFETY: `gcell` is valid.
        let grp = unsafe { pag_group(ctx.cd, ctx.v.gran_cells, gcell) };
        for &val in &sets.vals[ci] {
            // SAFETY: writes value and flushes when full.
            unsafe {
                row_map[*ctx.v.kb_n as usize] = m as u16;
                dist_put_val(ctx.pa, ctx.pb, ctx.v, ctx.cd, kd, ai.dist_kind, val, grp);
                if *ctx.v.kb_n == (VEC_LEN as c_int) {
                    let kbn = *ctx.v.kb_n as u16;
                    kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn);
                    dist_flush(ctx.pa, ctx.pb, ctx.v, j);
                }
            }
        }
    }
    // SAFETY: flushes tail.
    unsafe {
        if *ctx.v.kb_n > 0 {
            let kbn = *ctx.v.kb_n as u16;
            kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn);
            dist_flush(ctx.pa, ctx.pb, ctx.v, j);
        }
    }
}

struct ExpandArg<'a, 'b> {
    ctx: &'a mut StarFoldCtx<'b>,
    dim_idx: usize,
    cell_idx: &'a [c_int],
    dim_rows: Option<&'a [[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS]>,
}

unsafe extern "C" fn star_expand_cb(
    arg: *mut c_void,
    nmatch: u32,
    fact_idx: *const u16,
    match_row: *const u32,
) {
    // SAFETY: `arg` points to `ExpandArg` on stack.
    let ea = unsafe { &mut *arg.cast::<ExpandArg<'_, '_>>() };
    let nm = nmatch as usize;
    let dim_idx = ea.dim_idx;
    let mut next_cell = [0i32; VEC_LEN];
    let mut next_rows = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
    for m in 0..nm {
        // SAFETY: `m < nm`.
        let fi = unsafe { *fact_idx.add(m) } as usize;
        // SAFETY: `m < nm`.
        let mr = unsafe { *match_row.add(m) };
        next_cell[m] = ea.cell_idx[fi];
        if let Some(dr) = ea.dim_rows {
            for p in 0..dim_idx {
                next_rows[p][m] = dr[p][fi];
            }
        }
        next_rows[dim_idx][m] = mr;
    }
    // SAFETY: recurses to next star dimension.
    unsafe {
        fold_star_stage(
            ea.ctx,
            dim_idx + 1,
            nmatch as u16,
            &next_cell[..nm],
            Some(&next_rows),
        );
    }
}

unsafe fn fold_star_stage(
    ctx: &mut StarFoldCtx<'_>,
    dim_idx: usize,
    n: u16,
    cell_idx: &[c_int],
    dim_rows: Option<&[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS]>,
) {
    let nu = n as usize;
    if dim_idx == ctx.ndims {
        let Some(dr) = dim_rows else {
            return;
        };
        // SAFETY: populates key batch and flushes cells + distinct sets.
        unsafe {
            kb_reset(ctx.v, ctx.pb);
            for (m, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                let ci = cell_val as usize;
                let gcell = *ctx.cells.add(ci) as u32;
                let grp = pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                kb_put(ctx.pa, ctx.pb, ctx.v, ctx.cd, grp);
                ptr::copy_nonoverlapping(
                    ctx.acc.add(ci * ctx.naggs),
                    ctx.out_acc.as_mut_ptr().add(m * ctx.naggs),
                    ctx.naggs,
                );
            }
            kb_gather_star(ctx, dr, None, n);
            cells_flush(ctx.pa, ctx.pb, ctx.v, ctx.out_acc.as_ptr());
            for j in 0..ctx.naggs {
                if let Some(pool_idx) = ctx.sets[j] {
                    merge_dist_star(ctx, j as c_int, &ctx.dist_pool[pool_idx], n, cell_idx, dr);
                }
            }
        }
        return;
    }

    let mut mode = 0u32;
    let mut nkeys: c_int = 0;
    let mut key_dims = [0i32; SIFT_STAR_MAX_KEYS];
    // SAFETY: queries star dim metadata.
    unsafe {
        sift_f2e_pg_cells_star_dim_info(
            ctx.pa,
            ctx.pb,
            dim_idx as c_int,
            &mut mode,
            &mut nkeys,
            key_dims.as_mut_ptr(),
        );
    }

    if mode == SAGG_J_RANGE_SMALL
        && nkeys == 1
        && ctx.cd.dim_kind[key_dims[0] as usize] == SIFT_PDIM_DATE_MONTH
    {
        let d = key_dims[0];
        let sd = ctx.dims[dim_idx];
        // SAFETY: checks month alignment.
        if !unsafe { sift_agg_preagg_range_month_aligned(sd) } {
            return;
        }
        for r in 0..nu {
            // SAFETY: `cell_idx[r]` is valid.
            let grp = unsafe {
                let gcell = *ctx.cells.add(cell_idx[r] as usize) as u32;
                pag_group(ctx.cd, ctx.v.gran_cells, gcell)
            };
            // SAFETY: `grp` is valid.
            if ((unsafe { (*grp).dim_null_mask } >> (d as u32)) & 1) != 0 {
                continue;
            }
            let mut rows_out = [0u32; VEC_LEN];
            let mut nrows = 0u32;
            // SAFETY: computes matching period rows.
            let ok = unsafe {
                let mid = sift_agg_preagg_cell_month(ctx.cd, grp, d);
                sift_agg_preagg_month_cell_matches(
                    sd,
                    mid,
                    false,
                    ptr::null(),
                    0,
                    rows_out.as_mut_ptr(),
                    &mut nrows,
                )
            };
            if !ok || nrows == 0 {
                continue;
            }
            let nr = nrows as usize;
            let mut next_cell = [0i32; VEC_LEN];
            let mut next_rows = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
            for m in 0..nr {
                next_cell[m] = cell_idx[r];
                if let Some(dr) = dim_rows {
                    for p in 0..dim_idx {
                        next_rows[p][m] = dr[p][r];
                    }
                }
                next_rows[dim_idx][m] = rows_out[m] + 1;
            }
            // SAFETY: recurses to next dimension.
            unsafe {
                fold_star_stage(
                    ctx,
                    dim_idx + 1,
                    nrows as u16,
                    &next_cell[..nr],
                    Some(&next_rows),
                );
            }
        }
        return;
    }

    let mut active = [0u64; VEC_WORDS];
    for r in 0..nu {
        active[r >> 6] |= 1u64 << (r & 63);
    }
    let mut kvecs = [crate::f2::agg::common::make_sift_vec(
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        false,
        false,
        0,
        ptr::null(),
    ); SIFT_STAR_MAX_KEYS];

    {
        let st = &mut ctx.stages[dim_idx];
        st.active = active;
        for k in 0..(nkeys as usize) {
            let d = key_dims[k] as usize;
            let mut any_null = false;
            st.kvalid[k].fill(0);
            let is_dict32 = ctx.cd.dim_kind[d] == SIFT_PDIM_DICT32;
            let (data_ptr, vtype, dict_ptr) = if is_dict32 {
                let codes = st.kdata[k].as_mut_ptr().cast::<u32>();
                // SAFETY: `d` is a valid dim index and `r < nu <= VEC_LEN`.
                let gd = unsafe { &(*ctx.v.dict.add(d)).d };
                for (r, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                    // SAFETY: `cell_val` indexes `ctx.cells`; `d < ctx.cd.ndims`.
                    unsafe {
                        let gcell = *ctx.cells.add(cell_val as usize) as u32;
                        let gr = &*pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                        let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
                        if !is_null {
                            *codes.add(r) = dict_code(gr.keys[d], gd);
                            st.kvalid[k][r >> 6] |= 1u64 << (r & 63);
                        } else {
                            *codes.add(r) = gd.n;
                        }
                        any_null |= is_null;
                    }
                }
                (
                    codes.cast::<c_void>(),
                    SVEC_DICT32,
                    (gd as *const CSiftGranuleDict).cast::<c_void>(),
                )
            } else {
                // SAFETY: `d` is a valid dim index and `r < nu <= VEC_LEN`.
                unsafe {
                    for (r, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                        let gcell = *ctx.cells.add(cell_val as usize) as u32;
                        let gr = &*pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                        let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
                        if !is_null {
                            st.kdata[k][r] = gr.keys[d];
                            st.kvalid[k][r >> 6] |= 1u64 << (r & 63);
                        }
                        any_null |= is_null;
                    }
                }
                (
                    st.kdata[k].as_mut_ptr().cast::<c_void>(),
                    SVEC_I64,
                    ptr::null(),
                )
            };
            kvecs[k] = crate::f2::agg::common::make_sift_vec(
                data_ptr,
                if any_null {
                    st.kvalid[k].as_mut_ptr()
                } else {
                    ptr::null_mut()
                },
                n,
                !any_null,
                true,
                vtype,
                dict_ptr,
            );
        }
    }

    let dim_ptr = ctx.dims[dim_idx];
    let mut ea = ExpandArg {
        ctx,
        dim_idx,
        cell_idx,
        dim_rows,
    };
    // SAFETY: expands star probe matches and invokes `star_expand_cb`.
    unsafe {
        sift_f2e_pg_cells_star_expand_all(
            dim_ptr,
            n,
            active.as_ptr(),
            nkeys,
            kvecs.as_ptr(),
            star_expand_cb,
            (&mut ea as *mut ExpandArg<'_, '_>).cast::<c_void>(),
        );
    }
}

/// Fold passing granule cells into `pa->group`; returns false with nothing folded if any cell fails.
///
/// # Safety
/// `pa`, `pb`, `o`, and `gran` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_fold_cells(
    pa: *mut c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    gran: *const c_void,
) -> bool {
    let mut v = CPreaggCellsView::default();
    // SAFETY: extracts view from valid pointers.
    unsafe { sift_f2e_pg_cells_view(pa, pb, gran, &mut v) };
    if v.gran_pruned_all {
        return true;
    }
    if !v.gran_soa.is_null() {
        // SAFETY: delegates SOA granule folding to `preagg_soa.rs`.
        return unsafe { sift_agg_preagg_fold_soa(pa, pb, o, v.gran_soa.cast()) };
    }
    // SAFETY: `v.cd` is valid.
    let cd = unsafe { &*v.cd };
    let naggs = v.naggs;
    let need = v.gran_ncells.max(1);
    let mut cells: *mut c_int = ptr::null_mut();
    let mut acc: *mut CAggAcc = ptr::null_mut();
    // SAFETY: ensures scratch buffers in `pa`'s memory context.
    if !unsafe {
        sift_f2e_pg_cells_ensure_fold_bufs(
            pa,
            need,
            naggs,
            &mut cells,
            &mut acc,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    } {
        return false;
    }

    let mut ncells: c_int = 0;
    for c in 0..v.gran_ncells {
        // SAFETY: interrupt check.
        if unsafe { crate::c_host::sift_host_interrupt_pending() } {
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            let _ = unsafe {
                crate::c_host::sift_host_check_interrupts(
                    sift_abi::SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
        }
        // SAFETY: `c < v.gran_ncells` and `grp` is valid.
        let (grp, passes) = unsafe {
            let grp = pag_group(cd, v.gran_cells, c);
            let passes = (*grp).row_count != 0 && sift_agg_preagg_cell_passes(pb, v.cd, o, grp);
            (grp, passes)
        };
        if !passes {
            continue;
        }
        let mut mult = 1u32;
        if v.scope_mode != SIFT_PSCOPE_NONE {
            // SAFETY: computes scope multiplicity.
            let ok = unsafe { sift_f2e_pg_cells_scope_mult_scale(pa, pb, v.cd, grp, &mut mult) };
            if !ok || mult == 0 {
                continue;
            }
        }
        // SAFETY: computes cell accumulators and scales by scope multiplicity.
        let dst_acc = unsafe { acc.add((ncells as usize) * (naggs as usize)) };
        // SAFETY: `grp` and `dst_acc` are valid.
        let acc_ok = unsafe { cell_acc(pa, pb, cd, gran, v.gran_granule, c, grp, naggs, dst_acc) };
        if !acc_ok {
            return false;
        }
        if v.scope_mode != SIFT_PSCOPE_NONE {
            // SAFETY: scales `dst_acc` by `mult`.
            if !unsafe { sift_f2e_pg_cells_scope_scale(pa, pb, dst_acc, mult) } {
                return false;
            }
        }
        // SAFETY: `ncells < need`.
        unsafe { *cells.add(ncells as usize) = c as c_int };
        ncells += 1;
    }

    let mut set_map: Vec<Option<usize>> = vec![None; naggs.max(0) as usize];
    let mut dist_pool: Vec<DistSetVec> = Vec::new();
    let mut agg_meta: Vec<(u32, c_int, u8)> = Vec::new();
    if v.has_dist {
        agg_meta.reserve(naggs.max(0) as usize);
        for j in 0..naggs {
            let mut ai = CCellsAggInfo::default();
            // SAFETY: `j < naggs`.
            unsafe { sift_f2e_pg_cells_agg_info(pa, pb, j, &mut ai) };
            agg_meta.push((ai.src, ai.idx, ai.dist_kind));
        }
        for j in 0..(naggs as usize) {
            let (src, idx, dk) = agg_meta[j];
            if src != ASRC_DIST && src != ASRC_DIM_DIST {
                continue;
            }
            for p in 0..j {
                if set_map[p].is_some() && agg_meta[p] == (src, idx, dk) {
                    set_map[j] = set_map[p];
                    break;
                }
            }
            if set_map[j].is_none() {
                // SAFETY: reads distinct values for aggregate `j`.
                let Some(ds) =
                    (unsafe { read_dist(pa, pb, &v, cd, gran, cells, ncells, j as c_int) })
                else {
                    return false;
                };
                let pool_idx = dist_pool.len();
                dist_pool.push(ds);
                set_map[j] = Some(pool_idx);
            }
        }
    }

    if v.has_ext {
        let mut dims = [ptr::null(); SIFT_STAR_MAX_DIMS];
        let mut ndims: c_int = 0;
        // SAFETY: opens star dims for one-pass folding.
        if !unsafe { sift_f2e_pg_cells_star_open(pa, dims.as_mut_ptr(), &mut ndims) } {
            return false;
        }
        if ncells == 0 {
            return true;
        }
        let nd = ndims as usize;
        let mut ctx = StarFoldCtx {
            pa,
            pb,
            v: &v,
            cd,
            cells,
            acc,
            sets: &set_map,
            dist_pool: &dist_pool,
            dims,
            ndims: nd,
            naggs: naggs.max(0) as usize,
            out_acc: vec![CAggAcc::default(); VEC_LEN * naggs.max(1) as usize],
            stages: (0..nd).map(|_| StarFoldStage::default()).collect(),
        };
        let mut init_cell = [0i32; VEC_LEN];
        let mut base = 0;
        while base < ncells {
            let chunk = (ncells - base).min(VEC_LEN as c_int) as usize;
            for (r, slot) in init_cell.iter_mut().take(chunk).enumerate() {
                *slot = base + (r as c_int);
            }
            // SAFETY: folds star-expanded cells.
            unsafe { fold_star_stage(&mut ctx, 0, chunk as u16, &init_cell[..chunk], None) };
            base += VEC_LEN as c_int;
        }
        return true;
    }

    // SAFETY: merges cell accumulators into `pa->group`.
    unsafe { sift_agg_preagg_merge_cells(pa, pb, gran, cells, ncells, acc) };
    for (j, slot) in set_map.iter().enumerate().take(naggs as usize) {
        if let Some(pool_idx) = *slot {
            // SAFETY: merges distinct values for aggregate `j`.
            unsafe {
                merge_dist(
                    pa,
                    pb,
                    &v,
                    cd,
                    cells,
                    ncells,
                    j as c_int,
                    &dist_pool[pool_idx],
                )
            };
        }
    }
    true
}
