use super::acc::{
    DistSetVec, cell_acc, cells_flush, dist_flush, dist_put_val, kb_put, kb_reset, merge_cells, merge_dist,
    read_dist,
};
use super::*;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::filter::sift_agg_preagg_fcols_gather_star;
use crate::source::totals::CAggAcc;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::handles::{SiftAggPreagg, SiftPreaggGran};
use sift_abi::HostPreaggBlock;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftGranuleDict, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{VEC_LEN, VEC_WORDS};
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
    pa: *mut SiftAggPreagg,
    pb: *const HostPreaggBlock,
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
    err: Option<SiftError>,
}
fn kb_gather_star(
    ctx: &StarFoldCtx<'_>,
    dim_rows: &[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS],
    row_map: Option<&[u16]>,
    n: u16,
) {
    unsafe {
        let mut gathered = [0u32; VEC_LEN];
        let nu = n as usize;
        let nkeys = ctx.v.nkeys.max(0) as usize;
        let (key_dims, key_types, kb_datas) = (
            opt_slice(ctx.v.key_dim, nkeys),
            opt_slice(ctx.v.key_type, nkeys),
            opt_slice(ctx.v.kb_data, nkeys),
        );
        let (kb_valids, kb_any_nulls) =
            (opt_slice_mut(ctx.v.kb_valid, nkeys), opt_slice_mut(ctx.v.kb_any_null, nkeys));
        for i in 0..nkeys {
            if key_dims[i] != -2 {
                continue;
            }
            let (mut dim, mut slot) = (0 as c_int, 0 as c_int);
            crate::abi_readers::cells_star_key_info(ctx.pa.cast(), i as i32, &mut dim, &mut slot);
            let src_ptr = if let Some(rm) = row_map {
                for r in 0..nu {
                    gathered[r] = dim_rows[dim as usize][rm[r] as usize];
                }
                gathered.as_ptr()
            } else {
                dim_rows[dim as usize].as_ptr()
            };
            kb_valids[i].fill(0);
            crate::abi_readers::star_gather_col(
                ctx.dims[dim as usize], slot, key_types[i] == SVEC_STRVIEW,
                src_ptr, n, kb_datas[i].cast(), kb_valids[i].as_mut_ptr(),
            );
            kb_any_nulls[i] = true;
        }
        if ctx.v.eval_fclause_mask != 0 {
            let mut rows_buf = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
            let rows_ptr = if let Some(rm) = row_map {
                for d in 0..ctx.ndims {
                    for r in 0..nu {
                        rows_buf[d][r] = dim_rows[d][rm[r] as usize];
                    }
                }
                rows_buf.as_ptr()
            } else {
                dim_rows.as_ptr()
            };
            sift_agg_preagg_fcols_gather_star(ctx.v.fc, ctx.pb, ctx.dims.as_ptr(), rows_ptr, n);
        }
    }
}
fn merge_dist_star(
    ctx: &StarFoldCtx<'_>,
    j: c_int,
    sets: &DistSetVec,
    n: u16,
    cell_idx: &[c_int],
    dim_rows: &[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS],
) -> Result<(), SiftError> {
    unsafe {
        let mut ai = CCellsAggInfo::default();
        sift_f2e_pg_cells_agg_info(ctx.pa.cast(), ctx.pb, j, &mut ai);
        let kd = if ai.src == ASRC_DIM_DIST {
            ctx.v.dict.add(ai.idx as usize)
        } else {
            ctx.v.dist_dict.add(j as usize)
        };
        let dtype = if ai.arg_typid == UUIDOID {
            SVEC_UUID
        } else if preagg_dict_dim(ai.dist_kind) {
            SVEC_STRVIEW
        } else {
            SVEC_I64
        };
        let mut row_map = [0u16; VEC_LEN];
        *ctx.v.dvec = crate::common::make_sift_vec(
            ctx.v.ddata.cast(),
            ptr::null_mut(),
            0,
            false,
            true,
            dtype,
            ptr::null(),
        );
        kb_reset(ctx.v, ctx.pb);
        for (m, &cell_val) in cell_idx.iter().enumerate().take(n as usize) {
            let ci = cell_val as usize;
            if sift_pg_base::c::sift_host_interrupt_pending() {
                let _ = sift_pg_base::c::sift_host_check_interrupts(
                    sift_abi::SiftErrBuf::uninit_header().as_mut_ptr(),
                );
            }
            let gcell = opt_slice(ctx.cells, ci + 1)[ci] as u32;
            let grp = pag_group(ctx.cd, ctx.v.gran_cells, gcell);
            for &val in &sets.vals[ci] {
                row_map[*ctx.v.kb_n as usize] = m as u16;
                dist_put_val(ctx.pa.cast_const(), ctx.pb, ctx.v, ctx.cd, kd, ai.dist_kind, val, grp)?;
                if *ctx.v.kb_n == (VEC_LEN as i32) {
                    let kbn = *ctx.v.kb_n as u16;
                    kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn);
                    dist_flush(ctx.pa, ctx.pb, ctx.v, j);
                }
            }
        }
        if *ctx.v.kb_n > 0 {
            let kbn = *ctx.v.kb_n as u16;
            kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn);
            dist_flush(ctx.pa, ctx.pb, ctx.v, j);
        }
        Ok(())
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
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let ea = &mut *arg.cast::<ExpandArg<'_, '_>>();
            if ea.ctx.err.is_some() {
                return;
            }
            let (nm, dim_idx) = (nmatch as usize, ea.dim_idx);
            let mut next_cell = [0i32; VEC_LEN];
            let mut next_rows = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
            let fact_sl = opt_slice(fact_idx, nm);
            let match_sl = opt_slice(match_row, nm);
            for m in 0..nm {
                let fi = fact_sl[m] as usize;
                let mr = match_sl[m];
                next_cell[m] = ea.cell_idx[fi];
                if let Some(dr) = ea.dim_rows {
                    for p in 0..dim_idx {
                        next_rows[p][m] = dr[p][fi];
                    }
                }
                next_rows[dim_idx][m] = mr;
            }
            let res = fold_star_stage(
                ea.ctx,
                dim_idx + 1,
                nmatch as u16,
                &next_cell[..nm],
                Some(&next_rows),
            );
            ea.ctx.err = res.err();
        }
    })
}
fn fold_star_stage(
    ctx: &mut StarFoldCtx<'_>,
    dim_idx: usize,
    n: u16,
    cell_idx: &[c_int],
    dim_rows: Option<&[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS]>,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n as usize;
        if dim_idx == ctx.ndims {
            let Some(dr) = dim_rows else {
                return Ok(());
            };
            kb_reset(ctx.v, ctx.pb);
            for (m, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                let ci = cell_val as usize;
                let gcell = opt_slice(ctx.cells, ci + 1)[ci] as u32;
                let grp = pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                kb_put(ctx.pa.cast_const(), ctx.pb, ctx.v, ctx.cd, grp)?;
                sift_pg_base::guard::copy_opt(
                    ctx.acc.add(ci * ctx.naggs),
                    ctx.out_acc.as_mut_ptr().add(m * ctx.naggs),
                    ctx.naggs,
                );
            }
            kb_gather_star(ctx, dr, None, n);
            cells_flush(ctx.pa, ctx.pb, ctx.v, ctx.out_acc.as_ptr());
            for j in 0..ctx.naggs {
                if let Some(pool_idx) = ctx.sets[j] {
                    merge_dist_star(ctx, j as i32, &ctx.dist_pool[pool_idx], n, cell_idx, dr)?;
                }
            }
            return Ok(());
        }
        let mut mode = 0u32;
        let mut nkeys: c_int = 0;
        let mut key_dims = [0i32; SIFT_STAR_MAX_KEYS];
        sift_f2e_pg_cells_star_dim_info(
            ctx.pa.cast(), ctx.pb, dim_idx as i32, &mut mode, &mut nkeys, key_dims.as_mut_ptr(),
        );
        if mode == SAGG_J_RANGE_SMALL
            && nkeys == 1
            && ctx.cd.dim_kind[key_dims[0] as usize] == SIFT_PDIM_DATE_MONTH
        {
            let d = key_dims[0];
            let sd = ctx.dims[dim_idx];
            if !sift_agg_preagg_range_month_aligned(sd.cast()) {
                return Ok(());
            }
            for r in 0..nu {
                let ci = cell_idx[r] as usize;
                let gcell = opt_slice(ctx.cells, ci + 1)[ci] as u32;
                let gr = &*pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                if ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                    continue;
                }
                let mut rows_out = [0u32; VEC_LEN];
                let mut nrows = 0u32;
                let ok = {
                    let mid = sift_agg_preagg_cell_month(ctx.cd, gr, d);
                    sift_agg_preagg_month_cell_matches(
                        sd.cast(),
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
                fold_star_stage(
                    ctx,
                    dim_idx + 1,
                    nrows as u16,
                    &next_cell[..nr],
                    Some(&next_rows),
                )?;
            }
            return Ok(());
        }
        let mut active = [0u64; VEC_WORDS];
        for r in 0..nu {
            active[r >> 6] |= 1u64 << (r & 63);
        }
        let mut kvecs = [crate::common::make_sift_vec(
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
                    let codes_ptr: *mut u32 = st.kdata[k].as_mut_ptr().cast();
                    let codes_sl = opt_slice_mut(codes_ptr, nu);
                    let gd = &opt_slice(ctx.v.dict, d + 1)[d].d;
                    for (r, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                        let ci = cell_val as usize;
                        let gcell = opt_slice(ctx.cells, ci + 1)[ci] as u32;
                        let gr = &*pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                        let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
                        if !is_null {
                            codes_sl[r] = dict_code(gr.keys[d], gd);
                            st.kvalid[k][r >> 6] |= 1u64 << (r & 63);
                        } else {
                            codes_sl[r] = gd.n;
                        }
                        any_null |= is_null;
                    }
                    (
                        codes_ptr.cast(),
                        SVEC_DICT32,
                        (gd as *const CSiftGranuleDict).cast(),
                    )
                } else {
                    for (r, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                        let ci = cell_val as usize;
                        let gcell = opt_slice(ctx.cells, ci + 1)[ci] as u32;
                        let gr = &*pag_group(ctx.cd, ctx.v.gran_cells, gcell);
                        let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
                        if !is_null {
                            st.kdata[k][r] = gr.keys[d];
                            st.kvalid[k][r >> 6] |= 1u64 << (r & 63);
                        }
                        any_null |= is_null;
                    }
                    (st.kdata[k].as_mut_ptr().cast(), SVEC_I64, ptr::null())
                };
                kvecs[k] = crate::common::make_sift_vec(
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
        sift_f2e_pg_cells_star_expand_all(
            dim_ptr,
            n,
            active.as_ptr(),
            nkeys,
            kvecs.as_ptr(),
            star_expand_cb,
            (&mut ea as *mut ExpandArg<'_, '_>).cast(),
        );
        ctx.err.take().map_or(Ok(()), Err)
    }
}
pub(crate) unsafe fn sift_agg_preagg_fold_cells(
    pa: *mut c_void,
    pb: *const HostPreaggBlock,
    o: *const CSiftF2GranOffer,
    gran: *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let mut v = CPreaggCellsView::default();
        sift_f2e_pg_cells_view(pa, pb, gran, &mut v);
        if v.gran_pruned_all {
            return Ok(true);
        }
        if !v.gran_soa.is_null() {
            return Ok(sift_agg_preagg_fold_soa(pa, pb, o, v.gran_soa.cast()));
        }
        let cd = &*v.cd;
        let naggs = v.naggs;
        let need = v.gran_ncells.max(1);
        let mut cells = ptr::null_mut();
        let mut acc = ptr::null_mut();
        if !sift_f2e_pg_cells_ensure_fold_bufs(pa, need, naggs, &mut cells, &mut acc) {
            return Ok(false);
        }
        let pa_t: *mut SiftAggPreagg = pa.cast();
        let gran_t: *const SiftPreaggGran = gran.cast();
        let cells_mu: *mut MaybeUninit<c_int> = cells.cast();
        let cells_sl = opt_slice_mut(cells_mu, need as usize);
        let mut ncells: c_int = 0;
        for c in 0..v.gran_ncells {
            if sift_pg_base::c::sift_host_interrupt_pending() {
                let _ = sift_pg_base::c::sift_host_check_interrupts(
                    sift_abi::SiftErrBuf::uninit_header().as_mut_ptr(),
                );
            }
            let grp = pag_group(cd, v.gran_cells, c);
            let gr = &*grp;
            if gr.row_count == 0 || !sift_agg_preagg_cell_passes(pb, v.cd, &*o, grp) {
                continue;
            }
            let mut mult = 1u32;
            if v.scope_mode != SIFT_PSCOPE_NONE {
                let ok = sift_f2e_pg_cells_scope_mult_scale(pa, pb, v.cd, grp, &mut mult);
                if !ok || mult == 0 {
                    continue;
                }
            }
            let dst_acc = acc.add((ncells as usize) * (naggs as usize));
            if !cell_acc(pa_t.cast_const(), pb, cd, gran_t, v.gran_granule, c, grp, naggs, dst_acc) {
                return Ok(false);
            }
            if v.scope_mode != SIFT_PSCOPE_NONE && !sift_f2e_pg_cells_scope_scale(pa, pb, dst_acc, mult) {
                return Ok(false);
            }
            cells_sl[ncells as usize].write(c as i32);
            ncells += 1;
        }
        let mut set_map: Vec<Option<usize>> = vec![None; naggs.max(0) as usize];
        let mut dist_pool: Vec<DistSetVec> = Vec::new();
        let mut agg_meta: Vec<(u32, c_int, u8)> = Vec::new();
        if v.has_dist {
            agg_meta.reserve(naggs.max(0) as usize);
            for j in 0..naggs {
                let mut ai = CCellsAggInfo::default();
                sift_f2e_pg_cells_agg_info(pa, pb, j, &mut ai);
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
                    let Some(ds) = read_dist(pa_t.cast_const(), pb, &v, cd, gran_t, cells, ncells, j as i32) else {
                        return Ok(false);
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
            if !sift_f2e_pg_cells_star_open(pa, dims.as_mut_ptr(), &mut ndims) {
                return Ok(false);
            }
            if ncells == 0 {
                return Ok(true);
            }
            let nd = ndims as usize;
            let mut ctx = StarFoldCtx {
                pa: pa_t,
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
                err: None,
            };
            let mut init_cell = [0i32; VEC_LEN];
            for base in (0..ncells).step_by(VEC_LEN) {
                let chunk = (ncells - base).min(VEC_LEN as i32) as usize;
                for (r, slot) in init_cell.iter_mut().take(chunk).enumerate() {
                    *slot = base + (r as i32);
                }
                fold_star_stage(&mut ctx, 0, chunk as u16, &init_cell[..chunk], None)?;
            }
            return Ok(true);
        }
        merge_cells(pa_t, pb, gran_t, cells, ncells, acc)?;
        for (j, slot) in set_map.iter().enumerate().take(naggs as usize) {
            if let Some(pool_idx) = *slot {
                merge_dist(pa_t, pb, &v, cd, cells, ncells, j as i32, &dist_pool[pool_idx])?;
            }
        }
        Ok(true)
    }
}
