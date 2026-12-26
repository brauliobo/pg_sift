//! Live C-ABI cutover replacing `src/col/f2/build/stage.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_seek,
    sift_host_buffile_write, sift_host_check_interrupts, sift_host_realloc,
    sift_host_stringinfo_reset,
};
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::{
    BLCKSZ, CF2Stage, CStageClaims, CStageHead, CStageNode, CStagePosition, CStageSlice,
    CStageSliceIter, CStageWorkerSlot, INDEX_MAX_KEYS, SIFT_EPOCH_NONE, SIFT_STAGE_CHUNK_ROWS,
    SIFT_STAGE_DIRECT_BUCKETS, STAT_EVICTIONS, STAT_VAL_TEMP_BYTES, sift_r3_st_buffile_close_slot,
    sift_r3_st_buffile_create_fileset_try, sift_r3_st_buffile_delete_fileset_try,
    sift_r3_st_buffile_export_close_try, sift_r3_st_buffile_open_fileset_try,
    sift_r3_st_dsa_alloc_no_oom_try, sift_r3_st_dsa_alloc0_try, sift_r3_st_epoch_cut_splits,
    sift_r3_st_epoch_of_row, sift_r3_st_index_nkeys, sift_r3_st_mem_maint_kb, sift_r3_st_p1_free,
    sift_r3_st_phase_visit, sift_r3_st_progress_build_mem, sift_r3_st_rel_cut,
    sift_r3_st_rowbuf_at_cap, sift_r3_st_rowbuf_sort_perm_try, sift_r3_st_shared_codecs_free,
    sift_r3_st_stats_add, sift_r3_st_stats_add_pool, sift_r3_st_stats_add_spill,
    sift_r3_st_stats_first_claim, sift_r3_st_stats_set_cur, sift_r3_st_temp_file_limit,
    sift_r3_st_unique_order_matches_try, sift_r3_stage_append_slice_perm,
    sift_r3_stage_buffile_tell, sift_r3_stage_del_hash_build, sift_r3_stage_progress_spill,
    sift_stage_del_hash_find, sift_stage_find_split_perm, spec_int_keys, stage_cut_epoch_kind,
    stage_rowbuf_used, stage_set_cut_epoch_kind,
};
use crate::r3_f2_gp_ffi::build_ffi::stage_cursor::stage_chunk_scratch_impl;
use crate::r3_f2_gp_ffi::build_ffi::{
    CBuildRange, INVALID_DSA_POINTER, SIFT_STREAM_STAGE_BYTES, f2rel_spec,
    sift_r3_bs_allocset_create_try, sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try,
    sift_r3_bs_dsa_get_address,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_enc_ffi::sb_init;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CF2Rel, sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os, sift_r3_p1_summary_begin,
    sift_r3_p1_summary_observe_rowbuf, sift_r3_p1_summary_serialize,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CPartSpec, CRowBuf, SIFT_BOUND_COMPS, sift_r3_rb_ctx_delete,
};
use crate::r3_f2_gp_ffi::stage_slice_ffi::{CStageDel, CStageDelHash};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc, scope_free, status_from_eb};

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

fn work_cap_mode(budget: usize, direct_spill: bool) -> usize {
    if direct_spill {
        (budget - budget / 8).clamp(128 * 1024, 512 << 20)
    } else {
        let a = (budget / 4).clamp(128 * 1024, 512 << 20);
        let b = (budget / 2).max(128 * 1024);
        a.min(b)
    }
}

pub fn stage_pool_cap_impl(budget: usize) -> usize {
    let work = work_cap_mode(budget, false);
    if budget > work {
        budget - work
    } else {
        budget / 2
    }
}

pub fn stage_direct_spill_impl(est_comp_bytes: f64, pool_cap: usize) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let tfl = unsafe { sift_r3_st_temp_file_limit() };
    est_comp_bytes > (pool_cap as f64) * 0.8
        && (tfl < 0 || est_comp_bytes * 1.25 <= (tfl as f64) * 1024.0)
}

