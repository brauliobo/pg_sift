//! `WriteHost` implementation for `PgCompact`.
#![allow(unused_imports)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::format::{SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_compact::compact_exec::plan_write_outputs;
use sift_f2_compact::sink::{
    FlushAt, GranuleHost, InputSpan, OutStat, RowsStat, SettledRows, SinkHost, SinkParams,
};
use sift_f2_compact::write_outputs::{
    Deletes, OnlineHost, OnlinePlan, ParOutcome, WriteHost, WriteInputs,
};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::{
    sift_compact_key_order, sift_compact_merge_begin, sift_compact_merge_next,
    sift_compact_merge_read, sift_compact_merge_under,
};
use crate::f2_derived_compact_ffi::compact_epoch::{
    sift_epoch_bounds_hold, sift_epoch_cut_splits, sift_epoch_of_row, sift_epoch_part_flag,
    sift_epoch_sink_ensure, sift_epoch_sink_init, sift_epoch_sink_preagg,
};
use crate::f2_part_l0_ffi::rowbuf_reorder::sift_rowbuf_drop_if;
use crate::f2d_storage_ffi::abi::{
    CExtent, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_repalloc_huge,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftEpochSink, CSiftPartDesc, CSiftRowBuf};
use crate::f2d_storage_ffi::compact_core_ffi::adopt_api::{
    sift_compact_adopt_deletes, sift_compact_collect_meanwhile, sift_compact_collect_settled_dead,
    sift_compact_collect_unsettled_dead,
};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_adopt_part_dicts, sift_compact_drop_dead_outputs, sift_compact_output_row_cap,
    sift_compact_preagg_slack, sift_compact_release_outputs, sift_compact_release_part,
};
use crate::f2d_storage_ffi::compact_core_ffi::hybrid_api::sift_compact_hybrid_write;
use crate::f2d_storage_ffi::compact_core_ffi::par_api::sift_compact_par_run;
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{
    CSiftCompactIn, PG_EXCLUSIVE_LOCK, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO,
    SIFT_MAX_PART_LEVEL, SIFT_PART_CHANGE, pg_try, pg_try_void, sift_f2c_compact_visit,
    sift_f2c_gate, sift_f2c_holdoff_count, sift_f2c_page_lock, sift_maint_par_commit_lock,
};
use crate::f2d_storage_ffi::compact_core_ffi::xform_lineage_api::sift_transform_inline_ok;
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::{
    sift_transform_commit, sift_transform_dep_hint_begin, sift_transform_needed,
};
use crate::f2d_storage_ffi::compact_core_ffi::{
    sift_compact_any_packed_slot, sift_compact_drop_cols_wide, sift_compact_read_inputs,
};
use crate::f2d_storage_ffi::compact_corr_row_ffi::{
    sift_corr_row_capture_dead, sift_corr_row_diff_after_fold, sift_corr_row_init,
    sift_corr_row_snapshot_before_fold,
};
use crate::f2d_storage_ffi::compact_dict_ffi::sift_dict_merge_plan_from;
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactDeletes;
use crate::f2d_storage_ffi::compact_sink_ffi::*;
use crate::f2d_storage_ffi::compact_walk_api::{
    sift_compact_filter_row, sift_compact_row_bytes_of, sift_compact_rows_stat,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::hybrid_ops_ffi::sift_compact_hybrid_parts_disjoint;
use crate::f2d_storage_ffi::pg_prims::{pace_pay, vac_delay_point};
use crate::flip7_core_root::extent::{SiftExtVec, sift_ext_vec_drain};
use crate::guard::opt_slice;
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::memtrack::{sift_mem_delete_release, sift_mem_release_os, sift_mem_used};
use crate::r3_core_ffi::xid_cache::sift_xid_horizon_init;
use crate::r3_f2_gp_ffi::delvec_ffi::api::{
    sift_dv_extents_push, sift_dv_read, sift_dv_stream_len,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::{
    sift_rowbuf_add_granule_mapped, sift_rowbuf_copy_row, sift_rowbuf_new,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_free;

impl WriteHost for PgCompact<'_> {
    fn inputs(&mut self) -> Result<WriteInputs, SiftError> {
        // SAFETY: initializes `corr_buf` and plans input summary in pure Rust.
        unsafe {
            sift_f2c_compact_visit(36);
            *self.job.nout = 0;
            let n = self.job.ngens.max(0) as usize;
            let rel = self.job.rel;
            let corr_ptr = &raw mut self.job.corr_buf;
            pg_try_void(move || sift_corr_row_init(corr_ptr, rel, sift_f2d_current_mcxt()))?;
            self.job.at = Vec::with_capacity(n);
            self.job.remap = Vec::with_capacity(n);
            self.job.opened = vec![ptr::null_mut(); n];
            let (mut lvls, mut nb, mut nr, mut nd, mut remaps, mut unset) = (
                Vec::with_capacity(n),
                Vec::with_capacity(n),
                Vec::with_capacity(n),
                Vec::with_capacity(n),
                Vec::with_capacity(n),
                Vec::with_capacity(n),
            );
            for i in 0..n {
                let ins = self.job.ins.add(i);
                let d_ptr = &raw const (*ins).d;
                self.job.at.push(d_ptr);
                self.job.remap.push((*ins).remap.cast());
                remaps.push(!(*ins).remap.is_null());
                unset.push((*ins).dead.unsettled);
                lvls.push(u16::from((*d_ptr).level));
                nb.push((*d_ptr).nbytes);
                nr.push((*d_ptr).nrows);
                nd.push((*d_ptr).ndead);
                if !self.job.fold.is_null()
                    && sift_f2c_fold_folds_part(self.job.fold, (*d_ptr).part_gen)
                {
                    self.job.folding = true;
                }
            }
            let pl = plan_write_outputs(
                &lvls,
                &nb,
                &nr,
                &nd,
                &remaps,
                &unset,
                self.job.action,
                self.job.keep_level,
            );
            (*self.job.res).nparts_in = self.job.ngens;
            self.job.did_fold = self.job.folding;
            self.job.dominant = pl.dominant;
            self.job.total_rows = if !self.job.slice && !pl.mapped && !self.job.folding {
                pl.total_rows
            } else {
                0
            };
            self.job.input_bytes = pl.input_bytes;
            self.job.out_level = pl.out_level;
            self.job.mapped = pl.mapped;
            self.job.any_unsettled = pl.any_unsettled;
            self.job.any_dead = pl.any_dead;
            self.job.all_l2 = pl.all_l2;
            self.job.defer_preagg = pl.defer_preagg;
            Ok(WriteInputs {
                mapped: pl.mapped,
                drop_dead: pl.drop_dead,
                folding: self.job.folding,
                carry_lookup: self.job.derived_has_snap(),
                any_unsettled: pl.any_unsettled,
                out_level: pl.out_level,
            })
        }
    }

    fn try_join(&mut self) -> Result<bool, SiftError> {
        let j: *const CompactJobState = self.job;
        let at_ptr = self.job.at.as_ptr();
        let horizon = unsafe { crate::f2d_storage_ffi::abi::sift_f2d_xid_horizon_value((*j).hc) };
        // SAFETY: attempts zero-copy part join under `pg_try`.
        unsafe {
            pg_try(move || {
                let s = &*j;
                let mut joined: CSiftPartDesc = zeroed();
                if !sift_compact_join_parts_at_level(
                    s.rel,
                    s.part_id,
                    at_ptr,
                    s.ngens,
                    s.spec,
                    s.cut,
                    s.bounds_hold,
                    horizon,
                    s.keep_level,
                    s.rel_ext,
                    s.nrel,
                    s.res,
                    &mut joined,
                ) {
                    return false;
                }
                let p = pg_alloc(ptr::null_mut(), size_of::<CSiftPartDesc>(), false)
                    .cast::<CSiftPartDesc>();
                *p = joined;
                *s.out = p;
                *s.nout = 1;
                true
            })
        }
    }

    fn try_hybrid(&mut self) -> Result<bool, SiftError> {
        let n = self.job.ngens.max(0) as usize;
        let mut deads = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `i < ngens`.
            deads.push(unsafe { (*self.job.ins.add(i)).dead });
        }
        let rel = self.job.rel;
        let part_id = self.job.part_id;
        let at_ptr = self.job.at.as_ptr();
        let opened_ptr = self.job.opened.as_ptr();
        let remap_ptr = self.job.remap.as_ptr();
        let deads_ptr = deads.as_ptr();
        let ngens = self.job.ngens;
        let spec = self.job.spec;
        let cut = self.job.cut;
        let bounds_hold = self.job.bounds_hold;
        let hc = self.job.hc;
        let slack = self.job.slack;
        let mem = self.job.mem;
        let fold = if self.job.folding {
            self.job.fold
        } else {
            ptr::null_mut()
        };
        let derived = if self.job.derived_has_snap() {
            self.job.derived
        } else {
            ptr::null_mut()
        };
        let copy_only = self.job.action == SIFT_COMPACT_JOIN_ONLY;
        let draft = self.job.draft;
        let res = self.job.res;
        let rel_ext = self.job.rel_ext;
        let nrel = self.job.nrel;
        let out_pp = self.job.out;
        let nout_p = self.job.nout;
        // SAFETY: runs hybrid zero-decode compaction under `pg_try`.
        unsafe {
            pg_try(move || {
                sift_compact_hybrid_write(
                    rel,
                    part_id,
                    at_ptr,
                    opened_ptr,
                    remap_ptr,
                    deads_ptr,
                    ngens,
                    spec,
                    cut,
                    bounds_hold,
                    hc,
                    slack,
                    mem,
                    fold,
                    derived,
                    copy_only,
                    draft,
                    res,
                    rel_ext,
                    nrel,
                    out_pp,
                    nout_p,
                )
            })
        }
    }

    fn parallel_suits(&mut self) -> Result<bool, SiftError> {
        // SAFETY: checks sort order / disjointness / L2 dead eligibility.
        unsafe {
            Ok((*self.job.spec).nsort == 0
                || sift_compact_hybrid_parts_disjoint(self.job.at.as_ptr(), self.job.ngens)
                || (self.job.all_l2 && self.job.any_dead))
        }
    }

    fn try_parallel(&mut self) -> Result<ParOutcome, SiftError> {
        let j: *const CompactJobState = self.job;
        let n = self.job.ngens.max(0) as usize;
        let at_ptr = self.job.at.as_ptr();
        let horizon = unsafe { crate::f2d_storage_ffi::abi::sift_f2d_xid_horizon_value((*j).hc) };
        // SAFETY: orders inputs by key and invokes `sift_compact_par_run`.
        let ord = unsafe { pg_try(move || sift_compact_key_order(at_ptr.cast(), (*j).ngens))? };
        let mut descs = Vec::with_capacity(n);
        let mut grs = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `ord[i] < n`.
            let idx = unsafe { *ord.add(i) } as usize;
            let ci = unsafe { &*(*j).ins.add(idx) };
            descs.push(ci.d);
            grs.push(ci.ngranules);
        }
        let d_ptr = descs.as_ptr();
        let g_ptr = grs.as_ptr();
        // SAFETY: runs parallel compaction under `pg_try`.
        let par = unsafe {
            pg_try(move || {
                let s = &*j;
                sift_compact_par_run(
                    s.rel,
                    s.part_id,
                    d_ptr,
                    g_ptr,
                    s.ngens,
                    s.cut,
                    s.bounds_hold,
                    horizon,
                    s.res,
                    s.rel_ext,
                    s.nrel,
                    s.out,
                    s.nout,
                )
            })?
        };
        Ok(match par {
            0 => ParOutcome::Off,
            1 => ParOutcome::Done,
            _ => ParOutcome::Unsettled,
        })
    }

    fn begin_sink(&mut self) -> Result<SinkParams, SiftError> {
        let n = self.job.ngens.max(0) as usize;
        for i in 0..n {
            // SAFETY: updates stripped horizon watermark.
            unsafe {
                let s = (*self.job.ins.add(i)).dead.stripped;
                (*self.job.res).stripped = (*self.job.res).stripped.max(s);
            }
        }
        if self.job.dominant >= 0 {
            let dom = self.job.dominant as usize;
            self.job.open_part_of(dom)?;
            let dom_part = unsafe { (*self.job.ins.add(dom)).part };
            self.job.opened[dom] = dom_part;
            let rel = self.job.rel;
            // SAFETY: reads codec dicts of dominant part.
            self.job.adopt = unsafe { pg_try(move || sift_part_codec_dicts(rel, dom_part))? };
        }
        let rel = self.job.rel;
        let part_id = self.job.part_id as u32;
        let at_ptr = self.job.at.as_ptr();
        let opened_ptr = self.job.opened.as_ptr();
        let ngens = self.job.ngens;
        let spec = self.job.spec;
        let fold = self.job.fold;
        let remap_ptr = self.job.remap.as_ptr();
        let budget = unsafe { (*self.job.mem).budget };
        let cut = self.job.cut;
        let slack = self.job.slack;
        let es_ptr = &raw mut self.job.es;
        // SAFETY: plans dictionary merge, initializes epoch sink, merge cursor, granule cx.
        let (dm, mut mspec, cx, merge, granule_cx) = unsafe {
            pg_try(move || {
                let keep_str = if !fold.is_null() {
                    sift_f2c_fold_leaves(fold)
                } else {
                    ptr::null()
                };
                let dm = sift_dict_merge_plan_from(
                    rel,
                    part_id,
                    at_ptr.cast(),
                    opened_ptr.cast(),
                    ngens,
                    spec.cast(),
                    keep_str,
                    remap_ptr.cast(),
                    budget / SIFT_COMPACT_DICT_SHARE,
                );
                let mspec = sift_dict_merge_spec(dm, spec);
                let cx = sift_f2d_current_mcxt();
                sift_epoch_sink_init(es_ptr.cast(), cx.cast(), slack);
                let merge = sift_compact_merge_begin(at_ptr.cast(), ngens, false);
                let gcx = sift_mem_allocset_exact_create(cx, c"sift compact granule".as_ptr());
                (dm, mspec, cx, merge, gcx)
            })?
        };
        let mut any_incomplete = false;
        for &rm in &self.job.remap {
            if !rm.is_null() && unsafe { (*rm).incomplete } {
                any_incomplete = true;
            }
        }
        if any_incomplete {
            // SAFETY: binds unnamed path ids for incomplete remap.
            mspec.col_ids =
                unsafe { pg_try(move || sift_f2_unnamed_path_ids(sift_f2_store_open(rel)))? };
        }
        self.job.dm = dm;
        self.job.mspec = mspec;
        self.job.split = unsafe { sift_epoch_cut_splits(cut.cast(), spec.cast()) };
        self.job.cx = cx;
        self.job.sources = Vec::with_capacity(n);
        self.job.src_ngranules = (0..n)
            .map(|i| unsafe { (*self.job.ins.add(i)).ngranules })
            .collect();
        self.job.merge = merge;
        self.job.granule_cx = granule_cx;
        Ok(SinkParams {
            split: self.job.split,
            folding: self.job.folding,
            epoch_none: unsafe { (*cut).epoch_kind == 0 },
            bounds_hold: self.job.bounds_hold,
            out_level: self.job.out_level,
            nsort: unsafe { (*spec).nsort },
            row_cap: unsafe { sift_compact_output_row_cap(self.job.mem.cast()) },
            granule_rows: unsafe { sift_f2d_granule_rows() as c_int },
            input_bytes: self.job.input_bytes,
            budget,
        })
    }

    fn open_input(&mut self, input: usize) -> Result<InputSpan, SiftError> {
        self.job.open_part_of(input)?;
        let rel = self.job.rel;
        // SAFETY: `input < ngens`.
        let c = unsafe { self.job.ins.add(input) };
        unsafe {
            if (*c).dir.is_null() {
                pg_try_void(move || {
                    let old = sift_f2d_mcxt_switch((*c).cx);
                    (*c).dir = sift_part_granule_dir(rel, (*c).part);
                    sift_f2d_mcxt_switch(old);
                })?;
            }
            Ok(InputSpan {
                g_lo: (*c).g_lo,
                g_hi: (*c).g_hi,
                marks_settled: self.job.keep_dead
                    && ((*c).d.flags & SIFT_PART_FLAG_UNFROZEN as u16) != 0,
            })
        }
    }

    fn close_input(&mut self, input: usize) -> Result<(), SiftError> {
        if input as c_int != self.job.dominant {
            // SAFETY: releases non-dominant input MemoryContext.
            unsafe { sift_mem_delete_release((*self.job.ins.add(input)).cx.cast()) };
        }
        Ok(())
    }

    fn end_sink(&mut self) -> Result<(), SiftError> {
        // SAFETY: deletes granule, dominant, and adopted-dict MemoryContexts.
        unsafe {
            sift_f2d_mcxt_delete(self.job.granule_cx);
            if self.job.dominant >= 0 {
                sift_mem_delete_release((*self.job.ins.add(self.job.dominant as usize)).cx.cast());
            }
            if !self.job.adopt_cx.is_null() {
                sift_mem_delete_release(self.job.adopt_cx.cast());
            }
        }
        Ok(())
    }

    fn granules_preserved(&self) -> bool {
        self.job.granules_preserved
    }
}
