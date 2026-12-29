use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::leaf::{
    sift_r3_th_call_emit, sift_r3_th_restore_spilled_row, sift_r3_th_spill_drop,
    sift_r3_th_spill_get, sift_r3_th_spill_level_part, sift_r3_th_spill_put_raw,
    sift_r3_th_spill_rewind, sift_r3_th_store_min_tup,
};
use crate::two::hash::{
    CTwoHash, HashRow, TWO_HASH_MAX_LEVEL, build_buckets, sift_r3_mcxt_reset,
    sift_r3_th_spill_create, sift_r3_th_store_slot, sift_spill_free, sift_spill_nparts_of,
    sift_spill_part_bytes, sift_spill_part_records, two_hash_next, two_hash_probe,
    two_spill_nparts,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;

type TwoPairFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

unsafe fn load_spilled_chunk(
    h: &mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    part: u32,
    pending: &mut bool,
    pending_hash: &mut u64,
    pending_len: &mut u32,
) -> Result<bool, SiftError> {
    let mut cap = 64i64;
    unsafe {
        h.row = pg_alloc_bytes(h.rows_cx, (cap as usize) * size_of::<HashRow>(), 8, false)?.cast();
        h.nrows = 0;
        h.bytes = 0;
        h.bucket = ptr::null_mut();
        loop {
            let (hash, len) = if *pending {
                *pending = false;
                (*pending_hash, *pending_len)
            } else if let Some(v) = spill_next_rec(sp, part, &mut h.buf, &mut h.buf_cap)? {
                v
            } else {
                break;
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
                h.row =
                    pg_realloc_bytes(h.row.cast(), (cap as usize) * size_of::<HashRow>())?.cast();
            }
            let dst = h.row.add(h.nrows as usize);
            sift_r3_th_restore_spilled_row(h, hash, dst)?;
            h.nrows += 1;
            h.bytes += bytes;
        }
        if h.nrows > 0 {
            build_buckets(h)?;
        }
        Ok(h.nrows > 0)
    }
}

unsafe fn spill_next_rec(
    sp: *mut sift_abi::handles::SiftAggSpec,
    p: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
) -> Result<Option<(u64, u32)>, SiftError> {
    let (mut hash, mut len, mut got) = (0u64, 0u32, false);
    unsafe { sift_r3_th_spill_get(sp, p, &mut hash, buf, cap, &mut len, &mut got)? };
    Ok(got.then_some((hash, len)))
}

unsafe fn repartition_stream(
    src_sp: *mut c_void,
    dst_sp: *mut c_void,
    p: u32,
    level: u32,
    nsub: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
    filter_sp: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_th_spill_rewind(src_sp.cast(), p)?;
        while let Some((hash, len)) = spill_next_rec(src_sp.cast(), p, buf, cap)? {
            let q = sift_r3_th_spill_level_part(hash, level + 1, nsub);
            if filter_sp.is_null() || sift_spill_part_records(filter_sp.cast(), q) > 0 {
                sift_r3_th_spill_put_raw(dst_sp.cast(), q, hash, *buf, len)?;
            }
        }
        sift_r3_th_spill_drop(src_sp.cast(), p);
    }
    Ok(())
}

#[inline]
unsafe fn part_est_bytes(h: &CTwoHash, sp: *const sift_abi::handles::SiftAggSpec, p: u32) -> u64 {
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
    sp: *mut sift_abi::handles::SiftAggSpec,
    p: u32,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    if !h.left {
        return Ok(());
    }
    unsafe {
        sift_r3_th_spill_rewind(sp.cast(), p)?;
        while spill_next_rec(sp, p, &mut h.buf, &mut h.buf_cap)?.is_some() {
            sift_r3_th_store_min_tup(h.buf, h.slot.cast());
            sift_r3_th_call_emit(emit, arg.cast(), none_slot.cast(), h.slot.cast())?;
        }
    }
    Ok(())
}

