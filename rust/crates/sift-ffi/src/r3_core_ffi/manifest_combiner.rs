//! Rust cutover of `src/core/manifest_combiner.c`.

pub(crate) use crate::r3_core_ffi::crt::runtime::sift_r3_host_mc_submit;
pub(crate) use crate::r3_core_ffi::crt::shm_host::sift_comb_queue_init;
use crate::tbc_rest_ffi::shm_combiner::sift_comb_pool_init;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{CRelFileLocator, sift_fmix64, sift_fold64};

pub const SIFT_MC_QUEUES: usize = 512;
pub const SIFT_MC_MAX_BATCH: usize = 32;
pub const SIFT_MC_GATHER_SPINS: u32 = 8000;
const SIFT_MC_ENTRY_BYTES: usize = 192;
const SIFT_MC_MAX_RELEASE: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CCombHdr {
    pub state: u32,
    pub next: u32,
    pub procno: i32,
    pub result: u32,
    pub out: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CManifestExtent {
    pub start: u32,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CManifestEntryDelta {
    pub part_id: u64,
    pub min_xid: u64,
    pub key_least_gen: u64,
    pub nrelease: u32,
    pub key_sig: u32,
    pub entry: [u8; SIFT_MC_ENTRY_BYTES],
    pub release: [CManifestExtent; SIFT_MC_MAX_RELEASE],
    pub release_blk: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CMcSlotHdr {
    pub hdr: CCombHdr,
    pub locator: CRelFileLocator,
}

#[repr(C, align(128))]
#[derive(Clone, Copy, Debug)]
pub struct CMcSlot {
    pub h: CMcSlotHdr,
    pub delta: CManifestEntryDelta,
}

#[repr(C)]
#[derive(Debug)]
pub struct CCombArena {
    pub pool: *mut c_void,
    pub slots: *mut u8,
    pub stride: usize,
}

pub type CMcPublishFn =
    unsafe extern "C" fn(*mut c_void, *const *const CManifestEntryDelta, u32) -> u64;

#[repr(C)]
#[derive(Debug)]
pub struct CMcAdapter {
    pub publish: CMcPublishFn,
    pub ctx: *mut c_void,
}

/// Queue index for `RelFileLocator` (`sift_mc_queue_index`).
#[inline]
pub const fn mc_queue_index(rel: &CRelFileLocator) -> usize {
    let key = ((rel.db_oid as u64) << 32) | (rel.spc_oid as u64);
    (sift_fmix64(sift_fold64(key, rel.rel_number as u64)) as usize) & (SIFT_MC_QUEUES - 1)
}

/// Checks whether two combiner slots belong to the same relation.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mc_same_relation(
    lead: *const CCombHdr,
    other: *const CCombHdr,
) -> bool {
    // SAFETY: combiner slots embed `CMcSlotHdr` at offset 0.
    unsafe {
        let a = &*lead.cast::<CMcSlotHdr>();
        let b = &*other.cast::<CMcSlotHdr>();
        a.locator == b.locator
    }
}

/// Extracts delta pointers for a combiner batch.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mc_extract_deltas(
    batch: *const *mut CCombHdr,
    n: u32,
    out_deltas: *mut *const CManifestEntryDelta,
) {
    let count = (n as usize).min(SIFT_MC_MAX_BATCH);
    for i in 0..count {
        // SAFETY: `batch[i]` points to a `CMcSlot` and `out_deltas` has capacity `SIFT_MC_MAX_BATCH`.
        unsafe {
            let slot = (*batch.add(i)).cast::<CMcSlot>();
            *out_deltas.add(i) = &raw const (*slot).delta;
        }
    }
}

/// Writes the published version back into every combiner slot in the batch.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mc_finish_batch(
    batch: *const *mut CCombHdr,
    n: u32,
    version: u64,
) {
    let count = (n as usize).min(SIFT_MC_MAX_BATCH);
    for i in 0..count {
        // SAFETY: `batch[i]` is a valid writable `CCombHdr`.
        unsafe {
            let hdr = *batch.add(i);
            (*hdr).result = 0;
            (*hdr).out = version;
        }
    }
}

/// Replaces `sift_mc_init` from `src/core/manifest_combiner.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mc_init(
    mc: *mut c_void,
    tranche_id: i32,
    mc_total_bytes: usize,
    queues_offset: usize,
    queue_stride: usize,
) {
    // SAFETY: caller provides cacheline-aligned `SiftManifestCommitCombiner` buffer.
    unsafe {
        core::ptr::write_bytes(mc.cast::<u8>(), 0, mc_total_bytes);
        sift_comb_pool_init(mc.cast());
        let qbase = mc.cast::<u8>().add(queues_offset);
        for i in 0..SIFT_MC_QUEUES {
            sift_comb_queue_init(qbase.add(i * queue_stride).cast::<c_void>(), tranche_id);
        }
    }
}

/// Fallible Rust core of `sift_mc_commit`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mc_commit(
    mc: *mut c_void,
    queues_offset: usize,
    queue_stride: usize,
    slots_offset: usize,
    rel: *const CRelFileLocator,
    delta: *const CManifestEntryDelta,
    publish: CMcPublishFn,
    ctx: *mut c_void,
    out_version: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rel` and `delta` are valid inputs; `mc` points to `SiftManifestCommitCombiner`.
    unsafe {
        let queue_idx = mc_queue_index(&*rel);
        let mut local: CMcSlot = core::mem::zeroed();
        local.h.locator = *rel;
        local.delta = *delta;
        let mut adapter = CMcAdapter { publish, ctx };
        let arena = CCombArena {
            pool: mc,
            slots: mc.cast::<u8>().add(slots_offset),
            stride: core::mem::size_of::<CMcSlot>(),
        };
        let queue = mc
            .cast::<u8>()
            .add(queues_offset + queue_idx * queue_stride)
            .cast::<c_void>();
        let st = sift_r3_host_mc_submit(
            &arena,
            queue,
            &mut adapter,
            &raw mut local.h.hdr,
            core::mem::size_of::<CMcSlot>(),
            err,
        );
        if st == SiftStatus::Ok {
            *out_version = local.h.hdr.out;
        }
        st
    }
}
