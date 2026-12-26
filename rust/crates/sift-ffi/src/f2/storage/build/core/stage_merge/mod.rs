//! Live C-ABI cutover replacing `src/col/f2/build/stage_merge.c`.

mod plan;
pub use self::plan::{
    sift_r3_f2_stage_merge_fanin, sift_r3_f2_stage_merge_parallel,
    sift_r3_f2_stage_merge_partition, sift_r3_f2_stage_merge_serial, sift_r3_f2_stage_own_fds,
    sift_r3_f2_stage_reduce,
};

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buffile_create_temp, sift_host_check_interrupts, sift_host_limit_get,
    sift_host_realloc,
};
use crate::f2d_storage_ffi::abi::{CPartDesc, CPendDelRec};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::build_ffi::commit::{
    sift_r3_f2_build_index, sift_r3_f2_build_part_id, sift_r3_f2_build_record_part,
};
use crate::r3_f2_gp_ffi::build_ffi::stage::{
    format_bucket_name, stage_claim_order_impl, stage_collect_slices_impl, stage_drop_bucket_impl,
    stage_free_slice_impl, stage_next_impl, stage_spilled_impl,
};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::{
    BLCKSZ, CF2Stage, CStageClaims, CStageNode, CStageReduce, CStageSlice, CStageSliceIter,
    SIFT_EPOCH_NONE, SIFT_STAGE_CHUNK_ROWS, SIFT_STAGE_CHUNK_TARGET_RAW,
    SIFT_STAGE_CURSOR_READAHEAD, SIFT_STAGE_DIRECT_BUCKETS, SIFT_STAGE_FANIN_CAP,
    STAGE_EPOCH_FANIN, STAT_BUF_FILE_SEEKS, STAT_REDUCE_PASSES, STAT_WRITE_PAYLOAD_ROWS,
    sift_r3_st_buffile_close_slot, sift_r3_st_buffile_close_try,
    sift_r3_st_buffile_open_fileset_try, sift_r3_st_epoch_part_flag,
    sift_r3_st_gate_build_write_try, sift_r3_st_loser_advance_try, sift_r3_st_loser_create_try,
    sift_r3_st_loser_winner, sift_r3_st_max_safe_fds, sift_r3_st_progress_build_unit,
    sift_r3_st_rowbuf_at_cap, sift_r3_st_stats_add, sift_r3_st_stats_add_spill,
    sift_r3_st_temp_file_limit, sift_r3_st_unique_order_visit_try, sift_r3_stage_buffile_tell,
    sift_r3_stage_stream_begin, sift_r3_stage_stream_chunk, sift_r3_stage_stream_end,
    stage_cut_epoch_kind, stage_rowbuf_used,
};
use crate::r3_f2_gp_ffi::build_ffi::stage_cursor::{
    stage_chunk_scratch_impl, stage_cursor_close_impl, stage_cursor_emit_impl,
    stage_cursor_open_impl, stage_group_parents_impl,
};
use crate::r3_f2_gp_ffi::build_ffi::stream_finish::{
    part_stream_release_parts_impl, sift_r3_part_stream_abort, sift_r3_part_stream_finish,
};
use crate::r3_f2_gp_ffi::build_ffi::stream_write::{
    build_rowbuf_reset_impl, sift_r3_part_stream_begin, sift_r3_part_stream_free,
    sift_r3_part_stream_push_cursor_row, sift_r3_part_stream_set_epoch,
};
use crate::r3_f2_gp_ffi::build_ffi::{
    CStageSliceCursor, SIFT_STREAM_STAGE_BYTES, f2rel_spec, sift_r3_bs_allocset_create_try,
    sift_r3_bs_dsa_get_address, sift_r3_bs_rowbuf_free, sift_r3_bs_rowbuf_new_try,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_enc_ffi::sb_init;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_delete_release, sift_r3_p1_mem_release_os,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CPartSpec, CRowBuf, sift_r3_rb_ctx_delete};
use crate::r3_f2_gp_ffi::stage_slice_ffi::CStageDel;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb};

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

#[derive(Copy, Clone)]
struct BatchSpillHandle {
    worker_id: u32,
    bucket_id: u16,
    file: *mut c_void,
}

