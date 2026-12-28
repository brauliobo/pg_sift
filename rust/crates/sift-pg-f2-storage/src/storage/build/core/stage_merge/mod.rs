mod plan;
pub use self::plan::{
    SiftR3F2StageReduceArgs, sift_r3_f2_stage_merge_fanin, sift_r3_f2_stage_merge_parallel,
    sift_r3_f2_stage_merge_partition, sift_r3_f2_stage_merge_serial, sift_r3_f2_stage_own_fds,
    sift_r3_f2_stage_reduce,
};
use crate::c::{sift_host_buffile_create_temp, sift_host_limit_get, sift_host_realloc};
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::core::build::{check_host, run_status};
use crate::f2::storage::build::core::commit::{
    sift_r3_f2_build_index, sift_r3_f2_build_part_id, sift_r3_f2_build_record_part,
};
use crate::f2::storage::build::core::stage::{
    format_bucket_name, stage_claim_order_impl, stage_collect_slices_impl, stage_drop_bucket_impl,
    stage_free_slice_impl, stage_next_impl, stage_spilled_impl,
};
use crate::f2::storage::build::core::stage_abi::{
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
use crate::f2::storage::build::core::stage_cursor::{
    StageCursorOpenImplArgs, stage_chunk_scratch_impl, stage_cursor_close_impl,
    stage_cursor_emit_impl, stage_cursor_open_impl, stage_group_parents_impl,
};
use crate::f2::storage::build::core::stream_finish::{
    part_stream_release_parts_impl, sift_r3_part_stream_abort, sift_r3_part_stream_finish,
};
use crate::f2::storage::build::core::stream_write::{
    build_rowbuf_reset_impl, sift_r3_part_stream_begin, sift_r3_part_stream_free,
    sift_r3_part_stream_push_cursor_row, sift_r3_part_stream_set_epoch,
};
use crate::f2::storage::build::core::{
    CStageSliceCursor, SIFT_STREAM_STAGE_BYTES, f2rel_spec, sift_r3_bs_allocset_create_try,
    sift_r3_bs_dsa_get_address, sift_r3_bs_rowbuf_free, sift_r3_bs_rowbuf_new_try,
};
use crate::f2::storage::build::stage_slice::CSliceStageDel;
use crate::f2::storage::codec::p1::{
    sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_delete_release, sift_r3_p1_mem_release_os,
};
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::granule::enc::sb_init;
use crate::f2::storage::l0::rowbuf::{CPartSpec, sift_r3_rb_ctx_delete};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[derive(Copy, Clone)]
struct BatchSpillHandle {
    worker_id: u32,
    bucket_id: u16,
    file: *mut HostBufFile,
}
pub(crate) struct StagePartSink {
    bs: *mut sift_abi::HostF2Build,
    st: *mut CF2Stage,
    part_idx: c_int,
    est_rows: u64,
    est_bytes: u64,
    merge_cx: *mut HostMemCtx,
    epoch: i64,
    writer: *mut c_void,
    desc: CPartDesc,
    unrecorded: bool,
}
pub(crate) fn stage_own_fds_impl(budget: usize, k: c_int) -> c_int {
    let msf = unsafe { sift_r3_st_max_safe_fds() };
    let cap_fds = ((msf / 2).max(1) as usize).min((budget / (32 * 1024)).max(16));
    (k.max(1) as usize).min(cap_fds) as i32
}
struct OpenBatchCursorsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    st: &'a0 CF2Stage,
    batch_cx: *mut HostMemCtx,
    batch: *const CStageSlice,
    k: c_int,
    spec: *const CPartSpec,
    is_group_parent: *const bool,
    reduce: &'a1 [*mut HostBufFile; 2],
    reduce_out: *mut HostBufFile,
    io_cap: u32,
    shared_comp: &'a2 mut CStringInfoData,
    cursors: &'a3 mut [*mut CStageSliceCursor],
    handles: &'a4 mut Vec<BatchSpillHandle>,
}
unsafe fn open_batch_cursors(
    OpenBatchCursorsArgs {
        st,
        batch_cx,
        batch,
        k,
        spec,
        is_group_parent,
        reduce,
        reduce_out,
        io_cap,
        shared_comp,
        cursors,
        handles,
    }: OpenBatchCursorsArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let own_fd_budget = stage_own_fds_impl(st.budget, k);
        let mut own_fds: c_int = 0;
        let mut eb = SiftErrBuf::default();
        for (i, cursor_slot) in cursors.iter_mut().enumerate().take(k as usize) {
            let s = &*batch.add(i);
            let mut mem_base: *const c_void = ptr::null();
            let (mut sf, mut owns_file) = (ptr::null_mut(), false);
            if s.in_spill {
                if s.worker_id == u32::MAX {
                    sf = reduce[s.bucket_id as usize];
                } else if st.parallel {
                    let name = format_bucket_name(i32::from(s.bucket_id), s.worker_id as i32);
                    if own_fds < own_fd_budget {
                        sift_r3_st_buffile_open_fileset_try(
                            st.fileset,
                            name.as_ptr().cast(),
                            &mut sf,
                        )?;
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
                            sift_r3_st_buffile_open_fileset_try(
                                st.fileset,
                                name.as_ptr().cast(),
                                &mut sf,
                            )?;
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
            match stage_cursor_open_impl(StageCursorOpenImplArgs {
                merge_cx: batch_cx,
                slice_ptr: s,
                spec,
                is_group_parent,
                io_cap,
                mem_base,
                spill_file: sf,
                owns_file,
                comp_scratch: shared_comp,
            }) {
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
fn part_sink_finish_part(es: &mut StagePartSink) -> Result<(), SiftError> {
    unsafe {
        let sw = es.writer;
        if sw.is_null() {
            return Ok(());
        }
        let mut ended = ptr::null();
        let nended: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
            sift_r3_part_stream_finish(sw, &mut ended, output, &mut es.desc, eb)
        })?;
        es.unrecorded = true;
        sift_pg_base::host_result!(sift_r3_f2_build_record_part(
            es.bs,
            es.part_idx,
            &es.desc,
            ended,
            nended
        ))?;
        es.unrecorded = false;
        sift_pg_base::host_result!(sift_r3_part_stream_free(sw))?;
        es.writer = ptr::null_mut();
        if stage_cut_epoch_kind(&*es.st) != SIFT_EPOCH_NONE {
            sift_r3_st_gate_build_write_try()?;
        }
        Ok(())
    }
}
unsafe fn part_sink_push_row(
    es: &mut StagePartSink,
    top: *mut CStageSliceCursor,
    epoch: i64,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        if es.writer.is_null() || es.epoch != epoch {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(es.merge_cx);
            let res = (|| -> Result<(), SiftError> {
                part_sink_finish_part(es)?;
                es.epoch = epoch;
                let w = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_r3_part_stream_begin(
                        es.bs,
                        es.part_idx,
                        (*es.st).shared_codecs.cast(),
                        es.est_rows,
                        es.est_bytes,
                        output,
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
fn part_sink_abort(es: &mut StagePartSink) {
    unsafe {
        if !es.writer.is_null() {
            sift_r3_part_stream_abort(es.writer);
            let mut eb = SiftErrBuf::default();
            let _ = sift_r3_part_stream_free(es.writer, &mut eb);
            es.writer = ptr::null_mut();
        }
        if es.unrecorded {
            part_stream_release_parts_impl(
                sift_r3_f2_build_index(es.bs).cast(),
                sift_r3_f2_build_part_id(es.bs, es.part_idx),
                &es.desc,
                1,
            );
            es.unrecorded = false;
        }
    }
}
pub(crate) struct StageMergeBatchArgs<'a0, 'a1, 'a2> {
    pub(crate) st: &'a0 mut CF2Stage,
    pub(crate) merge_cx: *mut HostMemCtx,
    pub(crate) batch: *mut CStageSlice,
    pub(crate) k: c_int,
    pub(crate) is_group_parent: *const bool,
    pub(crate) rd: &'a1 CStageReduce,
    pub(crate) reduce_out_slot: c_int,
    pub(crate) reduced_out: *mut CStageSlice,
    pub(crate) es: Option<&'a2 mut StagePartSink>,
    pub(crate) unique: *mut c_void,
}
unsafe fn stage_merge_batch(
    StageMergeBatchArgs {
        st,
        merge_cx,
        batch,
        k,
        is_group_parent,
        rd,
        reduce_out_slot,
        reduced_out,
        mut es,
        unique,
    }: StageMergeBatchArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let reduce_out = if !reduced_out.is_null() {
            rd.files[reduce_out_slot as usize]
        } else {
            ptr::null_mut()
        };
        let mut eb = SiftErrBuf::default();
        let batch_cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_bs_allocset_create_try(merge_cx, c"sift f2 stage batch".as_ptr(), output, eb)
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
        let mut dst_rb = ptr::null_mut();
        let mut dels: *mut CSliceStageDel = ptr::null_mut();
        let mut ndels: c_int = 0;
        let mut dels_cap: c_int = 0;
        let io_cap =
            (st.budget / (8 * (k.max(1) as usize))).clamp(4096, SIFT_STAGE_CURSOR_READAHEAD) as u32;
        let reduce_target = (st.budget / 12).clamp(16384, SIFT_STAGE_CHUNK_TARGET_RAW as usize);
        let reduce_rows = if stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE {
            st.epoch_rows
        } else {
            SIFT_STAGE_CHUNK_ROWS
        };
        let body_res = (|| -> Result<(), SiftError> {
            sb_init(&mut shared_comp)?;
            if !reduced_out.is_null() {
                let mut hdr_written = 0usize;
                sift_r3_stage_stream_begin(
                    reduce_out,
                    &mut (*reduced_out).fileno,
                    &mut (*reduced_out).offset,
                    &mut hdr_written,
                )?;
                sift_r3_st_stats_add_spill(st, hdr_written as u64, 0, 0, true);
                sift_pg_base::host_result!(sift_r3_bs_rowbuf_new_try(spec, &mut dst_rb))?;
            }
            open_batch_cursors(OpenBatchCursorsArgs {
                st,
                batch_cx,
                batch,
                k,
                spec,
                is_group_parent,
                reduce: &rd.files,
                reduce_out,
                io_cap,
                shared_comp: &mut shared_comp,
                cursors: &mut cursors,
                handles: &mut handles,
            })?;
            let cut_arg = if validate || stage_cut_epoch_kind(st) == SIFT_EPOCH_NONE {
                ptr::null()
            } else {
                st.cut.as_ptr()
            };
            let mut lt = ptr::null_mut();
            sift_r3_st_loser_create_try(
                batch_cx,
                cursors.as_mut_ptr(),
                k,
                !validate && st.keys_cover_order,
                cut_arg,
                &mut lt,
            )?;
            loop {
                let top = sift_r3_st_loser_winner(lt);
                if top.is_null() {
                    break;
                }
                sift_pg_base::pg::check_interrupts()?;
                if es.is_some() {
                    sift_r3_st_stats_add(STAT_WRITE_PAYLOAD_ROWS, 1);
                }
                if !unique.is_null() {
                    sift_r3_st_unique_order_visit_try(unique, top)?;
                } else if let Some(sink) = es.as_deref_mut() {
                    let ep = (*(*lt).tree).epoch;
                    part_sink_push_row(sink, top, ep)?;
                } else {
                    let (mut del, mut has_del) = (CSliceStageDel::default(), false);
                    stage_cursor_emit_impl(top, dst_rb, &mut del, &mut has_del)?;
                    if has_del {
                        if ndels == dels_cap {
                            dels_cap = (dels_cap * 2).max(32);
                            let bytes =
                                (dels_cap as usize) * core::mem::size_of::<CSliceStageDel>();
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
                        let (freed, mut cw) = ((*dst_rb).mem_bytes as usize, 0usize);
                        sift_r3_stage_stream_chunk(&*dst_rb, dels, ndels, reduce_out, &mut cw)?;
                        sift_r3_st_stats_add_spill(st, cw as u64, 0, 0, true);
                        build_rowbuf_reset_impl(&mut *dst_rb);
                        if freed > (*dst_rb).mem_bytes as usize {
                            sift_r3_p1_mem_release_os(freed - (*dst_rb).mem_bytes as usize);
                        }
                        ndels = 0;
                    }
                }
                let mut exhausted: c_int = -1;
                sift_r3_st_loser_advance_try(&mut *lt, &mut exhausted)?;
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
                let (mut cw, mut ew) = (0usize, 0usize);
                sift_r3_stage_stream_chunk(&*dst_rb, dels, ndels, reduce_out, &mut cw)?;
                sift_r3_stage_stream_end(reduce_out, &mut ew)?;
                sift_r3_st_stats_add_spill(st, (cw + ew) as u64, 0, 1, true);
                let (out_fileno, out_offset) = ((*reduced_out).fileno, (*reduced_out).offset);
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
                for bi in sift_pg_base::guard::opt_slice(batch, k as usize) {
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
pub(crate) struct ReduceIntoArgs<'a0, 'a1> {
    pub(crate) st: &'a0 mut CF2Stage,
    pub(crate) merge_cx: *mut HostMemCtx,
    pub(crate) inp: *mut CStageSlice,
    pub(crate) n: c_int,
    pub(crate) is_group_parent: *const bool,
    pub(crate) rd: &'a1 CStageReduce,
    pub(crate) rslot: c_int,
    pub(crate) out: *mut CStageSlice,
}
unsafe fn reduce_into(
    ReduceIntoArgs {
        st,
        merge_cx,
        inp,
        n,
        is_group_parent,
        rd,
        rslot,
        out,
    }: ReduceIntoArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut merged = CStageSlice::default();
        stage_merge_batch(StageMergeBatchArgs {
            st,
            merge_cx,
            batch: inp,
            k: n,
            is_group_parent,
            rd,
            reduce_out_slot: rslot,
            reduced_out: &mut merged,
            es: None,
            unique: ptr::null_mut(),
        })?;
        *out = merged;
        Ok(())
    }
}
fn reduce_append(st: &mut CF2Stage, rd: &mut CStageReduce, rslot: usize) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        if rd.files[rslot].is_null() {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(st.cx);
            let mut bf: *mut c_void = core::ptr::null_mut();
            let rc = sift_host_buffile_create_temp(false, (&raw mut bf).cast(), &mut eb);
            sift_r3_mcxt_switch(old);
            check_host(rc, &eb)?;
            rd.files[rslot] = bf.cast();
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
