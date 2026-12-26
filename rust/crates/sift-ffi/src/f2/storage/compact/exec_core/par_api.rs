//! Direct C-ABI entrypoints replacing `src/col/f2/compact/par.c` (521 C LOC).

pub(crate) use crate::r3_core_ffi::crt::worker_par::{
    sift_par_end, sift_par_enter, sift_par_launch_workers, sift_par_setup, sift_par_terminate,
    sift_par_wait,
};
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::HostMemCtx;
use sift_abi::SiftStatus;
use sift_f2_compact::compact_exec::{group_par_join_buckets, plan_par_compaction};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact_epoch::{sift_epoch_cut_splits, sift_epoch_of_part};
use crate::f2d_storage_ffi::abi::{
    CExtent, CGranuleDesc, CRelFileLocator, PG_MAX_ALLOC_SIZE, pg_alloc, pg_free,
    sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_rel_locator,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftEpochSink, CSiftPart, CSiftPartDesc, CSiftPartSpec,
};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_drop_dead_outputs, sift_compact_open_input, sift_compact_release_outputs,
    sift_compact_release_part,
};
use crate::f2d_storage_ffi::compact_exec_ffi::{
    CSiftCompactResult, sift_rs_par_collect_slot_outputs, sift_rs_par_res_add,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::flip7_core_root::extent::{SiftExtVec, sift_ext_vec_drain};
use crate::guard::opt_slice;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f2_pc_ffi::compact_xform_ffi::{CParShareSlice, sift_rs_compact_par_share};

use super::compact_api::sift_compact_write_slice;
use super::pg_try::{
    CSiftCompactSlice, pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit, sift_f2c_gate,
};

use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_DONE;
use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_OFF;
use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_UNSETTLED;
use crate::f2::storage::abi::consts::SIFT_F2_HOST_INDEX;
const SIFT_L2_TARGET_PARTS: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_EPOCH_NONE;

/// C-ABI mirror of `SiftParCommon` (`src/core/parbuild.h`, 44 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftParCommon {
    heaprelid: u32,
    indexrelid: u32,
    _rest: [u8; 36],
}

/// C-ABI mirror of `SiftParLeader` (`src/core/parbuild.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftParLeader {
    pcxt: *mut c_void,
    _pad0: [u64; 2],
    shared: *mut c_void,
    parts: *mut c_void,
    _tail: [u64; 2],
}

/// C-ABI mirror of `CompactParShared` (aligned to 8; followed by `nin` `CSiftPartDesc`
/// + `nin` `u32` + MAXALIGN + `total` `CGranuleDesc` + `total` `u16`).
#[repr(C)]
struct CompactParShared {
    common: CSiftParCommon,
    part_id: u32,
    bounds_hold: bool,
    _pad0: [u8; 7],
    cut: CSiftCompactCut,
    horizon: u64,
    total: u64,
    nin: c_int,
    nparticipants: u32,
    nshares: u32,
    slot_cap: u32,
    next: AtomicU32,
    stopped: AtomicU32,
    abort: AtomicU32,
    fileset: [u8; 52],
}

/// Header of each per-share output slot (`CompactSlot`).
#[repr(C)]
struct CompactSlotHdr {
    res: CSiftCompactResult,
    nwide: u32,
    nout: u32,
}

const _: () = assert!(size_of::<CSiftParCommon>() == 44);
const _: () = assert!(size_of::<CSiftParLeader>() == 56);
const _: () = assert!(size_of::<CompactSlotHdr>() == 128);
const _: () = assert!(core::mem::offset_of!(CompactParShared, fileset) == 140);

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
const fn directory_offset(nin: usize) -> usize {
    maxalign(size_of::<CompactParShared>() + nin * (size_of::<CSiftPartDesc>() + size_of::<u32>()))
}

#[inline]
const fn slot_size(cap: u32) -> usize {
    maxalign(size_of::<CompactSlotHdr>() + (cap as usize) * size_of::<CSiftPartDesc>())
}

unsafe fn inputs_of(sh: *mut CompactParShared) -> *mut CSiftPartDesc {
    // SAFETY: `nin` `CSiftPartDesc` follow `CompactParShared`.
    unsafe { sh.add(1).cast() }
}

unsafe fn granules_of(sh: *mut CompactParShared) -> *mut u32 {
    // SAFETY: `nin` `u32` follow `inputs_of(sh)`.
    unsafe { inputs_of(sh).add((*sh).nin as usize).cast() }
}

