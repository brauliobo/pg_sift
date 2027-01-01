use crate::f2::storage::abi::base::{sift_f2d_current_mcxt, sift_f2d_mcxt_delete};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::corr_row::corrections_for;
use crate::f2::storage::compact::dict::DictMerge;
use crate::f2::storage::compact::epoch::cut_splits;
use crate::f2::storage::compact::hybrid::ops::sift_compact_hybrid_parts_disjoint;
use crate::f2::storage::compact::job::{
    AdoptedDicts, CompactJob, InputPlan, MergeContexts, Merging, ReadGranule, opened,
};
use crate::f2::storage::compact::runner::hybrid::api::sift_compact_hybrid_write;
use crate::f2::storage::compact::runner::par_api::sift_compact_par_run;
use crate::f2::storage::compact::runner::pg_try::{pg_try, sift_f2c_compact_visit};
use crate::f2::storage::compact::sink::*;
use core::ffi::c_int;

use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_f2_compact::compact_exec::plan_write_outputs;
use sift_f2_compact::epoch::EpochTable;
use sift_f2_compact::merge_order::{MergeOrder, key_order};
use sift_f2_compact::sink::{InputSpan, SinkParams};
use sift_f2_compact::write_outputs::{ParOutcome, WriteHost, WriteInputs};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

impl WriteHost for PgCompact<'_> {
    fn inputs(&mut self) -> Result<WriteInputs, SiftError> {
        sift_f2c_compact_visit(36);
        self.job.outputs.truncate(0);
        let CompactJob { rel, asked, inputs, res, fold, plan, corr_buf, .. } = &mut self.job;
        // SAFETY: the current context lives as long as the compaction.
        *corr_buf = unsafe { corrections_for(rel)? };
        let of_parts = |field: fn(&CSiftPartDesc) -> u64| inputs.descs().map(field).collect::<Vec<_>>();
        let levels: Vec<u16> = inputs.descs().map(|d| u16::from(d.level)).collect();
        let remapped: Vec<bool> = (0..inputs.len()).map(|i| inputs.remap(i).is_some()).collect();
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
        let descs: Vec<_> = inputs.descs().collect();
        let mut blocks = Vec::new();
        let mut joined: CSiftPartDesc = FromZeros::new_zeroed();
        let done = pg_try(|| unsafe {
            crate::storage::compact::runner::pg_try::run_pg_call_out(rel, false, || {
                crate::storage::build::delta_hooks::sift_f2d_compact_join_scratch_try(
                    rel,
                    *part_id,
                    &descs,
                    spec,
                    cut,
                    asked.bounds_hold,
                    horizon,
                    asked.keep_level,
                    false,
                    &mut blocks,
                    res,
                    &mut joined,
                )
            })
        })?;
        if done {
            unsafe { released.release_list() }.append(&blocks)?;
            outputs.push(joined);
        }
        Ok(done)
    }
    fn try_hybrid(&mut self) -> Result<bool, SiftError> {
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
            derived,
            plan,
            ..
        } = &mut self.job;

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
                derived.as_deref_mut().filter(|view| !view.snapshot.is_null()),
                asked.action == SIFT_COMPACT_JOIN_ONLY,
                draft.as_deref_mut(),
                res,
                released,
                outputs,
            )
        })
    }
    fn parallel_suits(&mut self) -> Result<bool, SiftError> {
        let CompactJob { spec, inputs, plan, .. } = &self.job;
        Ok(spec.nsort == 0 || sift_compact_hybrid_parts_disjoint(inputs) || (plan.all_l2 && plan.any_dead))
    }
    fn try_parallel(&mut self) -> Result<ParOutcome, SiftError> {
        let horizon = self.job.horizon_value();
        let CompactJob { rel, part_id, cut, asked, inputs, outputs, released, res, .. } = &mut self.job;
        let order = key_order(&inputs.descs().map(|d| d.key_lo).collect::<Vec<_>>());
        let descs: Vec<CSiftPartDesc> = order.iter().map(|&i| *inputs.desc(i)).collect();
        let granules: Vec<u32> = order.iter().map(|&i| inputs.ngranules(i)).collect();
        let outcome = pg_try(|| unsafe {
            sift_compact_par_run(
                rel,
                *part_id,
                &descs,
                &granules,
                cut,
                asked.bounds_hold,
                horizon,
                res,
                released,
                outputs,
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
        let dicts = match dominant {
            Some(input) => {
                crate::storage::granule::part::read_exports::part_codec_dicts(rel, inputs.opened_part(input)?)?
            }
            None => None,
        };
        let adopted = AdoptedDicts { dicts, cx: None };
        let folded = if fold.is_none() {
            &[][..]
        } else {
            pg_try(|| unsafe { sift_f2c_fold_leaves(fold, spec.ncols as usize) })?
        };
        let budget = mem.budget;
        let dicts =
            unsafe { DictMerge::plan(rel, *part_id as u32, inputs, spec, folded, budget / SIFT_COMPACT_DICT_SHARE)? };
        let mut merged_spec = dicts.spec(spec);
        if (0..inputs.len()).any(|i| inputs.remap(i).is_some_and(|r| r.incomplete)) {
            // SAFETY: the relation is open.
            merged_spec.col_ids = unsafe {
                sift_f2_unnamed_path_ids(&*crate::storage::store::store_open_impl(rel)?.as_ptr())?.into_raw().cast()
            };
        }
        // SAFETY: the current context lives as long as the compaction, and the new one until `end_sink`.
        let contexts = unsafe {
            let all = sift_f2d_current_mcxt();
            let granule = pg_try(|| {
                (crate::host::bindings().crt.sift_mem_allocset_exact_create)(all, c"sift compact granule".as_ptr())
            })?;
            MergeContexts::new(sift_pg_base::pg::context(all), sift_pg_base::pg::context(granule))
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
        inputs.read_directory(input, rel)?;
        let (g_lo, g_hi) = inputs.span(input);
        let unfrozen = inputs.desc(input).flags & SIFT_PART_FLAG_UNFROZEN as u16 != 0;
        Ok(InputSpan { g_lo, g_hi, marks_settled: self.job.asked.keep_dead && unfrozen })
    }
    fn close_input(&mut self, input: usize) -> Result<(), SiftError> {
        if self.job.plan.dominant != Some(input) {
            // SAFETY: every row of the part was read.
            self.job.inputs.close(input);
        }
        Ok(())
    }
    fn end_sink(&mut self) -> Result<(), SiftError> {
        let merging = opened(&mut self.job.merging)?;
        // SAFETY: the outputs are written, and nothing reads the granule, the part or the dictionaries any more.
        unsafe {
            sift_f2d_mcxt_delete(merging.contexts.granule().as_ptr());
            if let Some(input) = self.job.plan.dominant {
                self.job.inputs.close(input);
            }
            if let Some(cx) = merging.adopted.cx {
                (crate::host::bindings().crt.sift_mem_delete_release)(cx.as_ptr());
            }
        }
        Ok(())
    }
    fn granules_preserved(&self) -> bool {
        self.job.granules_preserved
    }
}
