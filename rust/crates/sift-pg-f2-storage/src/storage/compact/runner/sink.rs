use crate::f2::storage::abi::base::{pg_alloc, sift_f2d_alloc_huge, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::consts::{SIFT_TIER_COLD_L2, SIFT_TIER_WARM_L1};
use crate::f2::storage::abi::structs::{CSiftColIn, CSiftPartDesc, CSiftRows};
use crate::f2::storage::compact::corr_row::{
    sift_corr_row_attach_draft, sift_corr_row_capture_dead, sift_corr_row_diff_after_fold,
    sift_corr_row_snapshot_before_fold,
};
use crate::f2::storage::compact::epoch::{RowEpochs, part_flag};
use crate::f2::storage::compact::fold_rows::fold_rows;
use crate::f2::storage::compact::job::{AdoptedDicts, CompactJob, ReadGranule, opened};
use crate::f2::storage::compact::runner::part_io::{
    drop_empty_outputs, sift_compact_adopt_part_dicts, sift_compact_release_part,
};
use crate::f2::storage::compact::runner::pg_try::{
    McxtOwnedGuard, SIFT_MAX_PART_LEVEL, compact_filter_row_tramp, pg_try, pg_try_void, rowbuf_at_cap, rowbuf_elem_cap,
    sift_f2c_compact_visit,
};
use crate::f2::storage::compact::runner::xform_lineage_api::{
    sift_compact_granule_state_build, sift_compact_lineage_build_full, sift_transform_capture_inline_full,
    sift_transform_draft_capture_full,
};
use crate::f2::storage::compact::sink::*;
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
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_BUILT;
use sift_f2_compact::compact_exec::compute_granule_ends;
use sift_f2_compact::sink::{FlushAt, GranuleHost, OutStat, RowsStat, SinkHost};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_core::sys::root::extent::{ReleaseExtents, SiftExtVec};

impl CompactJob<'_> {
    /// Writes `rows` as a part with the current memory context for what that needs.
    fn write_side(&mut self, rows: &mut RowBufGuard, at: FlushAt, flags: u32) -> Result<CSiftPartDesc, SiftError> {
        sift_f2c_compact_visit(35);
        let (part_id, derived) = (self.part_id as u32, self.derived_ptr());
        let Self { rel, asked, inputs, outputs, res, fold, draft, plan, corr_buf, granules_preserved, merging, .. } =
            self;
        let merging = opened(merging)?;
        let preagg = merging.preagg_share(at.epoch, asked.slack).map_or(ptr::null_mut(), ptr::from_mut);
        let (dicts, spec, fold) = (&merging.dicts, &merging.spec, fold.as_ptr());
        let tier = if at.level >= u16::from(SIFT_MAX_PART_LEVEL) { SIFT_TIER_COLD_L2 } else { SIFT_TIER_WARM_L1 };
        let nrows = rows.n as u64;
        let all_rows = nrows == plan.total_rows;
        let ninputs = inputs.len() as c_int;
        let ends = if all_rows && !at.reordered && ninputs > 1 {
            pg_dup_slice(&compute_granule_ends(&inputs.descs().map(|d| d.nrows).collect::<Vec<_>>(), nrows))?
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
        r.adopt_dicts = merging.adopted.dicts();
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
                        r.compact_lineage = sift_compact_lineage_build_full(
                            rel,
                            spec,
                            sources,
                            fold,
                            whole_parts,
                            false,
                            nrows,
                            &mut r.compact_lineage_len,
                        );
                    }
                    Some(draft) if draft.inline_ok => {
                        r.transform_event = sift_transform_capture_inline_full(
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
                            &mut r.transform_event_len,
                        );
                    }
                    Some(_) => {}
                }
                if draft.is_some() || !r.compact_lineage.is_null() {
                    r.granule_state = sift_compact_granule_state_build(rel, sources, fold, &mut r.granule_state_len);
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
                let _cx = PgMcxtGuard::switch(cx);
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
                sift_corr_row_attach_draft(ptr::from_mut(draft).cast(), corr_buf);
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
            (crate::host::bindings().crt.sift_mem_allocset_exact_create)(cx, c"sift compact output".as_ptr())
        })?;
        // SAFETY: `scratch` is the owned memory context created above.
        let scratch = unsafe { McxtOwnedGuard::new(scratch, false) };
        let (written, freed) = {
            // SAFETY: the guard keeps the context.
            let _cx = unsafe { PgMcxtGuard::switch(scratch.cx()) };
            let written = self.job.write_side(&mut rows, at, flags);
            // SAFETY: as above.
            (written, unsafe { sift_f2c_mem_cx_allocated(scratch.cx(), true) })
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
        let (cx, pending) = (merging.contexts.all(), merging.pending);
        if adopt_dicts && merging.adopted.is_none() {
            // SAFETY: the dictionaries are those of the part just written, kept until `end_sink`.
            merging.adopted = pg_try(|| unsafe {
                let mut own = ptr::null_mut();
                let dicts = sift_compact_adopt_part_dicts(rel, &pending, part_id, cx, &mut own);
                AdoptedDicts::new(dicts, own)
            })?;
        }
        // SAFETY: a merge begins without outputs, and only this function adds to them.
        unsafe { self.job.outputs.push(cx, &mut merging.outputs_cap, pending) }
    }
    fn output_rows(&self, i: usize) -> u64 {
        self.job.outputs.as_slice()[i].nrows
    }
    fn join_outputs(&mut self, slots: &[usize]) -> Result<(), SiftError> {
        let slots: Vec<c_int> = slots.iter().map(|&s| s as c_int).collect();
        let horizon = self.job.horizon_value();
        let CompactJob { rel, part_id, cut, asked, outputs, res, merging, .. } = &mut self.job;
        let spec = &opened(merging)?.spec;
        let (out, slots, n) = (outputs.as_mut_slice().as_mut_ptr(), slots.as_ptr(), slots.len() as c_int);
        // SAFETY: the slots are indexes of outputs.
        pg_try_void(|| unsafe {
            sift_compact_join_outputs(rel, *part_id, out, slots, n, spec, *cut, asked.bounds_hold, horizon, *res);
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
        let (part, dir) = (inputs.part(input).0, inputs.dir(input));
        let desc = &dir[g as usize];
        // SAFETY: the current context is that of the granule, which holds its bytes until the next one is read.
        let bytes = unsafe { sift_f2d_alloc_huge(None, desc.data_len as usize, false)? }.cast::<c_char>();
        // SAFETY: the input is open, and `desc` describes its granule `g`.
        let read = pg_try(|| unsafe {
            sift_part_read_granule_into(rel.as_ptr(), part, g, ptr::null(), desc, bytes);
            let view = sift_granule_open_part(rel, part, bytes, desc.data_len, desc);
            let versions = sift_part_read_vers(rel.as_ptr(), part.cast(), dir.as_ptr().cast(), g);
            ReadGranule::new(view, versions.cast())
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
                granule.versions().cast(),
                spec,
                maps,
                remap,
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
        let (part_gen, remap, fold) = (inputs.desc(input).part_gen, inputs.remap(input), fold.as_ptr());
        let dead = if asked.keep_dead { ptr::null() } else { inputs.settled_table(input) };
        let (ext, next) = released.variables();
        let row0 = r0 as u32;
        let rows = {
            let _cx = merging.contexts.switch_to_all();
            // SAFETY: the spec has an entry for each column, and the context lives as long as the compaction.
            unsafe { RowBufGuard::new(spec, c"sift row buffer")? }
        };
        let rb = rows.as_ptr();
        // SAFETY: the granule is open and has the rows; the maps, columns and dead rows are those of its part.
        let before = pg_try(|| unsafe {
            let (view, versions) = (granule.view(), granule.versions().cast());
            sift_rowbuf_add_granule_mapped(&mut *rb, view, versions, spec, maps, remap, r0, r1);
            if let Some(remap) = remap.as_ref() {
                sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
                    sift_f2d_compact_drop_cols_wide_try(rel, view, remap, r0, r1, released)
                });
            }
            if !asked.keep_dead {
                sift_corr_row_capture_dead(corr_buf, rb, part_gen, g, row0, dead);
            }
            sift_corr_row_snapshot_before_fold(corr_buf, rb, part_gen, g, fold)
        })?;
        let rows = {
            let _cx = merging.contexts.switch_to_all();
            // SAFETY: the rows were made for the spec, and the list is that of the compaction.
            unsafe { fold_rows(fold, (part_gen, g, row0), rows, spec, (ext, next))? }
        };
        let rb = rows.as_ptr();
        // SAFETY: as above.
        pg_try_void(|| unsafe { sift_corr_row_diff_after_fold(corr_buf, before, rb, part_gen, g, row0, dead) })?;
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
        let (ext, next) = released.variables();
        let rb = rows.as_ptr();
        // SAFETY: the bitmaps have a bit for each row of the granule, and the list is that of the compaction.
        let mut wide = SiftExtVec::default();
        unsafe {
            pg_try_void(|| {
                let mut filter = CSiftCompactRowFilter {
                    dead: inputs.settled_table(input).cast_mut().cast(),
                    settled: settled.map_or(ptr::null_mut(), <[u64]>::as_mut_ptr),
                    part_gen: inputs.desc(input).part_gen,
                    granule: g,
                    row0: r0 as u32,
                    hc: ptr::from_mut(*horizon).cast(),
                    res: *res,
                    rel: rel.as_ptr(),
                    wide: &raw mut wide,
                    fold_buf: fold_buf.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut),
                    keep_dead: asked.keep_dead,
                    _pad: [0; 7],
                };
                let _ = sift_rowbuf_drop_if(rb.cast(), Some(compact_filter_row_tramp), (&raw mut filter).cast());
            })?;
            if let Some(mut dst) = ReleaseExtents::from_raw(ext.cast(), next) {
                dst.drain(wide.release_list())?;
            }
        }
        opened(merging)?.order.read(input, rows.keys());
        Ok(())
    }
    fn end_granule(&mut self, input: usize, g: u32, last: bool) -> Result<(), SiftError> {
        let merging = opened(&mut self.job.merging)?;
        merging.contexts.leave_granule();
        let cx = merging.contexts.granule();
        // SAFETY: the context of the granule is a live one.
        let allocated = unsafe { sift_f2c_mem_cx_allocated(cx, false) };
        if last {
            // SAFETY: a stop point for tests.
            pg_try_void(|| unsafe { crate::storage::compact::runner::f2cv_op::sift_f2c_gate_rows() })?;
        }
        merging.granule = ReadGranule::none();
        // SAFETY: nothing refers to the granule any more.
        unsafe { sift_f2d_mcxt_reset(cx) };
        (crate::host::bindings().crt.sift_mem_release_os)(allocated.saturating_sub(SIFT_MEM_INIT_BLOCK));
        self.job.inputs.set_read_up_to(input, g + 1);
        merging.order.set_done(input, last);
        Ok(())
    }
    fn finish_input(&mut self, input: usize, done: bool) -> Result<(), SiftError> {
        let CompactJob { inputs, released, merging, .. } = &mut self.job;
        opened(merging)?.order.set_done(input, done);
        if done && !inputs.shared(input) {
            let (part, (ext, next)) = (inputs.part(input).0, released.variables());
            // SAFETY: the part is open, and all of its rows were read.
            pg_try_void(|| unsafe { sift_compact_release_part(part, ext, next) })?;
        }
        Ok(())
    }
}
