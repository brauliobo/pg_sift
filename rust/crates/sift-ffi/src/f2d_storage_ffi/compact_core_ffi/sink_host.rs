//! `SinkHost` and `GranuleHost` implementations for `PgCompact`.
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
use crate::f2d_storage_ffi::compact_core_ffi::par_api::sift_compact_par_run;
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{
    CSiftCompactIn, PG_EXCLUSIVE_LOCK, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO,
    SIFT_MAX_PART_LEVEL, SIFT_PART_CHANGE, compact_filter_row_tramp, pg_try, pg_try_void,
    sift_f2c_compact_visit, sift_f2c_gate, sift_f2c_holdoff_count, sift_f2c_page_lock,
    sift_maint_par_commit_lock,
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

impl SinkHost for PgCompact<'_> {
    type Rows = *mut c_void;

    fn new_rows(&mut self) -> Result<Self::Rows, SiftError> {
        let cx = self.job.cx;
        let mspec_ptr = &raw const self.job.mspec;
        // SAFETY: creates rowbuf in `self.job.cx`.
        unsafe {
            pg_try(move || {
                let old = sift_f2d_mcxt_switch(cx);
                let rb = sift_rowbuf_new(mspec_ptr.cast());
                sift_f2d_mcxt_switch(old);
                rb.cast()
            })
        }
    }

    fn free_rows(&mut self, rows: Self::Rows) -> Result<(), SiftError> {
        // SAFETY: frees rowbuf.
        unsafe { pg_try_void(move || sift_rowbuf_free(rows.cast())) }
    }

    fn rows_stat(&self, rows: Self::Rows) -> RowsStat {
        let mut st = RowsStat::default();
        // SAFETY: `rows` is a live `SiftRowBuf`.
        unsafe { sift_compact_rows_stat(rows.cast(), &mut st.n, &mut st.mem_bytes) };
        st
    }

    fn at_cap(&mut self, rows: Self::Rows, incoming_rows: i32) -> Result<bool, SiftError> {
        // SAFETY: queries rowbuf cap.
        Ok(unsafe {
            crate::f2d_storage_ffi::compact_core_ffi::pg_try::rowbuf_at_cap(
                rows.cast(),
                incoming_rows,
            )
        })
    }

    fn epoch_of_row(&mut self, rows: Self::Rows, row: i32) -> Result<i64, SiftError> {
        // SAFETY: computes epoch of `row`.
        Ok(unsafe {
            sift_epoch_of_row(
                self.job.cut.cast(),
                (&raw const self.job.mspec).cast(),
                rows.cast(),
                row,
            )
        })
    }

    fn copy_run(
        &mut self,
        dst: Self::Rows,
        src: Self::Rows,
        from: i32,
        epoch: i64,
        max_rows: i32,
    ) -> Result<i32, SiftError> {
        let split = self.job.split;
        let cut = self.job.cut;
        let mspec_ptr = &raw const self.job.mspec;
        // SAFETY: copies rows matching `epoch` and element cap from `src` to `dst`.
        unsafe {
            pg_try(move || {
                let d = &mut *dst.cast::<CSiftRowBuf>();
                let s = &*src.cast::<CSiftRowBuf>();
                let max_elems =
                    u64::from(crate::f2d_storage_ffi::compact_core_ffi::pg_try::rowbuf_elem_cap());
                let mut r = from;
                while r < s.n {
                    let mut fits = d.n < max_rows;
                    let mut gi = 0isize;
                    while fits && gi < isize::from(d.ngroups) {
                        let g = *d.groups.offset(gi) as usize;
                        let est = *s.estart.add(g);
                        let add = (*est.add((r + 1) as usize)) - (*est.add(r as usize));
                        fits = u64::from(*d.nelem.add(g)) + u64::from(add) <= max_elems;
                        gi += 1;
                    }
                    if (d.n > 0 && !fits)
                        || (split
                            && sift_epoch_of_row(cut.cast(), mspec_ptr.cast(), src.cast(), r)
                                != epoch)
                    {
                        break;
                    }
                    sift_rowbuf_copy_row(
                        dst.cast(),
                        src.cast(),
                        r,
                        *s.xmin.add(r as usize),
                        *s.cmin.add(r as usize),
                        0,
                    );
                    r += 1;
                }
                r
            })
        }
    }

    fn mem_used(&mut self) -> Result<usize, SiftError> {
        // SAFETY: queries tracked memory bytes.
        Ok(unsafe { sift_mem_used(self.job.mem) })
    }

    fn merge_under(&mut self, rows: Self::Rows) -> Result<bool, SiftError> {
        // SAFETY: checks merge cursor bound.
        Ok(unsafe { sift_compact_merge_under(self.job.merge, rows.cast()) })
    }

    fn write_part(&mut self, rows: Self::Rows, at: FlushAt) -> Result<OutStat, SiftError> {
        let rb = rows.cast::<CSiftRowBuf>();
        let cx = self.job.cx;
        let es_ptr = &raw mut self.job.es;
        let has_preagg = self.job.mspec.preagg;
        let split = self.job.split;
        let cut = self.job.cut;
        // SAFETY: prepares epoch sink preagg & scratch context, writes part, frees `rb`.
        let (preagg, scratch, old, flags) = unsafe {
            pg_try(move || {
                let slot = if has_preagg {
                    sift_epoch_sink_ensure(es_ptr.cast(), at.epoch)
                } else {
                    -1
                };
                let preagg = if slot >= 0 {
                    sift_epoch_sink_preagg(es_ptr.cast(), (*es_ptr).items.add(slot as usize).cast())
                } else {
                    ptr::null_mut()
                };
                let sc = sift_mem_allocset_exact_create(cx, c"sift compact output".as_ptr());
                let old = sift_f2d_mcxt_switch(sc);
                let mut fl = if split {
                    sift_epoch_part_flag(cut.cast(), at.epoch)
                } else {
                    0
                };
                if at.level >= u16::from(SIFT_MAX_PART_LEVEL) {
                    fl |= SIFT_PART_FLAG_BUILT;
                }
                (preagg, sc, old, fl)
            })?
        };
        let write_res =
            self.job
                .write_side(rb, preagg, at.level, flags, at.single_out, at.reordered);
        // SAFETY: restores `old` and deletes `scratch` unconditionally.
        let freed_sc = unsafe {
            let fs = sift_f2c_mem_cx_allocated(scratch, true);
            sift_f2d_mcxt_switch(old);
            sift_f2d_mcxt_delete(scratch);
            fs
        };
        let d = write_res?;
        self.job.pending = d;
        // SAFETY: accounts output rows, frees `rb`, releases OS memory, pays pace.
        unsafe {
            let rb_n = (*rb).n as u64;
            let freed_rb = sift_f2c_mem_cx_allocated((*rb).cx, true);
            (*self.job.res).rows_out += rb_n;
            sift_rowbuf_free(rows.cast());
            sift_mem_release_os(freed_rb + freed_sc);
        }
        pace_pay()?;
        Ok(OutStat {
            nbytes: d.nbytes,
            nrows: d.nrows,
        })
    }

    fn push_output(&mut self, adopt_dicts: bool) -> Result<(), SiftError> {
        let rel = self.job.rel;
        let part_id = self.job.part_id as u32;
        let cx = self.job.cx;
        let out_pp = self.job.out;
        let nout_p = self.job.nout;
        let pending = self.job.pending;
        // SAFETY: grows output array if needed, adopts dicts on first output, pushes `pending`.
        unsafe {
            if *nout_p == self.job.cap {
                self.job.cap = (self.job.cap * 2).max(8);
                let bytes = (self.job.cap as usize) * size_of::<CSiftPartDesc>();
                let mut eb = sift_abi::SiftErrBuf::default();
                let np = if (*out_pp).is_null() {
                    pg_alloc(cx, bytes, false).cast::<CSiftPartDesc>()
                } else {
                    sift_f2d_repalloc_huge((*out_pp).cast(), bytes, &mut eb).cast::<CSiftPartDesc>()
                };
                *out_pp = np;
            }
            if adopt_dicts && self.job.adopt.is_null() && self.job.adopt_cx.is_null() {
                let (ad, acx) = pg_try(move || {
                    let mut acx_raw: *mut c_void = ptr::null_mut();
                    let ad = sift_compact_adopt_part_dicts(
                        rel,
                        (&raw const pending).cast(),
                        part_id,
                        cx.cast(),
                        &mut acx_raw,
                    );
                    (ad, acx_raw.cast::<HostMemCtx>())
                })?;
                self.job.adopt = ad;
                self.job.adopt_cx = acx;
            }
            let idx = *nout_p as usize;
            *(*out_pp).add(idx) = pending;
            *nout_p += 1;
        }
        Ok(())
    }

    fn output_rows(&self, i: usize) -> u64 {
        // SAFETY: `i < *self.job.nout`.
        unsafe { (*(*self.job.out).add(i)).nrows }
    }

    fn join_outputs(&mut self, slots: &[usize]) -> Result<(), SiftError> {
        let c_slots: Vec<c_int> = slots.iter().map(|&s| s as c_int).collect();
        let rel = self.job.rel;
        let part_id = self.job.part_id;
        let out = unsafe { *self.job.out };
        let slots_ptr = c_slots.as_ptr();
        let n = c_slots.len() as c_int;
        let mspec_ptr = &raw const self.job.mspec;
        let cut = self.job.cut;
        let bounds_hold = self.job.bounds_hold;
        let horizon =
            unsafe { crate::f2d_storage_ffi::abi::sift_f2d_xid_horizon_value(self.job.hc) };
        let res = self.job.res;
        // SAFETY: joins output slots under `pg_try`.
        unsafe {
            pg_try_void(move || {
                sift_compact_join_outputs(
                    rel,
                    part_id,
                    out,
                    slots_ptr,
                    n,
                    mspec_ptr,
                    cut,
                    bounds_hold,
                    horizon,
                    res,
                );
            })
        }
    }

    fn drop_empty_outputs(&mut self, from: usize) -> Result<(), SiftError> {
        // SAFETY: drops empty outputs starting at `from`.
        unsafe {
            let mut es: CSiftEpochSink = zeroed();
            sift_compact_drop_dead_outputs(
                (*self.job.out).cast(),
                self.job.nout,
                from as c_int,
                (&raw mut es).cast(),
            );
        }
        Ok(())
    }
}

