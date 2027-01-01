//! Splits a build into ranges of its key, by a sample of its rows.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::BLCKSZ;
use sift_alloc::{Budget, BudgetVec};
use sift_f2_l0::rows::{Kind, RowHead, RowKey, Rows};
use sift_f2_l0::stage::Encoder;
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartSpec;
use sift_pg_base::c::CAbiHost;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_table::rows::{new_rows, row_key, rows_budget};

use super::Build;
use super::run::ScanRow;
use crate::f2::consts::{SIFT_BUILD_MAX_PARTS, SIFT_BUILD_PART_FLOOR_BYTES, SIFT_BUILD_TARGET_PART_BYTES};
use crate::f2::storage::abi::consts::{SIFT_BUILD_SAMPLE_RANGES, SIFT_BUILD_SAMPLE_ROWS, SIFT_F2_PHASE_SAMPLE};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::build::core::pg::build::{
    sift_r3_bld_f2_progress_phase, sift_r3_bld_manifest_split_empty_try, sift_r3_bld_sample_plan_try,
    sift_r3_bld_sample_visit_try, sift_r3_bld_stats_monotonic,
};
use crate::f2::storage::build::core::staging::pool_memory;
use crate::f2::storage::build::core::{
    CBuildRange, bs_allocset_create, sift_r3_bs_granule_rows, sift_r3_bs_shred_reset_keys_try,
};
use crate::f2::storage::common::{MAX_ALLOC_SIZE, pg_mcxt_delete};
use crate::f2::storage::l0::rowbuf::{FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES};
use crate::f2::storage::part::base::format_abi::sift_r3_pf_temp_file_limit;

/// C-ABI mirror of `SiftColSample` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColSample {
    pub pages: u32,
    pub page_budget: u32,
    pub tuples: f64,
    pub capacity: c_int,
    pub nranges: c_int,
    pub _pad: u64,
    pub rows: *mut c_void,
}
const _: () = assert!(size_of::<CColSample>() == 40);

/// Most rows of the sample that are kept whole.
const ROWS_BYTES: usize = 32 << 20;

fn part_target(budget: usize) -> f64 {
    (budget as f64 / 2.0).clamp(SIFT_BUILD_PART_FLOOR_BYTES, SIFT_BUILD_TARGET_PART_BYTES)
}

fn sample_capacity(est_bytes: f64, budget: usize) -> c_int {
    let most = SIFT_BUILD_MAX_PARTS * 2;
    let by_memory = ((budget / (4 * SIFT_BOUND_BYTES)) as u64).max(64);
    let parts = (est_bytes / part_target(budget)).ceil();
    let by_parts = if parts <= (SIFT_BUILD_SAMPLE_ROWS / 2) as f64 {
        0
    } else if parts >= SIFT_BUILD_MAX_PARTS as f64 {
        most
    } else {
        parts as u64 * 2
    };
    SIFT_BUILD_SAMPLE_ROWS.max(by_parts).min(most).min(by_memory) as c_int
}

/// How to sample `heap` for a build with `budget`.
///
/// # Safety
/// The relation must be open.
pub unsafe fn sample_plan(heap: &HostRel, budget: usize, is_concurrent: bool) -> Result<CColSample, SiftError> {
    let (mut pages, mut tuples, mut toast_pages) = (0, 0.0, 0);
    // SAFETY: the caller promises it.
    unsafe { sift_r3_bld_sample_plan_try(heap, &mut pages, &mut tuples, &mut toast_pages)? };
    let capacity = sample_capacity((f64::from(pages) + f64::from(toast_pages)) * BLCKSZ as f64, budget);
    let page_budget = if is_concurrent { ((u64::from(pages) * 7 / 100) as u32).max(1) } else { pages };
    let nranges = page_budget.min(SIFT_BUILD_SAMPLE_RANGES) as c_int;
    Ok(CColSample { pages, page_budget, tuples, capacity, nranges, _pad: 0, rows: ptr::null_mut() })
}

/// Whether the first sort column of a part has integers, by which its rows can be split.
pub fn has_int_key(build: &Build<'_>) -> bool {
    build.rows.layout().sort().first().is_some_and(|key| build.rows.layout().kinds()[key.col] == Kind::Int)
}

/// Rows from all over the heap.
#[derive(Debug)]
pub struct BuildSample<'a, 'r> {
    build: &'a mut Build<'r>,
    /// The first sort column of each row.
    keys: BudgetVec<RowKey>,
    /// As many whole rows as the memory takes.
    rows: Rows,
    rows_bytes: usize,
    ranges: usize,
    last: RowKey,
    last_range: usize,
    inversions: usize,
    has_range_inversion: bool,
    budget: Budget,
}

