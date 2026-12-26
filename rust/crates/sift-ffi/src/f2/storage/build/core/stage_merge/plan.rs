//! Split submodule of `stage_merge`.

use super::*;

pub(super) fn cursor_bytes(spec: &CPartSpec, s: &CStageSlice) -> usize {
    let rows = s.nrows.min(SIFT_STAGE_CHUNK_ROWS);
    let raw = s.raw_len.min(SIFT_STAGE_CHUNK_TARGET_RAW);
    (raw as usize) + stage_chunk_scratch_impl(spec, rows, s.ndels.min(rows), raw) + BLCKSZ
}

pub(crate) unsafe fn stage_merge_fanin_impl(
    st: &CF2Stage,
    slices: *const CStageSlice,
    k: c_int,
    any_spilled: bool,
) -> c_int {
    // SAFETY: `slices` has `k` valid entries.
    unsafe {
        let mut bytes = 0u64;
        let full_spec = &*f2rel_spec(st.f);
        for i in 0..k as usize {
            let s = &*slices.add(i);
            let sp = if s.keys_only { &st.key_spec } else { full_spec };
            bytes += cursor_bytes(sp, s) as u64;
        }
        let cursor = ((bytes / (k.max(1) as u64)) as usize).max(24 * 1024);
        let floor = if any_spilled {
            16usize
        } else {
            sift_host_limit_get(c"stage_fanin_cap".as_ptr(), SIFT_STAGE_FANIN_CAP as i64) as usize
        };
        (st.budget / cursor).max(floor).min(k as usize) as c_int
    }
}

