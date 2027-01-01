use super::acc::{
    DistSetVec, cell_acc, cells_flush, dist_flush, dist_put_val, kb_put, kb_reset, merge_cells, merge_dist, read_dist,
};
use super::*;
use crate::preagg::elem::range::{month_days, whole_months};
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PDIM_DICT32};
use crate::preagg::filter::sift_agg_preagg_fcols_gather_star;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::HostPreaggBlock;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftAggPreagg;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftGranuleDict, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW, SVEC_UUID};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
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
    stored: PreaggCells<'a>,
    cells: &'a [c_int],
    acc: &'a [Acc],
    sets: &'a [Option<usize>],
    dist_pool: &'a [DistSetVec],
    dims: [*const c_void; SIFT_STAR_MAX_DIMS],
    ndims: usize,
    naggs: usize,
    out_acc: Vec<Acc>,
    stages: Vec<StarFoldStage>,
    err: Option<SiftError>,
}
fn kb_gather_star(
    ctx: &StarFoldCtx<'_>,
    dim_rows: &[[u32; VEC_LEN]; SIFT_STAR_MAX_DIMS],
    row_map: Option<&[u16]>,
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        let mut gathered = [0u32; VEC_LEN];
        let nu = n as usize;
        let nkeys = ctx.v.nkeys.max(0) as usize;
        let (key_dims, key_types, kb_datas) =
            (opt_slice(ctx.v.key_dim, nkeys), opt_slice(ctx.v.key_type, nkeys), opt_slice(ctx.v.kb_data, nkeys));
        let (kb_valids, kb_any_nulls) = (opt_slice_mut(ctx.v.kb_valid, nkeys), opt_slice_mut(ctx.v.kb_any_null, nkeys));
        for i in 0..nkeys {
            if key_dims[i] != -2 {
                continue;
            }
            let spec = (*ctx.pa.cast::<crate::preagg::core::abi::CSiftAggPreagg>()).spec;
            let key = &(&*spec).keys[i];
            let (dim, slot) = (key.dim, key.slot);
            let rows = if let Some(rm) = row_map {
                for r in 0..nu {
                    gathered[r] = dim_rows[dim as usize][rm[r] as usize];
                }
                &gathered[..nu]
            } else {
                &dim_rows[dim as usize][..nu]
            };
            let data = sift_pg_agg_abi::svec_typed::SvecMut::from_raw(key_types[i], kb_datas[i].cast(), nu)?;
            crate::abi_readers::star_gather_col(&*ctx.dims[dim as usize].cast(), slot, rows, data, &mut kb_valids[i])?;
            kb_any_nulls[i] = true;
        }
        if ctx.v.eval_fclause_mask != 0
            && let Some(fc) = ctx.v.fc.as_mut()
        {
            let mut rows_buf = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
            let rows_ptr = if let Some(rm) = row_map {
                for d in 0..ctx.ndims {
                    for r in 0..nu {
                        rows_buf[d][r] = dim_rows[d][rm[r] as usize];
                    }
                }
                &rows_buf
            } else {
                dim_rows
            };
            sift_agg_preagg_fcols_gather_star(fc, &*ctx.pb, |i| &*ctx.dims[i].cast(), rows_ptr, n)?;
        }
        Ok(())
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
        let kd =
            if ai.src == ASRC_DIM_DIST { ctx.v.dict.add(ai.idx as usize) } else { ctx.v.dist_dict.add(j as usize) };
        let dtype = if ai.arg_typid == UUIDOID {
            SVEC_UUID
        } else if preagg_dict_dim(ai.dist_kind) {
            SVEC_STRVIEW
        } else {
            SVEC_I64
        };
        let mut row_map = [0u16; VEC_LEN];
        *ctx.v.dvec =
            crate::common::make_sift_vec(ctx.v.ddata.cast(), ptr::null_mut(), 0, false, true, dtype, ptr::null())?;
        kb_reset(ctx.v, &*ctx.pb)?;
        for (m, &cell_val) in cell_idx.iter().enumerate().take(n as usize) {
            let ci = cell_val as usize;
            sift_pg_base::pg::error::check_interrupts()?;
            let gcell = ctx.cells[ci] as u32;
            let grp = ctx.stored.get(gcell).header();
            for &val in &sets.vals[ci] {
                row_map[*ctx.v.kb_n as usize] = m as u16;
                dist_put_val(&*ctx.pb, ctx.v, ctx.cd, kd.as_ref(), ai.dist_kind, val, grp)?;
                if *ctx.v.kb_n == (VEC_LEN as i32) {
                    let kbn = *ctx.v.kb_n as u16;
                    kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn)?;
                    dist_flush(&*ctx.pa, &*ctx.pb, ctx.v, j)?;
                }
            }
        }
        if *ctx.v.kb_n > 0 {
            let kbn = *ctx.v.kb_n as u16;
            kb_gather_star(ctx, dim_rows, Some(&row_map[..kbn as usize]), kbn)?;
            dist_flush(&*ctx.pa, &*ctx.pb, ctx.v, j)?;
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
unsafe extern "C" fn star_expand_cb(arg: *mut c_void, nmatch: u32, fact_idx: *const u16, match_row: *const u32) {
    sift_pg_base::ffi_catch_keep!((), {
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
            let res = fold_star_stage(ea.ctx, dim_idx + 1, nmatch as u16, &next_cell[..nm], Some(&next_rows));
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
            kb_reset(ctx.v, &*ctx.pb)?;
            for (m, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                let ci = cell_val as usize;
                let gcell = ctx.cells[ci] as u32;
                let grp = ctx.stored.get(gcell).header();
                kb_put(&*ctx.pb, ctx.v, ctx.cd, grp)?;
                let width = ctx.naggs;
                ctx.out_acc[m * width..(m + 1) * width].copy_from_slice(&ctx.acc[ci * width..(ci + 1) * width]);
            }
            kb_gather_star(ctx, dr, None, n)?;
            cells_flush(&*ctx.pa, &*ctx.pb, ctx.v, &ctx.out_acc)?;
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
        sift_f2e_pg_cells_star_dim_info(ctx.pa.cast(), ctx.pb, dim_idx as i32, &mut mode, &mut nkeys, &mut key_dims);
        if mode == SAGG_J_RANGE_SMALL && nkeys == 1 && ctx.cd.dim_kind[key_dims[0] as usize] == SIFT_PDIM_DATE_MONTH {
            let d = key_dims[0];
            let sd = ctx.dims[dim_idx];
            let Some(dim) = sd
                .cast::<sift_pg_agg_abi::plan_star::CSiftStarDim>()
                .as_ref()
                .map(StarDimView::new)
                .filter(|&dim| whole_months(dim))
            else {
                return Ok(());
            };
            for r in 0..nu {
                let ci = cell_idx[r] as usize;
                let gcell = ctx.cells[ci] as u32;
                let gr = &*ctx.stored.get(gcell).header();
                if ((gr.dim_null_mask >> (d as u32)) & 1) != 0 {
                    continue;
                }
                let month = sift_agg_preagg_cell_month(ctx.cd, gr, d);
                let (lo, hi) = month_days(month);
                let matches: Vec<u32> = dim.periods().filter(|p| p.covers(lo, hi)).map(|p| p.row + 1).collect();
                let next_cell = [cell_idx[r]; VEC_LEN];
                let mut next_rows = [[0u32; VEC_LEN]; SIFT_STAR_MAX_DIMS];
                if let Some(dr) = dim_rows {
                    (0..dim_idx).for_each(|p| next_rows[p] = [dr[p][r]; VEC_LEN]);
                }
                for rows in matches.chunks(VEC_LEN) {
                    next_rows[dim_idx][..rows.len()].copy_from_slice(rows);
                    fold_star_stage(ctx, dim_idx + 1, rows.len() as u16, &next_cell[..rows.len()], Some(&next_rows))?;
                }
            }
            return Ok(());
        }
        let mut active = [0u64; VEC_WORDS];
        for r in 0..nu {
            active[r >> 6] |= 1u64 << (r & 63);
        }
        let mut kvecs = [CSiftVec::default(); SIFT_STAR_MAX_KEYS];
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
                        let gcell = ctx.cells[ci] as u32;
                        let gr = &*ctx.stored.get(gcell).header();
                        let is_null = ((gr.dim_null_mask >> (d as u32)) & 1) != 0;
                        if !is_null {
                            codes_sl[r] = dict_code(gr.keys[d], gd)?;
                            st.kvalid[k][r >> 6] |= 1u64 << (r & 63);
                        } else {
                            codes_sl[r] = gd.n;
                        }
                        any_null |= is_null;
                    }
                    (codes_ptr.cast(), SVEC_DICT32, (gd as *const CSiftGranuleDict).cast())
                } else {
                    for (r, &cell_val) in cell_idx.iter().enumerate().take(nu) {
                        let ci = cell_val as usize;
                        let gcell = ctx.cells[ci] as u32;
                        let gr = &*ctx.stored.get(gcell).header();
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
                    if any_null { st.kvalid[k].as_mut_ptr() } else { ptr::null_mut() },
                    n,
                    !any_null,
                    true,
                    vtype,
                    dict_ptr,
                )?;
            }
        }
        let dim_ptr = ctx.dims[dim_idx];
        let mut ea = ExpandArg { ctx, dim_idx, cell_idx, dim_rows };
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
    state: &SiftAggPreagg,
    pb: &HostPreaggBlock,
    o: &GranuleOffer<'_>,
    gran: &CPreaggGran,
    excluded: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let bind = &*pb.as_ptr().cast::<crate::preagg::core::abi::CPartBind>();
        let v = CPreaggCellsView::new(state, bind);
        let pa = state.as_ptr().cast();
        if let Some(soa) = gran.soa.cast::<crate::preagg::soa::CSiftPreaggSoaGran>().as_ref() {
            return sift_agg_preagg_fold_soa(state, pb, &v, o, soa);
        }
        let cd = &*v.cd;
        let naggs = v.naggs;
        let need = (gran.ncells + u32::from(bind.map_dim == 0)).max(1);
        let mut cells = ptr::null_mut();
        let mut acc = ptr::null_mut();
        sift_f2e_pg_cells_ensure_fold_bufs(pa, need, naggs, &mut cells, &mut acc)?;
        let pa_t: *mut SiftAggPreagg = pa.cast();
        let stored = PreaggCells::new(gran, cd);
        let cells_mu: *mut MaybeUninit<c_int> = cells.cast();
        let cells_sl = opt_slice_mut(cells_mu, need as usize);
        let mut ncells: c_int = 0;
        for c in 0..gran.ncells {
            sift_pg_base::pg::error::check_interrupts()?;
            let cell = stored.get(c);
            let grp = cell.header();
            if grp.row_count == 0 || !sift_agg_preagg_cell_passes(pb, cd, o, grp)? {
                continue;
            }
            if bind.map_dim >= 0 {
                let dst = acc.add(ncells as usize * naggs as usize);
                for j in 0..naggs as usize {
                    dst.add(j).write(Acc::default());
                }
                let output = opt_slice_mut(dst, naggs as usize);
                use crate::preagg::map::MapCell;
                match crate::preagg::map::map_cell(&*v.spec.cast(), bind, cell, output)? {
                    MapCell::Invalid => return Ok(false),
                    MapCell::Skip => continue,
                    MapCell::Matched => {
                        cells_sl[ncells as usize].write(c as i32);
                        ncells += 1;
                        continue;
                    }
                }
            }
            let mut mult = 1u32;
            if v.scope_mode != SIFT_PSCOPE_NONE {
                let ok = sift_f2e_pg_cells_scope_mult_scale(pa, pb.as_ptr(), v.cd, grp, &mut mult);
                if !ok || mult == 0 {
                    continue;
                }
            }
            let dst_acc = acc.add((ncells as usize) * (naggs as usize));
            if !cell_acc(state, pb, cd, gran, gran.granule, c, cell, opt_slice_mut(dst_acc.cast(), naggs as usize))? {
                return Ok(false);
            }
            if v.scope_mode != SIFT_PSCOPE_NONE && !sift_f2e_pg_cells_scope_scale(pa, pb.as_ptr(), dst_acc, mult) {
                return Ok(false);
            }
            cells_sl[ncells as usize].write(c as i32);
            ncells += 1;
        }
        if bind.map_dim == 0 {
            let out = acc.add(ncells as usize * naggs as usize);
            for j in 0..naggs as usize {
                out.add(j).write(Acc::default());
            }
            crate::abi_readers::map_counts(
                &*v.spec.cast(),
                u64::from(o.granule_rows().saturating_sub(excluded)),
                opt_slice_mut(out, naggs as usize),
            );
            cells_sl[ncells as usize].write(-1);
            ncells += 1;
        }
        let cells = opt_slice(cells, ncells as usize);
        let acc = opt_slice(acc, cells.len() * naggs as usize);
        if bind.map_dim >= 0 {
            merge_cells(state, pb, &v, stored, cells, acc)?;
            return Ok(true);
        }
        let mut set_map: Vec<Option<usize>> = vec![None; naggs.max(0) as usize];
        let mut dist_pool: Vec<DistSetVec> = Vec::new();
        let mut agg_meta: Vec<(u32, c_int, u8)> = Vec::new();
        if v.has_dist {
            agg_meta.reserve(naggs.max(0) as usize);
            for j in 0..naggs {
                let mut ai = CCellsAggInfo::default();
                sift_f2e_pg_cells_agg_info(pa, pb.as_ptr(), j, &mut ai);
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
                    let Some(ds) = read_dist(state, pb, &v, stored, cells, j as i32)? else {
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
                pb: pb.as_ptr(),
                v: &v,
                cd,
                stored,
                cells,
                acc,
                sets: &set_map,
                dist_pool: &dist_pool,
                dims,
                ndims: nd,
                naggs: naggs.max(0) as usize,
                out_acc: vec![Acc::default(); VEC_LEN * naggs.max(1) as usize],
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
        merge_cells(state, pb, &v, stored, cells, acc)?;
        for (j, slot) in set_map.iter().enumerate().take(naggs as usize) {
            if let Some(pool_idx) = *slot {
                merge_dist(&*pa_t, pb, &v, stored, cells, j as i32, &dist_pool[pool_idx])?;
            }
        }
        Ok(true)
    }
}
