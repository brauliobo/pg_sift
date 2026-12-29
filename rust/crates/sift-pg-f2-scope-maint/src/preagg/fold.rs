use super::distinct::SiftDictEnc;
use super::plan::{SiftColIn, SiftPreaggPlan};
use super::soa_pack::SiftPreaggSketchSpec;
use crate::c::CAbiHost;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{host_alloc_bytes, part_buf_append};
use crate::shared::{CPreaggBudget, SiftPartBuf, SiftPreaggCubeDesc};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, GranFoldAcc, SIFT_PSK_HLL_BYTES, StreamFoldState,
    StreamFoldStep, is_fact_rollup,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::wire::{
    PreaggGroupHdr, PreaggSketchSpec, SIFT_PCUBE_ELEM_ENUM, WireLayout,
};

struct HoistedGranule {
    cols_ptr: *const SiftColIn,
    dicts_ptr: *const *const SiftDictEnc,
    ncols: usize,
    nrows: usize,
    active: bool,
    cols: Vec<FoldCol<'static>>,
    dicts: Vec<Option<BorrowedDict<'static>>>,
}

impl HoistedGranule {
    const fn new() -> Self {
        Self {
            cols_ptr: ptr::null(),
            dicts_ptr: ptr::null(),
            ncols: 0,
            nrows: 0,
            active: false,
            cols: Vec::new(),
            dicts: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.active = false;
        self.cols_ptr = ptr::null();
        self.dicts_ptr = ptr::null();
        self.ncols = 0;
        self.nrows = 0;
        self.cols.clear();
        self.dicts.clear();
    }
}

struct FoldScratch {
    acc: Option<GranFoldAcc>,
    cells: Vec<u8>,
    dist: Vec<u8>,
    hoisted: HoistedGranule,
}

impl FoldScratch {
    const fn new() -> Self {
        Self {
            acc: None,
            cells: Vec::new(),
            dist: Vec::new(),
            hoisted: HoistedGranule::new(),
        }
    }
}

thread_local! {
    static FOLD_SCRATCH: RefCell<FoldScratch> = const { RefCell::new(FoldScratch::new()) };
}

#[inline]
fn mark_c_cube_needs(
    cd: &SiftPreaggCubeDesc,
    sketches: &[SiftPreaggSketchSpec],
    ncols: usize,
    need_dict_entries: &mut [bool],
    need_str_vals: &mut [bool],
) {
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        let leaf = usize::from(cd.enum_leaf);
        if leaf < ncols {
            need_dict_entries[leaf] = true;
        }
    }
    for sp in sketches {
        if sp.kind == SIFT_PSK_HLL_BYTES {
            let leaf = usize::from(sp.leaf);
            if leaf < ncols {
                need_dict_entries[leaf] = true;
                need_str_vals[leaf] = true;
            }
        }
    }
}

#[inline]
fn mark_cube_needs(
    cd: &SiftPreaggCubeDesc,
    sketches: &[PreaggSketchSpec],
    ncols: usize,
    need_dict_entries: &mut [bool],
    need_str_vals: &mut [bool],
) {
    if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        let leaf = usize::from(cd.enum_leaf);
        if leaf < ncols {
            need_dict_entries[leaf] = true;
        }
    }
    for sp in sketches {
        if sp.kind == SIFT_PSK_HLL_BYTES {
            let leaf = usize::from(sp.leaf);
            if leaf < ncols {
                need_dict_entries[leaf] = true;
                need_str_vals[leaf] = true;
            }
        }
    }
}

enum BorrowedDict<'a> {
    Entries(Vec<&'a [u8]>),
    LenOnly(u32),
}

