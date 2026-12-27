#![forbid(unsafe_code)]

//! Multi-cube streaming fold state backing `SiftPreaggStream` in `src/col/f2/preagg/v2.c`.

use sift_host::Host;

use crate::wire::{PreaggCubeDesc, PreaggSketchSpec};

use super::{ColShape, FoldCol, FoldCubeOpts, FoldDict, GranFoldAcc, is_fact_rollup};

/// Result of folding a chunk of rows into [`StreamFoldState`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StreamFoldStep {
    Done,
    NeedSpill { next_row: usize },
    ExceededCap,
}

/// Multi-cube streaming fold state backing `SiftPreaggStream` in `src/col/f2/preagg/v2.c`.
#[derive(Debug)]
pub struct StreamFoldState {
    pub cubes: Vec<GranFoldAcc>,
    pub shape: Vec<ColShape>,
    pub dict_lens: Vec<Option<u32>>,
    pub rows: u64,
    pub member_rows: u64,
    pub cube_elems: Vec<u64>,
}

impl StreamFoldState {
    pub fn new(
        cubes: &[PreaggCubeDesc],
        sketches: &[Vec<PreaggSketchSpec>],
        ncols: usize,
        packed_distinct: bool,
        extrema_counts: bool,
        keep_rollups: u64,
        nan_next: [u8; 4],
    ) -> Self {
        let accs = cubes
            .iter()
            .enumerate()
            .map(|(k, cd)| {
                let opts = FoldCubeOpts {
                    packed_distinct,
                    extrema_counts,
                    fact_rollup: is_fact_rollup(cubes, cd),
                    keep_rollup: ((keep_rollups >> k) & 1) != 0,
                    nan_next,
                };
                GranFoldAcc::new(*cd, sketches[k].clone(), opts)
            })
            .collect();
        Self {
            cubes: accs,
            shape: vec![ColShape::default(); ncols],
            dict_lens: vec![None; ncols],
            rows: 0,
            member_rows: 0,
            cube_elems: vec![0u64; cubes.len()],
        }
    }

    pub(crate) fn held_bytes(&self) -> u64 {
        self.cubes.iter().map(GranFoldAcc::approx_bytes).sum()
    }

    pub fn begin_granule(
        &mut self,
        cols: &[FoldCol<'_>],
        nrows: usize,
        dicts: &[Option<FoldDict<'_>>],
        selected: Option<&[bool]>,
    ) -> bool {
        let add_rows = match selected {
            None => nrows as u64,
            Some(sel) => sel.iter().take(nrows).filter(|&&b| b).count() as u64,
        };
        self.member_rows += add_rows;
        for (c, col) in cols.iter().enumerate() {
            if c < self.shape.len() {
                self.shape[c] = ColShape {
                    kind: col.kind,
                    scale: col.scale,
                };
            }
        }
        for (c, d) in dicts.iter().enumerate() {
            if c < self.dict_lens.len() {
                self.dict_lens[c] = d.map(|dt| dt.len());
            }
        }
        for acc in &mut self.cubes {
            if !acc.cube_begin(cols, nrows, dicts, selected) {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fold_granule_rows<H: Host>(
        &mut self,
        host: &H,
        cols: &[FoldCol<'_>],
        dicts: &[Option<FoldDict<'_>>],
        start_row: usize,
        nrows: usize,
        selected: Option<&[bool]>,
        cap: u64,
        can_spill: bool,
    ) -> StreamFoldStep {
        let half_cap = cap / 2;
        for r in start_row..nrows {
            for acc in &mut self.cubes {
                if !acc.fold_rows(host, cols, dicts, r, r + 1, selected) {
                    return StreamFoldStep::ExceededCap;
                }
            }
            self.rows += 1;
            let held = self.held_bytes();
            if cap > 0 && held > cap {
                return StreamFoldStep::ExceededCap;
            }
            if can_spill && cap > 0 && held > half_cap {
                return StreamFoldStep::NeedSpill { next_row: r + 1 };
            }
        }
        StreamFoldStep::Done
    }

    pub fn end_granule(&mut self) -> bool {
        self.cubes.iter_mut().all(GranFoldAcc::cube_end)
    }

    pub fn take_probes(&mut self) -> u64 {
        self.cubes.iter_mut().map(GranFoldAcc::take_probes).sum()
    }

    pub fn reset_run(&mut self) {
        for acc in &mut self.cubes {
            acc.reset_groups();
        }
        self.rows = 0;
    }

    /// Emits all cubes of the current active run, updates cumulative `cube_elems`,
    /// and resets the active run.
    pub fn emit_run(
        &mut self,
        unfolded: &mut u64,
        slack: u64,
        cells_per_cube: &mut [Vec<u8>],
        dist_out: &mut Vec<u8>,
        ncells_out: &mut [u32],
        cflags_out: &mut [u8],
    ) {
        for k in 0..self.cubes.len() {
            let elems = self.cubes[k].elem_row_total();
            self.cube_elems[k] += elems;
            let dist_base = dist_out.len() as u32;
            let (nc, cf) = self.cubes[k].emit(
                &self.shape,
                &self.dict_lens,
                unfolded,
                slack,
                &mut cells_per_cube[k],
                dist_out,
                dist_base,
            );
            ncells_out[k] = nc;
            cflags_out[k] |= cf;
        }
    }
}
