use crate::abi::par::{
    CSiftParCoord, SIFT_BUDGET_HASH_MEM, SIFT_MAX_RADIX_PARTS, SIFT_MIN_RADIX_PARTS, SIFT_PAR_SHM_ALIGN,
    SIFT_RADIX_CHUNK_SIZE, SIFT_RADIX_NO_CHUNK,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    BarrierArriveAndWait, SharedFileSetAttach, SharedFileSetDeleteAll, SharedFileSetInit, c_try, fast_lock_init,
    fast_worker, fast_workers, invariant_check, palloc, par_worker_num, pwt_pg_entry, shm_mq_attach, shm_mq_create,
    shm_mq_set_receiver, shm_mq_set_sender, sift_radix_parts, u64_p,
};
use crate::host::{
    sift_mem_raw_bytes, sift_rs_par_budget_chunks, sift_rs_par_coord_size, sift_rs_par_coord_size_custom,
    sift_rs_par_mq_size_for, sift_rs_par_stage_cap,
};
use crate::par::shared::ParCoord;
use crate::pg::externs::{BarrierAttach, BarrierDetach, BarrierInit};
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_agg_exec::par::chunk_pool::head_word;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::shm_morsel::morsel_queue_sized;
use sift_pg_sys::pg::WaitEventExtensionNew;
use sift_shm::morsel::{Morsel, MorselHead};
static RADIX_BARRIER_EV: AtomicU32 = AtomicU32::new(0);
pub static RADIX_DRAIN_EV: AtomicU32 = AtomicU32::new(0);
#[inline]
const fn typealign(align: usize, v: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}
pub fn cached_wait_event(slot: &AtomicU32, name: &CStr) -> Result<u32, SiftError> {
    let ev = slot.load(Ordering::Relaxed);
    if ev != 0 {
        return Ok(ev);
    }
    let created = unsafe { c_try(|| WaitEventExtensionNew(name.as_ptr())) }?;
    slot.store(created, Ordering::Relaxed);
    Ok(created)
}
pub fn sift_par_coord_size_custom(mc: u32) -> usize {
    sift_rs_par_coord_size_custom(size_of::<CSiftParCoord>(), MorselHead::size_for(1), SIFT_PAR_SHM_ALIGN, mc)
}
pub fn sift_par_coord_size(mc: u32, nw: c_int) -> usize {
    sift_rs_par_coord_size(size_of::<CSiftParCoord>(), MorselHead::size_for(1), SIFT_PAR_SHM_ALIGN, mc, nw)
}
fn hash_memory_limit() -> u64 {
    sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM) as u64
}
pub fn sift_par_budget_chunks() -> u32 {
    sift_rs_par_budget_chunks(hash_memory_limit())
}
fn coord_reset_parts(c: ParCoord<'_>) -> Result<(), SiftError> {
    c.next_part.store(0, Ordering::Relaxed);
    c.next_free_chunk.store(0, Ordering::Relaxed);
    c.total_rows_scanned.store(0, Ordering::Relaxed);
    c.total_groups_out.store(0, Ordering::Relaxed);
    unsafe { c_try(|| BarrierInit(c.barrier(), 0)) }?;
    for part in &c.parts[..c.n_parts as usize] {
        part.head.store(head_word(SIFT_RADIX_NO_CHUNK, 0), Ordering::Relaxed);
        part.est_rows.store(0, Ordering::Relaxed);
        part.spilled.store(0, Ordering::Relaxed);
    }
    Ok(())
}
fn morsels_init(c: ParCoord<'_>, granules: u32) -> Result<(), SiftError> {
    let queue = unsafe { morsel_queue_sized(c.morsel_head(), 1) };
    invariant_check(queue.init(&[granules], None, c.n_participants), "one part and a participant fit the morsel queue")
}
/// # Safety
/// `raw` starts `sift_par_coord_size` writable bytes of the segment `seg` that no participant uses.
unsafe fn coord_init<'a>(
    raw: *mut u8,
    seg: *mut u8,
    n_parts: u32,
    max_chunks: u32,
    n_workers: c_int,
    local_cap: u32,
    mq_size: usize,
) -> Result<ParCoord<'a>, SiftError> {
    let c = raw.map_addr(|a| typealign(SIFT_PAR_SHM_ALIGN, a)).cast::<CSiftParCoord>();
    let coord_hdr = typealign(SIFT_PAR_SHM_ALIGN, size_of::<CSiftParCoord>());
    let morsel_span = typealign(SIFT_PAR_SHM_ALIGN, MorselHead::size_for(1));
    let n_participants = (n_workers + 1) as u32;
    let chunk_pool_off = coord_hdr + morsel_span;
    let stage_cap = sift_rs_par_stage_cap(hash_memory_limit(), n_participants, n_parts);
    let coord = unsafe {
        c.write_bytes(0, 1);
        (&raw mut (*c).n_participants).write(n_participants);
        (&raw mut (*c).n_parts).write(n_parts);
        (&raw mut (*c).stage_cap).write(stage_cap.into());
        (&raw mut (*c).radix_bits).write(n_parts.trailing_zeros() as u8);
        (&raw mut (*c).max_chunks).write(max_chunks);
        (&raw mut (*c).local_cap).write(local_cap);
        (&raw mut (*c).mq_size).write(mq_size);
        (&raw mut (*c).morsel_off).write(coord_hdr);
        (&raw mut (*c).chunk_pool_off).write(chunk_pool_off);
        (&raw mut (*c).mq_off).write(chunk_pool_off + SIFT_RADIX_CHUNK_SIZE * (max_chunks as usize));
        ParCoord::from_raw(c)
    };
    morsels_init(coord, 1)?;
    for part in &coord.parts[..n_parts as usize] {
        fast_lock_init(part.rollover.as_ptr());
    }
    coord_reset_parts(coord)?;
    unsafe { c_try(|| SharedFileSetInit(coord.files().cast(), seg.cast())) }?;
    Ok(coord)
}
pub unsafe extern "C" fn sift_par_coord_init(
    raw: *mut c_void,
    seg: *mut c_void,
    mc: u32,
    nw: c_int,
    tg: u32,
    lcap: u32,
) -> *mut CSiftParCoord {
    unsafe {
        pwt_pg_entry(|| {
            let nparts = c_try(|| sift_radix_parts(nw + 1))?;
            let c = coord_init(raw.cast(), seg.cast(), nparts, mc, nw, lcap, sift_rs_par_mq_size_for(nw))?;
            morsels_init(c, tg)?;
            let mq_sz = c.mq_size;
            for w in 0..nw {
                let q = c.queue(w as u32);
                c_try(|| shm_mq_set_receiver(shm_mq_create(q.cast(), mq_sz), sift_pg_sys::pg::MyProc.cast()))?;
            }
            Ok(c.as_ptr())
        })
    }
}
pub unsafe extern "C" fn sift_par_coord_init_custom(
    raw: *mut c_void,
    seg: *mut c_void,
    np: u32,
    mc: u32,
    nw: c_int,
    lcap: u32,
) -> *mut CSiftParCoord {
    unsafe {
        pwt_pg_entry(|| {
            invariant_check(
                np >= SIFT_MIN_RADIX_PARTS && np <= SIFT_MAX_RADIX_PARTS as u32 && (np & (np - 1)) == 0,
                "invalid custom radix partition count",
            )?;
            Ok(coord_init(raw.cast(), seg.cast(), np, mc, nw, lcap, 0)?.as_ptr())
        })
    }
}
pub unsafe extern "C" fn sift_par_coord_reset(c: *mut CSiftParCoord) {
    unsafe {
        pwt_pg_entry(|| {
            let c = ParCoord::from_raw(c);
            c_try(|| SharedFileSetDeleteAll(c.files().cast()))?;
            c.rescan_gen.fetch_add(1, Ordering::Relaxed);
            coord_reset_parts(c)?;
            morsels_init(c, 1)
        });
    }
}
/// Lets this worker read and write the spill files of the run.
///
/// # Safety
/// `seg` is the segment that `c` lies in.
pub unsafe fn attach_worker(c: ParCoord<'_>, seg: *mut sift_abi::handles::DsmSegment) -> Result<(), SiftError> {
    unsafe { c_try(|| SharedFileSetAttach(c.files().cast(), seg.cast())) }
}
pub unsafe extern "C" fn sift_par_worker_attach_custom(c: *mut CSiftParCoord, seg: *mut c_void) {
    pwt_pg_entry(|| unsafe { attach_worker(ParCoord::from_raw(c), seg.cast()) });
}
pub unsafe extern "C" fn sift_par_worker_attach(c: *mut CSiftParCoord, seg: *mut c_void) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            let (c, wn) = (ParCoord::from_raw(c), par_worker_num());
            invariant_check(
                wn >= 0 && (wn as u32) + 1 < c.n_participants,
                "parallel radix worker index fits the coordinator",
            )?;
            let mq = c.queue(wn as u32);
            c_try(|| SharedFileSetAttach(c.files().cast(), seg.cast()))?;
            c_try(|| {
                shm_mq_set_sender(mq.cast(), sift_pg_sys::pg::MyProc.cast());
                shm_mq_attach(mq.cast(), seg.cast(), ptr::null_mut()).cast()
            })
        })
    }
}
pub unsafe extern "C" fn sift_par_leader_queues(
    c: *mut CSiftParCoord,
    seg: *mut c_void,
    pcxt: *mut c_void,
) -> *mut *mut c_void {
    unsafe {
        (pwt_pg_entry(|| {
            let mut info = [0u64; 4];
            fast_workers(opaque(pcxt), opaque(info.as_mut_ptr()));
            let launched = info[1] as i32;
            let h = palloc(size_of::<*mut u8>() * (launched.max(1) as usize))?.cast::<*mut u8>();
            for w in 0..launched {
                let q = ParCoord::from_raw(c).queue(w as u32);
                let bgwh: *mut u8 = u64_p(fast_worker(opaque(pcxt), w as u64));
                *h.add(w as usize) = c_try(|| shm_mq_attach(q.cast(), seg.cast(), bgwh.cast()).cast())?;
            }
            Ok(h)
        }))
        .cast()
    }
}
pub fn par_next_morsel(c: ParCoord<'_>) -> Option<Morsel> {
    c.morsels().claim((par_worker_num() + 1) as u32)
}
pub fn radix_join(c: ParCoord<'_>) -> Result<c_int, SiftError> {
    unsafe { c_try(|| BarrierAttach(c.barrier())) }
}
pub fn radix_scan_done(c: ParCoord<'_>) -> Result<(), SiftError> {
    let ev = cached_wait_event(&RADIX_BARRIER_EV, c"SiftRadixBarrier")?;
    unsafe { c_try(|| BarrierArriveAndWait(c.barrier(), ev)) }?;
    Ok(())
}
pub fn radix_leave(c: ParCoord<'_>) -> Result<(), SiftError> {
    unsafe { c_try(|| BarrierDetach(c.barrier())) }?;
    Ok(())
}
pub use crate::par::radix_io::*;
