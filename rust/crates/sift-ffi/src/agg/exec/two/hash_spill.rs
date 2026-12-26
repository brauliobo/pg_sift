//! Live C-ABI replacement for `src/agg/two/hash.c` — recursive partitioned spill join.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::common::{alloc_pg_bytes, realloc_pg_bytes};
use crate::c_host::sift_host_check_interrupts;

use crate::agg::exec::two::hash::{
    CTwoHash, HashRow, TWO_HASH_MAX_LEVEL, build_buckets, sift_r3_mcxt_reset,
    sift_r3_th_put_cell_pg, sift_r3_th_spill_create, sift_r3_th_store_slot, sift_rs_two_hash_next,
    sift_rs_two_hash_probe, sift_spill_free, sift_spill_nparts_of, sift_spill_part_bytes,
    sift_spill_part_records, two_spill_nparts,
};

type TwoPairFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

use crate::agg::exec::leaf::{
    sift_r3_th_call_emit, sift_r3_th_restore_spilled_row, sift_r3_th_spill_drop,
    sift_r3_th_spill_get, sift_r3_th_spill_level_part, sift_r3_th_spill_put_raw,
    sift_r3_th_spill_rewind, sift_r3_th_store_min_tup,
};

/// Rust entrypoint for `sift_two_hash_put_cell`.
///
/// # Safety
/// `h`, `cell`, `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_two_hash_put_cell(
    h: *mut CTwoHash,
    cell: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: evaluates cell keys and writes cell tuple into `cell_spill`.
    unsafe { sift_r3_th_put_cell_pg(h, cell, err) }
}

unsafe fn load_spilled_chunk(
    h: &mut CTwoHash,
    sp: *mut c_void,
    part: u32,
    pending: &mut bool,
    pending_hash: &mut u64,
    pending_len: &mut u32,
    loaded_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cap = 64i64;
    // SAFETY: loads up to `h.budget` bytes of spine rows from `sp[part]` and builds buckets.
    unsafe {
        let rows = alloc_pg_bytes(
            h.rows_cx,
            (cap as usize) * size_of::<HashRow>(),
            8,
            false,
            err,
        );
        if rows.is_null() {
            return SiftStatus::ErrOom;
        }
        h.row = rows.cast();
        h.nrows = 0;
        h.bytes = 0;
        h.bucket = ptr::null_mut();

        loop {
            let (hash, len) = if *pending {
                *pending = false;
                (*pending_hash, *pending_len)
            } else {
                match spill_next_rec(sp, part, &mut h.buf, &mut h.buf_cap, err) {
                    Ok(Some(v)) => v,
                    Ok(None) => break,
                    Err(st) => return st,
                }
            };
            let bytes = size_of::<HashRow>()
                + (len as usize)
                + (h.nkeys as usize) * (size_of::<u64>() + size_of::<bool>())
                + 4 * size_of::<i64>();
            let grow = if h.nrows == cap {
                (cap as usize) * size_of::<HashRow>()
            } else {
                0
            };
            if h.nrows > 0 && (h.bytes + bytes + grow) as u64 > h.budget {
                *pending = true;
                *pending_hash = hash;
                *pending_len = len;
                break;
            }
            if h.nrows == cap {
                cap *= 2;
                let nr = realloc_pg_bytes(h.row.cast(), (cap as usize) * size_of::<HashRow>(), err);
                if nr.is_null() {
                    return SiftStatus::ErrOom;
                }
                h.row = nr.cast();
            }
            let dst = h.row.add(h.nrows as usize);
            let st = sift_r3_th_restore_spilled_row(h, hash, dst, err);
            if !st.is_ok() {
                return st;
            }
            h.nrows += 1;
            h.bytes += bytes;
        }
        if h.nrows > 0 {
            let st = build_buckets(h, err);
            if !st.is_ok() {
                return st;
            }
        }
        *loaded_out = h.nrows > 0;
    }
    SiftStatus::Ok
}