/// The bytes that a row takes.
#[derive(Copy, Clone, Debug)]
struct RowBytes {
    in_memory: f64,
    packed: f64,
}

impl<'a, 'r> BuildSample<'a, 'r> {
    fn new(build: &'a mut Build<'r>, plan: &CColSample) -> Result<Self, SiftError> {
        let budget = rows_budget()?;
        Ok(Self {
            keys: BudgetVec::new(&budget)?,
            rows: new_rows(&build.rel.spec)?,
            rows_bytes: (build.budget / 8).min(ROWS_BYTES),
            ranges: plan.nranges as usize,
            last: [0; SIFT_BOUND_BYTES],
            last_range: 0,
            inversions: 0,
            has_range_inversion: false,
            build,
            budget,
        })
    }

    pub(in crate::storage::build::core) fn width(&self) -> usize {
        use sift_pg_base::pg::RelFields as _;
        self.build.index.column_count()
    }
    /// Takes a row from the `range`th range of blocks.
    pub fn add(&mut self, row: ScanRow<'_>, range: usize) -> Result<(), SiftError> {
        let share = self.rows_bytes * (range + 1) / self.ranges;
        let key = if self.rows.mem_bytes() < share && !self.rows.at_limit(0) {
            let (tid, key) = self.build.read_row(row)?;
            let head = RowHead { tid, xmin: FROZEN_TRANSACTION_ID, cmin: 0, subxid: 0 };
            self.rows.push(head, key, &self.build.cells())?;
            key
        } else {
            self.build.read_key(row)?
        };
        if !self.keys.is_empty() && key < self.last {
            self.inversions += 1;
            self.has_range_inversion |= self.last_range != range;
        }
        (self.last, self.last_range) = (key, range);
        let first = CSiftPartSpec { nsort: 1, ..self.build.rel.spec };
        self.keys.push(row_key(&first, &self.build.cells, None)?)?;
        self.build.forget_row();
        Ok(())
    }

    fn row_bytes(&self) -> Result<Option<RowBytes>, SiftError> {
        if self.rows.is_empty() || self.keys.len() < 2 {
            return Ok(None);
        }
        let (rows, order) = (&self.rows, self.rows.sort_perm()?);
        let (mut slice, cols) = (BudgetVec::new(&self.budget)?, (0..rows.layout().ncols()).collect::<Vec<_>>());
        Encoder::new(&self.budget)?.slice(&CAbiHost, (rows, &cols), &&*order, &[], &mut slice)?;
        let mean = |bytes: usize| (bytes as f64 / rows.len() as f64).max(1.0);
        Ok(Some(RowBytes { in_memory: mean(rows.used_bytes()), packed: mean(slice.len()) }))
    }

    /// The least keys of the ranges behind the first one, for `target` ranges with as many rows each.
    fn bounds(&mut self, target: usize) -> Vec<RowKey> {
        self.keys.sort_unstable();
        let mut bounds: Vec<RowKey> = Vec::with_capacity(target);
        for at in 1..target {
            let key = self.keys[at * self.keys.len() / target];
            if key > *bounds.last().unwrap_or(&self.keys[0]) {
                bounds.push(key);
            }
        }
        bounds
    }
}

