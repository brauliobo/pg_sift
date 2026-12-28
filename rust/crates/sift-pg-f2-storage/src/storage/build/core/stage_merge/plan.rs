use super::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
pub(super) fn cursor_bytes(spec: &CPartSpec, s: &CStageSlice) -> usize {
    let rows = s.nrows.min(SIFT_STAGE_CHUNK_ROWS as u32);
    let raw = s.raw_len.min(SIFT_STAGE_CHUNK_TARGET_RAW);
    (raw as usize) + stage_chunk_scratch_impl(spec, rows, s.ndels.min(rows), raw) + BLCKSZ
}
pub(crate) unsafe fn stage_merge_fanin_impl(
    st: &CF2Stage,
    slices: &[CStageSlice],
    k: c_int,
    any_spilled: bool,
) -> c_int {
    unsafe {
        let mut bytes = 0u64;
        let full_spec = &*f2rel_spec(st.f);
        for s in slices {
            let sp = if s.keys_only { &st.key_spec } else { full_spec };
            bytes += cursor_bytes(sp, s) as u64;
        }
        let cursor = ((bytes / (k.max(1) as u64)) as usize).max(24 * 1024);
        let floor = if any_spilled {
            16usize
        } else {
            sift_host_limit_get(c"stage_fanin_cap".as_ptr(), SIFT_STAGE_FANIN_CAP as i64) as usize
        };
        (st.budget / cursor).max(floor).min(k as usize) as i32
    }
}
pub(crate) unsafe fn stage_reduce_impl(
    st: &mut CF2Stage,
    merge_cx: *mut sift_abi::HostMemCtx,
    slices: *mut CStageSlice,
    mut k: c_int,
    mut fanin: c_int,
    is_group_parent: *const bool,
    rd: &mut CStageReduce,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut pass = 0usize;
        while k > fanin {
            let rslot = pass & 1;
            let mut next_k: c_int = 0;
            let batch_limit = if k < 2 * fanin { k - fanin + 1 } else { k };
            sift_r3_st_stats_add(STAT_REDUCE_PASSES, 1);
            reduce_append(st, rd, rslot)?;
            let mut off: c_int = 0;
            while off < k {
                let take = if off < batch_limit {
                    fanin.min(batch_limit - off)
                } else {
                    1
                };
                if take == 1 {
                    *slices.add(next_k as usize) = *slices.add(off as usize);
                } else {
                    reduce_into(crate::storage::build::core::stage_merge::ReduceIntoArgs {
                        st,
                        merge_cx,
                        inp: slices.add(off as usize),
                        n: take,
                        is_group_parent,
                        rd,
                        rslot: rslot as i32,
                        out: slices.add(next_k as usize),
                    })?;
                }
                next_k += 1;
                off += take;
            }
            k = next_k;
            fanin = fanin.min(stage_merge_fanin_impl(
                st,
                opt_slice(slices, k as usize),
                k,
                true,
            ));
            for i in 0..k as usize {
                if k <= fanin {
                    break;
                }
                let si = *slices.add(i);
                if si.in_spill && si.worker_id == u32::MAX && si.bucket_id != rslot as u16 {
                    reduce_into(crate::storage::build::core::stage_merge::ReduceIntoArgs {
                        st,
                        merge_cx,
                        inp: slices.add(i),
                        n: 1,
                        is_group_parent,
                        rd,
                        rslot: rslot as i32,
                        out: slices.add(i),
                    })?;
                }
            }
            check_host(
                sift_r3_stage_buffile_tell(
                    rd.files[rslot],
                    &mut rd.end_fileno[rslot],
                    &mut rd.end_offset[rslot],
                    &mut eb,
                ),
                &eb,
            )?;
            pass += 1;
        }
        Ok(k)
    }
}
pub(super) struct MergePartsArgs<'a0, 'a1> {
    pub(super) st: &'a0 mut CF2Stage,
    pub(super) bs: *mut sift_abi::HostF2Build,
    pub(super) part_idx: c_int,
    pub(super) merge_cx: *mut sift_abi::HostMemCtx,
    pub(super) slices: *mut CStageSlice,
    pub(super) k: c_int,
    pub(super) is_group_parent: *const bool,
    pub(super) rd: &'a1 CStageReduce,
    pub(super) total_rows: u64,
    pub(super) est_bytes: u64,
}
pub(super) unsafe fn merge_parts(
    MergePartsArgs {
        st,
        bs,
        part_idx,
        merge_cx,
        slices,
        k,
        is_group_parent,
        rd,
        mut total_rows,
        mut est_bytes,
    }: MergePartsArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        if stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE {
            total_rows = (total_rows / 4).max(1);
            est_bytes = (est_bytes / 4).max(1);
        }
        let mut es = StagePartSink {
            bs,
            st,
            part_idx,
            est_rows: total_rows,
            est_bytes,
            merge_cx,
            epoch: 0,
            writer: ptr::null_mut(),
            desc: FromZeros::new_zeroed(),
            unrecorded: false,
        };
        let res = (|| -> Result<(), SiftError> {
            stage_merge_batch(
                crate::storage::build::core::stage_merge::StageMergeBatchArgs {
                    st,
                    merge_cx,
                    batch: slices,
                    k,
                    is_group_parent,
                    rd,
                    reduce_out_slot: 0,
                    reduced_out: ptr::null_mut(),
                    es: Some(&mut es),
                    unique: ptr::null_mut(),
                },
            )?;
            part_sink_finish_part(&mut es)
        })();
        if let Err(e) = res {
            part_sink_abort(&mut es);
            return Err(e);
        }
        Ok(())
    }
}
fn project_key_slice(s: &mut CStageSlice) {
    s.offset += s.comp_len as i64;
    s.comp_len = s.key_comp_len;
    s.raw_len = s.key_raw_len;
    s.keys_only = true;
}
pub(super) struct StageRunStream<'a> {
    input: CStageSliceIter,
    st: &'a mut CF2Stage,
    rd: &'a mut CStageReduce,
    cx: *mut sift_abi::HostMemCtx,
    parents: *const bool,
    validate: bool,
    fanin: c_int,
}
pub(super) unsafe fn read_runs(
    stream: &mut StageRunStream<'_>,
    level: c_int,
    span: u64,
    mut n: c_int,
    batch: &mut [CStageSlice; SIFT_STAGE_FANIN_CAP],
) -> Result<c_int, SiftError> {
    unsafe {
        if level == 0 {
            for run in &mut batch[..n as usize] {
                *run = *stage_next_impl(stream.st, &mut stream.input)?;
                if stream.validate {
                    project_key_slice(run);
                }
            }
            return Ok(n);
        }
        let mut k: c_int = 0;
        let mut eb = SiftErrBuf::default();
        while n > 0 {
            let mut inputs = [CStageSlice::default(); SIFT_STAGE_FANIN_CAP];
            let take = (n as u64).min(span) as i32;
            let count = read_runs(
                stream,
                level - 1,
                span / (stream.fanin as u64),
                take,
                &mut inputs,
            )?;
            let slot = ((level - 1) & 1) as usize;
            if take == 1 {
                batch[k as usize] = inputs[0];
            } else {
                reduce_append(stream.st, stream.rd, slot)?;
                reduce_into(crate::storage::build::core::stage_merge::ReduceIntoArgs {
                    st: stream.st,
                    merge_cx: stream.cx,
                    inp: inputs.as_mut_ptr(),
                    n: count,
                    is_group_parent: stream.parents,
                    rd: stream.rd,
                    rslot: slot as i32,
                    out: &mut batch[k as usize],
                })?;
                check_host(
                    sift_r3_stage_buffile_tell(
                        stream.rd.files[slot],
                        &mut stream.rd.end_fileno[slot],
                        &mut stream.rd.end_offset[slot],
                        &mut eb,
                    ),
                    &eb,
                )?;
            }
            k += 1;
            n -= take;
        }
        Ok(k)
    }
}
pub(super) struct EpochRunsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) st: &'a0 mut CF2Stage,
    pub(super) part: c_int,
    pub(super) cx: *mut sift_abi::HostMemCtx,
    pub(super) parents: *const bool,
    pub(super) rd: &'a1 mut CStageReduce,
    pub(super) validate: bool,
    pub(super) batch: &'a2 mut [CStageSlice; SIFT_STAGE_FANIN_CAP],
    pub(super) rows: &'a3 mut u64,
    pub(super) bytes: &'a4 mut u64,
}
pub(super) unsafe fn epoch_runs(
    EpochRunsArgs {
        st,
        part,
        cx,
        parents,
        rd,
        validate,
        batch,
        rows,
        bytes,
    }: EpochRunsArgs<'_, '_, '_, '_, '_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut it = CStageSliceIter {
            part,
            ..CStageSliceIter::default()
        };
        let mut cursor = 24 * 1024usize;
        let target = SIFT_STREAM_STAGE_BYTES.min(st.budget / 4);
        let reserved = target + st.budget / 4;
        let epoch = stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE;
        let cap =
            sift_host_limit_get(c"stage_fanin_cap".as_ptr(), SIFT_STAGE_FANIN_CAP as i64) as i32;
        let mut total_cursor = 0u64;
        let mut n: c_int = 0;
        let full_spec = &*f2rel_spec(st.f);
        loop {
            let s = stage_next_impl(st, &mut it)?;
            if s.is_null() {
                break;
            }
            let mut run = *s;
            if validate {
                project_key_slice(&mut run);
            }
            let need = cursor_bytes(if validate { &st.key_spec } else { full_spec }, &run);
            cursor = cursor.max(need);
            total_cursor += need as u64;
            *rows += (*s).nrows as u64;
            *bytes += (*s).comp_len as u64;
            n += 1;
        }
        let fanin = if epoch {
            let avail = st.budget.saturating_sub(reserved);
            ((avail / cursor) as i32)
                .min(cap.min(STAGE_EPOCH_FANIN))
                .max(2)
        } else {
            let mean = ((total_cursor / (n.max(1) as u64)) as usize).max(24 * 1024);
            let f = ((st.budget / mean) as i32).max(16).min(cap).max(2);
            if n <= SIFT_STAGE_FANIN_CAP as i32 {
                let mut stream = StageRunStream {
                    input: CStageSliceIter {
                        part,
                        ..CStageSliceIter::default()
                    },
                    st,
                    rd,
                    cx,
                    parents,
                    validate,
                    fanin: f,
                };
                read_runs(&mut stream, 0, 1, n, batch)?;
                return stage_reduce_impl(
                    stream.st,
                    cx,
                    batch.as_mut_ptr(),
                    n,
                    f,
                    parents,
                    stream.rd,
                );
            }
            f
        };
        let mut level: c_int = 0;
        let mut span = 1u64;
        while span.saturating_mul(fanin as u64) < n as u64 {
            span *= fanin as u64;
            level += 1;
        }
        sift_r3_st_stats_add(STAT_REDUCE_PASSES, level as u64);
        let mut stream = StageRunStream {
            input: CStageSliceIter {
                part,
                ..CStageSliceIter::default()
            },
            st,
            rd,
            cx,
            parents,
            validate,
            fanin,
        };
        read_runs(&mut stream, level, span, n, batch)
    }
}
pub(super) unsafe fn merge_slices(
    st: &mut CF2Stage,
    bs: *mut sift_abi::HostF2Build,
    part_idx: c_int,
    merge_cx: *mut sift_abi::HostMemCtx,
    rd: &mut CStageReduce,
    unique: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut batch = [CStageSlice::default(); SIFT_STAGE_FANIN_CAP];
        let mut slices;
        let (mut total_rows, mut est_bytes) = (0u64, 0u64);
        let validate = !unique.is_null();
        let spec = if validate {
            &st.key_spec
        } else {
            &*f2rel_spec(st.f)
        };
        let is_group_parent = stage_group_parents_impl(merge_cx, spec)?;
        let tfl = sift_r3_st_temp_file_limit();
        let k = if stage_spilled_impl(st, part_idx)
            || (stage_cut_epoch_kind(st) != SIFT_EPOCH_NONE && tfl != 0)
        {
            let count = epoch_runs(EpochRunsArgs {
                st,
                part: part_idx,
                cx: merge_cx,
                parents: is_group_parent,
                rd,
                validate,
                batch: &mut batch,
                rows: &mut total_rows,
                bytes: &mut est_bytes,
            })?;
            slices = batch.as_mut_ptr();
            count
        } else {
            slices = core::ptr::null_mut();
            let mut k0 = stage_collect_slices_impl(
                st,
                part_idx,
                &mut slices,
                &mut total_rows,
                &mut est_bytes,
            )?;
            if validate {
                for run in opt_slice_mut(slices, k0 as usize) {
                    project_key_slice(run);
                }
            }
            let fanin = if tfl == 0 {
                k0
            } else {
                stage_merge_fanin_impl(st, opt_slice(slices, k0 as usize), k0, false)
            };
            if k0 > fanin {
                k0 = stage_reduce_impl(st, merge_cx, slices, k0, fanin, is_group_parent, rd)?;
            }
            k0
        };
        if k == 0 {
            return Ok(());
        }
        if validate {
            stage_merge_batch(
                crate::storage::build::core::stage_merge::StageMergeBatchArgs {
                    st,
                    merge_cx,
                    batch: slices,
                    k,
                    is_group_parent,
                    rd,
                    reduce_out_slot: 0,
                    reduced_out: ptr::null_mut(),
                    es: None,
                    unique,
                },
            )
        } else {
            merge_parts(MergePartsArgs {
                st,
                bs,
                part_idx,
                merge_cx,
                slices,
                k,
                is_group_parent,
                rd,
                total_rows,
                est_bytes,
            })
        }
    }
}
pub(super) fn close_reduce(rd: &mut CStageReduce, unwind: bool, keep_below: i64) {
    unsafe {
        for r in 0..2 {
            if keep_below == 0 || rd.end_fileno[r] > 0 || rd.end_offset[r] > keep_below {
                sift_r3_st_buffile_close_slot(&mut rd.files[r], unwind);
            }
        }
    }
}
pub(crate) unsafe fn stage_merge_partition_impl(
    st: &mut CF2Stage,
    bs: *mut sift_abi::HostF2Build,
    part_idx: c_int,
    unique: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let caller = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::default();
        let mut merge_cx = ptr::null_mut();
        check_host(
            sift_r3_bs_allocset_create_try(
                st.cx,
                c"sift f2 stage merge".as_ptr(),
                &mut merge_cx,
                &mut eb,
            ),
            &eb,
        )?;
        let mut rd = CStageReduce {
            files: st.reduce.files,
            end_fileno: [0; 2],
            end_offset: [0; 2],
        };
        sift_r3_mcxt_switch(merge_cx);
        let res = merge_slices(st, bs, part_idx, merge_cx, &mut rd, unique);
        st.reduce = rd;
        sift_r3_mcxt_switch(caller);
        if let Err(e) = res {
            close_reduce(&mut st.reduce, true, 0);
            sift_r3_p1_mem_delete_release(merge_cx);
            return Err(e);
        }
        sift_r3_p1_mem_delete_release(merge_cx);
        let keep = st.budget.max(64 * 1024 * 1024) as i64;
        close_reduce(&mut st.reduce, false, keep);
        Ok(())
    }
}
pub fn sift_r3_f2_stage_own_fds(budget: usize, k: c_int) -> c_int {
    stage_own_fds_impl(budget, k)
}
pub unsafe fn sift_r3_f2_stage_merge_fanin(
    st: &CF2Stage,
    slices: *const CStageSlice,
    k: c_int,
    any_spilled: bool,
) -> c_int {
    unsafe { stage_merge_fanin_impl(st, opt_slice(slices, k as usize), k, any_spilled) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_reduce(
    p_0: *mut CF2Stage,
    p_1: *mut sift_abi::HostMemCtx,
    p_2: *mut CStageSlice,
    p_3: c_int,
    p_4: c_int,
    p_5: *const bool,
    p_6: *mut CStageReduce,
) -> c_int {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            sift_r3_f2_stage_reduce(SiftR3F2StageReduceArgs {
                st: p_0,
                merge_cx: p_1,
                slices: p_2,
                k: p_3,
                fanin: p_4,
                is_group_parent: p_5,
                rd: p_6,
                k_out: out,
                err: eb,
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftR3F2StageReduceArgs<'a0> {
    pub st: *mut CF2Stage,
    pub merge_cx: *mut sift_abi::HostMemCtx,
    pub slices: *mut CStageSlice,
    pub k: c_int,
    pub fanin: c_int,
    pub is_group_parent: *const bool,
    pub rd: *mut CStageReduce,
    pub k_out: *mut c_int,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_f2_stage_reduce(
    SiftR3F2StageReduceArgs {
        st,
        merge_cx,
        slices,
        k,
        fanin,
        is_group_parent,
        rd,
        k_out,
        err,
    }: SiftR3F2StageReduceArgs<'_>,
) -> SiftStatus {
    run_status(err, || unsafe {
        *k_out = stage_reduce_impl(
            &mut *st,
            merge_cx,
            slices,
            k,
            fanin,
            is_group_parent,
            &mut *rd,
        )?;
        Ok(())
    })
}
pub unsafe fn sift_r3_f2_stage_merge_partition(
    st: *mut CF2Stage,
    bs: *mut sift_abi::HostF2Build,
    part_idx: c_int,
    unique: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_status(err, || unsafe {
        stage_merge_partition_impl(&mut *st, bs, part_idx, unique)
    })
}
pub unsafe fn sift_r3_f2_stage_merge_serial(
    st_ptr: *mut CF2Stage,
    bs: *mut sift_abi::HostF2Build,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_status(err, || unsafe {
        let st = &mut *st_ptr;
        let order = scope_alloc((st.nparts as usize) * 4, false)?.cast::<u32>();
        let mut rem = [0u32; SIFT_STAGE_DIRECT_BUCKETS];
        stage_claim_order_impl(st, order, rem.as_mut_ptr());
        let res = (|| -> Result<(), SiftError> {
            for i in 0..st.nparts as usize {
                let p = *order.add(i) as i32;
                stage_merge_partition_impl(st, bs, p, ptr::null_mut())?;
                sift_r3_st_progress_build_unit();
                let b = (p % st.nbuckets) as usize;
                rem[b] -= 1;
                if rem[b] == 0 {
                    stage_drop_bucket_impl(st, b as i32)?;
                }
            }
            close_reduce(&mut st.reduce, false, 0);
            Ok(())
        })();
        scope_free(order);
        res
    })
}
pub unsafe fn sift_r3_f2_stage_merge_parallel(
    st_ptr: *mut CF2Stage,
    bs: *mut sift_abi::HostF2Build,
    claims: *mut CStageClaims,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_status(err, || unsafe {
        let st = &mut *st_ptr;
        let cl = &*claims;
        let order = sift_r3_bs_dsa_get_address(st.dsa, cl.order).cast::<u32>();
        loop {
            let i = cl.next.fetch_add(1, Ordering::SeqCst);
            if i >= st.nparts as u32 {
                break;
            }
            let p = *order.add(i as usize) as i32;
            if p >= st.nparts {
                return Err(corrupt_err(format!(
                    "sift: staged merge claimed partition {} of {}",
                    p, st.nparts
                )));
            }
            stage_merge_partition_impl(st, bs, p, ptr::null_mut())?;
            sift_r3_st_progress_build_unit();
            let b = (p % st.nbuckets) as usize;
            if cl.bucket_rem[b].fetch_sub(1, Ordering::SeqCst) == 1 {
                stage_drop_bucket_impl(st, b as i32)?;
            }
        }
        close_reduce(&mut st.reduce, false, 0);
        Ok(())
    })
}