pub fn format_bucket_name(bucket_id: c_int, worker_id: c_int) -> [u8; 32] {
    let mut buf = [0u8; 32];
    let s = format!("f2_b{:02}_w{:02}", bucket_id, worker_id);
    let n = s.len().min(31);
    buf[..n].copy_from_slice(&s.as_bytes()[..n]);
    buf
}

fn epoch_window_rows(spec: &CPartSpec, budget: usize) -> c_int {
    let target = SIFT_STREAM_STAGE_BYTES.min(budget / 4);
    let available = budget.saturating_sub(target).saturating_sub(budget / 4);
    let mut rows = (SIFT_STAGE_CHUNK_ROWS / 2) as c_int;
    while rows > 1 {
        let raw = (rows as usize) * (8 + (spec.ncols as usize) * 8);
        let scratch = stage_chunk_scratch_impl(spec, rows as u32, rows as u32, raw as u32);
        if scratch + raw + BLCKSZ <= available / 2 {
            break;
        }
        rows /= 2;
    }
    rows
}

unsafe fn worker_heads(st: &CF2Stage, worker: c_int) -> *const CStageHead {
    // SAFETY: `st` and `st.slots` are valid for `nparticipants`.
    unsafe {
        if worker == st.worker_id {
            st.heads
        } else {
            let dp = (*st.slots.add(worker as usize)).heads_dp;
            if dp != INVALID_DSA_POINTER {
                sift_r3_bs_dsa_get_address(st.dsa, dp).cast::<CStageHead>()
            } else {
                ptr::null()
            }
        }
    }
}

unsafe fn ram_node(st: &CF2Stage, link: u64) -> *mut CStageNode {
    // SAFETY: `link` is a valid DSA pointer or local pointer.
    unsafe {
        if st.parallel {
            sift_r3_bs_dsa_get_address(st.dsa, link).cast::<CStageNode>()
        } else {
            link as *mut CStageNode
        }
    }
}

unsafe fn ensure_spill_bucket(
    st: &mut CF2Stage,
    bucket_id: usize,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `bucket_id < st.nbuckets`.
    unsafe {
        let slot = st.spill_buckets.add(bucket_id);
        if (*slot).is_null() {
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(st.cx);
            let mut eb = SiftErrBuf::zeroed();
            let mut bf = ptr::null_mut();
            let st_rc = if st.parallel {
                let name = format_bucket_name(bucket_id as c_int, st.worker_id);
                sift_r3_st_buffile_create_fileset_try(
                    st.fileset,
                    name.as_ptr().cast(),
                    &mut bf,
                    &mut eb,
                )
            } else {
                sift_host_buffile_create_temp(false, (&raw mut bf).cast(), &mut eb)
            };
            sift_r3_mcxt_switch(old);
            check_host(st_rc, &eb)?;
            *slot = bf;
            sift_r3_st_stats_add_spill(st, 0, 1, 0, false);
        }
        Ok(*slot)
    }
}