impl Build<'_> {
    fn read_key(&mut self, row: ScanRow<'_>) -> Result<RowKey, SiftError> {
        let mut key = [0; SIFT_BOUND_BYTES];
        let f = core::ptr::from_ref(self.f()).cast();
        // SAFETY: the scan hands over a live row and the build has a cell for each column.
        sift_pg_base::pg::guard(|| unsafe {
            let columns = sift_pg_col::am::index_api::sift_col_rel(self.index.as_ptr()).cast_const().cast();
            crate::storage::root::rel::rel::sift_f2_key_of(
                columns,
                f,
                self.cells.as_mut_ptr(),
                row.tid,
                row.values.as_ptr().cast(),
                row.isnull.as_ptr(),
                key.as_mut_ptr(),
            )
        })?;
        Ok(key)
    }

    fn target_parts(&self, packed: f64, in_memory: f64, plan: &CColSample) -> usize {
        let (budget, granule) = (self.budget as f64, f64::from(sift_r3_bs_granule_rows()));
        let most = (SIFT_BUILD_MAX_PARTS as usize)
            .min(plan.capacity as usize / 2)
            .min(MAX_ALLOC_SIZE / size_of::<CBuildRange>());
        if most < 2 {
            return 1;
        }
        let capped = |parts: f64| parts.min(most as f64) as usize;
        let mut target = capped((packed / part_target(self.budget)).ceil().max(2.0));
        let (workers, rows) = (self.participants as usize, plan.tuples);
        if workers > 1 && rows >= workers as f64 * granule {
            target = target.max((workers * 2).min(capped(rows / granule)));
        }
        if workers > 1 && budget < 2.0 * (in_memory / rows) * granule && rows >= 2.0 * granule {
            target = target.max(capped((in_memory / (budget * 0.9)).ceil()).min(capped(rows / (granule / 2.0))));
        }
        target.min(most)
    }

    /// The bounds between the ranges of a build whose rows do not fit into memory and are not in order anyway.
    ///
    /// # Safety
    /// `info` must be that of the index.
    unsafe fn sample_bounds(
        &mut self,
        info: &mut sift_pg_sys::pg::IndexInfo,
        plan: &CColSample,
    ) -> Result<Vec<RowKey>, SiftError> {
        let (heap, index) = (self.heap, self.index);
        let mut sample = BuildSample::new(self, plan)?;
        // SAFETY: the relations are open, and nothing else uses the sample while the scan hands it rows.
        unsafe {
            let cx = sift_r3_mcxt_current();
            sift_r3_bld_sample_visit_try(heap, info, plan, &mut sample, &*cx)?;
        }
        (crate::host::bindings().crt.sift_progress_build_count)(sample.keys.len() as u64, plan.capacity as u64);
        let row = sample.row_bytes()?;
        let held = core::mem::replace(&mut sample.rows, new_rows(&sample.build.rel.spec)?).mem_bytes();
        // SAFETY: the index is open.
        unsafe { sift_r3_bs_shred_reset_keys_try(&*index)? };
        (crate::host::bindings().crt.sift_mem_release_os)(held);
        let Some(row) = row else {
            return Ok(Vec::new());
        };
        let (in_memory, packed) = (plan.tuples * row.in_memory, plan.tuples * row.packed);
        let build = &mut *sample.build;
        build.est_bytes = packed;
        let workers = f64::from(build.participants);
        let maintenance = (crate::host::bindings().crt.sift_mem_maint_kb)() as f64 * 1024.0 * 0.75;
        if in_memory <= maintenance.min(build.budget as f64 * workers) {
            return Ok(Vec::new());
        }
        if !sample.has_range_inversion && sample.inversions * 200 <= sample.keys.len() {
            // SAFETY: this only counts the build.
            unsafe { sift_r3_bld_stats_monotonic() };
            return Ok(Vec::new());
        }
        let pool = maintenance.min(pool_memory(build.budget) as f64 * workers);
        let spilled = (packed * 1.25 + plan.tuples * 3.0 - pool).max(0.0);
        let limit = sift_r3_pf_temp_file_limit();
        if limit >= 0 && spilled > limit as f64 * 1024.0 {
            return Ok(Vec::new());
        }
        let target = build.target_parts(packed * 0.70, in_memory, plan);
        Ok(sample.bounds(target))
    }

    /// Splits the build into ranges of the first sort column when a sample tells that this pays.
    ///
    /// # Safety
    /// `info` must be that of the index.
    pub unsafe fn split(&mut self, info: &mut sift_pg_sys::pg::IndexInfo, plan: &CColSample) -> Result<(), SiftError> {
        if !has_int_key(self) || plan.pages == 0 || plan.tuples < 2.0 {
            return Ok(());
        }
        // SAFETY: the index is open, and nothing uses the context of the sample when it is deleted.
        let (bounds, first) = unsafe {
            sift_r3_bld_f2_progress_phase(SIFT_F2_PHASE_SAMPLE);
            let cx = bs_allocset_create(self.cx.as_ptr(), c"sift f2 build sample".as_ptr())?;
            let in_sample = PgMcxtGuard::switch(cx);
            let bounds = self.sample_bounds(info, plan)?;
            if bounds.is_empty() {
                drop(in_sample);
                pg_mcxt_delete(cx);
                return Ok(());
            }
            let first = sift_r3_bld_manifest_split_empty_try(self.index, &bounds)?;
            drop(in_sample);
            pg_mcxt_delete(cx);
            (bounds, first)
        };
        self.ranges.to_mut().extend(bounds.into_iter().zip(first..).map(|(lo, id)| CBuildRange { lo, id }));
        Ok(())
    }
}
