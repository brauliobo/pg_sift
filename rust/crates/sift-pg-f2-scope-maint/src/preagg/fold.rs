use super::api::engine_v2::count_probes;
use super::dict::dict_enc_strings;
use super::distinct::SiftDictEnc;
use super::plan::{SiftColIn, SiftPreaggPlan};
use super::soa_pack::SiftPreaggSketchSpec;
use crate::c::CAbiHost;
use crate::guard::opt_slice;
use crate::host::part_buf_append;
use crate::shared::{CPreaggBudget, SiftPartBuf, SiftPreaggCubeDesc};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, GranFoldAcc, SIFT_PSK_HLL_BYTES, StreamFoldState, is_fact_rollup,
};
use sift_f2_preagg::wire::{PreaggGroupHdr, PreaggSketchSpec, SIFT_PCUBE_ELEM_ENUM, WireLayout};
use sift_pg_agg_abi::sys::root_nan_fold::nan_rules;

struct HoistedGranule {
    cols_ptr: *const SiftColIn,
    dicts_ptr: *const *const SiftDictEnc,
    ncols: usize,
    nrows: usize,
    active: bool,
    rows: FoldRows<'static>,
}

impl HoistedGranule {
    const fn new() -> Self {
        Self {
            cols_ptr: ptr::null(),
            dicts_ptr: ptr::null(),
            ncols: 0,
            nrows: 0,
            active: false,
            rows: FoldRows { columns: Vec::new(), dicts: Vec::new() },
        }
    }

    fn clear(&mut self) {
        *self = Self::new();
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
        Self { acc: None, cells: Vec::new(), dist: Vec::new(), hoisted: HoistedGranule::new() }
    }
}

sift_pg_base::pg_backend_local! {
    static FOLD_SCRATCH: RefCell<FoldScratch> = const { RefCell::new(FoldScratch::new()) };
}

pub(crate) fn release_fold_scratch() {
    FOLD_SCRATCH.with(|cell| {
        *cell.borrow_mut() = FoldScratch::new();
    });
}

/// For which columns the folds of some cubes read strings, and not codes alone.
struct Needs {
    dict_entries: Vec<bool>,
    strings: Vec<bool>,
}

impl Needs {
    fn new(ncols: usize) -> Self {
        Self { dict_entries: vec![false; ncols], strings: vec![false; ncols] }
    }

    fn add(&mut self, cd: &SiftPreaggCubeDesc, sketches: impl IntoIterator<Item = (u16, u16)>) {
        let mark = |marks: &mut [bool], leaf: u16| marks.get_mut(usize::from(leaf)).into_iter().for_each(|m| *m = true);
        if cd.flags & SIFT_PCUBE_ELEM_ENUM != 0 {
            mark(&mut self.dict_entries, cd.enum_leaf);
        }
        for (_, leaf) in sketches.into_iter().filter(|&(kind, _)| kind == SIFT_PSK_HLL_BYTES) {
            mark(&mut self.dict_entries, leaf);
            mark(&mut self.strings, leaf);
        }
    }
}

/// The rows of a granule as they were read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadRows<'r> {
    columns: &'r [SiftColIn],
    dicts: &'r [*const SiftDictEnc],
    selected: Option<&'r [bool]>,
    len: usize,
}

impl<'r> ReadRows<'r> {
    crate::scope::store::pg::pg_safe_methods! {
            /// # Safety
            /// For `'r`, `columns` has `ncols` entries and `dicts` is null or has as many, each null or an open dictionary.
            /// `selected` and the arrays of a column are null or have an entry for each row, or for each element of a row.
            pub(crate) new(columns: *const SiftColIn, ncols: c_int, nrows: c_int, dicts: *const *const SiftDictEnc, selected: *const bool,) -> Self => {
    let (ncols, len) = (ncols.max(0) as usize, nrows.max(0) as usize);
            // SAFETY: the caller upholds the same contract.
            {
                let selected = sift_pg_base::guard::some_slice(selected, len);
                Self { columns: opt_slice(columns, ncols), dicts: opt_slice(dicts, ncols), selected, len }
            }
            };
        }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) const fn selected(&self) -> Option<&'r [bool]> {
        self.selected
    }

    /// Borrows what the folds of a stream read.
    pub(crate) fn of_groups(&self, state: &StreamFoldState) -> FoldRows<'r> {
        let mut needs = Needs::new(self.columns.len());
        for cube in &state.cubes {
            needs.add(&cube.cd, cube.sketches.iter().map(|sketch| (sketch.kind, sketch.leaf)));
        }
        self.borrow(&needs)
    }

    crate::scope::store::pg::pg_safe_methods! {
            borrow(&self, needs: &Needs) -> FoldRows<'r> => {
    // SAFETY: `new` was promised that the arrays have their entries.
            let dicts: Vec<Option<&'r SiftDictEnc>> = self.dicts.iter().map(|&d| { d.as_ref() }).collect();
            FoldRows {
                columns: borrow_cols_filtered(self.columns, self.len, &needs.strings),
                dicts: borrow_dicts_filtered(&dicts, self.columns.len(), &needs.dict_entries),
            }
            };
        }
}