unsafe fn write_to_spill(
    st: &mut CF2Stage,
    mut s: CStageSlice,
    data: *const u8,
) -> Result<(), SiftError> {
    // SAFETY: `st` and `s.part_idx < st.nparts`, `data` has `comp_len + key_comp_len` bytes.
    unsafe {
        sift_r3_st_phase_visit(5);
        let len = (s.comp_len + s.key_comp_len) as usize;
        let b = (s.part_idx as usize) % (st.nbuckets as usize);
        let f = ensure_spill_bucket(st, b)?;
        let head = &mut *st.heads.add(s.part_idx as usize);
        let prev = head.disk;

        s.bucket_id = b as u16;
        s.dp = INVALID_DSA_POINTER;
        s.local_ptr = ptr::null_mut();
        s.in_spill = true;

        crate::guard::host_try(|eb| {
            sift_r3_stage_buffile_tell(f, &mut s.fileno, &mut s.offset, eb)
        })?;
        sift_r3_stage_progress_spill(true);
        let wres = (|| -> Result<(), SiftError> {
            crate::guard::host_try(|eb| sift_host_buffile_write(f.cast(), data.cast(), len, eb))?;
            crate::guard::host_try(|eb| {
                sift_r3_stage_buffile_tell(f, &mut head.disk.fileno, &mut head.disk.offset, eb)
            })?;
            crate::guard::host_try(|eb| {
                sift_host_buffile_write(
                    f.cast(),
                    (&prev as *const CStagePosition).cast(),
                    core::mem::size_of::<CStagePosition>(),
                    eb,
                )
            })?;
            crate::guard::host_try(|eb| {
                sift_host_buffile_write(
                    f.cast(),
                    (&s as *const CStageSlice).cast(),
                    core::mem::size_of::<CStageSlice>(),
                    eb,
                )
            })?;
            Ok(())
        })();
        sift_r3_stage_progress_spill(false);
        wres?;

        head.spilled += 1;
        let total_b = (len
            + core::mem::size_of::<CStagePosition>()
            + core::mem::size_of::<CStageSlice>()) as u64;
        sift_r3_st_stats_add_spill(st, total_b, 0, 1, false);
        st.spilled_slices += 1;
        sift_r3_st_progress_build_mem(st.pool_used, st.budget, st.spilled_slices);
        sift_r3_st_stats_add(STAT_VAL_TEMP_BYTES, s.key_comp_len as u64);
        Ok(())
    }
}

unsafe fn reserve_pool(st: &mut CF2Stage, bytes: usize) -> bool {
    // SAFETY: `shared_pool_used` (if non-null) points to a valid `pg_atomic_uint64`.
    unsafe {
        sift_r3_st_phase_visit(1);
        if !st.shared_pool_used.is_null() {
            let atom = AtomicU64::from_ptr(st.shared_pool_used);
            let mut used = atom.load(Ordering::Relaxed);
            loop {
                if (bytes as u64) > (st.pool_cap as u64).saturating_sub(used) {
                    return false;
                }
                match atom.compare_exchange_weak(
                    used,
                    used + bytes as u64,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(cur) => used = cur,
                }
            }
        } else if bytes > st.pool_cap.saturating_sub(st.pool_used) {
            return false;
        }
        st.pool_used += bytes;
        sift_r3_st_stats_add_pool(st, bytes as i64);
        true
    }
}

unsafe fn release_pool(st: &mut CF2Stage, bytes: usize) {
    // SAFETY: `shared_pool_used` (if non-null) points to a valid `pg_atomic_uint64`.
    unsafe {
        sift_r3_st_stats_add_pool(st, -(bytes as i64));
        st.pool_used = st.pool_used.saturating_sub(bytes);
        if !st.shared_pool_used.is_null() {
            AtomicU64::from_ptr(st.shared_pool_used).fetch_sub(bytes as u64, Ordering::SeqCst);
        }
    }
}

pub(crate) unsafe fn stage_free_slice_impl(
    st: &mut CF2Stage,
    slice: &CStageSlice,
) -> Result<(), SiftError> {
    // SAFETY: `slice` was allocated by `store_slice` in `st`.
    unsafe {
        let bytes = core::mem::size_of::<CStageNode>()
            + (slice.comp_len as usize)
            + (slice.key_comp_len as usize);
        if st.parallel {
            crate::guard::host_try(|eb| sift_r3_bs_dsa_free_try(st.dsa, slice.dp, eb))?;
        } else {
            scope_free(slice.local_ptr);
        }
        release_pool(st, bytes);
        Ok(())
    }
}

