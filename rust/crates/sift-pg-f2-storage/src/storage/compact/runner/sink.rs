use crate::f2::storage::abi::base::{pg_alloc, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::consts::{SIFT_TIER_COLD_L2, SIFT_TIER_WARM_L1};
use crate::f2::storage::abi::structs::{CSiftColIn, CSiftPartDesc, CSiftRows};
use crate::f2::storage::compact::corr_row::{
    capture_before_fold, sift_corr_row_attach_draft, sift_corr_row_diff_after_fold,
};
use crate::f2::storage::compact::epoch::{RowEpochs, part_flag};
use crate::f2::storage::compact::fold_rows::fold_rows;
use crate::f2::storage::compact::job::{AdoptedDicts, CompactJob, ReadGranule, opened};
use crate::f2::storage::compact::runner::part_io::drop_empty_outputs;
use crate::f2::storage::compact::runner::pg_try::{
    SIFT_MAX_PART_LEVEL, pg_try, pg_try_void, rowbuf_at_cap, rowbuf_elem_cap, sift_f2c_compact_visit,
};
use crate::f2::storage::compact::runner::xform_lineage_api::{
    build_lineage, sift_compact_granule_state_build, sift_transform_capture_inline_full,
    sift_transform_draft_capture_full,
};
use crate::f2::storage::compact::sink::*;
use crate::f2::storage::compact::walk::sift_compact_filter_row;
use crate::f2::storage::compact::walk::sift_compact_row_bytes_of;
use crate::f2::storage::compact::xform::capture::Sources;
use crate::f2::storage::compact::xform::ops::pg_dup_slice;
use crate::f2::storage::l0::rowbuf::api::{
    sift_rowbuf_add_granule_mapped, sift_rowbuf_cluster_compact, sift_rowbuf_copy_row,
};
use crate::f2::storage::l0::rowbuf::buf_granule::RowBufGuard;
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_drop_if;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::root::pg_prims::{pace_pay, vac_delay_point};
use crate::f2::storage::root::stor::sift_f2d_compact_drop_cols_wide_try;
use crate::guard::opt_slice_mut;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_BUILT;

use sift_f2_compact::sink::{FlushAt, GranuleHost, OutStat, RowsStat, SinkHost};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_core::sys::root::extent::SiftExtVec;

impl CompactJob<'_> {
    /// Writes `rows` as a part with the current memory context for what that needs.
    fn write_side(&mut self, rows: &mut RowBufGuard, at: FlushAt, flags: u32) -> Result<CSiftPartDesc, SiftError> {
        sift_f2c_compact_visit(35);
        let (part_id, derived) =
            (self.part_id as u32, self.derived.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut).cast());
        let Self { rel, asked, inputs, outputs, res, fold, draft, plan, corr_buf, granules_preserved, merging, .. } =
            self;
        let merging = opened(merging)?;
        let preagg = merging.preagg_share(at.epoch, asked.slack).map_or(ptr::null_mut(), ptr::from_mut);
        let (dicts, spec, fold) = (&merging.dicts, &merging.spec, *fold);
        let tier = if at.level >= u16::from(SIFT_MAX_PART_LEVEL) { SIFT_TIER_COLD_L2 } else { SIFT_TIER_WARM_L1 };
        let nrows = rows.n as u64;
        let all_rows = nrows == plan.total_rows;
        let ninputs = inputs.len() as c_int;
        let ends = if all_rows && !at.reordered && ninputs > 1 {
            pg_dup_slice(&inputs.granule_ends(nrows))?.map_or(core::ptr::null_mut(), |data| data.leak().as_mut_ptr())
        } else {
            ptr::null_mut()
        };
        let ncols = self.spec.ncols.max(1) as usize;
        let (kinds, rb) = (self.spec.kinds, rows.as_ptr());
        // SAFETY: the rows were made for the spec, whose arrays have an entry for each column.
        let (cols, part_gen, moved, mut r) = pg_try(|| unsafe {
            let cols = pg_alloc(None, ncols * size_of::<CSiftColIn>(), false).cast::<CSiftColIn>();
            let part_gen = sift_manifest_new_gen(rel.as_ptr(), 1);
            let mut moved = sift_rowbuf_sort(rb.cast(), ptr::from_ref(spec).cast());
            moved |= sift_rowbuf_cluster_compact(&mut *rb, spec, tier, kinds, ptr::null_mut());
            let r = ptr::from_ref(&crate::f2::storage::l0::rowbuf::api::sift_rowbuf_rows(
                rb,
                cols.cast(),
                ptr::from_ref(spec),
            ))
            .cast::<CSiftRows>()
            .read();
            (cols, part_gen, moved, r)
        })?;
        // SAFETY: the columns were made for the rows, and the strings stay until the part is written.
        let _strings = unsafe { dicts.finish(rows, opt_slice_mut(cols, ncols), res) };
        r.part_flags = flags;
        r.adopt_dicts = merging.adopted.dicts.map_or(ptr::null(), |d| d.as_ptr().cast());
        r.adopt_str_dicts = !at.single_out;
        r.preagg_share = preagg.cast();
        r.derived = derived;
        r.defer_preagg = plan.defer_preagg;
        r.bulk_tail = true;
        if all_rows {
            r.sources = merging.sources.as_ptr();
            r.nsource_gens = merging.sources.len() as i32;
            *granules_preserved = !at.reordered && !moved;
            r.source_order = *granules_preserved;
            if *granules_preserved && ninputs > 1 {
                r.granule_ends = ends;
                r.ngranule_ends = ninputs;
            }
        }
        let traced = !plan.any_unsettled
            && (at.single_out || (plan.total_rows > 0 && all_rows))
            && !plan.mapped
            && outputs.len() == 0
            && ninputs > 0;
        let sources = Sources::Merge(inputs, dicts);
        let (whole_parts, preserved) = (res.aborted_dropped == 0, *granules_preserved);
        let cx = merging.contexts.all();
        // SAFETY: the arrays have an entry for each input, and what the record points to stays until the part is
        // written.
        let desc = pg_try(|| unsafe {
            if traced {
                match draft.as_deref_mut() {
                    None => {
                        let lin = build_lineage(rel, spec, sources, fold, whole_parts, false, &[], nrows);
                        if !lin.is_empty() {
                            r.compact_lineage = lin.as_ptr().cast_mut().cast();
                            r.compact_lineage_len = lin.len() as u64;
                        }
                    }
                    Some(draft) if draft.inline_ok => {
                        let event = sift_transform_capture_inline_full(
                            draft,
                            cx,
                            rel,
                            spec,
                            sources,
                            fold,
                            whole_parts,
                            preserved,
                            part_gen,
                            nrows,
                        );
                        if !event.is_empty() {
                            r.transform_event = event.as_ptr().cast_mut().cast();
                            r.transform_event_len = event.len() as u64;
                        }
                    }
                    Some(_) => {}
                }
                if draft.is_some() || !r.compact_lineage.is_null() {
                    let gs = sift_compact_granule_state_build(rel, sources, fold);
                    if !gs.is_empty() {
                        r.granule_state = gs.as_ptr().cast_mut().cast();
                        r.granule_state_len = gs.len() as u64;
                    }
                }
            }
            let raw_desc = crate::host::sift_part_write_rows(
                rel.as_ptr(),
                part_id,
                part_gen,
                at.level,
                tier,
                ptr::from_ref(&r).cast(),
            );
            let desc: CSiftPartDesc = core::ptr::read((&raw const raw_desc).cast());
            if let Some(draft) = draft.as_deref_mut().filter(|d| traced && !d.populated) {
                let _cx = PgMcxtGuard::switch(cx.as_ptr());
                sift_transform_draft_capture_full(
                    draft,
                    rel,
                    spec,
                    sources,
                    fold,
                    whole_parts,
                    preserved,
                    &desc,
                    nrows,
                );
                sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || sift_corr_row_attach_draft(draft, corr_buf));
            }
            desc
        })?;
        if res.new_gen == 0 {
            res.new_gen = part_gen;
        }
        res.granules_written += u64::from(desc.ngranules);
        res.bytes_out += desc.nbytes;
        (crate::host::bindings().maint.sift_maint_objects)(desc.nbytes);
        Ok(desc)
    }
}