/// The rows of a granule as folds read them.
#[derive(Default)]
pub(crate) struct FoldRows<'r> {
    columns: Vec<FoldCol<'r>>,
    dicts: Vec<Option<BorrowedDict<'r>>>,
}

impl<'r> FoldRows<'r> {
    pub(crate) fn columns(&self) -> &[FoldCol<'r>] {
        &self.columns
    }

    pub(crate) fn dicts(&self) -> Vec<Option<FoldDict<'_>>> {
        self.dicts.iter().map(|dict| dict.as_ref().map(BorrowedDict::as_fold_dict)).collect()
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
    PreaggSketchSpec { leaf: s.leaf, kind: s.kind, k: s.k, pad: s.pad }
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
fn borrow_dicts_filtered<'a>(
    dicts: &[Option<&'a SiftDictEnc>],
    ncols: usize,
    need_entries: &[bool],
) -> Vec<Option<BorrowedDict<'a>>> {
    if dicts.is_empty() || ncols == 0 {
        return (0..ncols).map(|_| None).collect();
    }
    dicts
        .iter()
        .enumerate()
        .map(|(col, &dp)| {
            let d = dp?;
            if !need_entries.get(col).copied().unwrap_or(false) {
                return Some(BorrowedDict::LenOnly(d.n));
            }
            Some(BorrowedDict::Entries(dict_enc_strings(d)))
        })
        .collect()
}
fn borrow_cols_filtered<'a>(cslice: &'a [SiftColIn], nrows: usize, need_str_vals: &[bool]) -> Vec<FoldCol<'a>> {
    let ncols = cslice.len();
    unsafe {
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
                let i_sl = if c.i.is_null() { &[][..] } else { opt_slice(c.i, col_n) };
                let f_sl = if c.f.is_null() { &[][..] } else { opt_slice(c.f, col_n) };
                let isnull_sl = sift_pg_base::guard::some_slice(c.isnull, col_n);
                let tag_sl = sift_pg_base::guard::some_slice(c.tag, col_n);
                let eoff_sl = (!c.eoff.is_null()).then(|| opt_slice(c.eoff, nrows + 1));
                let dcode_sl = sift_pg_base::guard::some_slice(c.dcode, col_n);
                let want_s = need_str_vals.get(col_idx).copied().unwrap_or(false);
                let s_vec = if want_s && !c.s.is_null() && !c.slen.is_null() {
                    let ps = opt_slice(c.s, col_n);
                    let ls = opt_slice(c.slen, col_n);
                    let mut sv = Vec::with_capacity(col_n);
                    for r in 0..col_n {
                        let is_n = isnull_sl.is_some_and(|n| n[r]);
                        let len = if is_n { 0 } else { ls[r] as usize };
                        let b = if len == 0 || ps[r].is_null() { &[][..] } else { opt_slice(ps[r].cast::<u8>(), len) };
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
    cells: *mut SiftPartBuf,
    dist: *mut SiftPartBuf,
    ncells_out: *mut u32,
    cflags_out: *mut u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if cd.is_null() {
            if cols.is_null() {
                FOLD_SCRATCH.with(|cell| cell.borrow_mut().hoisted.clear());
                return Ok(true);
            }
            let mut needs = Needs::new(ncols.max(0) as usize);
            for (cube, sketches) in plan.cube.iter().zip(&plan.sketches).take(plan.ncubes.max(0) as usize) {
                let sketches = &sketches[..usize::from(cube.nsketches)];
                needs.add(cube, sketches.iter().map(|sketch| (sketch.kind, sketch.leaf)));
            }
            let rows = ReadRows::new(cols, ncols, nrows, dicts, selected).borrow(&needs);
            FOLD_SCRATCH.with(|cell| {
                cell.borrow_mut().hoisted = HoistedGranule {
                    cols_ptr: cols,
                    dicts_ptr: dicts,
                    ncols: ncols.max(0) as usize,
                    nrows: nrows.max(0) as usize,
                    active: true,
                    rows,
                };
            });
            return Ok(true);
        }
        let cd_r = *cd;
        let nr = nrows.max(0) as usize;
        let sel_opt = sift_pg_base::guard::some_slice(selected, nr);
        if cd_r.ndims == 0 && cd_r.nmeasures == 0 && cd_r.ndistinct == 0 && cd_r.nsketches == 0 && cd_r.flags == 0 {
            let row_count = match sel_opt {
                None => nr as u64,
                Some(sel) => sel.iter().take(nr).filter(|&&b| b).count() as u64,
            };
            let hdr = PreaggGroupHdr { row_count, ..PreaggGroupHdr::default() };
            let mut hdr_bytes = Vec::with_capacity(80);
            hdr.encode_into(WireLayout::Compact, &mut hdr_bytes);
            if !part_buf_append(&mut *cells, &hdr_bytes) {
                return Ok(false);
            }
            *ncells_out = 1;
            return Ok(true);
        }
        let (sk_r, reused_hoisted, rows, opts, unfolded, slack, dist_base) = {
            let (plan_ref, bud_ref) = (plan, &*budget);
            let nc = ncols.max(0) as usize;
            let nsk = usize::from(cd_r.nsketches);
            let sk_r: Vec<PreaggSketchSpec> = if nsk > 0 && !sketches.is_null() {
                opt_slice(sketches, nsk).iter().copied().map(c_sketch_to_rust).collect()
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
            let opts = FoldCubeOpts {
                packed_distinct: plan_packed_distinct(plan_ref),
                extrema_counts: plan_extrema_counts(plan_ref),
                fact_rollup: is_fact_rollup(plan_cubes, &cd_r),
                keep_rollup,
                nan_next: nan_rules(),
            };
            let hoisted_take = FOLD_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                let h = &mut sc.hoisted;
                if h.active && h.cols_ptr == cols && h.dicts_ptr == dicts && h.ncols == nc && h.nrows == nr {
                    Some(core::mem::take(&mut h.rows))
                } else {
                    None
                }
            });
            let reused_hoisted = hoisted_take.is_some();
            let rows = hoisted_take.unwrap_or_else(|| {
                let mut needs = Needs::new(nc);
                needs.add(&cd_r, sk_r.iter().map(|sketch| (sketch.kind, sketch.leaf)));
                ReadRows::new(cols, ncols, nrows, dicts, selected).borrow(&needs)
            });
            let dist_base = (*dist).len as u32;
            (sk_r, reused_hoisted, rows, opts, bud_ref.unfolded, bud_ref.slack, dist_base)
        };
        let dict_views = rows.dicts();
        let (mut acc, mut cells_bytes, mut dist_bytes) = FOLD_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            let acc = sc.acc.take().unwrap_or_else(|| GranFoldAcc::new(cd_r, Vec::new(), opts));
            let mut c = core::mem::take(&mut sc.cells);
            let mut d = core::mem::take(&mut sc.dist);
            c.clear();
            d.clear();
            (acc, c, d)
        });
        acc.reconfigure(cd_r, &sk_r, opts);
        let mut unfolded_mut = unfolded;
        let (res, probes) = acc.fold_granule(
            &CAbiHost,
            rows.columns(),
            nr,
            &dict_views,
            sel_opt,
            &mut unfolded_mut,
            slack,
            &mut cells_bytes,
            &mut dist_bytes,
            dist_base,
        );
        drop(dict_views);
        FOLD_SCRATCH.with(|cell| {
            let mut sc = cell.borrow_mut();
            sc.acc = Some(acc);
            if reused_hoisted && sc.hoisted.active {
                sc.hoisted.rows = rows;
            }
        });
        (*budget).unfolded = unfolded_mut;
        count_probes(probes);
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
            if cells_bytes.capacity() <= (64 << 10) {
                sc.cells = cells_bytes;
            }
            if dist_bytes.capacity() <= (64 << 10) {
                sc.dist = dist_bytes;
            }
        });
        Ok(append_res)
    }
}
/// The empty groups of a stream over the cubes of a plan.
pub(crate) fn stream_groups(plan: &SiftPreaggPlan) -> StreamFoldState {
    let cubes = &plan.cube[..plan.ncubes.max(0) as usize];
    let sketches: Vec<Vec<PreaggSketchSpec>> = cubes
        .iter()
        .zip(&plan.sketches)
        .map(|(cube, sketches)| sketches[..usize::from(cube.nsketches)].iter().copied().map(c_sketch_to_rust).collect())
        .collect();
    StreamFoldState::new(
        cubes,
        &sketches,
        plan.ncols.max(0) as usize,
        plan_packed_distinct(plan),
        plan_extrema_counts(plan),
        plan_keep_rollups(plan),
        nan_rules(),
    )
}