unsafe fn evict_largest_partition(st: &mut CF2Stage, need: usize) -> Result<bool, SiftError> {
    // SAFETY: `st.heads` has `st.nparts` entries.
    unsafe {
        let mut victim_idx: Option<usize> = None;
        let mut best_res = 0usize;
        for p in 0..st.nparts as usize {
            let res = (*st.heads.add(p)).resident;
            if res > 0 && res > best_res {
                best_res = res;
                victim_idx = Some(p);
            }
        }
        let Some(vp) = victim_idx else {
            return Ok(false);
        };
        sift_r3_st_stats_add(STAT_EVICTIONS, 1);
        let mut freed = 0usize;
        while (*st.heads.add(vp)).resident > 0 && freed < need {
            let ram = (*st.heads.add(vp)).ram;
            let node = ram_node(st, ram);
            let slice = (*node).slice;
            let next = (*node).next;
            let data = node.cast::<u8>().add(core::mem::size_of::<CStageNode>());
            let bytes = core::mem::size_of::<CStageNode>()
                + (slice.comp_len as usize)
                + (slice.key_comp_len as usize);
            write_to_spill(st, slice, data)?;
            let vhead = &mut *st.heads.add(vp);
            vhead.ram = next;
            vhead.resident -= bytes;
            freed += bytes;
            stage_free_slice_impl(st, &slice)?;
        }
        Ok(true)
    }
}

unsafe fn store_slice(st: &mut CF2Stage, mut s: CStageSlice) -> Result<(), SiftError> {
    // SAFETY: `st` is valid and `st.slice_buf` holds the encoded slice bytes.
    unsafe {
        sift_r3_st_phase_visit(4);
        let sb_len = st.slice_buf.len as usize;
        let bytes = core::mem::size_of::<CStageNode>() + sb_len;
        let p = s.part_idx as usize;
        (*st.heads.add(p)).weight += s.comp_len as u64;
        if bytes <= st.pool_cap {
            loop {
                if reserve_pool(st, bytes) {
                    let link: u64 = if st.parallel {
                        let mut dp = INVALID_DSA_POINTER;
                        crate::guard::host_try(|eb| {
                            sift_r3_st_dsa_alloc_no_oom_try(st.dsa, bytes, &mut dp, eb)
                        })?;
                        if dp == INVALID_DSA_POINTER {
                            release_pool(st, bytes);
                            if !evict_largest_partition(st, bytes)? {
                                break;
                            }
                            continue;
                        }
                        s.dp = dp;
                        dp
                    } else {
                        let ptr_out = crate::r3_f2_gp_ffi::mcxt_alloc(st.pool_cx, bytes, false)?;
                        s.local_ptr = ptr_out;
                        ptr_out as u64
                    };
                    let node = ram_node(st, link);
                    (*node).slice = s;
                    (*node).next = (*st.heads.add(p)).ram;
                    let dst = node.cast::<u8>().add(core::mem::size_of::<CStageNode>());
                    ptr::copy_nonoverlapping(st.slice_buf.data.cast::<u8>(), dst, sb_len);
                    (*st.heads.add(p)).ram = link;
                    (*st.heads.add(p)).resident += bytes;
                    return Ok(());
                }
                if !evict_largest_partition(st, bytes)? {
                    break;
                }
            }
        }
        write_to_spill(st, s, st.slice_buf.data.cast::<u8>())
    }
}

