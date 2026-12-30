use super::{CRelFileLocator, sift_fmix64, sift_fold64};
use crate::crt::host::leaf::op_rt::mc_submit;
pub(crate) use crate::crt::host::shm::sift_comb_queue_init;
use crate::shm::combiner::sift_comb_pool_init;
pub use crate::shm::combiner::{CCombArena, CCombHdr};
use core::ffi::c_void;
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
pub(crate) unsafe fn publish_batch(
    adapter: *const CMcAdapter,
    batch: *const *mut CCombHdr,
    n: u32,
) {
    unsafe {
        let CMcAdapter { publish, ctx } = *adapter;
        let count = (n as usize).min(SIFT_MC_MAX_BATCH);
        let mut deltas = [core::ptr::null(); SIFT_MC_MAX_BATCH];
        for (dst, &hdr) in deltas.iter_mut().zip(crate::guard::opt_slice(batch, count)) {
            *dst = &raw const (*hdr.cast::<CMcSlot>()).delta;
        }
        let version = publish(ctx, deltas.as_ptr(), count as u32);
        for &hdr in crate::guard::opt_slice(batch, count) {
            let hdr = &mut *hdr;
            hdr.result = 0;
            hdr.out = version;
        }
    }
}
pub(crate) unsafe fn sift_rs_r3_mc_init(
    mc: *mut u8,
    tranche_id: i32,
    mc_total_bytes: usize,
    queues_offset: usize,
    queue_stride: usize,
) {
    unsafe {
        sift_pg_base::zero::zero_slice(mc, mc_total_bytes);
        sift_comb_pool_init(mc.cast());
        let qbase = mc.add(queues_offset);
        for i in 0..SIFT_MC_QUEUES {
            sift_comb_queue_init(qbase.add(i * queue_stride).cast(), tranche_id);
        }
    }
}

pub(crate) unsafe fn sift_rs_r3_mc_commit(
    mc: *mut u8,
    queues_offset: usize,
    queue_stride: usize,
    slots_offset: usize,
    rel: *const CRelFileLocator,
    delta: *const CManifestEntryDelta,
    mut adapter: CMcAdapter,
) -> u64 {
    unsafe {
        let queue_idx = mc_queue_index(&*rel);
        let mut local: CMcSlot = FromZeros::new_zeroed();
        local.h.locator = *rel;
        local.delta = *delta;
        let arena = CCombArena {
            pool: mc.cast(),
            slots: mc.add(slots_offset),
            stride: core::mem::size_of::<CMcSlot>(),
        };
        let queue = mc.byte_add(queues_offset + queue_idx * queue_stride);
        mc_submit(
            &arena,
            queue,
            &mut adapter,
            &raw mut local.h.hdr,
            core::mem::size_of::<CMcSlot>(),
        );
        local.h.hdr.out
    }
}
