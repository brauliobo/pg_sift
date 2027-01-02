//! The summary of a part whose granules are read one after the other. StreamGroups that take too much memory go to a spool,
//! and are merged at the end.
use super::api::CPreaggMergePart;
use super::api::CPreaggSectionOpener;
use super::api::engine_v2::{
    compute_plan_flags, count_probes, sift_preagg_v2_begin, sift_preagg_v2_finish_ng, sift_preagg_v2_remap_images,
};
use super::api::merge_parts::{sift_preagg_merge_inputs, sift_preagg_section_open};
use super::distinct::SiftDictEnc;
use super::fold::{ReadRows, stream_groups};
use super::merge::SiftPreaggMergeDictsC;
use super::plan::SiftPreaggPlan;
use crate::c::CAbiHost;
use crate::f2::consts::{F2C_PV_PSTREAM_READ_RUN, F2C_PV_PSTREAM_SPILL_RUN};
use crate::f2::preagg::common::{MemoryContextReset, SIFT_PREAGG_PART, f2c_phase_visit};
use crate::host::{part_buf_append, sift_preagg_build_fits};
use crate::shared::CPreaggBudget;
use core::ptr;
use sift_abi::format::SIFT_PCUBE_ELEMENTS;
use sift_f2_preagg::fold::{StreamFoldState, StreamFoldStep};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_core::sys::runtime::spool::RecordSpool;

/// The groups that are in memory.
#[derive(Debug)]
struct StreamGroups<'a> {
    plan: &'a SiftPreaggPlan,
    state: &'a mut StreamFoldState,
    budget: CPreaggBudget,
    cube_elems: [u64; SIFT_PREAGG_MAX_CUBES],
}

impl StreamGroups<'_> {
    /// Makes a section of the groups in `cx`. Returns `None` if it would be too large.
    ///
    /// # Safety
    /// `images` is null, or has for each column a dictionary that maps the codes of the groups, or null.
    unsafe fn section<'c>(
        &mut self,
        cx: McxtRef<'c>,
        images: *const *const SiftDictEnc,
    ) -> Result<Option<&'c [u8]>, SiftError> {
        let Self { plan, state, budget, cube_elems } = self;
        let cubes = &plan.cube[..plan.ncubes.max(0) as usize];
        let (mut cells, mut sets) = (vec![Vec::new(); cubes.len()], Vec::new());
        let (mut counts, mut flags, slack) = (vec![0; cubes.len()], vec![0; cubes.len()], budget.slack);
        state.emit_run(&mut budget.unfolded, slack, &mut cells, &mut sets, &mut counts, &mut flags);
        cube_elems[..cubes.len()].copy_from_slice(&state.cube_elems);
        let elements = cubes.iter().any(|cube| cube.flags & SIFT_PCUBE_ELEMENTS != 0);
        let exempt = (0..cubes.len()).all(|k| plan.exempt >> k & 1 != 0);
        let most = counts.iter().copied().max().unwrap_or_default();
        // SAFETY: the build is made for these cubes and one granule, and `cx` outlives it.
        Ok(cx.guarded(|| unsafe {
            let build = &mut *sift_preagg_v2_begin(*plan, 1, Some(budget));
            build.member_rows = state.member_rows;
            for (k, cells) in cells.iter().enumerate() {
                if !part_buf_append(&mut build.cells[k], cells) {
                    return None;
                }
                build.first[k].add(1).write(counts[k]);
                build.cube_flags[k] |= flags[k];
                build.cube_elems[k] = cube_elems[k];
            }
            let fits = part_buf_append(&mut build.dist, &sets)
                && (images.is_null()
                    || sift_preagg_v2_remap_images(
                        build,
                        1,
                        sift_pg_base::guard::opt_slice(images, plan.ncols.max(0) as usize),
                    ))
                && sift_preagg_build_fits(build, 1, &build.dist, -1, 0, u64::from(most))
                && (*build.budget).fits(exempt, elements, build.dist.len);
            if fits { sift_preagg_v2_finish_ng(build, 1) } else { None }
        })?)
    }
}

/// See the [module](self).
#[derive(Debug)]
pub(crate) struct CubeStream<'a> {
    cx: McxtRef<'a>,
    run_cx: McxtRef<'a>,
    groups: StreamGroups<'a>,
    /// How to open the runs, if groups may leave memory.
    opener: Option<&'a CPreaggSectionOpener>,
    runs: Option<RecordSpool<u8>>,
    nruns: usize,
}

impl<'a> CubeStream<'a> {
    /// The groups take up to `cap` bytes of memory, or any number if that is zero.
    pub(crate) fn begin(
        cx: McxtRef<'a>,
        plan: &'a SiftPreaggPlan,
        cap: u64,
        opener: Option<&'a CPreaggSectionOpener>,
    ) -> Result<Self, SiftError> {
        let (state, budget) = (cx.hold(stream_groups(plan))?, CPreaggBudget::capped(cap));
        Ok(Self {
            cx,
            run_cx: cx.child(c"sift preagg stream run")?,
            groups: StreamGroups { plan, state, budget, cube_elems: [0; SIFT_PREAGG_MAX_CUBES] },
            opener: opener.filter(|_| cap != 0),
            runs: None,
            nruns: 0,
        })
    }

