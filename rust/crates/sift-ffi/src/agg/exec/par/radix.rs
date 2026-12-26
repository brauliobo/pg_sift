//! Parallel radix coordinator, local staging/spill, spill reader, and shm_mq sink/drain
//! (replaces Part 1 of `src/host_pg/agg_exec_par_radix.c`).

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_host::SiftError;

use crate::core_runtime::shm_morsel::sift_morsel_claim;
use crate::r3_apv_ffi::par_radix::{
    sift_rs_par_budget_chunks, sift_rs_par_coord_size, sift_rs_par_coord_size_custom,
    sift_rs_par_mq_size_for, sift_rs_par_stage_cap,
};
use crate::r3_csys_ffi::par_morsel::sift_morsel_size;

use crate::agg::exec::abi::par::{
    CSiftMorsel, CSiftMorselQueue, CSiftParCoord, CSiftRadixChunk, SIFT_MAX_RADIX_PARTS,
    SIFT_MIN_RADIX_PARTS, SIFT_PAR_SHM_ALIGN, SIFT_RADIX_CHUNK_SIZE, SIFT_RADIX_MAX_WORKERS,
    SIFT_RADIX_NO_CHUNK,
};
use crate::{
    agg::exec::abi::pg_leaves::{
        BarrierArriveAndWait, MyProc, SharedFileSetAttach, SharedFileSetDeleteAll,
        SharedFileSetInit, c_try, fast, invariant_check, p_u64, palloc, par_worker_num,
        pwt_pg_entry, shm_mq_attach, shm_mq_create, shm_mq_set_receiver, shm_mq_set_sender,
        sift_radix_parts, u64_p,
    },
    pg::externs::{
        BarrierAttach, BarrierDetach, BarrierInit, WaitEventExtensionNew, get_hash_memory_limit,
    },
    sys::crt::host::par_host::sift_morsel_init,
};

static RADIX_BARRIER_EV: AtomicU32 = AtomicU32::new(0);
pub(crate) static RADIX_DRAIN_EV: AtomicU32 = AtomicU32::new(0);

