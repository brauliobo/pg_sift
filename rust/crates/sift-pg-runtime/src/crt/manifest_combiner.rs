use super::{CRelFileLocator, sift_fmix64, sift_fold64};
pub(crate) use crate::crt::host::runtime::sift_r3_host_mc_submit;
pub(crate) use crate::crt::host::shm::sift_comb_queue_init;
use crate::shm::combiner::sift_comb_pool_init;
pub use crate::shm::combiner::{CCombArena, CCombHdr};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub const SIFT_MC_QUEUES: usize = 512;
use crate::abi::consts::SIFT_MC_ENTRY_BYTES;
pub use crate::abi::consts::SIFT_MC_MAX_BATCH;
use crate::abi::consts::SIFT_MC_MAX_RELEASE;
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
#[derive(Debug)]
pub struct CMcSlotHdr {
    pub hdr: CCombHdr,
    pub locator: CRelFileLocator,
}
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CMcSlot {
    pub h: CMcSlotHdr,
    pub delta: CManifestEntryDelta,
}
sift_pg_base::from_zeros!(CMcSlot);
pub type CMcPublishFn =
    unsafe extern "C" fn(*mut c_void, *const *const CManifestEntryDelta, u32) -> u64;
#[repr(C)]
#[derive(Debug)]
pub struct CMcAdapter {
    pub publish: CMcPublishFn,
    pub ctx: *mut c_void,
}
#[inline]
pub const fn mc_queue_index(rel: &CRelFileLocator) -> usize {
    let key = ((rel.db_oid as u64) << 32) | (rel.spc_oid as u64);
    (sift_fmix64(sift_fold64(key, rel.rel_number as u64)) as usize) & (SIFT_MC_QUEUES - 1)
}
pub(crate) unsafe fn sift_rs_r3_mc_same_relation(
    lead: *const CCombHdr,
    other: *const CCombHdr,
) -> bool {
    unsafe {
        let a = &*lead.cast::<CMcSlotHdr>();
        let b = &*other.cast::<CMcSlotHdr>();
        a.locator == b.locator
    }
}
pub(crate) unsafe fn sift_rs_r3_mc_extract_deltas(
    batch: *const *mut CCombHdr,
    n: u32,
    out_deltas: *mut *const CManifestEntryDelta,
) {
    let count = (n as usize).min(SIFT_MC_MAX_BATCH);
    for i in 0..count {
        unsafe {
            let slot = (*batch.add(i)).cast::<CMcSlot>();
            *out_deltas.add(i) = &raw const (*slot).delta;
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_mc_finish_batch(batch: *const *mut CCombHdr, n: u32, version: u64) {
    let count = (n as usize).min(SIFT_MC_MAX_BATCH);
    for i in 0..count {
        unsafe {
            let hdr = *batch.add(i);
            (*hdr).result = 0;
            (*hdr).out = version;
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_mc_init(
    mc: *mut c_void,
    tranche_id: i32,
    mc_total_bytes: usize,
    queues_offset: usize,
    queue_stride: usize,
) {
    unsafe {
        core::ptr::write_bytes(mc.cast::<u8>(), 0, mc_total_bytes);
        sift_comb_pool_init(mc.cast());
        let qbase = mc.cast::<u8>().add(queues_offset);
        for i in 0..SIFT_MC_QUEUES {
            sift_comb_queue_init(qbase.add(i * queue_stride).cast::<c_void>(), tranche_id);
        }
    }
}
pub(crate) struct SiftRsR3McCommitArgs<'a0> {
    pub(crate) mc: *mut c_void,
    pub(crate) queues_offset: usize,
    pub(crate) queue_stride: usize,
    pub(crate) slots_offset: usize,
    pub(crate) rel: *const CRelFileLocator,
    pub(crate) delta: *const CManifestEntryDelta,
    pub(crate) publish: CMcPublishFn,
    pub(crate) ctx: *mut c_void,
    pub(crate) out_version: *mut u64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_r3_mc_commit(
    SiftRsR3McCommitArgs {
        mc,
        queues_offset,
        queue_stride,
        slots_offset,
        rel,
        delta,
        publish,
        ctx,
        out_version,
        err,
    }: SiftRsR3McCommitArgs<'_>,
) -> SiftStatus {
    unsafe {
        let queue_idx = mc_queue_index(&*rel);
        let mut local: CMcSlot = FromZeros::new_zeroed();
        local.h.locator = *rel;
        local.delta = *delta;
        let mut adapter = CMcAdapter { publish, ctx };
        let arena = CCombArena {
            pool: mc.cast(),
            slots: mc.cast::<u8>().add(slots_offset),
            stride: core::mem::size_of::<CMcSlot>(),
        };
        let queue = mc.byte_add(queues_offset + queue_idx * queue_stride);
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