unsafe fn join_spilled_part_chunks(
    h: &mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    p: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let (mut pending, mut pending_hash, mut pending_len) = (false, 0u64, 0u32);
    unsafe {
        sift_r3_th_spill_rewind(sp.cast(), p)?;
        while load_spilled_chunk(h, sp, p, &mut pending, &mut pending_hash, &mut pending_len)? {
            sift_r3_th_spill_rewind(cell_sp.cast(), p)?;
            while spill_next_rec(cell_sp.cast(), p, &mut h.cell_buf, &mut h.cell_cap)?.is_some() {
                check_interrupts()?;
                sift_r3_th_store_min_tup(h.cell_buf, cell_slot.cast());
                two_hash_probe(h, cell_slot.cast())?;
                loop {
                    let sr = two_hash_next(h)?;
                    if sr.is_null() {
                        break;
                    }
                    sift_r3_th_call_emit(emit, arg.cast(), cell_slot.cast(), sr.cast())?;
                }
            }
            if h.left {
                for i in 0..h.nrows {
                    let r = &*h.row.add(i as usize);
                    if !r.matched {
                        let s = sift_r3_th_store_slot(h, r.tuple.cast());
                        sift_r3_th_call_emit(emit, arg.cast(), none_slot.cast(), s)?;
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
        sift_r3_th_spill_drop(cell_sp.cast(), p);
    }
    Ok(())
}

unsafe fn repartition_spilled_part(
    h: &mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    p: u32,
    level: u32,
    est: u64,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let nsub = two_spill_nparts(est, h.budget);
    let (mut sp_sub, mut cell_sub) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        sift_r3_th_spill_create(h.cx, nsub, &mut sp_sub)?;
        if let Err(e) = sift_r3_th_spill_create(h.cx, nsub, &mut cell_sub) {
            sift_spill_free(sp_sub.cast());
            return Err(e);
        }
        let res = (|| -> Result<(), SiftError> {
            repartition_stream(
                sp.cast(),
                sp_sub.cast(),
                p,
                level,
                nsub,
                &mut h.buf,
                &mut h.buf_cap,
                ptr::null(),
            )?;
            let (mut nonempty, mut only_q) = (0u32, 0u32);
            for q in 0..nsub {
                if sift_spill_part_records(sp_sub.cast(), q) > 0 {
                    nonempty += 1;
                    only_q = q;
                }
            }
            repartition_stream(
                cell_sp,
                cell_sub.cast(),
                p,
                level,
                nsub,
                &mut h.cell_buf,
                &mut h.cell_cap,
                sp_sub.cast_const().cast(),
            )?;
            if nonempty <= 1 {
                if nonempty == 1 {
                    if sift_spill_part_records(cell_sub.cast(), only_q) == 0 {
                        emit_unmatched_spilled(h, sp_sub.cast(), only_q, none_slot, emit, arg)?;
                        sift_r3_th_spill_drop(sp_sub.cast(), only_q);
                    } else {
                        join_spilled_part_chunks(
                            h,
                            sp_sub.cast(),
                            cell_sub.cast(),
                            only_q,
                            cell_slot,
                            none_slot,
                            emit,
                            arg,
                        )?;
                    }
                }
            } else {
                join_spilled_set(
                    h,
                    sp_sub.cast(),
                    cell_sub.cast(),
                    level + 1,
                    cell_slot,
                    none_slot,
                    emit,
                    arg,
                )?;
            }
            Ok(())
        })();
        sift_spill_free(sp_sub.cast());
        sift_spill_free(cell_sub.cast());
        res
    }
}

unsafe fn join_spilled_set(
    h: &mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    level: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let nparts = sift_spill_nparts_of(sp);
        for p in 0..nparts {
            check_interrupts()?;
            let nsp = sift_spill_part_records(sp, p);
            let ncell = if !cell_sp.is_null() {
                sift_spill_part_records(cell_sp.cast(), p)
            } else {
                0
            };
            if nsp == 0 {
                sift_r3_th_spill_drop(sp, p);
                if !cell_sp.is_null() {
                    sift_r3_th_spill_drop(cell_sp.cast(), p);
                }
                continue;
            }
            if ncell == 0 {
                emit_unmatched_spilled(h, sp, p, none_slot, emit, arg)?;
                sift_r3_th_spill_drop(sp, p);
                if !cell_sp.is_null() {
                    sift_r3_th_spill_drop(cell_sp.cast(), p);
                }
                continue;
            }
            if level < TWO_HASH_MAX_LEVEL && nsp > 1 {
                let est = part_est_bytes(h, sp, p);
                if est > h.budget {
                    repartition_spilled_part(
                        h, sp, cell_sp, p, level, est, cell_slot, none_slot, emit, arg,
                    )?;
                    continue;
                }
            }
            join_spilled_part_chunks(h, sp, cell_sp, p, cell_slot, none_slot, emit, arg)?;
        }
    }
    Ok(())
}

pub unsafe extern "C" fn sift_rs_two_hash_join_spilled(
    h_ptr: *mut CTwoHash,
    cell_slot: *mut sift_abi::HostSlot,
    none_slot: *mut sift_abi::HostSlot,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &mut *h_ptr;
        let (sp, csp) = (h.spill, h.cell_spill);
        crate::common::status(
            join_spilled_set(
                h,
                sp.cast(),
                csp.cast(),
                0,
                cell_slot.cast(),
                none_slot.cast(),
                emit,
                arg,
            ),
            &mut *err,
        )
    }
}