#[inline]
const fn typealign(align: usize, v: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

#[inline]
pub(crate) unsafe fn chunk_at(c: *mut CSiftParCoord, idx: u32) -> *mut CSiftRadixChunk {
    // SAFETY: `chunk_pool_off` and `idx` point into the shared chunk pool.
    unsafe {
        c.cast::<u8>()
            .add((*c).chunk_pool_off + (idx as usize) * SIFT_RADIX_CHUNK_SIZE)
            .cast()
    }
}

#[inline]
unsafe fn morsel_of(c: *mut CSiftParCoord) -> *mut CSiftMorselQueue {
    // SAFETY: `morsel_off` points to the embedded `SiftMorselQueue`.
    unsafe { c.cast::<u8>().add((*c).morsel_off).cast() }
}

#[inline]
pub(crate) unsafe fn queue_at(c: *mut CSiftParCoord, w: i32) -> *mut c_void {
    // SAFETY: `mq_off` and `mq_size` point to worker `w`'s `shm_mq`.
    unsafe {
        c.cast::<u8>()
            .add((*c).mq_off + (w as usize) * (*c).mq_size)
            .cast()
    }
}

pub(crate) fn cached_wait_event(slot: &AtomicU32, name: &CStr) -> Result<u32, SiftError> {
    let ev = slot.load(Ordering::Relaxed);
    if ev != 0 {
        return Ok(ev);
    }
    // SAFETY: `WaitEventExtensionNew` runs under `c_try`.
    let created = unsafe { c_try(|| WaitEventExtensionNew(name.as_ptr())) }?;
    slot.store(created, Ordering::Relaxed);
    Ok(created)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_par_coord_size_custom(mc: u32) -> usize {
    sift_rs_par_coord_size_custom(
        size_of::<CSiftParCoord>(),
        sift_morsel_size(1),
        SIFT_PAR_SHM_ALIGN,
        mc,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_par_coord_size(mc: u32, nw: c_int) -> usize {
    sift_rs_par_coord_size(
        size_of::<CSiftParCoord>(),
        sift_morsel_size(1),
        SIFT_PAR_SHM_ALIGN,
        mc,
        nw,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_par_budget_chunks() -> u32 {
    // SAFETY: `get_hash_memory_limit` is pure GUC arithmetic.
    let lim = unsafe { get_hash_memory_limit() } as u64;
    sift_rs_par_budget_chunks(lim)
}

unsafe fn coord_reset_parts(c: *mut CSiftParCoord) -> Result<(), SiftError> {
    // SAFETY: `c` is a valid aligned `CSiftParCoord`.
    unsafe {
        (*c).next_part.store(0, Ordering::Relaxed);
        (*c).next_free_chunk.store(0, Ordering::Relaxed);
        (*c).total_rows_scanned.store(0, Ordering::Relaxed);
        (*c).total_groups_out.store(0, Ordering::Relaxed);
        let bar = (*c).phase_barrier.as_mut_ptr().cast::<c_void>();
        c_try(|| BarrierInit(bar, 0))?;
        let no_head = (u64::from(SIFT_RADIX_NO_CHUNK)) << 32;
        for p in 0..((*c).n_parts as usize) {
            (*c).parts[p].head.store(no_head, Ordering::Relaxed);
            (*c).parts[p].est_rows.store(0, Ordering::Relaxed);
            (*c).parts[p].spilled.store(0, Ordering::Relaxed);
        }
        for w in 0..SIFT_RADIX_MAX_WORKERS {
            (*c).spill_dir[w].r#fn = -1;
            (*c).spill_dir[w].off = 0;
        }
    }
    Ok(())
}

unsafe fn coord_init(
    raw: *mut c_void,
    seg: *mut c_void,
    n_parts: u32,
    max_chunks: u32,
    n_workers: c_int,
    local_cap: u32,
    mq_size: usize,
) -> Result<*mut CSiftParCoord, SiftError> {
    let aligned = typealign(SIFT_PAR_SHM_ALIGN, raw as usize) as *mut CSiftParCoord;
    let coord_hdr = typealign(SIFT_PAR_SHM_ALIGN, size_of::<CSiftParCoord>());
    let morsel_span = typealign(SIFT_PAR_SHM_ALIGN, sift_morsel_size(1));
    let one: u32 = 1;
    // SAFETY: `aligned` is valid writable DSM memory of size `sift_par_coord_size*`.
    unsafe {
        ptr::write_bytes(aligned, 0, 1);
        let c = &mut *aligned;
        c.n_participants = (n_workers + 1) as u32;
        c.n_parts = n_parts;
        c.stage_cap =
            sift_rs_par_stage_cap(get_hash_memory_limit() as u64, c.n_participants, n_parts);
        c.radix_bits = n_parts.trailing_zeros() as u8;
        c.max_chunks = max_chunks;
        c.local_cap = local_cap;
        c.mq_size = mq_size;
        c.morsel_off = coord_hdr;
        c.chunk_pool_off = coord_hdr + morsel_span;
        c.mq_off = c.chunk_pool_off + SIFT_RADIX_CHUNK_SIZE * (max_chunks as usize);
        let mq = morsel_of(aligned);
        let np = c.n_participants;
        c_try(|| sift_morsel_init(mq.cast(), 1, &raw const one, np))?;
        for p in 0..(n_parts as usize) {
            fast(3, 0, p_u64(&raw mut c.parts[p].rollover), 0);
            c.parts[p].head.store(0, Ordering::Relaxed);
            c.parts[p].est_rows.store(0, Ordering::Relaxed);
            c.parts[p].spilled.store(0, Ordering::Relaxed);
        }
        coord_reset_parts(aligned)?;
        let sfs = c.spill_files.as_mut_ptr().cast::<c_void>();
        c_try(|| SharedFileSetInit(sfs, seg))?;
    }
    Ok(aligned)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_coord_init(
    raw: *mut c_void,
    seg: *mut c_void,
    mc: u32,
    nw: c_int,
    tg: u32,
    lcap: u32,
) -> *mut CSiftParCoord {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let nparts = c_try(|| sift_radix_parts(nw + 1))?;
            let c = coord_init(raw, seg, nparts, mc, nw, lcap, sift_rs_par_mq_size_for(nw))?;
            let mq = morsel_of(c);
            let np = (*c).n_participants;
            c_try(|| sift_morsel_init(mq.cast(), 1, &raw const tg, np))?;
            let mq_sz = (*c).mq_size;
            for w in 0..nw {
                let q = queue_at(c, w);
                c_try(|| shm_mq_set_receiver(shm_mq_create(q, mq_sz), MyProc))?;
            }
            Ok(c)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_coord_init_custom(
    raw: *mut c_void,
    seg: *mut c_void,
    np: u32,
    mc: u32,
    nw: c_int,
    lcap: u32,
) -> *mut CSiftParCoord {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            invariant_check(
                np >= SIFT_MIN_RADIX_PARTS
                    && np <= SIFT_MAX_RADIX_PARTS as u32
                    && (np & (np - 1)) == 0,
                "invalid custom radix partition count",
            )?;
            coord_init(raw, seg, np, mc, nw, lcap, 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_coord_reset(c: *mut CSiftParCoord) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let one: u32 = 1;
            let sfs = (*c).spill_files.as_mut_ptr().cast::<c_void>();
            c_try(|| SharedFileSetDeleteAll(sfs))?;
            (*c).rescan_gen = (*c).rescan_gen.wrapping_add(1);
            coord_reset_parts(c)?;
            let mq = morsel_of(c);
            let np = (*c).n_participants;
            c_try(|| sift_morsel_init(mq.cast(), 1, &raw const one, np))?;
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_coord_parts_spilled(c: *mut CSiftParCoord) -> u32 {
    // SAFETY: `c` is a valid `CSiftParCoord`.
    unsafe {
        let mut n = 0u32;
        for p in 0..((*c).n_parts as usize) {
            if (*c).parts[p].spilled.load(Ordering::Relaxed) != 0 {
                n += 1;
            }
        }
        n
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_coord_spilled(c: *mut CSiftParCoord) -> bool {
    // SAFETY: delegates to `sift_par_coord_parts_spilled`.
    unsafe { sift_par_coord_parts_spilled(c) > 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_attach_custom(c: *mut CSiftParCoord, seg: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let sfs = (*c).spill_files.as_mut_ptr().cast::<c_void>();
            c_try(|| SharedFileSetAttach(sfs, seg))
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_attach(
    c: *mut CSiftParCoord,
    seg: *mut c_void,
) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let wn = par_worker_num();
            invariant_check(
                wn >= 0 && (wn as u32) + 1 < (*c).n_participants,
                "parallel radix worker index fits the coordinator",
            )?;
            let mq = queue_at(c, wn);
            let sfs = (*c).spill_files.as_mut_ptr().cast::<c_void>();
            c_try(|| SharedFileSetAttach(sfs, seg))?;
            c_try(|| {
                shm_mq_set_sender(mq, MyProc);
                shm_mq_attach(mq, seg, ptr::null_mut())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_leader_queues(
    c: *mut CSiftParCoord,
    seg: *mut c_void,
    pcxt: *mut c_void,
) -> *mut *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut info = [0u64; 4];
            fast(22, p_u64(pcxt), p_u64(info.as_mut_ptr()), 0);
            let launched = info[1] as i32;
            let h = palloc(size_of::<*mut c_void>() * (launched.max(1) as usize))?
                .cast::<*mut c_void>();
            for w in 0..launched {
                let q = queue_at(c, w);
                let bgwh: *mut c_void = u64_p(fast(23, p_u64(pcxt), w as u64, 0));
                *h.add(w as usize) = c_try(|| shm_mq_attach(q, seg, bgwh))?;
            }
            Ok(h)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_morsel(
    c: *mut CSiftParCoord,
    first: *mut u32,
    n: *mut u32,
) -> bool {
    // SAFETY: `c`, `first`, and `n` are valid.
    unsafe {
        let mut m = CSiftMorsel::default();
        let pid = (par_worker_num() + 1) as u32;
        if !sift_morsel_claim(morsel_of(c).cast(), pid, (&raw mut m).cast()) {
            return false;
        }
        *first = m.first;
        *n = m.n;
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_join(c: *mut CSiftParCoord) -> c_int {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let bar = (*c).phase_barrier.as_mut_ptr().cast::<c_void>();
            c_try(|| BarrierAttach(bar))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_scan_done(c: *mut CSiftParCoord) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let ev = cached_wait_event(&RADIX_BARRIER_EV, c"SiftRadixBarrier")?;
            let bar = (*c).phase_barrier.as_mut_ptr().cast::<c_void>();
            c_try(|| {
                let _ = BarrierArriveAndWait(bar, ev);
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_leave(c: *mut CSiftParCoord) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let bar = (*c).phase_barrier.as_mut_ptr().cast::<c_void>();
            c_try(|| {
                let _ = BarrierDetach(bar);
            })
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_part(c: *mut CSiftParCoord, part: *mut u32) -> bool {
    // SAFETY: `c` and `part` are valid.
    unsafe {
        let p = (*c).next_part.fetch_add(1, Ordering::AcqRel);
        *part = p;
        p < (*c).n_parts
    }
}

pub(crate) use crate::agg::exec::par::radix_io::*;