unsafe fn append_keys(
    st: &mut CF2Stage,
    rb: &CRowBuf,
    lo: c_int,
    hi: c_int,
    slice: &mut CStageSlice,
) -> Result<(), SiftError> {
    // SAFETY: `st.key_spec.ncols <= INDEX_MAX_KEYS` and `rb` has all columns.
    unsafe {
        let mut ints = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut strs = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut lens = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut nulls = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut tags = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut xpay = [ptr::null_mut(); INDEX_MAX_KEYS];
        let mut xplen = [ptr::null_mut(); INDEX_MAX_KEYS];

        let key_cols = st.f.cast::<u8>().add(32).cast::<u16>();
        let ncols = st.key_spec.ncols as usize;
        for k in 0..ncols {
            let c = *key_cols.add(k) as usize;
            ints[k] = *rb.i.add(c);
            strs[k] = *rb.s.add(c);
            lens[k] = *rb.slen.add(c);
            nulls[k] = *rb.isnull.add(c);
            tags[k] = *rb.tag.add(c);
            xpay[k] = *rb.xpay.add(c);
            xplen[k] = *rb.xplen.add(c);
        }
        let mut key: CRowBuf = core::mem::zeroed();
        key.ncols = st.key_spec.ncols;
        key.kinds = st.key_kinds.as_mut_ptr();
        key.tid = rb.tid;
        key.xmin = rb.xmin;
        key.cmin = rb.cmin;
        key.i = ints.as_mut_ptr();
        key.s = strs.as_mut_ptr();
        key.slen = lens.as_mut_ptr();
        key.isnull = nulls.as_mut_ptr();
        key.tag = tags.as_mut_ptr();
        key.xpay = xpay.as_mut_ptr();
        key.xplen = xplen.as_mut_ptr();

        let mut raw_len = 0usize;
        crate::guard::host_try(|eb| {
            sift_r3_stage_append_slice_perm(
                &key,
                st.perm,
                lo,
                hi,
                st.dels_tmp,
                slice.ndels as c_int,
                &mut st.slice_buf,
                &mut raw_len,
                eb,
            )
        })?;
        slice.key_raw_len = raw_len as u32;
        slice.key_comp_len = (st.slice_buf.len as u32) - slice.comp_len;
        Ok(())
    }
}

unsafe fn run_deletes(
    st: &mut CF2Stage,
    rb: &CRowBuf,
    dh: &CStageDelHash,
    perm: *const c_int,
    n: c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: `perm` has `n` valid row indices into `rb`.
    unsafe {
        let mut ndels: c_int = 0;
        if !dh.slots.is_null() {
            for k in 0..n as usize {
                let d = sift_stage_del_hash_find(dh, *rb.tid.add(*perm.add(k) as usize));
                if d.is_null() {
                    continue;
                }
                if ndels == st.dels_cap {
                    let cap = (st.dels_cap * 2).max(32).min(n);
                    let bytes = (cap as usize) * core::mem::size_of::<CStageDel>();
                    let p = if !st.dels_tmp.is_null() {
                        crate::r3_f2_gp_ffi::host_realloc(st.dels_tmp.cast(), bytes)?
                            .cast::<CStageDel>()
                    } else {
                        scope_alloc(bytes, false)?.cast::<CStageDel>()
                    };
                    st.dels_tmp = p;
                    st.dels_cap = cap;
                }
                *st.dels_tmp.add(ndels as usize) = CStageDel {
                    row_idx: k as u32,
                    xmax: (*d).xmax,
                    cmax: (*d).cmax,
                };
                ndels += 1;
            }
        }
        Ok(ndels)
    }
}

