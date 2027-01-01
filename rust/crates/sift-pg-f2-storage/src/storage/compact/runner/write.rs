use crate::f2::storage::abi::base::{sift_f2d_current_mcxt, sift_f2d_mcxt_delete};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::corr_row::sift_corr_row_init;
use crate::f2::storage::compact::dict::DictMerge;
use crate::f2::storage::compact::epoch::cut_splits;
use crate::f2::storage::compact::hybrid::ops::sift_compact_hybrid_parts_disjoint;
use crate::f2::storage::compact::job::{
    AdoptedDicts, CompactJob, InputPlan, MergeContexts, Merging, ReadGranule, opened,
};
use crate::f2::storage::compact::runner::hybrid::api::sift_compact_hybrid_write;
use crate::f2::storage::compact::runner::par_api::sift_compact_par_run;
use crate::f2::storage::compact::runner::pg_try::{pg_try, pg_try_void, sift_f2c_compact_visit};
use crate::f2::storage::compact::sink::*;
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_f2_compact::compact_exec::plan_write_outputs;
use sift_f2_compact::epoch::EpochTable;
use sift_f2_compact::merge_order::{MergeOrder, key_order};
use sift_f2_compact::sink::{InputSpan, SinkParams};
use sift_f2_compact::write_outputs::{ParOutcome, WriteHost, WriteInputs};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;