impl SinkHost for PgCompact<'_> {
    type Rows = RowBufGuard;
    fn new_rows(&mut self) -> Result<RowBufGuard, SiftError> {
        let merging = opened(&mut self.job.merging)?;
        let _cx = merging.contexts.switch_to_all();
        // SAFETY: the spec has an entry for each column, and the context lives as long as the compaction.
        unsafe { RowBufGuard::new(&merging.spec, c"sift row buffer") }
    }
    fn rows_stat(&self, rows: &RowBufGuard) -> RowsStat {
        RowsStat { n: rows.n, mem_bytes: rows.mem_bytes as usize }
    }
    fn at_cap(&mut self, rows: &RowBufGuard, incoming_rows: i32) -> Result<bool, SiftError> {
        // SAFETY: the buffer has an element count for each of its groups.
        Ok(unsafe { rowbuf_at_cap(rows, incoming_rows) })
    }
    fn epoch_of_row(&mut self, rows: &RowBufGuard, row: i32) -> Result<i64, SiftError> {
        // SAFETY: the columns hold the rows of the buffer.
        Ok(unsafe { RowEpochs::new(self.job.cut, &opened(&mut self.job.merging)?.spec, rows) }.of(row as usize))
    }
    fn copy_run(
        &mut self,
        dst: &mut RowBufGuard,
        src: &RowBufGuard,
        from: i32,
        epoch: i64,
        max_rows: i32,
    ) -> Result<i32, SiftError> {
        let merging = opened(&mut self.job.merging)?;
        // SAFETY: the columns hold the rows of the buffer.
        let epochs = unsafe { RowEpochs::new(self.job.cut, &merging.spec, src) };
        let split = merging.split;
        let max_elems = u64::from(rowbuf_elem_cap());
        // SAFETY: both buffers were made for the same spec: they have the same groups, and `src` has row `row`.
        let fits = |dst: &RowBufGuard, row: usize| unsafe {
            dst.n < max_rows
                && (0..isize::from(dst.ngroups)).all(|at| {
                    let group = *dst.groups.offset(at) as usize;
                    let starts = *src.estart.add(group);
                    let added = *starts.add(row + 1) - *starts.add(row);
                    u64::from(*dst.nelem.add(group)) + u64::from(added) <= max_elems
                })
        };
        pg_try(|| {
            for row in from..src.n {
                let at = row as usize;
                if (dst.n > 0 && !fits(dst, at)) || (split && epochs.of(at) != epoch) {
                    return row;
                }
                // SAFETY: as above.
                unsafe {
                    let (xmin, cmin) = (*src.xmin.add(at), *src.cmin.add(at));
                    sift_rowbuf_copy_row(dst, src, row, xmin, cmin, 0);
                }
            }
            src.n
        })
    }
    fn mem_used(&mut self) -> Result<usize, SiftError> {
        // SAFETY: the tracker is a live one.
        Ok(unsafe { (crate::host::bindings().crt.sift_mem_used)(self.job.mem) })
    }
    fn merge_under(&mut self, rows: &RowBufGuard) -> Result<bool, SiftError> {
        Ok(opened(&mut self.job.merging)?.order.under(rows.keys()))
    }
    fn write_part(&mut self, mut rows: RowBufGuard, at: FlushAt) -> Result<OutStat, SiftError> {
        let merging = opened(&mut self.job.merging)?;
        let mut flags = if merging.split { part_flag(self.job.cut, at.epoch) } else { 0 };
        if at.level >= u16::from(SIFT_MAX_PART_LEVEL) {
            flags |= SIFT_PART_FLAG_BUILT;
        }
        let cx = merging.contexts.all();
        // SAFETY: the context of the merge is a live one.
        let scratch = pg_try(|| unsafe {
            (crate::host::bindings().crt.sift_mem_allocset_exact_create)(cx.as_ptr(), c"sift compact output".as_ptr())
        })?;
        // SAFETY: `scratch` is the owned memory context created above.
        let scratch =
            unsafe { sift_pg_base::pg::PgMemCtx::from_owned(scratch) }.ok_or_else(crate::storage::common::oom_err)?;
        let (written, freed) = {
            // SAFETY: the guard keeps the context.
            let _cx = unsafe { PgMcxtGuard::switch(scratch.mcxt().as_ptr()) };
            let written = self.job.write_side(&mut rows, at, flags);
            // SAFETY: as above.
            (written, scratch.allocated())
        };
        drop(scratch);
        let desc = written?;
        opened(&mut self.job.merging)?.pending = desc;
        self.job.res.rows_out += rows.n as u64;
        // SAFETY: the buffer lives in its own context.
        let freed = freed + unsafe { sift_f2c_mem_cx_allocated(rows.cx.cast(), true) };
        drop(rows);
        (crate::host::bindings().crt.sift_mem_release_os)(freed);
        pace_pay()?;
        Ok(OutStat { nbytes: desc.nbytes, nrows: desc.nrows })
    }
    fn push_output(&mut self, adopt_dicts: bool) -> Result<(), SiftError> {
        let (rel, part_id) = (self.job.rel, self.job.part_id as u32);
        let merging = opened(&mut self.job.merging)?;
        let pending = merging.pending;
        if adopt_dicts && merging.adopted.is_none() {
            // SAFETY: the dictionaries are those of the part just written, kept until `end_sink`.
            let _guard = merging.contexts.switch_to_all();
            let (part, own) =
                unsafe { crate::storage::build::compact_hooks::sift_compact_open_input(rel, &pending, part_id)? };
            let dicts = crate::storage::granule::part::read_exports::part_codec_dicts(rel, part)?;
            merging.adopted = AdoptedDicts { dicts, cx: unsafe { own.into_raw().as_ref() } };
        }
        self.job.outputs.push(pending);
        Ok(())
    }
    fn output_rows(&self, i: usize) -> u64 {
        self.job.outputs.as_slice()[i].nrows
    }
    fn join_outputs(&mut self, slots: &[usize]) -> Result<(), SiftError> {
        let horizon = self.job.horizon_value();
        let CompactJob { rel, part_id, cut, asked, outputs, res, merging, .. } = &mut self.job;
        let spec = &opened(merging)?.spec;
        pg_try_void(|| unsafe {
            sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
                crate::storage::build::delta_hooks::sift_f2d_compact_join_outputs_try(
                    rel,
                    *part_id,
                    outputs.as_mut_slice(),
                    slots,
                    spec,
                    cut,
                    asked.bounds_hold,
                    horizon,
                    res,
                )
            })
        })
    }
    fn drop_empty_outputs(&mut self, from: usize) -> Result<(), SiftError> {
        let kept = drop_empty_outputs(self.job.outputs.as_mut_slice(), from);
        self.job.outputs.truncate(kept);
        Ok(())
    }
}