unsafe fn store_run(
    st: &mut CF2Stage,
    rb: &CRowBuf,
    dh: &CStageDelHash,
    part: c_int,
    lo: c_int,
    n: c_int,
    epochs: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: `st`, `rb`, `st.perm` are valid for `lo..lo+n`.
    unsafe {
        let keys = st.perm.add(lo as usize);
        let payload = if !epochs.is_null() {
            let spec = f2rel_spec(st.f);
            let mut pairs: Vec<(i64, c_int)> = Vec::with_capacity(n as usize);
            for i in 0..n {
                let ep = sift_r3_st_epoch_of_row(st.cut.as_ptr(), spec, rb, *keys.add(i as usize));
                pairs.push((ep, i));
            }
            pairs.sort_unstable_by_key(|&(ep, i)| (ep, i));
            for (dst, &(_, i)) in pairs.iter().enumerate() {
                *epochs.add(dst) = *keys.add(i as usize);
            }
            epochs as *const c_int
        } else {
            keys as *const c_int
        };

        let mut slice = CStageSlice {
            part_idx: part as u32,
            worker_id: st.worker_id as u32,
            nrows: n as u32,
            ..CStageSlice::default()
        };
        slice.ndels = run_deletes(st, rb, dh, payload, n)? as u32;
        sift_host_stringinfo_reset((&raw mut st.slice_buf).cast());
        let mut raw_len = 0usize;
        crate::guard::host_try(|eb| {
            sift_r3_stage_append_slice_perm(
                rb,
                payload,
                0,
                n,
                st.dels_tmp,
                slice.ndels as c_int,
                &mut st.slice_buf,
                &mut raw_len,
                eb,
            )
        })?;
        slice.raw_len = raw_len as u32;
        slice.comp_len = st.slice_buf.len as u32;
        if st.key_spec.ncols > 0 {
            if !epochs.is_null() && slice.ndels > 0 {
                let _ = run_deletes(st, rb, dh, keys, n)?;
            }
            append_keys(st, rb, lo, lo + n, &mut slice)?;
        }
        store_slice(st, slice)
    }
}

pub(crate) unsafe fn stage_next_impl(
    st: &CF2Stage,
    it: &mut CStageSliceIter,
) -> Result<*const CStageSlice, SiftError> {
    // SAFETY: `st` and `it` are valid.
    unsafe {
        sift_r3_st_phase_visit(6);
        let max_w = if st.parallel { st.nparticipants } else { 1 };
        while it.head.resident == 0 && it.head.spilled == 0 {
            if it.worker == max_w {
                return Ok(ptr::null());
            }
            let w = it.worker;
            it.worker += 1;
            let heads = worker_heads(st, w);
            if !heads.is_null() {
                it.head = *heads.add(it.part as usize);
            }
        }
        if it.head.resident > 0 {
            let node = ram_node(st, it.head.ram);
            it.head.ram = (*node).next;
            let bytes = core::mem::size_of::<CStageNode>()
                + ((*node).slice.comp_len as usize)
                + ((*node).slice.key_comp_len as usize);
            it.head.resident -= bytes;
            return Ok(&(*node).slice as *const CStageSlice);
        }
        if it.file.is_null() {
            let bucket = it.part % st.nbuckets;
            if st.parallel {
                let name = format_bucket_name(bucket, it.worker - 1);
                crate::guard::host_try(|eb| {
                    sift_r3_st_buffile_open_fileset_try(
                        st.fileset,
                        name.as_ptr().cast(),
                        &mut it.file,
                        eb,
                    )
                })?;
            } else {
                it.file = *st.spill_buckets.add(bucket as usize);
            }
        }
        crate::guard::host_try(|eb| {
            sift_host_buffile_seek(
                it.file.cast(),
                it.head.disk.fileno,
                it.head.disk.offset,
                0,
                eb,
            )
        })?;
        let mut next_disk = CStagePosition::default();
        crate::guard::host_try(|eb| {
            sift_host_buffile_read_exact(
                it.file.cast(),
                (&mut next_disk as *mut CStagePosition).cast(),
                core::mem::size_of::<CStagePosition>(),
                eb,
            )
        })?;
        it.head.disk = next_disk;
        crate::guard::host_try(|eb| {
            sift_host_buffile_read_exact(
                it.file.cast(),
                (&mut it.slice as *mut CStageSlice).cast(),
                core::mem::size_of::<CStageSlice>(),
                eb,
            )
        })?;
        it.head.spilled -= 1;
        if it.head.spilled == 0 && st.parallel {
            sift_r3_st_buffile_close_slot(&mut it.file, false);
        }
        Ok(&it.slice as *const CStageSlice)
    }
}