impl WriteHost for PgCompact<'_> {
    fn inputs(&mut self) -> Result<WriteInputs, SiftError> {
        sift_f2c_compact_visit(36);
        self.job.outputs.truncate(0);
        let CompactJob { rel, asked, inputs, res, fold, plan, corr_buf, .. } = &mut self.job;
        // SAFETY: the current context lives as long as the compaction.
        pg_try_void(|| unsafe { sift_corr_row_init(corr_buf, rel.as_ptr().cast(), sift_f2d_current_mcxt()) })?;
        let of_parts = |field: fn(&CSiftPartDesc) -> u64| inputs.descs().map(field).collect::<Vec<_>>();
        let levels: Vec<u16> = inputs.descs().map(|d| u16::from(d.level)).collect();
        let remapped: Vec<bool> = inputs.remaps().iter().map(|r| !r.is_null()).collect();
        let unsettled: Vec<bool> = (0..inputs.len()).map(|i| inputs.dead(i).unsettled).collect();
        let written = plan_write_outputs(
            &levels,
            &of_parts(|d| d.nbytes),
            &of_parts(|d| d.nrows),
            &of_parts(|d| d.ndead),
            &remapped,
            &unsettled,
            asked.action,
            asked.keep_level,
        );
        // SAFETY: the fold is open.
        let folds = |d: &CSiftPartDesc| unsafe { sift_f2c_fold_folds_part(*fold, d.part_gen) };
        let folding = !fold.is_none() && inputs.descs().any(folds);
        res.nparts_in = inputs.len() as c_int;
        *plan = InputPlan {
            dominant: usize::try_from(written.dominant).ok(),
            total_rows: if !asked.slice && !written.mapped && !folding { written.total_rows } else { 0 },
            input_bytes: written.input_bytes,
            out_level: written.out_level,
            mapped: written.mapped,
            any_unsettled: written.any_unsettled,
            any_dead: written.any_dead,
            all_l2: written.all_l2,
            defer_preagg: written.defer_preagg,
            folding,
        };
        Ok(WriteInputs {
            mapped: written.mapped,
            drop_dead: written.drop_dead,
            folding,
            carry_lookup: self.job.derived_has_snapshot(),
            any_unsettled: written.any_unsettled,
            out_level: written.out_level,
        })
    }
    fn try_join(&mut self) -> Result<bool, SiftError> {
        let horizon = self.job.horizon_value();
        let CompactJob { rel, part_id, spec, cut, asked, inputs, outputs, released, res, .. } = &mut self.job;
        let (descs, n, (ext, next)) = (inputs.desc_ptrs(), inputs.len() as c_int, released.variables());
        let descs = descs.as_ptr().cast();
        let mut joined: CSiftPartDesc = FromZeros::new_zeroed();
        // SAFETY: the descriptors are those of live parts.
        let done = pg_try(|| unsafe {
            sift_compact_join_parts_at_level(
                rel,
                *part_id,
                descs,
                n,
                *spec,
                ptr::from_ref(*cut).cast(),
                asked.bounds_hold,
                horizon,
                asked.keep_level,
                ext,
                next,
                ptr::from_mut(*res).cast(),
                (&raw mut joined).cast(),
            )
        })?;
        if done {
            // SAFETY: there are no outputs yet, and the current context lives as long as the compaction.
            unsafe { outputs.push(sift_f2d_current_mcxt(), &mut 0, joined)? };
        }
        Ok(done)
    }
    fn try_hybrid(&mut self) -> Result<bool, SiftError> {
        let derived = if self.job.derived_has_snapshot() { self.job.derived_ptr() } else { ptr::null_mut() };
        let CompactJob {
            rel,
            part_id,
            spec,
            cut,
            asked,
            inputs,
            outputs,
            released,
            res,
            mem,
            horizon,
            fold,
            draft,
            plan,
            ..
        } = &mut self.job;
        let ((ext, next), (out, nout)) = (released.variables(), outputs.variables());
        // SAFETY: the job holds the inputs and output lists through the write.
        pg_try(|| unsafe {
            sift_compact_hybrid_write(
                rel,
                *part_id,
                inputs,
                spec,
                cut,
                asked.bounds_hold,
                horizon,
                asked.slack,
                *mem,
                if plan.folding { *fold } else { crate::storage::compact::CompactFold::NONE },
                derived,
                asked.action == SIFT_COMPACT_JOIN_ONLY,
                draft.as_deref_mut().map_or(ptr::null_mut(), ptr::from_mut),
                *res,
                ext,
                next,
                out,
                nout,
            )
        })
    }
    fn parallel_suits(&mut self) -> Result<bool, SiftError> {
        let CompactJob { spec, inputs, plan, .. } = &self.job;
        // SAFETY: the descriptors are those of the inputs.
        let disjoint =
            || unsafe { sift_compact_hybrid_parts_disjoint(inputs.desc_ptrs().as_ptr(), inputs.len() as c_int) };
        Ok(spec.nsort == 0 || disjoint() || (plan.all_l2 && plan.any_dead))
    }
    fn try_parallel(&mut self) -> Result<ParOutcome, SiftError> {
        let horizon = self.job.horizon_value();
        let CompactJob { rel, part_id, cut, asked, inputs, outputs, released, res, .. } = &mut self.job;
        let order = key_order(&inputs.descs().map(|d| d.key_lo).collect::<Vec<_>>());
        let descs: Vec<CSiftPartDesc> = order.iter().map(|&i| *inputs.desc(i)).collect();
        let granules: Vec<u32> = order.iter().map(|&i| inputs.ngranules(i)).collect();
        let (descs, granules, n) = (descs.as_ptr(), granules.as_ptr(), inputs.len() as c_int);
        let ((ext, next), (out, nout)) = (released.variables(), outputs.variables());
        // SAFETY: the job holds the inputs and output lists through the write.
        let outcome = pg_try(|| unsafe {
            sift_compact_par_run(
                rel,
                *part_id,
                descs,
                granules,
                n,
                *cut,
                asked.bounds_hold,
                horizon,
                *res,
                ext,
                next,
                out,
                nout,
            )
        })?;
        Ok(match outcome {
            0 => ParOutcome::Off,
            1 => ParOutcome::Done,
            _ => ParOutcome::Unsettled,
        })
    }
    fn begin_sink(&mut self) -> Result<SinkParams, SiftError> {
        let dominant = self.job.plan.dominant;
        if let Some(input) = dominant {
            self.job.open_part(input)?;
        }
        let CompactJob { rel, part_id, spec, cut, asked, inputs, res, mem, fold, plan, merging, .. } = &mut self.job;
        let (rel, spec, cut) = (*rel, *spec, *cut);
        res.stripped = (0..inputs.len()).map(|i| inputs.dead(i).stripped).fold(res.stripped, u64::max);
        let adopted = match dominant.map(|input| inputs.part(input).0) {
            // SAFETY: the part stays open until `end_sink`, and its dictionaries as long.
            Some(part) => unsafe {
                let part = sift_pg_col::host::types::OpenPart::borrow(part.cast())?;
                let dicts = crate::storage::granule::part::read_exports::part_codec_dicts(rel, part.into())?;
                AdoptedDicts::new(dicts.map_or(ptr::null(), |ds| ds.as_ptr().cast()), ptr::null_mut())
            },
            None => AdoptedDicts::NONE,
        };
        let folded = if fold.is_none() {
            ptr::null()
        } else {
            // SAFETY: the fold is open.
            pg_try(|| unsafe { sift_f2c_fold_leaves(*fold) })?
        };
        let budget = mem.budget;
        let remaps = inputs.remaps();
        // SAFETY: the descriptors, parts and columns are those of the inputs.
        let dicts = unsafe {
            DictMerge::plan(
                rel,
                *part_id as u32,
                &inputs.desc_ptrs(),
                &inputs.parts(),
                &remaps,
                spec,
                folded,
                budget / SIFT_COMPACT_DICT_SHARE,
            )?
        };
        let mut merged_spec = dicts.spec(spec);
        // SAFETY: a remap that is not null is one of an input.
        if remaps.iter().any(|r| unsafe { r.as_ref() }.is_some_and(|r| r.incomplete)) {
            // SAFETY: the relation is open.
            merged_spec.col_ids =
                pg_try(|| unsafe { sift_f2_unnamed_path_ids(sift_f2_store_open(rel.as_ptr())) })?.cast();
        }
        // SAFETY: the current context lives as long as the compaction, and the new one until `end_sink`.
        let contexts = unsafe {
            let all = sift_f2d_current_mcxt();
            let granule = pg_try(|| {
                (crate::host::bindings().crt.sift_mem_allocset_exact_create)(all, c"sift compact granule".as_ptr())
            })?;
            MergeContexts::new(all, granule)
        };
        let merging = merging.insert(Merging {
            dicts,
            spec: merged_spec,
            split: cut_splits(cut, spec),
            order: MergeOrder::new(inputs.descs().map(|d| d.key_lo)),
            sources: Vec::with_capacity(inputs.len()),
            adopted,
            preaggs: EpochTable::default(),
            pending: FromZeros::new_zeroed(),
            outputs_cap: 0,
            contexts,
            granule: ReadGranule::none(),
        });
        Ok(SinkParams {
            split: merging.split,
            folding: plan.folding,
            epoch_none: cut.epoch_kind == 0,
            bounds_hold: asked.bounds_hold,
            out_level: plan.out_level,
            nsort: spec.nsort,
            row_cap: super::output_row_cap(budget, crate::storage::l0::rowbuf::sift_r3_rb_row_cap() as i32),
            granule_rows: sift_f2d_granule_rows() as i32,
            input_bytes: plan.input_bytes,
            budget,
        })
    }
    fn open_input(&mut self, input: usize) -> Result<InputSpan, SiftError> {
        self.job.open_part(input)?;
        let (rel, inputs) = (self.job.rel, &mut self.job.inputs);
        if inputs.dir(input).is_empty() {
            let (part, cx) = inputs.part(input);
            // SAFETY: the part is open and lives in `cx`, and so does its directory.
            unsafe {
                let dir = pg_try(|| {
                    let _cx = PgMcxtGuard::switch(cx);
                    sift_part_granule_dir(rel, part)
                })?;
                inputs.set_dir(input, dir);
            }
        }
        let (g_lo, g_hi) = inputs.span(input);
        let unfrozen = inputs.desc(input).flags & SIFT_PART_FLAG_UNFROZEN as u16 != 0;
        Ok(InputSpan { g_lo, g_hi, marks_settled: self.job.asked.keep_dead && unfrozen })
    }
    fn close_input(&mut self, input: usize) -> Result<(), SiftError> {
        if self.job.plan.dominant != Some(input) {
            // SAFETY: every row of the part was read.
            unsafe { (crate::host::bindings().crt.sift_mem_delete_release)(self.job.inputs.part(input).1) };
        }
        Ok(())
    }
    fn end_sink(&mut self) -> Result<(), SiftError> {
        let merging = opened(&mut self.job.merging)?;
        // SAFETY: the outputs are written, and nothing reads the granule, the part or the dictionaries any more.
        unsafe {
            sift_f2d_mcxt_delete(merging.contexts.granule());
            if let Some(input) = self.job.plan.dominant {
                (crate::host::bindings().crt.sift_mem_delete_release)(self.job.inputs.part(input).1);
            }
            if !merging.adopted.context().is_null() {
                (crate::host::bindings().crt.sift_mem_delete_release)(merging.adopted.context());
            }
        }
        Ok(())
    }
    fn granules_preserved(&self) -> bool {
        self.job.granules_preserved
    }
}
