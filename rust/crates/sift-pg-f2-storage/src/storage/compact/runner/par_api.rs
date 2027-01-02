use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, PG_MAX_ALLOC_SIZE, pg_free, sift_f2d_current_mcxt};
use crate::f2::storage::abi::consts::{
    SIFT_COMPACT_PAR_DONE, SIFT_COMPACT_PAR_OFF, SIFT_COMPACT_PAR_UNSETTLED, SIFT_F2_HOST_INDEX,
};
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::epoch::{cut_splits, epoch_of_part};
use crate::f2::storage::compact::exec::{CSiftCompactResult, sift_rs_par_res_add};
use crate::f2::storage::compact::runner::part_io::{
    drop_empty_outputs, sift_compact_open_input, sift_compact_release_outputs,
};
use crate::guard::opt_slice;
use crate::storage::compact::job::{Outputs, Released};
use crate::storage::compact::runner::compact_api::{CompactSlice, sift_compact_write_slice};
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_f2_compact::compact_exec::{group_par_join_buckets, plan_par_compaction};
use sift_f2_compact::xform_wire::compact_par_share_slices;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;

use sift_pg_core::sys::root::extent::SiftExtVec;
const SIFT_L2_TARGET_PARTS: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_EPOCH_NONE;
/// C-ABI mirror of `SiftParCommon` (`src/core/scan_types.h`, 44 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftParCommon {
    pub(crate) heaprelid: u32,
    pub(crate) indexrelid: u32,
    pub(crate) isconcurrent: bool,
    pub(crate) _rest: [u8; 35],
}
/// C-ABI mirror of `SiftParLeader` (`src/core/scan_types.h`, 56 bytes).
use crate::host::CSiftParLeader;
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
pub const fn maxalign(n: usize) -> usize {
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
struct ShareInputs<'a> {
    parts: &'a [CSiftPartDesc],
    counts: &'a [u32],
    dirs: &'a [CGranuleDesc],
    rows: &'a [u16],
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_par_dsm_fail, sift_f2c_par_env, sift_f2c_par_fileset_init, sift_f2c_par_finish_workers,
    sift_f2c_par_read_wide, sift_f2c_par_write_wide,
};
use crate::storage::compact::runner::rust_deps::{sift_f2_store_open, sift_fsm_note_orphans};
fn share_directories(
    rel: &sift_abi::HostRel,
    storage: &mut [MaybeUninit<u8>],
    part_id: u32,
    parts: &[CSiftPartDesc],
    counts: &[u32],
    total: usize,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2c_compact_visit(40);
        let base = storage.as_mut_ptr();
        let ins = base.add(size_of::<CompactParShared>()).cast::<CSiftPartDesc>();
        sift_pg_base::guard::write_slice(ins, parts);
        sift_pg_base::guard::write_slice(ins.add(parts.len()).cast(), counts);
        let dirs = base.add(directory_offset(parts.len())).cast::<CGranuleDesc>();
        let rows = dirs.add(total).cast::<u16>();
        let mut offset = 0;
        for (d, &count) in parts.iter().zip(counts) {
            let (part, _cx) = sift_compact_open_input(rel, d, part_id)?;
            if count != part.ngranules() {
                return Err(SiftError::corrupt_data("sift: compaction input granule count changed"));
            }
            let dir = crate::storage::granule::part::read_exports::sift_r3_part_granule_dir(
                sift_pg_col::host::types::PartReader { rel, part: part.open() },
            )?;
            sift_pg_base::guard::write_slice(dirs.add(offset), &dir);
            for granule in dir.iter() {
                rows.add(offset).write(granule.nrows);
                offset += 1;
            }
        }
        Ok(())
    }
}
fn run_share(
    rel: &sift_abi::HostRel,
    shared: &CompactParShared,
    input: &ShareInputs<'_>,
    slot: &mut CompactSlotHdr,
    out: &mut [MaybeUninit<CSiftPartDesc>],
    s: u32,
) {
    unsafe {
        sift_f2c_compact_visit(42);
        sift_f2c_compact_visit(41);
        let ShareInputs { parts, counts, dirs, rows } = *input;
        let slices = compact_par_share_slices(counts, shared.total, s, shared.nshares);
        let inputs = slices.iter().map(|sl| {
            let start = sl.off as usize;
            let span = start..start + sl.count as usize;
            CompactSlice {
                part: &parts[sl.input_idx as usize],
                dir: &dirs[span.clone()],
                rows: &rows[span],
                lo: sl.lo,
                hi: sl.hi,
            }
        });
        let mut nout: c_int = 0;
        let mut wide = SiftExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
        let store = sift_f2_store_open(rel.as_ptr());
        let result = sift_compact_write_slice(
            rel,
            u64::from(shared.part_id),
            &(*store).spec,
            inputs,
            &shared.cut,
            shared.bounds_hold,
            shared.horizon,
            shared.nparticipants as i32,
            &mut slot.res,
            &mut wide,
            out,
            &mut nout,
        );
        if result != SIFT_COMPACT_PAR_DONE {
            shared.stopped.fetch_or(1u32 << (result as u32), Ordering::AcqRel);
        }
        if wide.n > 0 {
            if let Err(e) = sift_pg_base::host_result!(sift_f2c_par_write_wide(
                shared.fileset.as_ptr().cast_mut().cast(),
                s,
                wide.ext.cast(),
                wide.n,
            )) {
                pg_free(wide.ext);
                crate::f2::storage::common::raise_sift_err(e);
            }
            pg_free(wide.ext);
        }
        slot.nwide = wide.n as u32;
        slot.nout = nout as u32;
    }
}
pub unsafe extern "C" fn sift_compact_par_run_shares(
    rel: *mut sift_abi::HostRel,
    sh_raw: *mut c_void,
    slots: *mut c_void,
) {
    unsafe {
        let sh = &*sh_raw.cast::<CompactParShared>();
        let nin = sh.nin as usize;
        let total = sh.total as usize;
        let ins = sh_raw.byte_add(size_of::<CompactParShared>()).cast::<CSiftPartDesc>();
        let dir = sh_raw.byte_add(directory_offset(nin)).cast::<CGranuleDesc>();
        let input = ShareInputs {
            parts: opt_slice(ins, nin),
            counts: opt_slice(ins.add(nin).cast(), nin),
            dirs: opt_slice(dir, total),
            rows: opt_slice(dir.add(total).cast(), total),
        };
        while sh.stopped.load(Ordering::Acquire) == 0 && sh.abort.load(Ordering::Acquire) == 0 {
            let s = sh.next.fetch_add(1, Ordering::AcqRel);
            if s >= sh.nshares {
                break;
            }
            let slot = slots.byte_add(s as usize * slot_size(sh.slot_cap)).cast::<CompactSlotHdr>();
            let out = sift_pg_base::guard::opt_slice_mut(slot.add(1).cast(), sh.slot_cap as usize);
            run_share(&*rel, sh, &input, &mut *slot, out, s);
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_parallel();
        }
    }
}
unsafe fn slot_outputs(slots: &[MaybeUninit<u8>], cap: u32) -> Vec<CSiftPartDesc> {
    let mut outputs = Vec::new();
    for bytes in slots.chunks_exact(slot_size(cap)) {
        let slot = bytes.as_ptr().cast::<CompactSlotHdr>();
        unsafe { outputs.extend_from_slice(opt_slice(slot.add(1).cast(), (*slot).nout as usize)) };
    }
    outputs
}