pub(crate) unsafe fn stage_reduce_impl(
    st: &mut CF2Stage,
    merge_cx: *mut c_void,
    slices: *mut CStageSlice,
    mut k: c_int,
    mut fanin: c_int,
    is_group_parent: *const bool,
    rd: &mut CStageReduce,
) -> Result<c_int, SiftError> {
    // SAFETY: `slices` has `k` valid entries.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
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
                    reduce_into(
                        st,
                        merge_cx,
                        slices.add(off as usize),
                        take,
                        is_group_parent,
                        rd,
                        rslot as c_int,
                        slices.add(next_k as usize),
                    )?;
                }
                next_k += 1;
                off += take;
            }
            k = next_k;
            fanin = fanin.min(stage_merge_fanin_impl(st, slices, k, true));
            for i in 0..k as usize {
                if k <= fanin {
                    break;
                }
                let si = *slices.add(i);
                if si.in_spill && si.worker_id == u32::MAX && si.bucket_id != rslot as u16 {
                    reduce_into(
                        st,
                        merge_cx,
                        slices.add(i),
                        1,
                        is_group_parent,
                        rd,
                        rslot as c_int,
                        slices.add(i),
                    )?;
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

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn merge_parts(
    st: &mut CF2Stage,
    bs: *mut c_void,
    part_idx: c_int,
    merge_cx: *mut c_void,
    slices: *mut CStageSlice,
    k: c_int,
    is_group_parent: *const bool,
    rd: &CStageReduce,
    mut total_rows: u64,
    mut est_bytes: u64,
) -> Result<(), SiftError> {
    // SAFETY: `st`, `bs`, `slices` are valid.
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
            desc: core::mem::zeroed(),
            unrecorded: false,
        };
        let res = (|| -> Result<(), SiftError> {
            stage_merge_batch(
                st,
                merge_cx,
                slices,
                k,
                is_group_parent,
                rd,
                0,
                ptr::null_mut(),
                Some(&mut es),
                ptr::null_mut(),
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

pub(super) unsafe fn project_key_slices(slices: *mut CStageSlice, count: c_int) {
    // SAFETY: `slices` has `count` entries.
    unsafe {
        for i in 0..count as usize {
            let s = &mut *slices.add(i);
            s.offset += s.comp_len as i64;
            s.comp_len = s.key_comp_len;
            s.raw_len = s.key_raw_len;
            s.keys_only = true;
        }
    }
}

pub(super) struct StageRunStream<'a> {
    input: CStageSliceIter,
    st: &'a mut CF2Stage,
    rd: &'a mut CStageReduce,
    cx: *mut c_void,
    parents: *const bool,
    validate: bool,
    fanin: c_int,
}

pub(super) unsafe fn read_runs(
    stream: &mut StageRunStream<'_>,
    level: c_int,
    span: u64,
    mut n: c_int,
    batch: *mut CStageSlice,
) -> Result<c_int, SiftError> {
    // SAFETY: `batch` has enough room for the returned count (`<= SIFT_STAGE_FANIN_CAP`).
    unsafe {
        if level == 0 {
            for i in 0..n as usize {
                let s = stage_next_impl(stream.st, &mut stream.input)?;
                *batch.add(i) = *s;
            }
            if stream.validate {
                project_key_slices(batch, n);
            }
            return Ok(n);
        }
        let mut k: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        while n > 0 {
            let mut inputs = [CStageSlice::default(); SIFT_STAGE_FANIN_CAP];
            let take = (n as u64).min(span) as c_int;
            let count = read_runs(
                stream,
                level - 1,
                span / (stream.fanin as u64),
                take,
                inputs.as_mut_ptr(),
            )?;
            let slot = ((level - 1) & 1) as usize;
            if take == 1 {
                *batch.add(k as usize) = inputs[0];
            } else {
                reduce_append(stream.st, stream.rd, slot)?;
                reduce_into(
                    stream.st,
                    stream.cx,
                    inputs.as_mut_ptr(),
                    count,
                    stream.parents,
                    stream.rd,
                    slot as c_int,
                    batch.add(k as usize),
                )?;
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

pub(super) unsafe fn epoch_runs(
    st: &mut CF2Stage,
    part: c_int,
    cx: *mut c_void,
    parents: *const bool,
    rd: &mut CStageReduce,
    validate: bool,
    batch: *mut CStageSlice,
    rows: &mut u64,
    bytes: &mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: `st`, `batch` (len `SIFT_STAGE_FANIN_CAP`) are valid.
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
            sift_host_limit_get(c"stage_fanin_cap".as_ptr(), SIFT_STAGE_FANIN_CAP as i64) as c_int;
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
                project_key_slices(&mut run, 1);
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
            ((avail / cursor) as c_int)
                .min(cap.min(STAGE_EPOCH_FANIN))
                .max(2)
        } else {
            let mean = ((total_cursor / (n.max(1) as u64)) as usize).max(24 * 1024);
            let f = ((st.budget / mean) as c_int).max(16).min(cap).max(2);
            if n <= SIFT_STAGE_FANIN_CAP as c_int {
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
                return stage_reduce_impl(stream.st, cx, batch, n, f, parents, stream.rd);
            }
            f
        };

        let mut level: c_int = 0;
        let mut span: u64 = 1;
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
    bs: *mut c_void,
    part_idx: c_int,
    merge_cx: *mut c_void,
    rd: &mut CStageReduce,
    unique: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `st` and `merge_cx` are valid.
    unsafe {
        let mut batch = [CStageSlice::default(); SIFT_STAGE_FANIN_CAP];
        let mut slices = batch.as_mut_ptr();
        let mut total_rows = 0u64;
        let mut est_bytes = 0u64;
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
            epoch_runs(
                st,
                part_idx,
                merge_cx,
                is_group_parent,
                rd,
                validate,
                slices,
                &mut total_rows,
                &mut est_bytes,
            )?
        } else {
            let mut k0 = stage_collect_slices_impl(
                st,
                part_idx,
                &mut slices,
                &mut total_rows,
                &mut est_bytes,
            )?;
            if validate {
                project_key_slices(slices, k0);
            }
            let fanin = if tfl == 0 {
                k0
            } else {
                stage_merge_fanin_impl(st, slices, k0, false)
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
                st,
                merge_cx,
                slices,
                k,
                is_group_parent,
                rd,
                0,
                ptr::null_mut(),
                None,
                unique,
            )
        } else {
            merge_parts(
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
            )
        }
    }
}

pub(super) unsafe fn close_reduce(rd: &mut CStageReduce, unwind: bool, keep_below: i64) {
    // SAFETY: `rd` is valid.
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
    bs: *mut c_void,
    part_idx: c_int,
    unique: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `st` is valid.
    unsafe {
        let caller = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::zeroed();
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

pub extern "C" fn sift_r3_f2_stage_own_fds(budget: usize, k: c_int) -> c_int {
    stage_own_fds_impl(budget, k)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_merge_fanin(
    st: *const CF2Stage,
    slices: *const CStageSlice,
    k: c_int,
    any_spilled: bool,
) -> c_int {
    // SAFETY: `st` and `slices` are valid.
    unsafe { stage_merge_fanin_impl(&*st, slices, k, any_spilled) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_reduce`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_reduce(
    p_0: *mut CF2Stage,
    p_1: *mut c_void,
    p_2: *mut CStageSlice,
    p_3: c_int,
    p_4: c_int,
    p_5: *const bool,
    p_6: *mut CStageReduce,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_f2_stage_reduce(p_0, p_1, p_2, p_3, p_4, p_5, p_6, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_f2_stage_reduce(
    st: *mut CF2Stage,
    merge_cx: *mut c_void,
    slices: *mut CStageSlice,
    k: c_int,
    fanin: c_int,
    is_group_parent: *const bool,
    rd: *mut CStageReduce,
    k_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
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

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_merge_partition`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_merge_partition(
    p_0: *mut CF2Stage,
    p_1: *mut c_void,
    p_2: c_int,
    p_3: *mut c_void,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_stage_merge_partition(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_f2_stage_merge_partition(
    st: *mut CF2Stage,
    bs: *mut c_void,
    part_idx: c_int,
    unique: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        stage_merge_partition_impl(&mut *st, bs, part_idx, unique)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_merge_serial(
    st_ptr: *mut CF2Stage,
    bs: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let st = &mut *st_ptr;
        let order = scope_alloc((st.nparts as usize) * 4, false)?.cast::<u32>();
        let mut rem = [0u32; SIFT_STAGE_DIRECT_BUCKETS];
        stage_claim_order_impl(st, order, rem.as_mut_ptr());
        let res = (|| -> Result<(), SiftError> {
            for i in 0..st.nparts as usize {
                let p = *order.add(i) as c_int;
                stage_merge_partition_impl(st, bs, p, ptr::null_mut())?;
                sift_r3_st_progress_build_unit();
                let b = (p % st.nbuckets) as usize;
                rem[b] -= 1;
                if rem[b] == 0 {
                    stage_drop_bucket_impl(st, b as c_int)?;
                }
            }
            close_reduce(&mut st.reduce, false, 0);
            Ok(())
        })();
        scope_free(order.cast());
        res
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_f2_stage_merge_parallel(
    st_ptr: *mut CF2Stage,
    bs: *mut c_void,
    claims: *mut CStageClaims,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let st = &mut *st_ptr;
        let cl = &*claims;
        let order = sift_r3_bs_dsa_get_address(st.dsa, cl.order).cast::<u32>();
        loop {
            let i = cl.next.fetch_add(1, Ordering::SeqCst);
            if i >= st.nparts as u32 {
                break;
            }
            let p = *order.add(i as usize) as c_int;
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
                stage_drop_bucket_impl(st, b as c_int)?;
            }
        }
        close_reduce(&mut st.reduce, false, 0);
        Ok(())
    })
}
