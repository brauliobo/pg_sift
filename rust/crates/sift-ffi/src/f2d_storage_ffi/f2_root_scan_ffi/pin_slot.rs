//! Thread-safe slot filter/decode and drain/replay for `PinWin`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
};
use crate::guard::run_ffi;
use crate::r3_f2_gp_ffi::granule_filter_ffi::sift_granule_filter_compressed_live_a;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

use super::pin_win::*;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_tid(w: *mut c_void, jobno: u32, row: u32) -> u64 {
    let wr = unsafe { &mut *w.cast::<PinWin>() };
    if wr.tid_job != jobno {
        unsafe {
            pg_rs_call(wr.rel, |eb| {
                run_ffi(eb, || {
                    if wr.tids.len() < SIFT_GRANULE_ROWS {
                        wr.tids.resize(SIFT_GRANULE_ROWS, 0);
                    }
                    let job = &wr.jobs[jobno as usize];
                    let pt = &wr.parts[job.part as usize];
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2s3_pin_win_read_tids_try(
                        wr.rel,
                        pt.c_part,
                        job.granule,
                        wr.tids.as_mut_ptr(),
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    wr.tid_job = jobno;
                    Ok(())
                })
            });
        }
    }
    wr.tids[row as usize]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_replay(w: *mut PinWin, jobno: u32) {
    let wr = unsafe { &*w };
    let job = &wr.jobs[jobno as usize];
    let pt = &wr.parts[job.part as usize];
    unsafe {
        pg_rs_call(wr.rel, |eb| {
            sift_f2s3_pin_win_replay_try(
                wr.rel,
                wr.snap,
                wr.scan,
                wr.replay,
                wr.replay_arg,
                pt.c_part,
                job.granule,
                ptr::null(),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_json(
    rel: *mut c_void,
    snap: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    defs: *const c_void,
    part_ok: *const c_void,
    part_arg: *mut c_void,
) -> *mut PinWin {
    if unsafe { sift_f2s3_pin_win_json_has_kinds(defs, leaves, nleaves) } {
        return unsafe { sift_pin_win_new(rel, snap, leaves, nleaves, 1, part_ok, part_arg) };
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_drain(
    w: *mut PinWin,
    granules: *mut u64,
    parts: *mut u64,
    batches: *mut u64,
) {
    let wr = unsafe { &mut *w };
    let njobs = wr.jobs.len() as u64;
    let nparts = wr.parts.len() as u64;
    let cx = wr.cx;
    unsafe {
        pg_rs_call(wr.rel, |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::zeroed();
                let old_top = sift_f2s3_chk_mcxt_switch(cx);
                let mut bcx = ptr::null_mut();
                let st = sift_f2s3_chk_mcxt_create_try(
                    c"sift pin window batch".as_ptr(),
                    &mut bcx,
                    &mut ceb,
                );
                sift_f2s3_chk_mcxt_switch(old_top);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let old = sift_f2s3_chk_mcxt_switch(bcx);
                let prev_caller = if !wr.scan.is_null() {
                    sift_f2s3_pin_win_scan_cx_swap(wr.scan, old)
                } else {
                    ptr::null_mut()
                };
                let dres = (|| -> Result<(), sift_host::SiftError> {
                    let mut i = 0usize;
                    while i < wr.jobs.len() {
                        let part_id = wr.jobs[i].part;
                        let pt = &wr.parts[part_id as usize];
                        let mut gids = [0u32; SIFT_GRANULE_READ_BATCH];
                        let mut decs = [ptr::null::<bool>(); SIFT_GRANULE_READ_BATCH];
                        let mut bytes = 0usize;
                        let mut n = 0usize;
                        while i + n < wr.jobs.len()
                            && n < SIFT_GRANULE_READ_BATCH
                            && wr.jobs[i + n].part == part_id
                        {
                            let g = wr.jobs[i + n].granule;
                            let gl = sift_f2s3_pin_win_gran_len(pt.pin, g);
                            bytes += (gl + 7) & !7;
                            if n > 0 && bytes > SIFT_PIN_RECORD_MAX {
                                break;
                            }
                            gids[n] = g;
                            decs[n] = if wr.jobs[i + n].decided.is_empty() {
                                ptr::null()
                            } else {
                                wr.jobs[i + n].decided.as_ptr()
                            };
                            n += 1;
                        }
                        if n > 1 {
                            *batches += 1;
                        }
                        let st = sift_f2s3_pin_win_drain_batch_try(
                            wr.rel,
                            wr.snap,
                            wr.scan,
                            wr.replay,
                            wr.replay_arg,
                            pt.c_part,
                            gids.as_ptr(),
                            decs.as_ptr(),
                            n as c_int,
                            &mut ceb,
                        );
                        pg_mcxt_reset(bcx);
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        i += n;
                    }
                    Ok(())
                })();
                if !wr.scan.is_null() {
                    let _ = sift_f2s3_pin_win_scan_cx_swap(wr.scan, prev_caller);
                }
                sift_f2s3_chk_mcxt_switch(old);
                dres
            })
        });
        *granules += njobs;
        *parts += nparts;
        pg_mcxt_delete(cx);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_win_end(w: *mut PinWin) {
    let cx = unsafe { (*w).cx };
    unsafe { pg_mcxt_delete(cx) };
}

/* ---- Thread-safe pure Rust slot filter & decode ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_slot_filter_a(
    sl: *const c_void,
    a: *mut c_void,
    err: *mut c_void,
    memo: *mut c_void,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    let s = unsafe { &*sl.cast::<CPinSlot>() };
    let n = s.nrows as usize;
    let words = n.div_ceil(64);
    // SAFETY: `active` holds `SIFT_PIN_ACTIVE_WORDS` writable `u64`s.
    let act = unsafe { slice::from_raw_parts_mut(active, SIFT_PIN_ACTIVE_WORDS) };
    act.fill(0);
    for w in act.iter_mut().take(n / 64) {
        *w = u64::MAX;
    }
    if (n & 63) != 0 {
        act[n / 64] = (1u64 << (n & 63)) - 1;
    }
    let mut count = if s.any_dead {
        let mut c = 0u32;
        for w in 0..words {
            act[w] &= !s.dead[w];
            c += act[w].count_ones();
        }
        c
    } else {
        n as u32
    };
    if count == 0 {
        unsafe { *nactive = 0 };
        return true;
    }
    let mut npreds: c_int = 0;
    let mut cf_base = ptr::null();
    let mut cf_stride = 0usize;
    unsafe { sift_f2s3_pin_slot_part_preds(s.part, &mut npreds, &mut cf_base, &mut cf_stride) };
    for k in 0..usize::try_from(npreds).unwrap_or(0) {
        if count == 0 {
            break;
        }
        if !s.decided.is_null() && unsafe { *s.decided.add(k) } {
            continue;
        }
        let mut mask = [0u64; SIFT_PIN_ACTIVE_WORDS];
        let mut res: c_int = 0;
        let cf_k = unsafe { cf_base.cast::<u8>().add(k * cf_stride).cast() };
        let ok = unsafe {
            sift_granule_filter_compressed_live_a(
                a.cast(),
                err.cast(),
                memo.cast(),
                (&raw const s.view).cast(),
                cf_k,
                active,
                mask.as_mut_ptr(),
                &mut res,
            )
        };
        if !ok {
            return false;
        }
        if res == SIFT_CFILT_UNSUPPORTED {
            unsafe { sift_f2s3_pin_slot_err_serial(err, k as c_int) };
            return false;
        }
        if res == SIFT_CFILT_ALL_FALSE {
            act[..words].fill(0);
            count = 0;
            break;
        }
        if res == SIFT_CFILT_BITS {
            count = unsafe { sift_f2s3_pin_slot_mask_and(active, mask.as_ptr(), s.nrows) };
            if count == 0 {
                break;
            }
        }
    }
    unsafe { *nactive = count };
    true
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pin_slot_view_a(
    sl: *const c_void,
    a: *mut c_void,
    err: *mut c_void,
    memo: *const c_void,
    leaf: c_int,
    codes: bool,
    rows: *const u16,
    nrows: c_int,
    out: *mut c_void,
) -> bool {
    let s = unsafe { &*sl.cast::<CPinSlot>() };
    unsafe {
        sift_f2s3_pin_slot_decode_view_a(
            s.part,
            &s.view,
            u32::from(s.nrows),
            a,
            err,
            memo,
            leaf,
            codes,
            rows,
            nrows,
            out,
        )
    }
}