    pub(crate) const fn cube_elems(&self) -> &[u64; SIFT_PREAGG_MAX_CUBES] {
        &self.groups.cube_elems
    }

    pub(crate) const fn member_rows(&self) -> u64 {
        self.groups.state.member_rows
    }

    /// Adds the rows of a granule with `data_len` stored bytes. Returns `false` if the summary would be too large.
    pub(crate) fn add(&mut self, rows: &ReadRows<'_>, data_len: u64) -> Result<bool, SiftError> {
        let (len, selected) = (rows.len(), rows.selected());
        self.groups.budget.add_granule(data_len, len as u32, self.groups.plan.ncols);
        let borrowed = rows.of_groups(self.groups.state);
        let (columns, dicts) = (borrowed.columns(), &borrowed.dicts());
        if !self.groups.state.begin_granule(columns, len, dicts, selected) {
            return Ok(false);
        }
        let mut next = 0;
        loop {
            if next >= len {
                break;
            }
            let (state, cap) = (&mut *self.groups.state, self.groups.budget.cap);
            let step =
                state.fold_granule_rows(&CAbiHost, columns, dicts, next, len, selected, cap, self.opener.is_some());
            count_probes(state.take_probes());
            next = match step {
                StreamFoldStep::Done => len,
                StreamFoldStep::NeedSpill { next_row } if self.spill()? => next_row,
                _ => return Ok(false),
            };
        }
        Ok(self.groups.state.end_granule())
    }

    /// Moves the groups to the spool. Returns `false` if they are too large for a section.
    fn spill(&mut self) -> Result<bool, SiftError> {
        f2c_phase_visit(F2C_PV_PSTREAM_SPILL_RUN);
        // SAFETY: no codes are mapped.
        let Some(section) = (unsafe { self.groups.section(self.run_cx, ptr::null()) })? else {
            return Ok(false);
        };
        let runs = match self.runs {
            Some(runs) => runs,
            // SAFETY: the spool lives in the context of the stream.
            None => self.cx.switch(|| RecordSpool::begin((self.groups.budget.cap / 2) as usize))?,
        };
        self.runs = Some(runs);
        for word in [section.len() as u64, self.groups.state.rows] {
            runs.extend(&word.to_ne_bytes())?;
        }
        runs.extend(section)?;
        self.nruns += 1;
        self.groups.state.reset_run();
        // SAFETY: the section, which was just copied, is all that is in the context.
        guard(|| unsafe { MemoryContextReset(self.run_cx.as_ptr()) })?;
        #[cfg(feature = "testing")]
        super::api::engine_v2::cancel_after_run(self.nruns);
        Ok(true)
    }

    /// Makes the section of all groups. Returns `None` if it would be too large.
    ///
    /// # Safety
    /// `dicts` has for each column its dictionary or null. If `has_images` is set, they map the codes of the rows.
    pub(crate) unsafe fn finish(
        &mut self,
        dicts: *const *const SiftDictEnc,
        has_images: bool,
    ) -> Result<Option<&'a [u8]>, SiftError> {
        if self.nruns != 0 && self.groups.state.rows > 0 && !self.spill()? {
            return Ok(None);
        }
        let (Some(runs), Some(opener)) = (self.runs, self.opener) else {
            let images = if has_images { dicts } else { ptr::null() };
            // SAFETY: the caller upholds the same contract.
            return unsafe { self.groups.section(self.cx, images) };
        };
        let (plan, nruns) = (self.groups.plan, self.nruns as i32);
        let dicts = SiftPreaggMergeDictsC { base: dicts, derived: ptr::null(), ncols: plan.ncols, nderived: 0 };
        let mut run = |at| unsafe {
            crate::pg_result_val(opener.index.cast::<sift_abi::HostRel>().as_ref(), || read_run(runs, opener, at))
        };
        // SAFETY: as above. Each run is read once for each cube, in the order in which they were written.
        Ok(self.cx.guarded(|| unsafe {
            let flags = compute_plan_flags(plan);
            let merged = sift_preagg_merge_inputs(&mut run, nruns, 1, flags, SIFT_PREAGG_PART as i32, Some(&dicts));
            runs.close();
            merged
        })?)
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Reads the next run into the current context, or the first one if `at` is zero.
    read_run(runs: RecordSpool<u8>, opener: &CPreaggSectionOpener, at: usize) -> Result<CPreaggMergePart, SiftError> => {
f2c_phase_visit(F2C_PV_PSTREAM_READ_RUN);
    if at == 0 {
        runs.rewind()?;
    }
    let (mut len, mut rows) = ([0; size_of::<u64>()], [0; size_of::<u64>()]);
    runs.read_into(&mut len)?;
    runs.read_into(&mut rows)?;
    // SAFETY: the caller of the merge keeps the current context for as long as it uses the run.
    let section = { McxtRef::from_raw(ptr::null_mut()) }.alloc_zeroed_slice(u64::from_ne_bytes(len) as usize)?;
    runs.read_into(section)?;
    // SAFETY: the index of the opener is open.
    let part = guard(|| sift_preagg_section_open(opener, section, u64::from_ne_bytes(rows), 1))?;
    Ok(CPreaggMergePart::whole(opener.index, part, ptr::null()))
    };
}