fn join_share_outputs(
    rel: &sift_abi::HostRel,
    part_id: u64,
    parts: &mut [CSiftPartDesc],
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: &mut CSiftCompactResult,
) -> Result<c_int, SiftError> {
    unsafe {
        let sp = &(*sift_f2_store_open(rel.as_ptr())).spec;
        let by_ep = cut_splits(&*cut, &*sp);
        let n = parts.len();
        let nrows: Vec<u64> = parts.iter().map(|p| p.nrows).collect();
        let epochs: Vec<Option<i64>> = if by_ep {
            let epoch = |p: &CSiftPartDesc| epoch_of_part(p, &*cut, bounds_hold).filter(|_| p.nrows > 0);
            parts.iter().map(epoch).collect()
        } else {
            vec![Some(0); n]
        };
        for bucket in group_par_join_buckets(&nrows, &epochs, by_ep) {
            pg_try_void(|| {
                sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
                    crate::storage::build::delta_hooks::sift_f2d_compact_join_outputs_try(
                        rel,
                        part_id,
                        parts,
                        &bucket,
                        sp,
                        cut,
                        bounds_hold,
                        horizon,
                        res,
                    )
                })
            })?;
        }
        Ok(drop_empty_outputs(parts, 0) as c_int)
    }
}

pub(crate) fn sift_compact_par_run(
    rel: &sift_abi::HostRel,
    part_id: u64,
    in_parts: &[CSiftPartDesc],
    granules: &[u32],
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: &mut CSiftCompactResult,
    released: &mut Released,
    outputs: &mut Outputs,
) -> c_int {
    unsafe {
        run_pg_call_out(rel, SIFT_COMPACT_PAR_OFF, || {
            let nin_u = in_parts.len();
            let total: u64 = granules.iter().map(|&g| u64::from(g)).sum();
            let (mut workers, mut max_maint, mut max_par, mut blocked, mut relid) = (0, 0, 0, false, 0u32);
            sift_f2c_par_env(rel.as_ptr(), &mut workers, &mut max_maint, &mut max_par, &mut blocked, &mut relid);
            blocked |= (crate::host::bindings().crt.sift_worker_paced)();
            let store = pg_try(move || sift_f2_store_open(rel.as_ptr()))?;
            let sp = &(*store).spec as *const CSiftPartSpec;
            let cut_splits = cut_splits(&*cut, &*sp);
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
            let sh_sz = directory_offset(nin_u) + (total as usize) * (size_of::<CGranuleDesc>() + size_of::<u16>());
            let sl_sz = slot_size(cap) * (nshares as usize);
            let ldr = pg_try(move || {
                let l = (crate::host::bindings().crt.sift_par_enter)(false).cast::<CSiftParLeader>();
                if !(crate::host::bindings().crt.sift_par_setup)(
                    l.cast(),
                    c"sift_compact_par_worker".as_ptr(),
                    (n as i32) - 1,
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
            *sh = sift_pg_base::zero::FromZeros::new_zeroed();
            let shared = &mut *sh;
            shared.common.heaprelid = if index { 0 } else { relid };
            shared.common.indexrelid = if index { relid } else { 0 };
            shared.part_id = part_id as u32;
            shared.bounds_hold = bounds_hold;
            shared.cut = *cut;
            shared.horizon = horizon;
            shared.total = total;
            shared.nin = nin_u as c_int;
            shared.nparticipants = n;
            shared.nshares = nshares;
            shared.slot_cap = cap;
            sift_f2c_par_fileset_init(shared.fileset.as_mut_ptr().cast(), (*ldr).pcxt.cast());
            let storage = sift_pg_base::guard::opt_slice_mut(sh.cast(), sh_sz);
            share_directories(rel, storage, part_id as u32, in_parts, granules, total as usize)?;
            sift_pg_base::guard::opt_slice_mut((*ldr).parts.cast::<u8>(), sl_sz).fill(0);
            let launched = pg_try(move || (crate::host::bindings().crt.sift_par_launch_workers)(ldr.cast()))?;
            if launched == 0 {
                pg_try_void(move || (crate::host::bindings().crt.sift_par_end)(ldr.cast()))?;
                return Ok(SIFT_COMPACT_PAR_OFF);
            }
            let run_res = (|| -> Result<(), SiftError> {
                pg_try_void(move || {
                    sift_pg_base::pg::server::WaitForParallelWorkersToAttach((*ldr).pcxt.cast());
                    sift_compact_par_run_shares(rel.as_ptr(), sh.cast(), (*ldr).parts);
                })?;
                sift_pg_base::host_result!(sift_f2c_par_dsm_fail(c"compact_par_share".as_ptr()))?;
                pg_try_void(move || (crate::host::bindings().crt.sift_par_wait)(ldr.cast()))
            })();
            if let Err(err) = run_res {
                (*sh).abort.store(1, Ordering::Release);
                let sqlstate = err.sqlstate();
                let mut ret = Err::<(), _>(err);
                ret = ret.and(pg_try_void(move || (crate::host::bindings().crt.sift_par_terminate)(ldr.cast())));
                let wspace = sift_f2c_par_finish_workers((*ldr).pcxt.cast(), cx);
                let space = wspace
                    || [sift_host::SqlState::new(b"53100"), sift_host::SqlState::new(b"53200")].contains(&sqlstate);
                let mut abandoned = if space {
                    Vec::new()
                } else {
                    slot_outputs(sift_pg_base::guard::opt_slice((*ldr).parts.cast(), sl_sz), cap)
                };
                ret = ret.and(pg_try_void(move || (crate::host::bindings().crt.sift_par_end)(ldr.cast())));
                let loc = rel.locator();
                sift_fsm_note_orphans(&loc);
                if !abandoned.is_empty() {
                    ret = ret.and(pg_try_void(|| sift_compact_release_outputs(rel, part_id, &mut abandoned)));
                }
                return ret.map(|()| SIFT_COMPACT_PAR_OFF);
            }
            let stopped = (*sh).stopped.load(Ordering::Acquire);
            let slots = sift_pg_base::guard::opt_slice((*ldr).parts.cast::<MaybeUninit<u8>>(), sl_sz);
            let parts = slot_outputs(slots, cap);
            if (stopped & (1u32 << (SIFT_COMPACT_PAR_OFF as u32))) != 0 {
                let mut parts = parts;
                pg_try_void(|| {
                    (crate::host::bindings().crt.sift_par_end)(ldr.cast());
                    sift_compact_release_outputs(rel, part_id, &mut parts);
                })?;
                return Ok(SIFT_COMPACT_PAR_OFF);
            }
            *outputs = parts;
            let collected = (|| -> Result<(), SiftError> {
                for (i, bytes) in slots.chunks_exact(slot_size(cap)).enumerate() {
                    let s = i as u32;
                    let slot = &*bytes.as_ptr().cast::<CompactSlotHdr>();
                    sift_rs_par_res_add(res, &slot.res);
                    if stopped == 0 && (*slot).nwide > 0 {
                        let nw = (*slot).nwide;
                        let buf = callback_result(alloc_typed::<CExtent>(nw as usize, false));
                        let fs_ptr = (*sh).fileset.as_mut_ptr().cast::<u8>();
                        sift_pg_base::host_result!(sift_f2c_par_read_wide(fs_ptr.cast(), s, nw, buf))?;
                        released.release_list().append(opt_slice(buf, nw as usize))?;
                        pg_free(buf);
                    }
                }
                Ok(())
            })();
            let ended = pg_try_void(move || (crate::host::bindings().crt.sift_par_end)(ldr.cast()));
            let join_res = (|| -> Result<(), SiftError> {
                collected?;
                ended?;
                sift_pg_base::host_result!(sift_f2c_par_dsm_fail(c"compact_par_join".as_ptr()))?;
                if stopped == 0 && outputs.len() > SIFT_L2_TARGET_PARTS as usize {
                    let n = join_share_outputs(rel, part_id, outputs.as_mut_slice(), cut, bounds_hold, horizon, res)?;
                    outputs.truncate(n as usize);
                }
                Ok(())
            })();
            if let Err(err) = join_res {
                let loc = rel.locator();
                sift_fsm_note_orphans(&loc);
                return Err(err);
            }
            if stopped != 0 {
                sift_compact_release_outputs(rel, part_id, outputs.as_mut_slice());
                outputs.truncate(0);
                return Ok(SIFT_COMPACT_PAR_UNSETTLED);
            }
            for d in in_parts {
                let (part, _cx) = sift_compact_open_input(rel, d, part_id as u32)?;
                released.release_list().append(&part.blocks())?;
            }
            Ok(SIFT_COMPACT_PAR_DONE)
        })
    }
}
sift_pg_base::from_zeros!(CompactParShared);