impl GranuleHost for PgCompact<'_> {
    fn merge_next(&mut self) -> Result<Option<usize>, SiftError> {
        Ok(opened(&mut self.job.merging)?.order.next_input())
    }
    fn add_source(&mut self, input: usize) -> Result<(), SiftError> {
        opened(&mut self.job.merging)?.sources.push(self.job.inputs.source(input));
        Ok(())
    }
    fn begin_granule(&mut self, input: usize, g: u32) -> Result<u16, SiftError> {
        opened(&mut self.job.merging)?.contexts.enter_granule();
        vac_delay_point()?;
        pace_pay()?;
        Ok(self.job.inputs.dir(input)[g as usize].nrows)
    }
    fn settled_seed(&self, input: usize, g: u32, nrows: u16) -> Vec<u64> {
        self.job.inputs.settled_rows(input, g, nrows).to_vec()
    }
    fn read_granule(&mut self, input: usize, g: u32) -> Result<i32, SiftError> {
        let (rel, inputs) = (self.job.rel, &self.job.inputs);
        let (input_part, dir) = (inputs.opened_part(input)?, inputs.dir(input));
        let part = input_part.as_ptr().cast_mut();
        let desc = &dir[g as usize];
        let bytes = read_granule(rel, input_part, g, desc)?.into_raw().cast();
        let read = pg_try(|| unsafe {
            let view = sift_granule_open_part(rel, part, bytes, desc.data_len, desc);
            let versions = sift_part_read_vers(rel.as_ptr(), part.cast(), dir.as_ptr().cast(), g);
            ReadGranule::new(view, sift_pg_base::guard::opt_slice(versions.cast(), desc.nrows as usize))
        })?;
        let nrows = i32::from(read.nrows());
        opened(&mut self.job.merging)?.granule = read;
        Ok(nrows)
    }
    fn probe_row_bytes(&mut self, input: usize) -> Result<usize, SiftError> {
        let merging = opened(&mut self.job.merging)?;
        let (spec, granule, maps) = (&merging.spec, &merging.granule, merging.dicts.source(input));
        let remap = self.job.inputs.remap(input);
        // SAFETY: the spec has an entry for each column, and the current context outlives the probe.
        let mut probe = unsafe { RowBufGuard::new(spec, c"sift row buffer")? };
        let nrows = i32::from(granule.nrows()).min(1024);
        // SAFETY: the granule is open, and the maps and columns are those of its part.
        pg_try_void(|| unsafe {
            sift_rowbuf_add_granule_mapped(
                &mut probe,
                granule.view(),
                granule.versions().first().map_or(ptr::null(), ptr::from_ref),
                spec,
                maps,
                remap.map_or(ptr::null(), ptr::from_ref),
                0,
                nrows,
            );
        })?;
        Ok(sift_compact_row_bytes_of(&probe))
    }
    fn row_counts(&self) -> (u64, u64) {
        let res = &self.job.res;
        (res.rows_in, res.dead_dropped + res.aborted_dropped)
    }
    fn take_slice(&mut self, input: usize, g: u32, r0: i32, r1: i32) -> Result<(RowBufGuard, usize), SiftError> {
        let CompactJob { rel, asked, inputs, released, fold, corr_buf, merging, .. } = &mut self.job;
        let merging = opened(merging)?;
        let (spec, granule, maps) = (&merging.spec, &merging.granule, merging.dicts.source(input));
        let (part_gen, remap, fold) = (inputs.desc(input).part_gen, inputs.remap(input), *fold);
        let dead = if asked.keep_dead { &[] } else { inputs.settled_rows(input, g, r1 as u16) };

        let row0 = r0 as u32;
        let rows = {
            let _cx = merging.contexts.switch_to_all();
            // SAFETY: the spec has an entry for each column, and the context lives as long as the compaction.
            unsafe { RowBufGuard::new(spec, c"sift row buffer")? }
        };
        let rb = rows.as_ptr();
        // SAFETY: the granule is open and has the rows; the maps, columns and dead rows are those of its part.
        let mut before = None;
        pg_try_void(|| unsafe {
            let (view, versions) = (granule.view(), granule.versions().first().map_or(ptr::null(), ptr::from_ref));
            sift_rowbuf_add_granule_mapped(
                &mut *rb,
                view,
                versions,
                spec,
                maps,
                remap.map_or(ptr::null(), ptr::from_ref),
                r0,
                r1,
            );
            if let Some(remap) = remap {
                sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
                    sift_f2d_compact_drop_cols_wide_try(rel, view, remap, r0, r1, released)
                });
            }
            before = capture_before_fold(corr_buf, &*rb, part_gen, g, row0, dead, fold);
        })?;
        let rows = {
            let _cx = merging.contexts.switch_to_all();
            // SAFETY: the rows were made for the spec, and the list is that of the compaction.
            unsafe { fold_rows(fold, (part_gen, g, row0), rows, spec, released)? }
        };
        let rb = rows.as_ptr();
        // SAFETY: as above.
        unsafe { sift_corr_row_diff_after_fold(corr_buf, before.as_ref(), &*rb, part_gen, g, row0, dead) };
        let bytes = sift_compact_row_bytes_of(&rows);
        Ok((rows, bytes))
    }
    fn filter_slice(
        &mut self,
        input: usize,
        g: u32,
        r0: i32,
        rows: &mut RowBufGuard,
        settled: Option<&mut [u64]>,
    ) -> Result<(), SiftError> {
        let CompactJob { rel, asked, inputs, released, res, horizon, fold_buf, merging, .. } = &mut self.job;

        let rb = rows.as_ptr();
        // SAFETY: the bitmaps have a bit for each row of the granule, and the list is that of the compaction.
        let mut wide = pg_try(|| unsafe {
            let mut wide = SiftExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
            let mut filter = CompactRowFilter {
                dead: inputs.settled_rows(input, g, inputs.dir(input)[g as usize].nrows),
                settled,
                part_gen: inputs.desc(input).part_gen,
                granule: g,
                row0: r0 as u32,
                hc: horizon,
                res: *res,
                rel,
                wide: &mut wide,
                fold_buf: fold_buf.as_deref_mut(),
                keep_dead: asked.keep_dead,
            };
            sift_rowbuf_drop_if(&mut *rb, |rows, r| sift_compact_filter_row(rows, r, &mut filter));
            wide
        })?;
        unsafe { released.release_list().drain(wide.release_list())? };
        opened(merging)?.order.read(input, rows.keys());
        Ok(())
    }
    fn end_granule(&mut self, input: usize, g: u32, last: bool) -> Result<(), SiftError> {
        let merging = opened(&mut self.job.merging)?;
        merging.contexts.leave_granule();
        let cx = merging.contexts.granule();
        // SAFETY: the context of the granule is a live one.
        let allocated = unsafe { sift_f2c_mem_cx_allocated(cx.as_ptr(), false) };
        if last {
            // SAFETY: a stop point for tests.
            pg_try_void(|| unsafe { crate::storage::compact::runner::f2cv_op::sift_f2c_gate_rows() })?;
        }
        merging.granule = ReadGranule::none();
        // SAFETY: nothing refers to the granule any more.
        unsafe { sift_f2d_mcxt_reset(cx.as_ptr()) };
        (crate::host::bindings().crt.sift_mem_release_os)(allocated.saturating_sub(SIFT_MEM_INIT_BLOCK));
        self.job.inputs.set_read_up_to(input, g + 1);
        merging.order.set_done(input, last);
        Ok(())
    }
    fn finish_input(&mut self, input: usize, done: bool) -> Result<(), SiftError> {
        let CompactJob { inputs, released, merging, .. } = &mut self.job;
        opened(merging)?.order.set_done(input, done);
        if done && !inputs.shared(input) {
            unsafe { released.release_list() }.append(&inputs.opened_part(input)?.blocks())?;
        }
        Ok(())
    }
}