pub(crate) unsafe fn stage_spilled_impl(st: &CF2Stage, part: c_int) -> bool {
    // SAFETY: `st` is valid and `part < st.nparts`.
    unsafe {
        sift_r3_st_phase_visit(3);
        let max_w = if st.parallel { st.nparticipants } else { 1 };
        for w in 0..max_w {
            let heads = worker_heads(st, w);
            if !heads.is_null() && (*heads.add(part as usize)).spilled > 0 {
                return true;
            }
        }
        false
    }
}

pub(crate) unsafe fn stage_claim_order_impl(st: &CF2Stage, order: *mut u32, rem: *mut u32) {
    // SAFETY: `order` has `st.nparts` entries and `rem` has `SIFT_STAGE_DIRECT_BUCKETS`.
    unsafe {
        sift_r3_st_phase_visit(0);
        let nparts = st.nparts as usize;
        let nb = st.nbuckets as usize;
        let mut weight = vec![0u64; nparts];
        let max_w = if st.parallel { st.nparticipants } else { 1 };
        for w in 0..max_w {
            let heads = worker_heads(st, w);
            if !heads.is_null() {
                for (p, wp) in weight.iter_mut().enumerate().take(nparts) {
                    *wp += (*heads.add(p)).weight;
                }
            }
        }
        let mut bucket_weight = [0u64; SIFT_STAGE_DIRECT_BUCKETS];
        ptr::write_bytes(rem, 0, SIFT_STAGE_DIRECT_BUCKETS);
        for (p, &wp) in weight.iter().enumerate().take(nparts) {
            let b = p % nb;
            bucket_weight[b] += wp;
            *rem.add(b) += 1;
        }
        let mut claims: Vec<(u64, u32, u64, u32)> = (0..nparts)
            .map(|p| {
                let b = p % nb;
                (bucket_weight[b], b as u32, weight[p], p as u32)
            })
            .collect();
        claims.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        for (i, c) in claims.iter().enumerate() {
            *order.add(i) = c.3;
        }
    }
}

pub(crate) unsafe fn stage_drop_bucket_impl(
    st: &mut CF2Stage,
    bucket_id: c_int,
) -> Result<(), SiftError> {
    // SAFETY: `st` is valid and `bucket_id < st.nbuckets`.
    unsafe {
        if !st.parallel {
            sift_r3_st_buffile_close_slot(st.spill_buckets.add(bucket_id as usize), false);
            return Ok(());
        }
        for w in 0..st.nparticipants {
            if !(*st.slots.add(w as usize)).spilled {
                continue;
            }
            let name = format_bucket_name(bucket_id, w);
            crate::guard::host_try(|eb| {
                sift_r3_st_buffile_delete_fileset_try(st.fileset, name.as_ptr().cast(), eb)
            })?;
        }
        Ok(())
    }
}

pub(crate) unsafe fn stage_collect_slices_impl(
    st: &CF2Stage,
    part_idx: c_int,
    out: *mut *mut CStageSlice,
    total_rows_out: *mut u64,
    est_bytes_out: *mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: `st` and output pointers are valid.
    unsafe {
        let mut it = CStageSliceIter {
            part: part_idx,
            ..CStageSliceIter::default()
        };
        let mut n: c_int = 0;
        *total_rows_out = 0;
        *est_bytes_out = 0;
        loop {
            let s = stage_next_impl(st, &mut it)?;
            if s.is_null() {
                break;
            }
            *total_rows_out += (*s).nrows as u64;
            *est_bytes_out += (*s).comp_len as u64;
            n += 1;
        }
        let arr = scope_alloc((n as usize) * core::mem::size_of::<CStageSlice>(), false)?
            .cast::<CStageSlice>();
        *out = arr;
        let mut it2 = CStageSliceIter {
            part: part_idx,
            ..CStageSliceIter::default()
        };
        for i in 0..n as usize {
            let s = stage_next_impl(st, &mut it2)?;
            *arr.add(i) = *s;
        }
        Ok(n)
    }
}

#[path = "stage_exports.rs"]
pub mod stage_exports;
#[allow(unused_imports)]
pub use stage_exports::*;
