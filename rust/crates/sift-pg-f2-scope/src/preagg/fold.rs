use super::distinct::SiftDictEnc;
use super::plan::{SiftColIn, SiftPreaggPlan};
use super::soa_pack::SiftPreaggSketchSpec;
use crate::c::CAbiHost;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{host_alloc_bytes, part_buf_append};
use crate::shared::{CPreaggBudget, SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, StreamFoldState, StreamFoldStep, fold_cube_granule,
    is_fact_rollup,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::wire::PreaggSketchSpec;
#[inline]
fn c_sketch_to_rust(s: SiftPreaggSketchSpec) -> PreaggSketchSpec {
    PreaggSketchSpec {
        leaf: s.leaf,
        kind: s.kind,
        k: s.k,
        pad: s.pad,
    }
}
#[inline]
fn plan_packed_distinct(plan: &SiftPreaggPlan) -> bool {
    plan.packed_distinct
}
#[inline]
fn plan_extrema_counts(plan: &SiftPreaggPlan) -> bool {
    plan.extrema_counts
}
#[inline]
fn plan_keep_rollups(plan: &SiftPreaggPlan) -> u64 {
    plan.keep_rollups
}
unsafe fn borrow_dicts<'a>(
    dicts: &[*const SiftDictEnc],
    ncols: usize,
) -> Vec<Option<Vec<&'a [u8]>>> {
    unsafe {
        if dicts.is_empty() || ncols == 0 {
            return vec![None; ncols];
        }
        let ptrs = dicts;
        ptrs.iter()
            .map(|&dp| {
                if dp.is_null() {
                    return None;
                }
                let d = &*dp;
                let n = d.n as usize;
                if n == 0 || d.p.is_null() || d.len.is_null() {
                    return Some(Vec::new());
                }
                let (ps, ls) = (
                    opt_slice(d.p.cast_const(), n),
                    opt_slice(d.len.cast_const(), n),
                );
                let mut entries = Vec::with_capacity(n);
                for i in 0..n {
                    let len = ls[i] as usize;
                    let bytes = if len == 0 || ps[i].is_null() {
                        &[][..]
                    } else {
                        opt_slice(ps[i].cast::<u8>(), len)
                    };
                    entries.push(bytes);
                }
                Some(entries)
            })
            .collect()
    }
}
unsafe fn borrow_cols<'a>(cols: *const SiftColIn, ncols: usize, nrows: usize) -> Vec<FoldCol<'a>> {
    unsafe {
        if cols.is_null() || ncols == 0 {
            return Vec::new();
        }
        let cslice = opt_slice(cols, ncols);
        let mut out = Vec::with_capacity(ncols);
        for c in cslice {
            let col_n = if c.group1 == 0 {
                nrows
            } else {
                let pidx = usize::from(c.group1 - 1);
                if pidx < ncols && !cslice[pidx].eoff.is_null() {
                    let peoff = opt_slice(cslice[pidx].eoff, nrows + 1);
                    (peoff[nrows] - peoff[0]) as usize
                } else {
                    0
                }
            };
            let (i_sl, f_sl, s_vec, isnull_sl, tag_sl, eoff_sl, dcode_sl) = {
                let i_sl = if c.i.is_null() {
                    &[][..]
                } else {
                    opt_slice(c.i, col_n)
                };
                let f_sl = if c.f.is_null() {
                    &[][..]
                } else {
                    opt_slice(c.f, col_n)
                };
                let isnull_sl = (!c.isnull.is_null()).then(|| opt_slice(c.isnull, col_n));
                let tag_sl = (!c.tag.is_null()).then(|| opt_slice(c.tag, col_n));
                let eoff_sl = (!c.eoff.is_null()).then(|| opt_slice(c.eoff, nrows + 1));
                let dcode_sl = (!c.dcode.is_null()).then(|| opt_slice(c.dcode, col_n));
                let s_vec = if !c.s.is_null() && !c.slen.is_null() {
                    let ps = opt_slice(c.s, col_n);
                    let ls = opt_slice(c.slen, col_n);
                    let mut sv = Vec::with_capacity(col_n);
                    for r in 0..col_n {
                        let is_n = isnull_sl.is_some_and(|n| n[r]);
                        let len = if is_n { 0 } else { ls[r] as usize };
                        let b = if len == 0 || ps[r].is_null() {
                            &[][..]
                        } else {
                            opt_slice(ps[r].cast::<u8>(), len)
                        };
                        sv.push(b);
                    }
                    Some(sv)
                } else {
                    None
                };
                (i_sl, f_sl, s_vec, isnull_sl, tag_sl, eoff_sl, dcode_sl)
            };
            out.push(FoldCol {
                kind: c.kind,
                scale: c.scale,
                group1: c.group1,
                i: i_sl,
                f: f_sl,
                s: s_vec,
                isnull: isnull_sl,
                tag: tag_sl,
                eoff: eoff_sl,
                dcode: dcode_sl,
            });
        }
        out
    }
}
#[derive(Debug)]
pub struct SiftRsPreaggV2CubeGranuleArgs<'a0, 'a1, 'a2> {
    pub cd: *const SiftPreaggCubeDesc,
    pub sketches: *const SiftPreaggSketchSpec,
    pub cols: *const SiftColIn,
    pub ncols: c_int,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub plan: &'a0 SiftPreaggPlan,
    pub budget: *mut CPreaggBudget,
    pub nan_next: *const u8,
    pub cells: *mut SiftPartBuf,
    pub dist: *mut SiftPartBuf,
    pub ncells_out: *mut u32,
    pub cflags_out: *mut u8,
    pub probes_out: &'a1 mut u64,
    pub ok_out: &'a2 mut bool,
}
pub unsafe fn sift_rs_preagg_v2_cube_granule(
    SiftRsPreaggV2CubeGranuleArgs {
        cd,
        sketches,
        cols,
        ncols,
        nrows,
        dicts,
        selected,
        plan,
        budget,
        nan_next,
        cells,
        dist,
        ncells_out,
        cflags_out,
        probes_out,
        ok_out,
    }: SiftRsPreaggV2CubeGranuleArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cd_r, sk_r, cols_r, dict_storage, sel_opt, opts, unfolded, slack, dist_base) = {
            let (cd_ref, plan_ref, bud_ref) = (&*cd, plan, &*budget);
            let nc = ncols.max(0) as usize;
            let nr = nrows.max(0) as usize;
            let cd_r = *cd_ref;
            let nsk = usize::from(cd_r.nsketches);
            let sk_r: Vec<PreaggSketchSpec> = if nsk > 0 && !sketches.is_null() {
                opt_slice(sketches, nsk)
                    .iter()
                    .copied()
                    .map(c_sketch_to_rust)
                    .collect()
            } else {
                Vec::new()
            };
            let plan_ncubes = plan_ref.ncubes.max(0) as usize;
            let plan_cubes = &plan_ref.cube[..plan_ncubes];
            let base_ptr = plan_ref.cube.as_ptr();
            let keep_rollup = if cd >= base_ptr && cd < base_ptr.add(plan_ncubes) {
                let k = cd.offset_from(base_ptr) as u64;
                ((plan_keep_rollups(plan_ref) >> k) & 1) != 0
            } else {
                false
            };
            let mut nn = [0u8; 4];
            if !nan_next.is_null() {
                nn.copy_from_slice(opt_slice(nan_next, 4));
            }
            let opts = FoldCubeOpts {
                packed_distinct: plan_packed_distinct(plan_ref),
                extrema_counts: plan_extrema_counts(plan_ref),
                fact_rollup: is_fact_rollup(plan_cubes, &cd_r),
                keep_rollup,
                nan_next: nn,
            };
            let cols_r = borrow_cols(cols, nc, nr);
            let dict_storage = borrow_dicts(opt_slice(dicts, nc), nc);
            let sel_opt = (!selected.is_null()).then(|| opt_slice(selected, nr));
            let dist_base = (*dist).len as u32;
            (
                cd_r,
                sk_r,
                cols_r,
                dict_storage,
                sel_opt,
                opts,
                bud_ref.unfolded,
                bud_ref.slack,
                dist_base,
            )
        };
        let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
            .iter()
            .map(|o| o.as_deref().map(|entries| FoldDict { entries }))
            .collect();
        let (mut unfolded_mut, mut cells_bytes) = (unfolded, Vec::new());
        let (mut dist_bytes, mut probes) = (Vec::new(), 0u64);
        let res = fold_cube_granule(
            &CAbiHost,
            &cd_r,
            &sk_r,
            &cols_r,
            nrows.max(0) as usize,
            &dict_views,
            sel_opt,
            opts,
            &mut unfolded_mut,
            slack,
            &mut cells_bytes,
            &mut dist_bytes,
            dist_base,
            &mut probes,
        );
        {
            (*budget).unfolded = unfolded_mut;
            *probes_out = probes;
            if let Some((nc, cf)) = res {
                if !cells_bytes.is_empty() && !part_buf_append(&mut *cells, &cells_bytes) {
                    *ok_out = false;
                    return Ok(());
                }
                if !dist_bytes.is_empty() && !part_buf_append(&mut *dist, &dist_bytes) {
                    *ok_out = false;
                    return Ok(());
                }
                *ncells_out = nc;
                *cflags_out |= cf;
                *ok_out = true;
            } else {
                *ok_out = false;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_stream_new(
    plan: *const SiftPreaggPlan,
    nan_next: *const u8,
    out_handle: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let state = {
            let p = &*plan;
            let ncubes = p.ncubes.max(0) as usize;
            let cubes = &p.cube[..ncubes];
            let sketches: Vec<Vec<PreaggSketchSpec>> = (0..ncubes)
                .map(|k| {
                    let nsk = usize::from(cubes[k].nsketches);
                    p.sketches[k][..nsk]
                        .iter()
                        .copied()
                        .map(c_sketch_to_rust)
                        .collect()
                })
                .collect();
            let mut nn = [0u8; 4];
            if !nan_next.is_null() {
                nn.copy_from_slice(opt_slice(nan_next, 4));
            }
            StreamFoldState::new(
                cubes,
                &sketches,
                p.ncols.max(0) as usize,
                plan_packed_distinct(p),
                plan_extrema_counts(p),
                plan_keep_rollups(p),
                nn,
            )
        };
        let boxed = Box::into_raw(Box::new(state)).cast::<c_void>();
        *out_handle = boxed;
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_stream_free(handle: *mut StreamFoldState) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) };
    }
}
unsafe fn with_stream_inputs<R>(
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    f: impl FnOnce(&[FoldCol<'_>], &[Option<FoldDict<'_>>], Option<&[bool]>, usize) -> R,
) -> R {
    let nc = ncols.max(0) as usize;
    let nr = nrows.max(0) as usize;
    let (cols_r, dict_storage, sel_opt) = unsafe {
        (
            borrow_cols(cols, nc, nr),
            borrow_dicts(opt_slice(dicts, nc), nc),
            (!selected.is_null()).then(|| opt_slice(selected, nr)),
        )
    };
    let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
        .iter()
        .map(|o| o.as_deref().map(|entries| FoldDict { entries }))
        .collect();
    f(&cols_r, &dict_views, sel_opt, nr)
}
#[derive(Debug)]
pub struct SiftRsPreaggStreamBeginGranuleArgs<'a0> {
    pub handle: *mut StreamFoldState,
    pub cols: *const SiftColIn,
    pub ncols: c_int,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub member_rows_out: *mut u64,
    pub ok_out: &'a0 mut bool,
}
pub unsafe fn sift_rs_preagg_stream_begin_granule(
    SiftRsPreaggStreamBeginGranuleArgs {
        handle,
        cols,
        ncols,
        nrows,
        dicts,
        selected,
        member_rows_out,
        ok_out,
    }: SiftRsPreaggStreamBeginGranuleArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        let ok = with_stream_inputs(cols, ncols, nrows, dicts, selected, |cr, dv, sel, nr| {
            st.begin_granule(cr, nr, dv, sel)
        });
        sift_pg_base::guard::write_opt(member_rows_out, st.member_rows);
        *ok_out = ok;
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggStreamFoldRowsArgs<'a0, 'a1, 'a2> {
    pub handle: *mut StreamFoldState,
    pub cols: *const SiftColIn,
    pub ncols: c_int,
    pub start_row: c_int,
    pub nrows: c_int,
    pub dicts: *const *const SiftDictEnc,
    pub selected: *const bool,
    pub cap: u64,
    pub can_spill: bool,
    pub rows_out: *mut u64,
    pub next_row_out: &'a0 mut c_int,
    pub status_out: &'a1 mut c_int,
    pub probes_out: &'a2 mut u64,
}
pub unsafe fn sift_rs_preagg_stream_fold_rows(
    SiftRsPreaggStreamFoldRowsArgs {
        handle,
        cols,
        ncols,
        start_row,
        nrows,
        dicts,
        selected,
        cap,
        can_spill,
        rows_out,
        next_row_out,
        status_out,
        probes_out,
    }: SiftRsPreaggStreamFoldRowsArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        let sr = start_row.max(0) as usize;
        let step = with_stream_inputs(cols, ncols, nrows, dicts, selected, |cr, dv, sel, nr| {
            st.fold_granule_rows(&CAbiHost, cr, dv, sr, nr, sel, cap, can_spill)
        });
        *probes_out = st.take_probes();
        sift_pg_base::guard::write_opt(rows_out, st.rows);
        match step {
            StreamFoldStep::Done => {
                *next_row_out = nrows;
                *status_out = 0;
            }
            StreamFoldStep::NeedSpill { next_row } => {
                *next_row_out = next_row as i32;
                *status_out = 1;
            }
            StreamFoldStep::ExceededCap => {
                *next_row_out = start_row;
                *status_out = 2;
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_stream_end_granule(
    handle: *mut StreamFoldState,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        *ok_out = st.end_granule();
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggStreamEmitRunArgs {
    pub handle: *mut StreamFoldState,
    pub ncubes: c_int,
    pub budget: *mut CPreaggBudget,
    pub cells_bufs: *mut SiftPartBuf,
    pub dist_buf: *mut SiftPartBuf,
    pub first_ncells_out: *mut u32,
    pub cube_flags_out: *mut u8,
    pub cube_elems_out: *mut u64,
    pub reset_after: bool,
}
pub unsafe fn sift_rs_preagg_stream_emit_run(
    SiftRsPreaggStreamEmitRunArgs {
        handle,
        ncubes,
        budget,
        cells_bufs,
        dist_buf,
        first_ncells_out,
        cube_flags_out,
        cube_elems_out,
        reset_after,
    }: SiftRsPreaggStreamEmitRunArgs,
) -> Result<(), sift_host::SiftError> {
    let nc = ncubes.max(0) as usize;
    unsafe {
        let st = &mut *handle;
        let bud = &mut *budget;
        let mut cells_per_cube: Vec<Vec<u8>> = (0..nc).map(|_| Vec::new()).collect();
        let mut dist_bytes = Vec::new();
        let mut ncells = vec![0u32; nc];
        let mut cflags = vec![0u8; nc];
        let mut unfolded = bud.unfolded;
        st.emit_run(
            &mut unfolded,
            bud.slack,
            &mut cells_per_cube,
            &mut dist_bytes,
            &mut ncells,
            &mut cflags,
        );
        bud.unfolded = unfolded;
        let bufs = opt_slice_mut(cells_bufs, nc);
        let f_out = opt_slice_mut(first_ncells_out, nc);
        let cf_out = opt_slice_mut(cube_flags_out, nc);
        let ce_out = opt_slice_mut(cube_elems_out, nc);
        for k in 0..nc {
            if !cells_per_cube[k].is_empty() {
                let _ = part_buf_append(&mut bufs[k], &cells_per_cube[k]);
            }
            f_out[k] = ncells[k];
            cf_out[k] |= cflags[k];
            ce_out[k] = st.cube_elems[k];
        }
        if !dist_bytes.is_empty() {
            let _ = part_buf_append(&mut *dist_buf, &dist_bytes);
        }
        if reset_after {
            st.reset_run();
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_images_new(
    ncols: c_int,
    active_leaves: &[c_int],

    out_handle: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let leaves: Vec<usize> = active_leaves
            .iter()
            .filter_map(|&c| usize::try_from(c).ok())
            .collect();
        let boxed = Box::into_raw(Box::new(PreaggImageSet::new(
            ncols.max(0) as usize,
            &leaves,
        )))
        .cast::<c_void>();
        *out_handle = boxed;
        Ok(())
    }
}
pub unsafe fn sift_rs_preagg_images_free(handle: *mut PreaggImageSet) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) };
    }
}
pub unsafe fn sift_rs_preagg_image_intern(
    handle: *mut PreaggImageSet,
    leaf: c_int,
    bytes: *const c_char,
    len: u32,
    code_out: &mut u32,
    prov_n_out: *mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = &mut *handle;
        let slice = if len == 0 || bytes.is_null() {
            &[][..]
        } else {
            opt_slice(bytes.cast::<u8>(), len as usize)
        };
        if let Ok(li) = usize::try_from(leaf)
            && let Some(code) = set.intern(li, slice)
        {
            *code_out = code;
            if !prov_n_out.is_null()
                && let Some(Some(d)) = set.leaves.get(li)
            {
                *prov_n_out = d.len();
            }
            *ok_out = true;
        } else {
            *ok_out = false;
        }
    }
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsPreaggImageCodesArgs<'a0, 'a1, 'a2> {
    pub handle: *mut PreaggImageSet,
    pub leaf: c_int,
    pub c: &'a0 SiftColIn,
    pub nrows: c_int,
    pub selected: *const bool,
    pub strip_header: bool,
    pub dict: *const SiftDictEnc,
    pub codes_out: &'a1 mut [u32],
    pub prov_out: *mut SiftDictEnc,
    pub ok_out: &'a2 mut bool,
}
pub unsafe fn sift_rs_preagg_image_codes(
    SiftRsPreaggImageCodesArgs {
        handle,
        leaf,
        c,
        nrows,
        selected,
        strip_header,
        dict,
        codes_out,
        prov_out,
        ok_out,
    }: SiftRsPreaggImageCodesArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    let nr = nrows.max(0) as usize;
    unsafe {
        let sel = (!selected.is_null()).then(|| opt_slice(selected, nr));
        let tags = (!c.tag.is_null()).then(|| opt_slice(c.tag, nr));
        let nulls = (!c.isnull.is_null()).then(|| opt_slice(c.isnull, nr));
        let ps = if c.s.is_null() {
            &[][..]
        } else {
            opt_slice(c.s, nr)
        };
        let ls = if c.slen.is_null() {
            &[][..]
        } else {
            opt_slice(c.slen, nr)
        };
        let codes = codes_out;
        let mut encode_rows = |lookup: &mut dyn FnMut(&[u8]) -> Option<u32>| -> bool {
            for r in 0..nr {
                if sel.is_some_and(|s| !s[r])
                    || tags.is_some_and(|t| t[r] != 0)
                    || nulls.is_some_and(|n| n[r])
                {
                    continue;
                }
                let raw = if ls[r] == 0 || ps[r].is_null() {
                    &[][..]
                } else {
                    opt_slice(ps[r].cast::<u8>(), ls[r] as usize)
                };
                let val = strip_pg_varlena(raw, strip_header);
                let Some(code) = lookup(val) else {
                    return false;
                };
                codes[r] = code;
            }
            true
        };
        if !handle.is_null() {
            let set = &mut *handle;
            let Ok(li) = usize::try_from(leaf) else {
                *ok_out = false;
                return Ok(());
            };
            if !encode_rows(&mut |val| set.intern(li, val)) {
                *ok_out = false;
                return Ok(());
            }
            if !prov_out.is_null()
                && let Some(Some(d)) = set.leaves.get(li)
            {
                let n = d.len() as usize;
                let prov = &mut *prov_out;
                prov.n = n as u32;
                if n > 0 {
                    let p_arr = host_alloc_bytes(n * size_of::<*const c_char>(), false)
                        .cast::<*const c_char>();
                    let l_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
                    let b_arr = host_alloc_bytes(d.bytes.len().max(1), false);
                    if !d.bytes.is_empty() {
                        ptr::copy_nonoverlapping(d.bytes.as_ptr(), b_arr, d.bytes.len());
                    }
                    let p_sl = opt_slice_mut(p_arr, n);
                    let l_sl = opt_slice_mut(l_arr, n);
                    for k in 0..n {
                        let s = d.offsets[k] as usize;
                        let e = d.offsets[k + 1] as usize;
                        p_sl[k] = b_arr.add(s).cast::<c_char>();
                        l_sl[k] = (e - s) as u32;
                    }
                    prov.p = p_arr;
                    prov.len = l_arr;
                }
            }
        } else {
            let d_entries = borrow_dicts(opt_slice(&dict, 1), 1);
            let Some(entries) = d_entries.first().and_then(|o| o.as_deref()) else {
                *ok_out = false;
                return Ok(());
            };
            if !encode_rows(&mut |val| dict_find_sorted(entries, val)) {
                *ok_out = false;
                return Ok(());
            }
        }
        *ok_out = true;
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_image_finish_leaf(
    handle: *mut PreaggImageSet,
    leaf: c_int,
    dict_out: *mut *const SiftDictEnc,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = &*handle;
        let Some(Some(d)) = usize::try_from(leaf).ok().and_then(|i| set.leaves.get(i)) else {
            *dict_out = ptr::null();
            *ok_out = true;
            return Ok(());
        };
        let n = d.len() as usize;
        if n == 0 {
            *dict_out = ptr::null();
            *ok_out = true;
            return Ok(());
        }
        let (sorted_bytes, sorted_off, remap) = d.into_sorted();
        let enc = host_alloc_bytes(size_of::<SiftDictEnc>(), true).cast::<SiftDictEnc>();
        let p_arr = host_alloc_bytes(n * size_of::<*const c_char>(), false).cast::<*const c_char>();
        let l_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
        let rc_arr = host_alloc_bytes(n * size_of::<u32>(), false).cast::<u32>();
        let b_arr = host_alloc_bytes(sorted_bytes.len().max(1), false);
        sift_pg_base::guard::write_slice(b_arr, sorted_bytes.as_ref());
        ptr::copy_nonoverlapping(remap.as_ptr(), rc_arr, n);
        let p_sl = opt_slice_mut(p_arr, n);
        let l_sl = opt_slice_mut(l_arr, n);
        for k in 0..n {
            let s = sorted_off[k] as usize;
            let e = sorted_off[k + 1] as usize;
            p_sl[k] = b_arr.add(s).cast::<c_char>();
            l_sl[k] = (e - s) as u32;
        }
        *enc = SiftDictEnc {
            n: n as u32,
            p: p_arr,
            len: l_arr,
            row_codes: rc_arr,
            nrows: n as i32,
        };
        *dict_out = enc.cast_const();
        *ok_out = true;
    }
    Ok(())
}