struct StagePartSink {
    bs: *mut c_void,
    st: *mut CF2Stage,
    part_idx: c_int,
    est_rows: u64,
    est_bytes: u64,
    merge_cx: *mut c_void,
    epoch: i64,
    writer: *mut c_void,
    desc: CPartDesc,
    unrecorded: bool,
}

pub(crate) fn stage_own_fds_impl(budget: usize, k: c_int) -> c_int {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let msf = unsafe { sift_r3_st_max_safe_fds() };
    let cap_fds = ((msf / 2).max(1) as usize).min((budget / (32 * 1024)).max(16));
    (k.max(1) as usize).min(cap_fds) as c_int
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_batch_cursors(
    st: &CF2Stage,
    batch_cx: *mut c_void,
    batch: *const CStageSlice,
    k: c_int,
    spec: *const CPartSpec,
    is_group_parent: *const bool,
    reduce: &[*mut c_void; 2],
    reduce_out: *mut c_void,
    io_cap: u32,
    shared_comp: *mut CStringInfoData,
    cursors: &mut [*mut CStageSliceCursor],
    handles: &mut Vec<BatchSpillHandle>,
) -> Result<(), SiftError> {
    // SAFETY: `st`, `batch` (len `k`), `spec`, `cursors` (len `k`) are valid.
    unsafe {
        let own_fd_budget = stage_own_fds_impl(st.budget, k);
        let mut own_fds: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();

        for (i, cursor_slot) in cursors.iter_mut().enumerate().take(k as usize) {
            let s = &*batch.add(i);
            let mut mem_base: *const c_void = ptr::null();
            let mut sf: *mut c_void = ptr::null_mut();
            let mut owns_file = false;

            if s.in_spill {
                if s.worker_id == u32::MAX {
                    sf = reduce[s.bucket_id as usize];
                } else if st.parallel {
                    let name = format_bucket_name(s.bucket_id as c_int, s.worker_id as c_int);
                    if own_fds < own_fd_budget {
                        crate::guard::host_try(|eb| {
                            sift_r3_st_buffile_open_fileset_try(
                                st.fileset,
                                name.as_ptr().cast(),
                                &mut sf,
                                eb,
                            )
                        })?;
                        owns_file = true;
                        own_fds += 1;
                    } else {
                        for h in handles.iter() {
                            if h.worker_id == s.worker_id && h.bucket_id == s.bucket_id {
                                sf = h.file;
                                break;
                            }
                        }
                        if sf.is_null() {
                            crate::guard::host_try(|eb| {
                                sift_r3_st_buffile_open_fileset_try(
                                    st.fileset,
                                    name.as_ptr().cast(),
                                    &mut sf,
                                    eb,
                                )
                            })?;
                            handles.push(BatchSpillHandle {
                                worker_id: s.worker_id,
                                bucket_id: s.bucket_id,
                                file: sf,
                            });
                        }
                    }
                } else {
                    sf = *st.spill_buckets.add(s.bucket_id as usize);
                }
            } else {
                let node = if st.parallel {
                    sift_r3_bs_dsa_get_address(st.dsa, s.dp).cast::<u8>()
                } else {
                    s.local_ptr.cast::<u8>()
                };
                mem_base = node.add(core::mem::size_of::<CStageNode>()).cast();
            }

            if !reduce_out.is_null() && !sf.is_null() && sf == reduce_out {
                if owns_file {
                    let _ = sift_r3_st_buffile_close_try(sf, &mut eb);
                }
                return Err(corrupt_err("sift: staged reduce input aliases output"));
            }
            match stage_cursor_open_impl(
                batch_cx,
                s,
                spec,
                is_group_parent,
                io_cap,
                mem_base,
                sf,
                owns_file,
                shared_comp,
            ) {
                Ok(c) => *cursor_slot = c,
                Err(e) => {
                    if owns_file {
                        let _ = sift_r3_st_buffile_close_try(sf, &mut eb);
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}

unsafe fn part_sink_finish_part(es: &mut StagePartSink) -> Result<(), SiftError> {
    // SAFETY: `es` is valid.
    unsafe {
        let sw = es.writer;
        if sw.is_null() {
            return Ok(());
        }
        let mut ended: *const CPendDelRec = ptr::null();
        let mut nended: c_int = 0;
        crate::guard::host_try(|eb| {
            sift_r3_part_stream_finish(sw, &mut ended, &mut nended, &mut es.desc, eb)
        })?;
        es.unrecorded = true;
        crate::guard::host_try(|eb| {
            sift_r3_f2_build_record_part(es.bs, es.part_idx, &es.desc, ended, nended, eb)
        })?;
        es.unrecorded = false;
        crate::guard::host_try(|eb| sift_r3_part_stream_free(sw, eb))?;
        es.writer = ptr::null_mut();
        if stage_cut_epoch_kind(&*es.st) != SIFT_EPOCH_NONE {
            crate::guard::host_try(|eb| sift_r3_st_gate_build_write_try(eb))?;
        }
        Ok(())
    }
}

unsafe fn part_sink_push_row(
    es: &mut StagePartSink,
    top: *mut CStageSliceCursor,
    epoch: i64,
) -> Result<(), SiftError> {
    // SAFETY: `es` and `top` are valid.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if es.writer.is_null() || es.epoch != epoch {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(es.merge_cx);
            let res = (|| -> Result<(), SiftError> {
                part_sink_finish_part(es)?;
                es.epoch = epoch;
                let mut w = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    sift_r3_part_stream_begin(
                        es.bs,
                        es.part_idx,
                        (*es.st).shared_codecs.cast(),
                        es.est_rows,
                        es.est_bytes,
                        &mut w,
                        eb,
                    )
                })?;
                es.writer = w;
                if stage_cut_epoch_kind(&*es.st) != SIFT_EPOCH_NONE {
                    let flag = sift_r3_st_epoch_part_flag((*es.st).cut.as_ptr(), epoch);
                    sift_r3_part_stream_set_epoch(w, flag);
                }
                Ok(())
            })();
            sift_r3_mcxt_switch(old);
            res?;
        }
        check_host(
            sift_r3_part_stream_push_cursor_row(es.writer, top, &mut eb),
            &eb,
        )
    }
}

unsafe fn part_sink_abort(es: &mut StagePartSink) {
    // SAFETY: `es` is valid; called only on error unwind.
    unsafe {
        if !es.writer.is_null() {
            sift_r3_part_stream_abort(es.writer);
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_r3_part_stream_free(es.writer, &mut eb);
            es.writer = ptr::null_mut();
        }
        if es.unrecorded {
            part_stream_release_parts_impl(
                sift_r3_f2_build_index(es.bs),
                sift_r3_f2_build_part_id(es.bs, es.part_idx),
                &es.desc,
                1,
            );
            es.unrecorded = false;
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn stage_merge_batch(
    st: &mut CF2Stage,
    merge_cx: *mut c_void,
    batch: *mut CStageSlice,
    k: c_int,
    is_group_parent: *const bool,
    rd: &CStageReduce,
    reduce_out_slot: c_int,
    reduced_out: *mut CStageSlice,
    mut es: Option<&mut StagePartSink>,
    unique: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `st`, `merge_cx`, `batch` (len `k`), `is_group_parent`, `rd` are valid.
    unsafe {
        let reduce_out = if !reduced_out.is_null() {
            rd.files[reduce_out_slot as usize]
        } else {
            ptr::null_mut()
        };
        let mut eb = SiftErrBuf::zeroed();
        let mut batch_cx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            sift_r3_bs_allocset_create_try(
                merge_cx,
                c"sift f2 stage batch".as_ptr(),
                &mut batch_cx,
                eb,
            )
        })?;
        let old_cx = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(batch_cx);

        let validate = (*batch).keys_only;
        let spec: *const CPartSpec = if validate {
            &st.key_spec
        } else {
            f2rel_spec(st.f)
        };
        let mut cursors: Vec<*mut CStageSliceCursor> = vec![ptr::null_mut(); k as usize];
        let mut handles: Vec<BatchSpillHandle> = Vec::with_capacity(k.max(1) as usize);
        let mut shared_comp = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        let mut dst_rb: *mut CRowBuf = ptr::null_mut();
        let mut dels: *mut CStageDel = ptr::null_mut();
        let mut ndels: c_int = 0;
        let mut dels_cap: c_int = 0;
        let io_cap =
            (st.budget / (8 * (k.max(1) as usize))).clamp(4096, SIFT_STAGE_CURSOR_READAHEAD) as u32;
        let reduce_target = (st.budget / 12).clamp(16384, SIFT_STAGE_CHUNK_TARGET_RAW as usize);
        let reduce_rows = if stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE {
            st.epoch_rows
        } else {
            SIFT_STAGE_CHUNK_ROWS as c_int
        };

        let body_res = (|| -> Result<(), SiftError> {
            sb_init(&mut shared_comp)?;
            if !reduced_out.is_null() {
                let mut hdr_written = 0usize;
                crate::guard::host_try(|eb| {
                    sift_r3_stage_stream_begin(
                        reduce_out,
                        &mut (*reduced_out).fileno,
                        &mut (*reduced_out).offset,
                        &mut hdr_written,
                        eb,
                    )
                })?;
                sift_r3_st_stats_add_spill(st, hdr_written as u64, 0, 0, true);
                crate::guard::host_try(|eb| sift_r3_bs_rowbuf_new_try(spec, &mut dst_rb, eb))?;
            }

            open_batch_cursors(
                st,
                batch_cx,
                batch,
                k,
                spec,
                is_group_parent,
                &rd.files,
                reduce_out,
                io_cap,
                &mut shared_comp,
                &mut cursors,
                &mut handles,
            )?;

            let cut_arg = if validate || stage_cut_epoch_kind(st) == SIFT_EPOCH_NONE {
                ptr::null()
            } else {
                st.cut.as_ptr()
            };
            let mut lt = ptr::null_mut();
            crate::guard::host_try(|eb| {
                sift_r3_st_loser_create_try(
                    batch_cx,
                    cursors.as_mut_ptr(),
                    k,
                    !validate && st.keys_cover_order,
                    cut_arg,
                    &mut lt,
                    eb,
                )
            })?;

            loop {
                let top = sift_r3_st_loser_winner(lt);
                if top.is_null() {
                    break;
                }
                crate::guard::host_try(|eb| sift_host_check_interrupts(eb))?;
                if es.is_some() {
                    sift_r3_st_stats_add(STAT_WRITE_PAYLOAD_ROWS, 1);
                }
                if !unique.is_null() {
                    crate::guard::host_try(|eb| {
                        sift_r3_st_unique_order_visit_try(unique, top, eb)
                    })?;
                } else if let Some(sink) = es.as_deref_mut() {
                    let ep = (*(*lt).tree).epoch;
                    part_sink_push_row(sink, top, ep)?;
                } else {
                    let mut del = CStageDel::default();
                    let mut has_del = false;
                    stage_cursor_emit_impl(top, dst_rb, &mut del, &mut has_del)?;
                    if has_del {
                        if ndels == dels_cap {
                            dels_cap = (dels_cap * 2).max(32);
                            let bytes = (dels_cap as usize) * core::mem::size_of::<CStageDel>();
                            dels = if !dels.is_null() {
                                let q =
                                    sift_host_realloc(dels.cast(), ptr::null_mut(), bytes, &mut eb);
                                if q.is_null() {
                                    return Err(err_from_buf(
                                        status_from_eb(&eb, SiftStatus::ErrOom),
                                        &eb,
                                    ));
                                }
                                q.cast()
                            } else {
                                scope_alloc(bytes, false)?.cast()
                            };
                        }
                        *dels.add(ndels as usize) = del;
                        ndels += 1;
                    }
                    if (*dst_rb).n >= reduce_rows
                        || stage_rowbuf_used(&*dst_rb) >= reduce_target as u64
                        || sift_r3_st_rowbuf_at_cap(dst_rb, 0)
                    {
                        let freed = (*dst_rb).mem_bytes as usize;
                        let mut cw = 0usize;
                        crate::guard::host_try(|eb| {
                            sift_r3_stage_stream_chunk(dst_rb, dels, ndels, reduce_out, &mut cw, eb)
                        })?;
                        sift_r3_st_stats_add_spill(st, cw as u64, 0, 0, true);
                        build_rowbuf_reset_impl(dst_rb);
                        if freed > (*dst_rb).mem_bytes as usize {
                            sift_r3_p1_mem_release_os(freed - (*dst_rb).mem_bytes as usize);
                        }
                        ndels = 0;
                    }
                }

                let mut exhausted: c_int = -1;
                crate::guard::host_try(|eb| sift_r3_st_loser_advance_try(lt, &mut exhausted, eb))?;
                if exhausted >= 0 {
                    let ex = exhausted as usize;
                    let done_slice = *((*cursors[ex]).slice.cast::<CStageSlice>());
                    stage_cursor_close_impl(cursors[ex])?;
                    cursors[ex] = ptr::null_mut();
                    if !validate && !done_slice.in_spill {
                        stage_free_slice_impl(st, &done_slice)?;
                    }
                }
            }

            if !reduced_out.is_null() {
                let freed = (*dst_rb).mem_bytes as usize;
                let mut cw = 0usize;
                let mut ew = 0usize;
                crate::guard::host_try(|eb| {
                    sift_r3_stage_stream_chunk(dst_rb, dels, ndels, reduce_out, &mut cw, eb)
                })?;
                crate::guard::host_try(|eb| sift_r3_stage_stream_end(reduce_out, &mut ew, eb))?;
                sift_r3_st_stats_add_spill(st, (cw + ew) as u64, 0, 1, true);
                let out_fileno = (*reduced_out).fileno;
                let out_offset = (*reduced_out).offset;
                *reduced_out = CStageSlice {
                    part_idx: (*batch).part_idx,
                    worker_id: u32::MAX,
                    bucket_id: reduce_out_slot as u16,
                    in_spill: true,
                    keys_only: validate,
                    fileno: out_fileno,
                    offset: out_offset,
                    ..CStageSlice::default()
                };
                for i in 0..k as usize {
                    let bi = &*batch.add(i);
                    (*reduced_out).nrows =
                        ((*reduced_out).nrows as u64 + bi.nrows as u64).min(u32::MAX as u64) as u32;
                    (*reduced_out).ndels =
                        ((*reduced_out).ndels as u64 + bi.ndels as u64).min(u32::MAX as u64) as u32;
                    (*reduced_out).raw_len = ((*reduced_out).raw_len as u64 + bi.raw_len as u64)
                        .min(u32::MAX as u64) as u32;
                }
                sift_r3_bs_rowbuf_free(dst_rb);
                dst_rb = ptr::null_mut();
                sift_r3_p1_mem_release_os(freed);
            }
            Ok(())
        })();

        /* Unconditional PG_FINALLY equivalent */
        for c in cursors.iter_mut() {
            if !(*c).is_null() {
                let _ = stage_cursor_close_impl(*c);
                *c = ptr::null_mut();
            }
        }
        for h in handles.iter() {
            if !h.file.is_null() {
                let _ = sift_r3_st_buffile_close_try(h.file, &mut eb);
            }
        }
        if !dst_rb.is_null() {
            sift_r3_bs_rowbuf_free(dst_rb);
        }
        let batch_freed = sift_r3_p1_ctx_mem_allocated(batch_cx);
        sift_r3_mcxt_switch(old_cx);
        sift_r3_rb_ctx_delete(batch_cx);
        sift_r3_p1_mem_release_os(batch_freed);
        body_res
    }
}

unsafe fn reduce_into(
    st: &mut CF2Stage,
    merge_cx: *mut c_void,
    inp: *mut CStageSlice,
    n: c_int,
    is_group_parent: *const bool,
    rd: &CStageReduce,
    rslot: c_int,
    out: *mut CStageSlice,
) -> Result<(), SiftError> {
    // SAFETY: `inp` has `n` valid slices and `out` is writable.
    unsafe {
        let mut merged = CStageSlice::default();
        stage_merge_batch(
            st,
            merge_cx,
            inp,
            n,
            is_group_parent,
            rd,
            rslot,
            &mut merged,
            None,
            ptr::null_mut(),
        )?;
        *out = merged;
        Ok(())
    }
}

unsafe fn reduce_append(
    st: &mut CF2Stage,
    rd: &mut CStageReduce,
    rslot: usize,
) -> Result<(), SiftError> {
    // SAFETY: `rslot < 2`.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if rd.files[rslot].is_null() {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(st.cx);
            let mut bf: *mut c_void = ptr::null_mut();
            let rc = sift_host_buffile_create_temp(false, (&raw mut bf).cast(), &mut eb);
            sift_r3_mcxt_switch(old);
            check_host(rc, &eb)?;
            rd.files[rslot] = bf;
            sift_r3_st_stats_add_spill(st, 0, 1, 0, true);
        }
        sift_r3_st_stats_add(STAT_BUF_FILE_SEEKS, 1);
        super::stage_cursor::buffile_seek_checked(
            rd.files[rslot],
            rd.end_fileno[rslot],
            rd.end_offset[rslot],
            "sift: staged build reduce seek failed",
        )
    }
}