impl GranuleHost for PgCompact<'_> {
    fn merge_next(&mut self) -> Result<Option<usize>, SiftError> {
        // SAFETY: queries next merge input index.
        let idx = unsafe { sift_compact_merge_next(self.job.merge) };
        Ok(usize::try_from(idx).ok())
    }

    fn add_source(&mut self, input: usize) -> Result<(), SiftError> {
        // SAFETY: `input < ngens`.
        let ins = unsafe { &*self.job.ins.add(input) };
        self.job.sources.push(CSiftGranuleSource {
            part_gen: ins.d.part_gen,
            ngranules: ins.ngranules,
            _pad: 0,
            grows: ins.grows,
        });
        Ok(())
    }

    fn begin_granule(&mut self, input: usize, g: u32) -> Result<u16, SiftError> {
        // SAFETY: switches into `granule_cx`, pays vacuum delay & pace, returns granule nrows.
        unsafe {
            self.job.outer_cx = sift_f2d_mcxt_switch(self.job.granule_cx);
        }
        vac_delay_point()?;
        pace_pay()?;
        // SAFETY: `input < ngens`, `g < ngranules`.
        Ok(unsafe { (*(*self.job.ins.add(input)).dir.add(g as usize)).nrows })
    }

    fn settled_seed(&self, input: usize, g: u32, nrows: u16) -> Vec<u64> {
        let words = self.seeds(input)[g as usize];
        // SAFETY: granule bitmap holds `ceil(nrows / 64)` u64s.
        unsafe { opt_slice(words, usize::from(nrows).div_ceil(64)) }.to_vec()
    }

    fn read_granule(&mut self, input: usize, g: u32) -> Result<i32, SiftError> {
        let rel = self.job.rel;
        let ins = unsafe { self.job.ins.add(input) };
        let view_ptr = &raw mut self.job.view;
        let vers_ptr = &raw mut self.job.vers;
        // SAFETY: reads granule bytes and opens view + vers in `granule_cx`.
        unsafe {
            pg_try(move || {
                let gd = (*ins).dir.add(g as usize);
                let mut eb = sift_abi::SiftErrBuf::default();
                let rec =
                    sift_f2d_alloc_huge(ptr::null_mut(), (*gd).data_len as usize, false, &mut eb)
                        .cast::<c_char>();
                sift_part_read_granule_into(rel, (*ins).part, g, ptr::null(), gd, rec);
                *view_ptr = sift_granule_open_part(rel, (*ins).part, rec, (*gd).data_len, gd);
                *vers_ptr = sift_part_read_vers(rel, (*ins).part, (*ins).dir, g);
                i32::from((*(*view_ptr).hdr).nrows)
            })
        }
    }

    fn probe_row_bytes(&mut self, input: usize) -> Result<usize, SiftError> {
        let mspec_ptr = &raw const self.job.mspec;
        let view_ptr = &raw const self.job.view;
        let vers = self.job.vers;
        let dm = self.job.dm;
        let ins = unsafe { self.job.ins.add(input) };
        // SAFETY: probes up to 1024 rows to estimate row memory size.
        unsafe {
            pg_try(move || {
                let probe = sift_rowbuf_new(mspec_ptr.cast());
                let nrows = i32::from((*(*view_ptr).hdr).nrows).min(1024);
                let map = (*dm).map.add(input * ((*dm).ncols as usize));
                sift_rowbuf_add_granule_mapped(
                    probe,
                    view_ptr.cast(),
                    vers.cast(),
                    mspec_ptr.cast(),
                    map.cast(),
                    (*ins).remap.cast(),
                    0,
                    nrows,
                );
                let bytes = sift_compact_row_bytes_of(probe.cast());
                sift_rowbuf_free(probe);
                bytes
            })
        }
    }

    fn row_counts(&self) -> (u64, u64) {
        // SAFETY: reads result counters.
        let r = unsafe { &*self.job.res };
        (r.rows_in, r.dead_dropped + r.aborted_dropped)
    }

    fn take_slice(
        &mut self,
        input: usize,
        g: u32,
        r0: i32,
        r1: i32,
    ) -> Result<(Self::Rows, usize), SiftError> {
        let rel = self.job.rel;
        let cx = self.job.cx;
        let mspec_ptr = &raw const self.job.mspec;
        let view_ptr = &raw const self.job.view;
        let vers = self.job.vers;
        let dm = self.job.dm;
        let ins = unsafe { self.job.ins.add(input) };
        let keep_dead = self.job.keep_dead;
        let rel_ext = self.job.rel_ext;
        let nrel = self.job.nrel;
        let corr_ptr = &raw mut self.job.corr_buf;
        let fold = self.job.fold;
        // SAFETY: extracts slice `[r0, r1)`, drops wide cols, captures corrections, applies folds.
        unsafe {
            pg_try(move || {
                let prev = sift_f2d_mcxt_switch(cx);
                let one = sift_rowbuf_new(mspec_ptr.cast());
                sift_f2d_mcxt_switch(prev);
                let map = (*dm).map.add(input * ((*dm).ncols as usize));
                sift_rowbuf_add_granule_mapped(
                    one,
                    view_ptr.cast(),
                    vers.cast(),
                    mspec_ptr.cast(),
                    map.cast(),
                    (*ins).remap.cast(),
                    r0,
                    r1,
                );
                if !(*ins).remap.is_null() {
                    sift_compact_drop_cols_wide(
                        rel,
                        view_ptr.cast(),
                        (*ins).remap,
                        r0,
                        r1,
                        rel_ext,
                        nrel,
                    );
                }
                let dead = if keep_dead {
                    ptr::null()
                } else {
                    (*ins).dead.settled.cast::<*const u64>()
                };
                let pgen = (*ins).d.part_gen;
                if !keep_dead {
                    sift_corr_row_capture_dead(corr_ptr, one.cast(), pgen, g, r0 as u32, dead);
                }
                let csnap = sift_corr_row_snapshot_before_fold(corr_ptr, one.cast(), pgen, g, fold);
                if !fold.is_null() {
                    sift_f2c_fold_apply(fold, pgen, g, r0 as u32, one.cast(), rel_ext, nrel);
                }
                sift_corr_row_diff_after_fold(
                    corr_ptr,
                    csnap,
                    one.cast(),
                    pgen,
                    g,
                    r0 as u32,
                    dead,
                );
                let bytes = sift_compact_row_bytes_of(one.cast());
                (one.cast(), bytes)
            })
        }
    }

    fn filter_slice(
        &mut self,
        input: usize,
        g: u32,
        r0: i32,
        rows: Self::Rows,
        settled: Option<&mut [u64]>,
    ) -> Result<(), SiftError> {
        let rel = self.job.rel;
        let ins = unsafe { self.job.ins.add(input) };
        let hc = self.job.hc;
        let res = self.job.res;
        let rel_ext = self.job.rel_ext;
        let nrel = self.job.nrel;
        let fold_buf = self.job.fold_buf;
        let keep_dead = self.job.keep_dead;
        let merge = self.job.merge;
        let settled_ptr = settled.map_or(ptr::null_mut(), <[u64]>::as_mut_ptr);
        // SAFETY: filters dead/aborted rows and feeds live rows into merge heap.
        unsafe {
            pg_try_void(move || {
                let mut wide = SiftExtVec {
                    ext: ptr::null_mut(),
                    n: 0,
                    cap: 0,
                };
                let mut gr = CSiftCompactRowFilter {
                    dead: (*ins).dead.settled,
                    settled: settled_ptr,
                    part_gen: (*ins).d.part_gen,
                    granule: g,
                    row0: r0 as u32,
                    hc,
                    res,
                    rel,
                    wide: &raw mut wide,
                    fold_buf,
                    keep_dead,
                    _pad: [0; 7],
                };
                let _ = sift_rowbuf_drop_if(
                    rows.cast(),
                    Some(compact_filter_row_tramp),
                    (&raw mut gr).cast(),
                );
                sift_ext_vec_drain(&mut wide, rel_ext.cast(), nrel);
                sift_compact_merge_read(merge, input as c_int, rows.cast());
            })
        }
    }

    fn end_granule(&mut self, input: usize, g: u32, last: bool) -> Result<(), SiftError> {
        // SAFETY: switches back to outer cx, triggers gate on last granule, resets `granule_cx`.
        unsafe {
            sift_f2d_mcxt_switch(self.job.outer_cx);
            let allocd = sift_f2c_mem_cx_allocated(self.job.granule_cx, false);
            let freed = allocd.saturating_sub(SIFT_MEM_INIT_BLOCK);
            if last {
                let rel = self.job.rel;
                pg_try_void(move || sift_f2c_gate(2, rel, false))?;
            }
            sift_f2d_mcxt_reset(self.job.granule_cx);
            sift_mem_release_os(freed);
            (*self.job.ins.add(input)).g_lo = g + 1;
            *(*self.job.merge).done.add(input) = last;
        }
        Ok(())
    }

    fn finish_input(&mut self, input: usize, done: bool) -> Result<(), SiftError> {
        // SAFETY: marks merge input done and releases non-shared part blocks.
        unsafe {
            *(*self.job.merge).done.add(input) = done;
            let ins = self.job.ins.add(input);
            if done && !(*ins).share {
                let part = (*ins).part;
                let rel_ext = self.job.rel_ext;
                let nrel = self.job.nrel;
                pg_try_void(move || sift_compact_release_part(part.cast(), rel_ext, nrel))?;
            }
        }
        Ok(())
    }
}