unsafe fn directories_of(sh: *mut CompactParShared) -> *mut CGranuleDesc {
    // SAFETY: directories begin at `directory_offset(nin)`.
    unsafe {
        sh.cast::<u8>()
            .add(directory_offset((*sh).nin as usize))
            .cast()
    }
}

unsafe fn slot_at(slots: *mut c_void, cap: u32, share: u32) -> *mut CompactSlotHdr {
    // SAFETY: `share < nshares` slot at stride `slot_size(cap)`.
    unsafe {
        slots
            .cast::<u8>()
            .add((share as usize) * slot_size(cap))
            .cast()
    }
}

unsafe fn slot_out_parts(slot: *mut CompactSlotHdr) -> *mut CSiftPartDesc {
    // SAFETY: flexible array member follows `CompactSlotHdr`.
    unsafe { slot.add(1).cast() }
}

use super::rust_deps::{sift_compact_join_outputs, sift_f2_store_open, sift_fsm_note_orphans};

#[inline]
unsafe fn sift_part_granule_dir(rel: *mut c_void, part: *const CSiftPart) -> *mut CGranuleDesc {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_granule_dir(rel, part.cast()) }).cast()
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_err_is_space, sift_f2c_par_dsm_fail, sift_f2c_par_env, sift_f2c_par_fileset_init,
    sift_f2c_par_finish_workers, sift_f2c_par_read_wide, sift_f2c_par_wait_attach,
    sift_f2c_par_write_wide,
};

unsafe fn share_directories(rel: *mut c_void, sh: *mut CompactParShared) -> Result<(), SiftError> {
    // SAFETY: opens each input, copies its granule directory & row counts into shared memory.
    unsafe {
        sift_f2c_compact_visit(40);
        let mut dst = directories_of(sh);
        let mut rows = dst.add((*sh).total as usize).cast::<u16>();
        let ins = inputs_of(sh);
        let grans = granules_of(sh);
        let nin = (*sh).nin.max(0) as usize;
        let part_id = (*sh).part_id;
        for i in 0..nin {
            let count = *grans.add(i);
            let d = ins.add(i);
            let (dir, cx, ng) = pg_try(move || {
                let mut cx_raw: *mut c_void = ptr::null_mut();
                let part = sift_compact_open_input(rel, d.cast(), part_id, &mut cx_raw)
                    .cast::<CSiftPart>();
                let dir = sift_part_granule_dir(rel, part);
                (dir, cx_raw.cast::<HostMemCtx>(), (*part).hdr.ngranules)
            })?;
            if count != ng {
                pg_free(dir.cast());
                sift_f2d_mcxt_delete(cx);
                return Err(SiftError::CorruptData {
                    msg: "sift: compaction input granule count changed".into(),
                    detail: String::new(),
                });
            }
            ptr::copy_nonoverlapping(dir, dst, count as usize);
            for g in 0..count as usize {
                *rows = (*dir.add(g)).nrows;
                rows = rows.add(1);
            }
            dst = dst.add(count as usize);
            pg_free(dir.cast());
            sift_f2d_mcxt_delete(cx);
        }
        Ok(())
    }
}

unsafe fn run_share(rel: *mut c_void, sh: *mut CompactParShared, slots: *mut c_void, s: u32) {
    // SAFETY: runs inside worker or leader `pg_try` with zero live Drop locals.
    unsafe {
        sift_f2c_compact_visit(42);
        let slot = slot_at(slots, (*sh).slot_cap, s);
        let nin = (*sh).nin.max(0) as usize;
        let slices = pg_alloc(
            ptr::null_mut(),
            nin.max(1) * size_of::<CParShareSlice>(),
            false,
        )
        .cast::<CParShareSlice>();
        let mut k: c_int = 0;
        let mut eb = sift_abi::SiftErrBuf::default();
        sift_f2c_compact_visit(41);
        let _ = sift_rs_compact_par_share(
            granules_of(sh),
            (*sh).nin,
            (*sh).total,
            s,
            (*sh).nshares,
            slices,
            &mut k,
            &mut eb,
        );
        let sub = pg_alloc(
            ptr::null_mut(),
            nin.max(1) * size_of::<CSiftCompactSlice>(),
            false,
        )
        .cast::<CSiftCompactSlice>();
        let dir = directories_of(sh);
        let rows = dir.add((*sh).total as usize).cast::<u16>();
        let ins = inputs_of(sh);
        for i in 0..k.max(0) as usize {
            let sl = *slices.add(i);
            *sub.add(i) = CSiftCompactSlice {
                part: ins.add(sl.input_idx as usize),
                dir: dir.add(sl.off as usize),
                rows: rows.add(sl.off as usize),
                count: sl.count,
                lo: sl.lo,
                hi: sl.hi,
                _pad: 0,
            };
        }
        pg_free(slices.cast());
        let mut nout: c_int = 0;
        let mut wide = SiftExtVec {
            ext: ptr::null_mut(),
            n: 0,
            cap: 0,
        };
        let store = sift_f2_store_open(rel);
        let result = sift_compact_write_slice(
            rel,
            u64::from((*sh).part_id),
            &(*store).spec,
            sub,
            k,
            &(*sh).cut,
            (*sh).bounds_hold,
            (*sh).horizon,
            (*sh).nparticipants as c_int,
            &mut (*slot).res,
            (&raw mut wide).cast(),
            slot_out_parts(slot),
            (*sh).slot_cap as c_int,
            &mut nout,
        );
        if result != SIFT_COMPACT_PAR_DONE {
            (*sh)
                .stopped
                .fetch_or(1u32 << (result as u32), Ordering::AcqRel);
        }
        if wide.n > 0 {
            sift_f2c_par_write_wide(
                (*sh).fileset.as_mut_ptr().cast(),
                s,
                wide.ext.cast(),
                wide.n,
            );
            pg_free(wide.ext.cast());
        }
        (*slot).nwide = wide.n as u32;
        (*slot).nout = nout as u32;
        pg_free(sub.cast());
    }
}