unsafe fn spill_next_rec(
    sp: *mut c_void,
    p: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<Option<(u64, u32)>, SiftStatus> {
    let (mut hash, mut len, mut got) = (0u64, 0u32, false);
    // SAFETY: caller guarantees `sp`, `buf`, `cap`, `err` are valid.
    let st = unsafe { sift_r3_th_spill_get(sp, p, &mut hash, buf, cap, &mut len, &mut got, err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(got.then_some((hash, len)))
}

#[allow(clippy::too_many_arguments)]
unsafe fn repartition_stream(
    src_sp: *mut c_void,
    dst_sp: *mut c_void,
    p: u32,
    level: u32,
    nsub: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
    filter_sp: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: rewinds `src_sp[p]` and distributes records into `dst_sp`.
    unsafe {
        let st = sift_r3_th_spill_rewind(src_sp, p, err);
        if !st.is_ok() {
            return st;
        }
        loop {
            let (hash, len) = match spill_next_rec(src_sp, p, buf, cap, err) {
                Ok(Some(v)) => v,
                Ok(None) => break,
                Err(st) => return st,
            };
            let q = sift_r3_th_spill_level_part(hash, level + 1, nsub);
            if filter_sp.is_null() || sift_spill_part_records(filter_sp, q) > 0 {
                let st = sift_r3_th_spill_put_raw(dst_sp, q, hash, *buf, len, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        sift_r3_th_spill_drop(src_sp, p);
    }
    SiftStatus::Ok
}

#[inline]
unsafe fn part_est_bytes(h: &CTwoHash, sp: *const c_void, p: u32) -> u64 {
    // SAFETY: reads spill partition record and byte counts.
    unsafe {
        let n = sift_spill_part_records(sp, p);
        let per = (size_of::<HashRow>()
            + (h.nkeys as usize) * (size_of::<u64>() + size_of::<bool>())
            + 4 * size_of::<i64>()) as u64;
        sift_spill_part_bytes(sp, p) + n * per
    }
}

unsafe fn emit_unmatched_spilled(
    h: &mut CTwoHash,
    sp: *mut c_void,
    p: u32,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !h.left {
        return SiftStatus::Ok;
    }
    // SAFETY: rewinds and streams unmatched spine rows through `emit`.
    unsafe {
        let st = sift_r3_th_spill_rewind(sp, p, err);
        if !st.is_ok() {
            return st;
        }
        loop {
            match spill_next_rec(sp, p, &mut h.buf, &mut h.buf_cap, err) {
                Ok(Some(_)) => {}
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            }
            sift_r3_th_store_min_tup(h.buf, h.slot);
            let st = sift_r3_th_call_emit(emit, arg, none_slot, h.slot, err);
            if !st.is_ok() {
                return st;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn join_spilled_part_chunks(
    h: &mut CTwoHash,
    sp: *mut c_void,
    cell_sp: *mut c_void,
    p: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pending = false;
    let mut pending_hash = 0u64;
    let mut pending_len = 0u32;
    // SAFETY: joins `sp[p]` with `cell_sp[p]` in budget-sized chunks.
    unsafe {
        let st = sift_r3_th_spill_rewind(sp, p, err);
        if !st.is_ok() {
            return st;
        }
        loop {
            let mut loaded = false;
            let st = load_spilled_chunk(
                h,
                sp,
                p,
                &mut pending,
                &mut pending_hash,
                &mut pending_len,
                &mut loaded,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            if !loaded {
                break;
            }
            let st = sift_r3_th_spill_rewind(cell_sp, p, err);
            if !st.is_ok() {
                return st;
            }
            loop {
                match spill_next_rec(cell_sp, p, &mut h.cell_buf, &mut h.cell_cap, err) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(st) => return st,
                }
                let st = sift_host_check_interrupts(err);
                if !st.is_ok() {
                    return st;
                }
                sift_r3_th_store_min_tup(h.cell_buf, cell_slot);
                let st = sift_rs_two_hash_probe(h, cell_slot, err);
                if !st.is_ok() {
                    return st;
                }
                loop {
                    let mut sr = ptr::null_mut();
                    let st = sift_rs_two_hash_next(h, &mut sr, err);
                    if !st.is_ok() {
                        return st;
                    }
                    if sr.is_null() {
                        break;
                    }
                    let st = sift_r3_th_call_emit(emit, arg, cell_slot, sr, err);
                    if !st.is_ok() {
                        return st;
                    }
                }
            }
            if h.left {
                for i in 0..h.nrows {
                    let r = &*h.row.add(i as usize);
                    if !r.matched {
                        let s = sift_r3_th_store_slot(h, r.tuple);
                        let st = sift_r3_th_call_emit(emit, arg, none_slot, s, err);
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
            }
            sift_r3_mcxt_reset(h.rows_cx);
            h.row = ptr::null_mut();
            h.nrows = 0;
            h.bucket = ptr::null_mut();
            h.bytes = 0;
        }
        sift_r3_th_spill_drop(sp, p);
        sift_r3_th_spill_drop(cell_sp, p);
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn repartition_spilled_part(
    h: &mut CTwoHash,
    sp: *mut c_void,
    cell_sp: *mut c_void,
    p: u32,
    level: u32,
    est: u64,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let nsub = two_spill_nparts(est, h.budget);
    let mut sp_sub = ptr::null_mut();
    let mut cell_sub = ptr::null_mut();
    // SAFETY: splits oversized partition `p` across `nsub` child partitions.
    unsafe {
        let st = sift_r3_th_spill_create(h.cx, nsub, &mut sp_sub, err);
        if !st.is_ok() {
            return st;
        }
        let st = sift_r3_th_spill_create(h.cx, nsub, &mut cell_sub, err);
        if !st.is_ok() {
            sift_spill_free(sp_sub);
            return st;
        }
        let mut fail = SiftStatus::Ok;
        'work: {
            let st = repartition_stream(
                sp,
                sp_sub,
                p,
                level,
                nsub,
                &mut h.buf,
                &mut h.buf_cap,
                ptr::null(),
                err,
            );
            if !st.is_ok() {
                fail = st;
                break 'work;
            }

            let mut nonempty = 0u32;
            let mut only_q = 0u32;
            for q in 0..nsub {
                if sift_spill_part_records(sp_sub, q) > 0 {
                    nonempty += 1;
                    only_q = q;
                }
            }
            let st = repartition_stream(
                cell_sp,
                cell_sub,
                p,
                level,
                nsub,
                &mut h.cell_buf,
                &mut h.cell_cap,
                sp_sub,
                err,
            );
            if !st.is_ok() {
                fail = st;
                break 'work;
            }

            if nonempty <= 1 {
                if nonempty == 1 {
                    if sift_spill_part_records(cell_sub, only_q) == 0 {
                        let st =
                            emit_unmatched_spilled(h, sp_sub, only_q, none_slot, emit, arg, err);
                        if !st.is_ok() {
                            fail = st;
                            break 'work;
                        }
                        sift_r3_th_spill_drop(sp_sub, only_q);
                    } else {
                        let st = join_spilled_part_chunks(
                            h, sp_sub, cell_sub, only_q, cell_slot, none_slot, emit, arg, err,
                        );
                        if !st.is_ok() {
                            fail = st;
                            break 'work;
                        }
                    }
                }
            } else {
                fail = join_spilled_set(
                    h,
                    sp_sub,
                    cell_sub,
                    level + 1,
                    cell_slot,
                    none_slot,
                    emit,
                    arg,
                    err,
                );
            }
        }
        sift_spill_free(sp_sub);
        sift_spill_free(cell_sub);
        fail
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn join_spilled_set(
    h: &mut CTwoHash,
    sp: *mut c_void,
    cell_sp: *mut c_void,
    level: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: iterates partitions of `sp`/`cell_sp`, repartitioning or chunk-joining.
    unsafe {
        let nparts = sift_spill_nparts_of(sp);
        for p in 0..nparts {
            let st = sift_host_check_interrupts(err);
            if !st.is_ok() {
                return st;
            }
            let nsp = sift_spill_part_records(sp, p);
            let ncell = if !cell_sp.is_null() {
                sift_spill_part_records(cell_sp, p)
            } else {
                0
            };
            if nsp == 0 {
                sift_r3_th_spill_drop(sp, p);
                if !cell_sp.is_null() {
                    sift_r3_th_spill_drop(cell_sp, p);
                }
                continue;
            }
            if ncell == 0 {
                let st = emit_unmatched_spilled(h, sp, p, none_slot, emit, arg, err);
                if !st.is_ok() {
                    return st;
                }
                sift_r3_th_spill_drop(sp, p);
                if !cell_sp.is_null() {
                    sift_r3_th_spill_drop(cell_sp, p);
                }
                continue;
            }
            if level < TWO_HASH_MAX_LEVEL && nsp > 1 {
                let est = part_est_bytes(h, sp, p);
                if est > h.budget {
                    let st = repartition_spilled_part(
                        h, sp, cell_sp, p, level, est, cell_slot, none_slot, emit, arg, err,
                    );
                    if !st.is_ok() {
                        return st;
                    }
                    continue;
                }
            }
            let st =
                join_spilled_part_chunks(h, sp, cell_sp, p, cell_slot, none_slot, emit, arg, err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_two_hash_join_spilled`.
///
/// # Safety
/// `h_ptr`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_hash_join_spilled(
    h_ptr: *mut CTwoHash,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: joins top-level spill sets `h.spill` and `h.cell_spill`.
    unsafe {
        let h = &mut *h_ptr;
        let sp = h.spill;
        let csp = h.cell_spill;
        join_spilled_set(h, sp, csp, 0, cell_slot, none_slot, emit, arg, err)
    }
}
