use crate::c::sift_host_check_interrupts;
use crate::common::{alloc_pg_bytes, realloc_pg_bytes};
use crate::two::hash::{
    CTwoHash, HashRow, TWO_HASH_MAX_LEVEL, build_buckets, sift_r3_mcxt_reset,
    sift_r3_th_spill_create, sift_r3_th_store_slot, sift_rs_two_hash_next, sift_rs_two_hash_probe,
    sift_spill_free, sift_spill_nparts_of, sift_spill_part_bytes, sift_spill_part_records,
    two_spill_nparts,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
type TwoPairFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);
use crate::leaf::{
    SiftR3ThSpillGetArgs, sift_r3_th_call_emit, sift_r3_th_restore_spilled_row,
    sift_r3_th_spill_drop, sift_r3_th_spill_get, sift_r3_th_spill_level_part,
    sift_r3_th_spill_put_raw, sift_r3_th_spill_rewind, sift_r3_th_store_min_tup,
};
struct LoadSpilledChunkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    h: &'a0 mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    part: u32,
    pending: &'a1 mut bool,
    pending_hash: &'a2 mut u64,
    pending_len: &'a3 mut u32,
    loaded_out: &'a4 mut bool,
    err: &'a5 mut SiftErrBuf,
}
unsafe fn load_spilled_chunk(
    LoadSpilledChunkArgs {
        h,
        sp,
        part,
        pending,
        pending_hash,
        pending_len,
        loaded_out,
        err,
    }: LoadSpilledChunkArgs<'_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let mut cap = 64i64;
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
            crate::try_status!(sift_r3_th_restore_spilled_row(h, hash, dst, err));
            h.nrows += 1;
            h.bytes += bytes;
        }
        if h.nrows > 0 {
            crate::try_status!(build_buckets(h, err));
        }
        *loaded_out = h.nrows > 0;
    }
    SiftStatus::Ok
}
unsafe fn spill_next_rec(
    sp: *mut sift_abi::handles::SiftAggSpec,
    p: u32,
    buf: &mut *mut u8,
    cap: &mut u32,
    err: &mut SiftErrBuf,
) -> Result<Option<(u64, u32)>, SiftStatus> {
    let (mut hash, mut len, mut got) = (0u64, 0u32, false);
    let st = unsafe {
        sift_r3_th_spill_get(SiftR3ThSpillGetArgs {
            sp,
            p,
            hash_out: &mut hash,
            buf_io: buf,
            cap_io: cap,
            len_out: &mut len,
            got_out: &mut got,
            err,
        })
    };
    st.into_result()?;
    Ok(got.then_some((hash, len)))
}
struct RepartitionStreamArgs<'a0, 'a1, 'a2> {
    src_sp: *mut c_void,
    dst_sp: *mut c_void,
    p: u32,
    level: u32,
    nsub: u32,
    buf: &'a0 mut *mut u8,
    cap: &'a1 mut u32,
    filter_sp: *const c_void,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn repartition_stream(
    RepartitionStreamArgs {
        src_sp,
        dst_sp,
        p,
        level,
        nsub,
        buf,
        cap,
        filter_sp,
        err,
    }: RepartitionStreamArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let st = sift_r3_th_spill_rewind(src_sp.cast(), p, err);
        sift_pg_base::try_status!(st);
        loop {
            let (hash, len) = match spill_next_rec(src_sp.cast(), p, buf, cap, err) {
                Ok(Some(v)) => v,
                Ok(None) => break,
                Err(st) => return st,
            };
            let q = sift_r3_th_spill_level_part(hash, level + 1, nsub);
            if filter_sp.is_null() || sift_spill_part_records(filter_sp.cast(), q) > 0 {
                crate::try_status!(sift_r3_th_spill_put_raw(
                    dst_sp.cast(),
                    q,
                    hash,
                    *buf,
                    len,
                    err
                ));
            }
        }
        sift_r3_th_spill_drop(src_sp.cast(), p);
    }
    SiftStatus::Ok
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if !h.left {
        return SiftStatus::Ok;
    }
    unsafe {
        let st = sift_r3_th_spill_rewind(sp.cast(), p, err);
        sift_pg_base::try_status!(st);
        loop {
            match spill_next_rec(sp, p, &mut h.buf, &mut h.buf_cap, err) {
                Ok(Some(_)) => {}
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            }
            sift_r3_th_store_min_tup(h.buf, h.slot.cast());
            crate::try_status!(sift_r3_th_call_emit(
                emit,
                arg.cast(),
                none_slot.cast(),
                h.slot.cast(),
                err
            ));
        }
    }
}
struct JoinSpilledPartChunksArgs<'a0, 'a1> {
    h: &'a0 mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    p: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn join_spilled_part_chunks(
    JoinSpilledPartChunksArgs {
        h,
        sp,
        cell_sp,
        p,
        cell_slot,
        none_slot,
        emit,
        arg,
        err,
    }: JoinSpilledPartChunksArgs<'_, '_>,
) -> SiftStatus {
    let mut pending = false;
    let mut pending_hash = 0u64;
    let mut pending_len = 0u32;
    unsafe {
        crate::try_status!(sift_r3_th_spill_rewind(sp.cast(), p, err));
        loop {
            let mut loaded = false;
            crate::try_status!(load_spilled_chunk(LoadSpilledChunkArgs {
                h,
                sp,
                part: p,
                pending: &mut pending,
                pending_hash: &mut pending_hash,
                pending_len: &mut pending_len,
                loaded_out: &mut loaded,
                err
            }));
            if !loaded {
                break;
            }
            let st = sift_r3_th_spill_rewind(cell_sp.cast(), p, err);
            sift_pg_base::try_status!(st);
            loop {
                match spill_next_rec(cell_sp.cast(), p, &mut h.cell_buf, &mut h.cell_cap, err) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(st) => return st,
                }
                crate::try_status!(sift_host_check_interrupts(err));
                sift_r3_th_store_min_tup(h.cell_buf, cell_slot.cast());
                crate::try_status!(sift_rs_two_hash_probe(h, cell_slot.cast(), err));
                loop {
                    let mut sr = ptr::null_mut();
                    crate::try_status!(sift_rs_two_hash_next(h, &mut sr, err));
                    if sr.is_null() {
                        break;
                    }
                    crate::try_status!(sift_r3_th_call_emit(
                        emit,
                        arg.cast(),
                        cell_slot.cast(),
                        sr.cast(),
                        err
                    ));
                }
            }
            if h.left {
                for i in 0..h.nrows {
                    let r = &*h.row.add(i as usize);
                    if !r.matched {
                        let s = sift_r3_th_store_slot(h, r.tuple.cast());
                        crate::try_status!(sift_r3_th_call_emit(
                            emit,
                            arg.cast(),
                            none_slot.cast(),
                            s,
                            err
                        ));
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
    SiftStatus::Ok
}
struct RepartitionSpilledPartArgs<'a0, 'a1> {
    h: &'a0 mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    p: u32,
    level: u32,
    est: u64,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn repartition_spilled_part(
    RepartitionSpilledPartArgs {
        h,
        sp,
        cell_sp,
        p,
        level,
        est,
        cell_slot,
        none_slot,
        emit,
        arg,
        err,
    }: RepartitionSpilledPartArgs<'_, '_>,
) -> SiftStatus {
    let nsub = two_spill_nparts(est, h.budget);
    let mut sp_sub = ptr::null_mut();
    let mut cell_sub = ptr::null_mut();
    unsafe {
        crate::try_status!(sift_r3_th_spill_create(h.cx, nsub, &mut sp_sub, err));
        let st = sift_r3_th_spill_create(h.cx, nsub, &mut cell_sub, err);
        if !st.is_ok() {
            sift_spill_free(sp_sub.cast());
            return st;
        }
        let mut fail = SiftStatus::Ok;
        'work: {
            let st = repartition_stream(RepartitionStreamArgs {
                src_sp: sp.cast(),
                dst_sp: sp_sub.cast(),
                p,
                level,
                nsub,
                buf: &mut h.buf,
                cap: &mut h.buf_cap,
                filter_sp: ptr::null(),
                err,
            });
            if !st.is_ok() {
                fail = st;
                break 'work;
            }
            let mut nonempty = 0u32;
            let mut only_q = 0u32;
            for q in 0..nsub {
                if sift_spill_part_records(sp_sub.cast(), q) > 0 {
                    nonempty += 1;
                    only_q = q;
                }
            }
            let st = repartition_stream(RepartitionStreamArgs {
                src_sp: cell_sp,
                dst_sp: cell_sub.cast(),
                p,
                level,
                nsub,
                buf: &mut h.cell_buf,
                cap: &mut h.cell_cap,
                filter_sp: sp_sub.cast_const().cast(),
                err,
            });
            if !st.is_ok() {
                fail = st;
                break 'work;
            }
            if nonempty <= 1 {
                if nonempty == 1 {
                    if sift_spill_part_records(cell_sub.cast(), only_q) == 0 {
                        let st = emit_unmatched_spilled(
                            h,
                            sp_sub.cast(),
                            only_q,
                            none_slot,
                            emit,
                            arg,
                            err,
                        );
                        if !st.is_ok() {
                            fail = st;
                            break 'work;
                        }
                        sift_r3_th_spill_drop(sp_sub.cast(), only_q);
                    } else {
                        let st = join_spilled_part_chunks(JoinSpilledPartChunksArgs {
                            h,
                            sp: sp_sub.cast(),
                            cell_sp: cell_sub.cast(),
                            p: only_q,
                            cell_slot,
                            none_slot,
                            emit,
                            arg,
                            err,
                        });
                        if !st.is_ok() {
                            fail = st;
                            break 'work;
                        }
                    }
                }
            } else {
                fail = join_spilled_set(JoinSpilledSetArgs {
                    h,
                    sp: sp_sub.cast(),
                    cell_sp: cell_sub.cast(),
                    level: level + 1,
                    cell_slot,
                    none_slot,
                    emit,
                    arg,
                    err,
                });
            }
        }
        sift_spill_free(sp_sub.cast());
        sift_spill_free(cell_sub.cast());
        fail
    }
}
struct JoinSpilledSetArgs<'a0, 'a1> {
    h: &'a0 mut CTwoHash,
    sp: *mut sift_abi::handles::SiftAggSpec,
    cell_sp: *mut c_void,
    level: u32,
    cell_slot: *mut c_void,
    none_slot: *mut c_void,
    emit: TwoPairFn,
    arg: *mut c_void,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn join_spilled_set(
    JoinSpilledSetArgs {
        h,
        sp,
        cell_sp,
        level,
        cell_slot,
        none_slot,
        emit,
        arg,
        err,
    }: JoinSpilledSetArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let nparts = sift_spill_nparts_of(sp);
        for p in 0..nparts {
            crate::try_status!(sift_host_check_interrupts(err));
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
                crate::try_status!(emit_unmatched_spilled(h, sp, p, none_slot, emit, arg, err));
                sift_r3_th_spill_drop(sp, p);
                if !cell_sp.is_null() {
                    sift_r3_th_spill_drop(cell_sp.cast(), p);
                }
                continue;
            }
            if level < TWO_HASH_MAX_LEVEL && nsp > 1 {
                let est = part_est_bytes(h, sp, p);
                if est > h.budget {
                    crate::try_status!(repartition_spilled_part(RepartitionSpilledPartArgs {
                        h,
                        sp,
                        cell_sp,
                        p,
                        level,
                        est,
                        cell_slot,
                        none_slot,
                        emit,
                        arg,
                        err
                    }));
                    continue;
                }
            }
            crate::try_status!(join_spilled_part_chunks(JoinSpilledPartChunksArgs {
                h,
                sp,
                cell_sp,
                p,
                cell_slot,
                none_slot,
                emit,
                arg,
                err
            }));
        }
    }
    SiftStatus::Ok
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
        join_spilled_set(JoinSpilledSetArgs {
            h,
            sp: sp.cast(),
            cell_sp: csp.cast(),
            level: 0,
            cell_slot: cell_slot.cast(),
            none_slot: none_slot.cast(),
            emit,
            arg,
            err: &mut *err,
        })
    }
}