/// Called from `PGDLLEXPORT sift_compact_par_worker` and the leader.
///
/// # Safety
/// `rel`, `sh_raw`, and `slots` must be valid DSM pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_par_run_shares(
    rel: *mut c_void,
    sh_raw: *mut c_void,
    slots: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals; atomically claims shares until exhausted/aborted.
    unsafe {
        let sh = &mut *sh_raw.cast::<CompactParShared>();
        while sh.stopped.load(Ordering::Acquire) == 0 && sh.abort.load(Ordering::Acquire) == 0 {
            let s = sh.next.fetch_add(1, Ordering::AcqRel);
            if s >= sh.nshares {
                break;
            }
            run_share(rel, sh, slots, s);
            sift_f2c_gate(3, rel, false);
        }
    }
}

unsafe fn collect_slot_outputs_try(
    slots: *mut c_void,
    cap: u32,
    nshares: u32,
) -> Result<(*mut CSiftPartDesc, c_int), SiftError> {
    let mut out = ptr::null_mut();
    let mut nout: c_int = 0;
    let mut eb = sift_abi::SiftErrBuf::default();
    // SAFETY: calls Rust `sift_rs_par_collect_slot_outputs`.
    let st = unsafe {
        sift_rs_par_collect_slot_outputs(
            slots.cast(),
            slot_size(cap),
            core::mem::offset_of!(CompactSlotHdr, nout),
            size_of::<CompactSlotHdr>(),
            nshares,
            &mut out,
            &mut nout,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((out, nout))
}

#[allow(clippy::too_many_arguments)]
unsafe fn join_share_outputs(
    rel: *mut c_void,
    part_id: u64,
    out: *mut CSiftPartDesc,
    nout: *mut c_int,
    cut: *const CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: *mut CSiftCompactResult,
) -> Result<(), SiftError> {
    // SAFETY: groups outputs by epoch and joins oversized buckets via `sift_compact_join_outputs`.
    unsafe {
        let sp = &(*sift_f2_store_open(rel)).spec as *const CSiftPartSpec;
        let by_ep = sift_epoch_cut_splits(cut.cast(), sp.cast());
        let n = (*nout).max(0) as usize;
        let parts = opt_slice(out, n);
        let nrows: Vec<u64> = parts.iter().map(|p| p.nrows).collect();
        let epochs: Vec<Option<i64>> = if by_ep {
            let mut v = Vec::with_capacity(n);
            for p in parts {
                if p.nrows > 0 {
                    let mut ep = 0i64;
                    let has = sift_epoch_of_part(
                        ptr::from_ref(p).cast(),
                        cut.cast(),
                        bounds_hold,
                        &mut ep,
                    );
                    v.push(has.then_some(ep));
                } else {
                    v.push(None);
                }
            }
            v
        } else {
            vec![Some(0); n]
        };
        for bucket in group_par_join_buckets(&nrows, &epochs, by_ep) {
            let slots: Vec<c_int> = bucket.into_iter().map(|i| i as c_int).collect();
            let slots_ptr = slots.as_ptr();
            let cnt = slots.len() as c_int;
            pg_try_void(move || {
                sift_compact_join_outputs(
                    rel,
                    part_id,
                    out,
                    slots_ptr,
                    cnt,
                    sp,
                    cut,
                    bounds_hold,
                    horizon,
                    res,
                );
            })?;
        }
        let mut es: CSiftEpochSink = zeroed();
        sift_compact_drop_dead_outputs(out.cast(), nout, 0, (&raw mut es).cast());
        Ok(())
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_par_write`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_par_write(
    rel: *mut c_void,
    part_id: u64,
    in_parts: *const CSiftPartDesc,
    granules: *const u32,
    nin: c_int,
    cut: *const CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: *mut CSiftCompactResult,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
) -> c_int {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, SIFT_COMPACT_PAR_OFF, || {
            let nin_u = nin.max(0) as usize;
            let total: u64 = opt_slice(granules, nin_u)
                .iter()
                .map(|&g| u64::from(g))
                .sum();
            let (mut workers, mut max_maint, mut max_par, mut blocked, mut relid) =
                (0, 0, 0, false, 0u32);
            sift_f2c_par_env(
                rel,
                &mut workers,
                &mut max_maint,
                &mut max_par,
                &mut blocked,
                &mut relid,
            );
            blocked |= sift_worker_paced();
            let store = pg_try(move || sift_f2_store_open(rel))?;
            let sp = &(*store).spec as *const CSiftPartSpec;
            let cut_splits = sift_epoch_cut_splits(cut.cast(), sp.cast());
            let Some((n, nshares, cap)) = plan_par_compaction(
                total,
                workers,
                max_maint,
                max_par,
                blocked,
                cut_splits,
                (*cut).epoch_kind == SIFT_EPOCH_NONE,
                PG_MAX_ALLOC_SIZE,
                size_of::<CSiftPartDesc>(),
                size_of::<CompactSlotHdr>(),
            ) else {
                return Ok(SIFT_COMPACT_PAR_OFF);
            };
            let cx = sift_f2d_current_mcxt();
            let sh_sz = directory_offset(nin_u)
                + (total as usize) * (size_of::<CGranuleDesc>() + size_of::<u16>());
            let sl_sz = slot_size(cap) * (nshares as usize);
            let ldr = pg_try(move || {
                let l = sift_par_enter(false).cast::<CSiftParLeader>();
                if !sift_par_setup(
                    l.cast(),
                    c"sift_compact_par_worker".as_ptr(),
                    (n as c_int) - 1,
                    sh_sz,
                    sl_sz,
                    ptr::null_mut(),
                ) {
                    ptr::null_mut()
                } else {
                    l
                }
            })?;
            if ldr.is_null() {
                return Ok(SIFT_COMPACT_PAR_OFF);
            }
            let index = (*(*store).host).host_kind == SIFT_F2_HOST_INDEX;
            let sh = (*ldr).shared.cast::<CompactParShared>();
            ptr::write_bytes(sh, 0, 1);
            (*sh).common.heaprelid = if index { 0 } else { relid };
            (*sh).common.indexrelid = if index { relid } else { 0 };
            (*sh).part_id = part_id as u32;
            (*sh).bounds_hold = bounds_hold;
            (*sh).cut = *cut;
            (*sh).horizon = horizon;
            (*sh).total = total;
            (*sh).nin = nin;
            (*sh).nparticipants = n;
            (*sh).nshares = nshares;
            (*sh).slot_cap = cap;
            sift_f2c_par_fileset_init((*sh).fileset.as_mut_ptr().cast(), (*ldr).pcxt);
            ptr::copy_nonoverlapping(in_parts, inputs_of(sh), nin_u);
            ptr::copy_nonoverlapping(granules, granules_of(sh), nin_u);
            share_directories(rel, sh)?;
            ptr::write_bytes((*ldr).parts.cast::<u8>(), 0, sl_sz);
            let launched = pg_try(move || sift_par_launch_workers(ldr.cast()))?;
            if launched == 0 {
                pg_try_void(move || sift_par_end(ldr.cast()))?;
                return Ok(SIFT_COMPACT_PAR_OFF);
            }
            let run_res = pg_try_void(move || {
                sift_f2c_par_wait_attach((*ldr).pcxt);
                sift_compact_par_run_shares(rel, sh.cast(), (*ldr).parts);
                sift_f2c_par_dsm_fail(c"compact_par_share".as_ptr());
                sift_par_wait(ldr.cast());
            });
            if let Err(err) = run_res {
                (*sh).abort.store(1, Ordering::Release);
                let _ = pg_try_void(move || sift_par_terminate(ldr.cast()));
                let wspace = sift_f2c_par_finish_workers((*ldr).pcxt, cx);
                let space = wspace || sift_f2c_err_is_space();
                let (ab_out, ab_nout) = collect_slot_outputs_try((*ldr).parts, cap, nshares)
                    .unwrap_or((ptr::null_mut(), 0));
                let _ = pg_try_void(move || sift_par_end(ldr.cast()));
                let mut loc = CRelFileLocator::default();
                sift_f2d_rel_locator(rel, &mut loc);
                sift_fsm_note_orphans(&loc);
                if !space && ab_nout > 0 {
                    let _ = pg_try_void(move || {
                        sift_compact_release_outputs(rel, part_id, ab_out.cast(), ab_nout);
                    });
                }
                return Err(err);
            }
            let stopped = (*sh).stopped.load(Ordering::Acquire);
            let (out_p, nout_v) = collect_slot_outputs_try((*ldr).parts, cap, nshares)?;
            *out = out_p;
            *nout = nout_v;
            if (stopped & (1u32 << (SIFT_COMPACT_PAR_OFF as u32))) != 0 {
                pg_try_void(move || {
                    sift_par_end(ldr.cast());
                    sift_compact_release_outputs(rel, part_id, out_p.cast(), nout_v);
                })?;
                pg_free(out_p.cast());
                *out = ptr::null_mut();
                *nout = 0;
                return Ok(SIFT_COMPACT_PAR_OFF);
            }
            let mut eb = sift_abi::SiftErrBuf::default();
            for s in 0..nshares {
                let slot = slot_at((*ldr).parts, cap, s);
                let _ = sift_rs_par_res_add(res, &(*slot).res, &mut eb);
                if stopped == 0 && (*slot).nwide > 0 {
                    let nw = (*slot).nwide;
                    let buf =
                        pg_alloc(ptr::null_mut(), (nw as usize) * size_of::<CExtent>(), false)
                            .cast::<CExtent>();
                    let fs_ptr = (*sh).fileset.as_mut_ptr().cast::<c_void>();
                    pg_try_void(move || sift_f2c_par_read_wide(fs_ptr, s, nw, buf))?;
                    let mut v = SiftExtVec {
                        ext: buf.cast(),
                        n: nw as i32,
                        cap: nw as i32,
                    };
                    sift_ext_vec_drain(&mut v, rel_ext.cast(), nrel);
                    pg_free(buf.cast());
                }
            }
            pg_try_void(move || sift_par_end(ldr.cast()))?;
            let join_res = (|| -> Result<(), SiftError> {
                pg_try_void(move || sift_f2c_par_dsm_fail(c"compact_par_join".as_ptr()))?;
                if stopped == 0 && *nout > SIFT_L2_TARGET_PARTS {
                    join_share_outputs(rel, part_id, *out, nout, cut, bounds_hold, horizon, res)?;
                }
                Ok(())
            })();
            if let Err(err) = join_res {
                let mut loc = CRelFileLocator::default();
                sift_f2d_rel_locator(rel, &mut loc);
                sift_fsm_note_orphans(&loc);
                return Err(err);
            }
            Ok(if stopped != 0 {
                SIFT_COMPACT_PAR_UNSETTLED
            } else {
                SIFT_COMPACT_PAR_DONE
            })
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_par_run`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_par_run(
    rel: *mut c_void,
    part_id: u64,
    descs: *const CSiftPartDesc,
    granules: *const u32,
    ngens: c_int,
    cut: *const CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: *mut CSiftCompactResult,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
) -> c_int {
    // SAFETY: zero live `Drop` locals across calls.
    unsafe {
        let par = sift_compact_par_write(
            rel,
            part_id,
            descs,
            granules,
            ngens,
            cut,
            bounds_hold,
            horizon,
            res,
            rel_ext,
            nrel,
            out,
            nout,
        );
        if par == SIFT_COMPACT_PAR_UNSETTLED {
            sift_compact_release_outputs(rel, part_id, (*out).cast(), *nout);
            *out = ptr::null_mut();
            *nout = 0;
        }
        if par == SIFT_COMPACT_PAR_DONE {
            for i in 0..ngens.max(0) as usize {
                let mut icx: *mut c_void = ptr::null_mut();
                let part =
                    sift_compact_open_input(rel, descs.add(i).cast(), part_id as u32, &mut icx);
                sift_compact_release_part(part, rel_ext, nrel);
                sift_f2d_mcxt_delete(icx.cast());
            }
        }
        par
    }
}
