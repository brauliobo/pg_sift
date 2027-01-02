use super::pin_win::*;
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::granule::filter::sift_granule_filter_compressed_live_a;
use crate::f2::storage::root::tail::prims::sift_f2s3_chk_mcxt_create_try;
use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::handles::{SiftArena, SiftErr, SiftPinSlot, SiftStrMemo};
use sift_abi::{HostRel, SiftErrBuf};
pub fn sift_pin_win_tid(wr: &mut sift_abi::handles::SiftPinWin, jobno: u32, row: u32) -> u64 {
    unsafe {
        let wr = &mut *core::ptr::from_mut(wr).cast::<PinWin<'_>>();
        if wr.tid_job != jobno {
            sift_pg_base::pg::frame::pg_rs_call_on(Some(wr.rel), |eb| {
                run_ffi(eb, || {
                    if wr.tids.len() < SIFT_GRANULE_ROWS {
                        wr.tids.resize(SIFT_GRANULE_ROWS, 0);
                    }
                    let job = &wr.jobs[jobno as usize];
                    let pt = &wr.parts[job.part as usize];
                    crate::storage::l0::gbuf::gbuf::sift_r3_pin_granule_tids(
                        wr.rel,
                        &*pt.pin,
                        job.granule,
                        &mut wr.tids,
                    )?;
                    wr.tid_job = jobno;
                    Ok(())
                })
            });
        }
        wr.tids[row as usize]
    }
}
pub fn sift_pin_win_replay(wr: &sift_abi::handles::SiftPinWin, jobno: u32) {
    unsafe {
        let wr = &*wr.as_ptr().cast::<PinWin<'_>>();
        let job = &wr.jobs[jobno as usize];
        let pt = &wr.parts[job.part as usize];
        sift_pg_base::pg::frame::pg_rs_call_on(Some(wr.rel), |eb| {
            sift_f2s3_pin_win_replay_try(
                wr.rel.as_ptr(),
                wr.snap,
                wr.scan.cast(),
                wr.replay,
                wr.replay_arg,
                pt.c_part.cast(),
                job.granule,
                ptr::null(),
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_pin_win_json(
    rel: Option<&HostRel>,
    snap: *mut sift_abi::HostSnap,
    leaves: *const c_int,
    nleaves: c_int,
    defs: *const sift_abi::ffi::CSiftColDef,
    part_ok: *const c_void,
    part_arg: *mut c_void,
) -> *mut sift_abi::handles::SiftPinWin {
    let Some(rel) = rel else { return ptr::null_mut() };
    unsafe {
        if sift_f2s3_pin_win_json_has_kinds(defs, leaves, nleaves) {
            return sift_pin_win_new(rel, snap, leaves, nleaves, 1, part_ok, part_arg).cast();
        }
        ptr::null_mut()
    }
}
pub fn sift_pin_win_drain(wr: &PinWin<'_>, granules: &mut u64, parts: &mut u64, batches: &mut u64) {
    unsafe {
        let (njobs, nparts, cx) = (wr.jobs.len() as u64, wr.parts.len() as u64, wr.cx);
        sift_pg_base::pg::frame::pg_rs_call_on(Some(wr.rel), |eb| {
            run_ffi(eb, || {
                let mut ceb = SiftErrBuf::default();
                let _top_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                let mut bcx = ptr::null_mut();
                let st = sift_f2s3_chk_mcxt_create_try(c"sift pin window batch".as_ptr(), &mut bcx, &mut ceb);
                drop(_top_mcxt);
                sift_pg_base::pg::error::check_status(st, &ceb)?;
                let old = sift_pg_base::pg::mcxt_current();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bcx);
                let prev_caller = if !wr.scan.is_null() {
                    sift_f2s3_pin_win_scan_cx_swap(wr.scan.cast(), old)
                } else {
                    ptr::null_mut()
                };
                let dres = (|| -> Result<(), sift_host::SiftError> {
                    let mut i = 0usize;
                    while wr.jobs.len() > i {
                        let part_id = wr.jobs[i].part;
                        let pt = &wr.parts[part_id as usize];
                        let mut gids = [0u32; SIFT_GRANULE_READ_BATCH];
                        let mut decs = [ptr::null::<bool>(); SIFT_GRANULE_READ_BATCH];
                        let (mut bytes, mut n) = (0usize, 0usize);
                        while i + n < wr.jobs.len() && n < SIFT_GRANULE_READ_BATCH && wr.jobs[i + n].part == part_id {
                            let g = wr.jobs[i + n].granule;
                            let gl = sift_f2s3_pin_win_gran_len(&*pt.pin, g);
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
                            wr.rel.as_ptr(),
                            wr.snap,
                            wr.scan.cast(),
                            wr.replay,
                            wr.replay_arg,
                            pt.c_part.cast(),
                            gids.as_ptr(),
                            decs.as_ptr(),
                            n as i32,
                            &mut ceb,
                        );
                        pg_mcxt_reset(bcx);
                        sift_pg_base::pg::error::check_status(st, &ceb)?;
                        i += n;
                    }
                    Ok(())
                })();
                if !wr.scan.is_null() {
                    let _ = sift_f2s3_pin_win_scan_cx_swap(wr.scan.cast(), prev_caller);
                }
                drop(_mcxt);
                dres
            })
        });
        *granules += njobs;
        *parts += nparts;
    }
}
pub fn sift_pin_win_end(w: &mut PinWin<'_>) {
    unsafe {
        let cx = w.cx;
        pg_mcxt_delete(cx);
    }
}
/* ---- Thread-safe pure Rust slot filter & decode ---- */
pub unsafe extern "C" fn sift_pin_slot_filter_a(
    sl: *const SiftPinSlot,
    a: *mut SiftArena,
    err: *mut SiftErr,
    memo: *mut SiftStrMemo,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    unsafe {
        let s = &*sl.cast::<CPinSlot>();
        let n = s.nrows as usize;
        let words = n.div_ceil(64);
        let act = sift_pg_base::guard::opt_slice_mut(active, SIFT_PIN_ACTIVE_WORDS);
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
            *nactive = 0;
            return true;
        }
        let mut npreds: c_int = 0;
        let (mut cf_base, mut cf_stride) = (ptr::null(), 0usize);
        sift_f2s3_pin_slot_part_preds(s.part.cast(), &mut npreds, &mut cf_base, &mut cf_stride);
        let decided =
            (!s.decided.is_null() && npreds > 0).then(|| &*ptr::slice_from_raw_parts(s.decided, npreds as usize));
        for k in 0..usize::try_from(npreds).unwrap_or(0) {
            if count == 0 {
                break;
            }
            if decided.is_some_and(|d| d[k]) {
                continue;
            }
            let mut mask = [0u64; SIFT_PIN_ACTIVE_WORDS];
            let mut res: c_int = 0;
            let cf_k = cf_base.byte_add(k * cf_stride).cast();
            let ok = sift_granule_filter_compressed_live_a(
                a.cast(),
                err.cast(),
                memo.cast(),
                (&raw const s.view),
                cf_k,
                active,
                mask.as_mut_ptr(),
                &mut res,
            );
            if !ok {
                return false;
            }
            if res == SIFT_CFILT_UNSUPPORTED {
                sift_f2s3_pin_slot_err_serial(err, k as i32);
                return false;
            }
            if res == SIFT_CFILT_ALL_FALSE {
                act[..words].fill(0);
                count = 0;
                break;
            }
            if res == SIFT_CFILT_BITS {
                count = sift_f2s3_pin_slot_mask_and(act, &mask, s.nrows);
                if count == 0 {
                    break;
                }
            }
        }
        *nactive = count;
        true
    }
}
pub fn sift_pin_slot_view_a(
    slot: &CPinSlot,
    arena: &SiftArena,
    err: &SiftErr,
    memo: &SiftStrMemo,
    leaf: c_int,
    codes: bool,
    rows: Option<&[u16]>,
    out: &mut core::mem::MaybeUninit<crate::storage::abi::structs::CColView>,
) -> bool {
    let (ptr, n) = rows.map_or((ptr::null(), 0), |r| (r.as_ptr(), r.len() as c_int));
    unsafe {
        sift_f2s3_pin_slot_decode_view_a(
            slot.part.cast(),
            &slot.view,
            u32::from(slot.nrows),
            arena.as_ptr(),
            err.as_ptr(),
            memo,
            leaf,
            codes,
            ptr,
            n,
            out.as_mut_ptr().cast(),
        )
    }
}