impl<'a> BorrowedDict<'a> {
    #[inline]
    fn as_fold_dict(&self) -> FoldDict<'_> {
        match self {
            Self::Entries(v) => FoldDict::from_entries(v),
            Self::LenOnly(n) => FoldDict::len_only(*n),
        }
    }
}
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
unsafe fn borrow_dicts_filtered<'a>(
    dicts: &[*const SiftDictEnc],
    ncols: usize,
    need_entries: &[bool],
) -> Vec<Option<BorrowedDict<'a>>> {
    unsafe {
        if dicts.is_empty() || ncols == 0 {
            return (0..ncols).map(|_| None).collect();
        }
        dicts
            .iter()
            .enumerate()
            .map(|(col, &dp)| {
                if dp.is_null() {
                    return None;
                }
                let d = &*dp;
                let n = d.n as usize;
                if !need_entries.get(col).copied().unwrap_or(false) {
                    return Some(BorrowedDict::LenOnly(d.n));
                }
                if n == 0 || d.p.is_null() || d.len.is_null() {
                    return Some(BorrowedDict::Entries(Vec::new()));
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
                Some(BorrowedDict::Entries(entries))
            })
            .collect()
    }
}
unsafe fn borrow_dict_entries<'a>(dp: *const SiftDictEnc) -> Option<Vec<&'a [u8]>> {
    unsafe {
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
    }
}
unsafe fn borrow_cols_filtered<'a>(
    cols: *const SiftColIn,
    ncols: usize,
    nrows: usize,
    need_str_vals: &[bool],
) -> Vec<FoldCol<'a>> {
    unsafe {
        if cols.is_null() || ncols == 0 {
            return Vec::new();
        }
        let cslice = opt_slice(cols, ncols);
        let mut out = Vec::with_capacity(ncols);
        for (col_idx, c) in cslice.iter().enumerate() {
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
                let want_s = need_str_vals.get(col_idx).copied().unwrap_or(false);
                let s_vec = if want_s && !c.s.is_null() && !c.slen.is_null() {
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
pub unsafe fn sift_rs_preagg_v2_cube_granule(
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    plan: &SiftPreaggPlan,
    budget: *mut CPreaggBudget,
    nan_next: *const u8,
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells_out: *mut u32,
    cflags_out: *mut u8,
    probes_out: &mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if cd.is_null() {
            *probes_out = 0;
            if cols.is_null() {
                FOLD_SCRATCH.with(|cell| cell.borrow_mut().hoisted.clear());
                *ok_out = true;
                return Ok(());
            }
            let nc = ncols.max(0) as usize;
            let nr = nrows.max(0) as usize;
            let plan_ncubes = plan.ncubes.max(0) as usize;
            let mut need_dict_entries = vec![false; nc];
            let mut need_str_vals = vec![false; nc];
            for k in 0..plan_ncubes {
                let cd_k = &plan.cube[k];
                let nsk = usize::from(cd_k.nsketches);
                mark_c_cube_needs(
                    cd_k,
                    &plan.sketches[k][..nsk],
                    nc,
                    &mut need_dict_entries,
                    &mut need_str_vals,
                );
            }
            let cols_r: Vec<FoldCol<'static>> =
                borrow_cols_filtered(cols, nc, nr, &need_str_vals);
            let dict_storage: Vec<Option<BorrowedDict<'static>>> =
                borrow_dicts_filtered(opt_slice(dicts, nc), nc, &need_dict_entries);
            FOLD_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.hoisted.cols_ptr = cols;
                sc.hoisted.dicts_ptr = dicts;
                sc.hoisted.ncols = nc;
                sc.hoisted.nrows = nr;
                sc.hoisted.cols = cols_r;
                sc.hoisted.dicts = dict_storage;
                sc.hoisted.active = true;
            });
            *ok_out = true;
            return Ok(());
        }
        let cd_r = *cd;
        let nr = nrows.max(0) as usize;
        let sel_opt = (!selected.is_null()).then(|| opt_slice(selected, nr));
        if cd_r.ndims == 0
            && cd_r.nmeasures == 0
            && cd_r.ndistinct == 0
            && cd_r.nsketches == 0
            && cd_r.flags == 0
        {
            *probes_out = 0;
            let row_count = match sel_opt {
                None => nr as u64,
                Some(sel) => sel.iter().take(nr).filter(|&&b| b).count() as u64,
            };
            let hdr = PreaggGroupHdr {
                row_count,
                ..PreaggGroupHdr::default()
            };
            let mut hdr_bytes = Vec::with_capacity(80);
            hdr.encode_into(WireLayout::Compact, &mut hdr_bytes);
            if !part_buf_append(&mut *cells, &hdr_bytes) {
                *ok_out = false;
                return Ok(());
            }
            *ncells_out = 1;
            *ok_out = true;
            return Ok(());
        }
        let (sk_r, reused_hoisted, cols_r, dict_storage, opts, unfolded, slack, dist_base) = {
            let (plan_ref, bud_ref) = (plan, &*budget);
            let nc = ncols.max(0) as usize;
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
            let hoisted_take = FOLD_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                let h = &mut sc.hoisted;
                if h.active
                    && h.cols_ptr == cols
                    && h.dicts_ptr == dicts
                    && h.ncols == nc
                    && h.nrows == nr
                {
                    Some((core::mem::take(&mut h.cols), core::mem::take(&mut h.dicts)))
                } else {
                    None
                }
            });
            let (reused_hoisted, cols_r, dict_storage) = match hoisted_take {
                Some((c, d)) => (true, c, d),
                None => {
                    let mut need_dict_entries = vec![false; nc];
                    let mut need_str_vals = vec![false; nc];
                    mark_cube_needs(
                        &cd_r,
                        &sk_r,
                        nc,
                        &mut need_dict_entries,
                        &mut need_str_vals,
                    );
                    (
                        false,
                        borrow_cols_filtered(cols, nc, nr, &need_str_vals),
                        borrow_dicts_filtered(opt_slice(dicts, nc), nc, &need_dict_entries),
                    )
                }
            };
            let dist_base = (*dist).len as u32;
            (
                sk_r,
                reused_hoisted,
                cols_r,
                dict_storage,
                opts,
                bud_ref.unfolded,
                bud_ref.slack,
                dist_base,
            )
        };
        let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
            .iter()
            .map(|o| o.as_ref().map(BorrowedDict::as_fold_dict))
            .collect();
        let (mut acc, mut cells_bytes, mut dist_bytes) = FOLD_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            let acc = sc
                .acc
                .take()
                .unwrap_or_else(|| GranFoldAcc::new(cd_r, Vec::new(), opts));
            let mut c = core::mem::take(&mut sc.cells);
            let mut d = core::mem::take(&mut sc.dist);
            c.clear();
            d.clear();
            (acc, c, d)
        });
        acc.reconfigure(cd_r, &sk_r, opts);
        let mut unfolded_mut = unfolded;
        let mut probes = 0u64;
        let res = acc.fold_granule(
            &CAbiHost,
            &cols_r,
            nr,
            &dict_views,
            sel_opt,
            &mut unfolded_mut,
            slack,
            &mut cells_bytes,
            &mut dist_bytes,
            dist_base,
            &mut probes,
        );
        drop(dict_views);
        FOLD_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            sc.acc = Some(acc);
            if reused_hoisted && sc.hoisted.active {
                sc.hoisted.cols = cols_r;
                sc.hoisted.dicts = dict_storage;
            }
        });
        (*budget).unfolded = unfolded_mut;
        *probes_out = probes;
        let append_res = if let Some((nc, cf)) = res {
            if !cells_bytes.is_empty() && !part_buf_append(&mut *cells, &cells_bytes) {
                false
            } else if !dist_bytes.is_empty() && !part_buf_append(&mut *dist, &dist_bytes) {
                false
            } else {
                *ncells_out = nc;
                *cflags_out |= cf;
                true
            }
        } else {
            false
        };
        FOLD_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            if cells_bytes.capacity() <= (1 << 20) {
                sc.cells = cells_bytes;
            }
            if dist_bytes.capacity() <= (1 << 20) {
                sc.dist = dist_bytes;
            }
        });
        *ok_out = append_res;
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
        let boxed = Box::into_raw(Box::new(state)).cast();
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
    st: &mut StreamFoldState,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    f: impl FnOnce(
        &mut StreamFoldState,
        &[FoldCol<'_>],
        &[Option<FoldDict<'_>>],
        Option<&[bool]>,
        usize,
    ) -> R,
) -> R {
    let nc = ncols.max(0) as usize;
    let nr = nrows.max(0) as usize;
    let mut need_dict_entries = vec![false; nc];
    let mut need_str_vals = vec![false; nc];
    for acc in &st.cubes {
        mark_cube_needs(
            &acc.cd,
            &acc.sketches,
            nc,
            &mut need_dict_entries,
            &mut need_str_vals,
        );
    }
    let (cols_r, dict_storage, sel_opt) = unsafe {
        (
            borrow_cols_filtered(cols, nc, nr, &need_str_vals),
            borrow_dicts_filtered(opt_slice(dicts, nc), nc, &need_dict_entries),
            (!selected.is_null()).then(|| opt_slice(selected, nr)),
        )
    };
    let dict_views: Vec<Option<FoldDict<'_>>> = dict_storage
        .iter()
        .map(|o| o.as_ref().map(BorrowedDict::as_fold_dict))
        .collect();
    f(st, &cols_r, &dict_views, sel_opt, nr)
}
pub unsafe fn sift_rs_preagg_stream_begin_granule(
    handle: *mut StreamFoldState,
    cols: *const SiftColIn,
    ncols: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    member_rows_out: *mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        let ok = with_stream_inputs(
            st,
            cols,
            ncols,
            nrows,
            dicts,
            selected,
            |st, cr, dv, sel, nr| st.begin_granule(cr, nr, dv, sel),
        );
        sift_pg_base::guard::write_opt(member_rows_out, st.member_rows);
        *ok_out = ok;
    }
    Ok(())
}
pub unsafe fn sift_rs_preagg_stream_fold_rows(
    handle: *mut StreamFoldState,
    cols: *const SiftColIn,
    ncols: c_int,
    start_row: c_int,
    nrows: c_int,
    dicts: *const *const SiftDictEnc,
    selected: *const bool,
    cap: u64,
    can_spill: bool,
    rows_out: *mut u64,
    next_row_out: &mut c_int,
    status_out: &mut c_int,
    probes_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = &mut *handle;
        let sr = start_row.max(0) as usize;
        let step = with_stream_inputs(
            st,
            cols,
            ncols,
            nrows,
            dicts,
            selected,
            |st, cr, dv, sel, nr| st.fold_granule_rows(&CAbiHost, cr, dv, sr, nr, sel, cap, can_spill),
        );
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
pub unsafe fn sift_rs_preagg_stream_emit_run(
    handle: *mut StreamFoldState,
    ncubes: c_int,
    budget: *mut CPreaggBudget,
    cells_bufs: *mut SiftPartBuf,
    dist_buf: *mut SiftPartBuf,
    first_ncells_out: *mut u32,
    cube_flags_out: *mut u8,
    cube_elems_out: *mut u64,
    reset_after: bool,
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
        .cast();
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
pub unsafe fn sift_rs_preagg_image_codes(
    handle: *mut PreaggImageSet,
    leaf: c_int,
    c: &SiftColIn,
    nrows: c_int,
    selected: *const bool,
    strip_header: bool,
    dict: *const SiftDictEnc,
    codes_out: &mut [u32],
    prov_out: *mut SiftDictEnc,
    ok_out: &mut bool,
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
            let Some(entries) = borrow_dict_entries(dict) else {
                *ok_out = false;
                return Ok(());
            };
            if !encode_rows(&mut |val| dict_find_sorted(&entries, val)) {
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
