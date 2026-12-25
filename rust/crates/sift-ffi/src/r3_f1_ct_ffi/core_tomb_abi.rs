//! C-ABI struct mirrors and host hook declarations for `core_tomb_{runtime,verdict,iter,journal}.rs`.

use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
pub(crate) use crate::r3_f1_ct_ffi::f1_shims::{
    sift_f1c_rel_name, sift_f1lt_clog_committed_try, sift_f1lt_dir_segs, sift_f1lt_has_top_xid,
    sift_f1lt_hotm_destroy, sift_f1lt_hotm_enter_try, sift_f1lt_hotm_find,
    sift_f1lt_hotm_spill_try, sift_f1lt_read_tomb_hdr_try, sift_f1lt_read_tomb_page_try,
    sift_f1lt_regrow_huge_try, sift_f1lt_rel_nblocks_try, sift_f1lt_ring_slot, sift_f1lt_snap_info,
    sift_f1lt_snap_set_xmax, sift_f1lt_srun_active, sift_f1lt_srun_add_try,
    sift_f1lt_srun_cur_chunk_try, sift_f1lt_srun_cur_init_try, sift_f1lt_srun_cur_next_try,
    sift_f1lt_srun_cur_peek_try, sift_f1lt_srun_cur_seek_try, sift_f1lt_srun_range_try,
    sift_f1lt_sync_batch_assert_try, sift_f1lt_sync_batch_begin_try, sift_f1lt_sync_batch_end,
    sift_f1lt_sync_batch_grow_try, sift_f1lt_sync_mem_params, sift_f1lt_tomb_corrupt_try,
    sift_f1lt_tomb_table_count_try, sift_f1lt_vis_removable_try, sift_f1lt_xid_did_commit_try,
    sift_f1lt_xid_in_mvcc_snap, sift_f1lt_xid_in_progress_try, sift_f1lt_xid_is_current,
};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_maint::tomb_ops::{SIFT_TOMB_CAP, SIFT_TOMB_MEMO};

use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::core_tomb_write::CSiftTombChan;

/// C-ABI `SiftTombKeys` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTombKeys {
    pub lineage: u64,
    pub trim: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftTombKeys>() == 16);

/// C-ABI `SiftSortRunSet` matching `src/core/sortruns.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTombSortRunSet {
    pub cxt: *mut c_void,
    pub resowner: *mut c_void,
    pub recsz: u32,
    pub _pad: u32,
    pub runs: *mut c_void,
    pub nruns: u32,
    pub capruns: u32,
}

const _: () = assert!(size_of::<CTombSortRunSet>() == 40);

/// C-ABI `SiftSortRunCur` matching `src/core/sortruns.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTombSortRunCur {
    pub run: *const c_void,
    pub recsz: u32,
    pub _pad: u32,
    pub pos: u64,
    pub blkno: i64,
    pub blk: *mut u8,
}

const _: () = assert!(size_of::<CTombSortRunCur>() == 40);

/// C-ABI `SiftTombLog` matching `src/core/f1/tomb/tomb.h` (368 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombLog {
    pub cxt: *mut c_void,
    pub dir: *mut *mut c_void,
    pub spill: bool,
    pub _pad0: [u8; 7],
    pub append_gen: u64,
    pub append_tail: u32,
    pub _pad1: u32,
    pub generation: u64,
    pub hdr: u32,
    pub head: u32,
    pub dir_head: u32,
    pub dir_tail: u32,
    pub published: u64,
    pub journal_pages: *mut c_void,
    pub synced: u64,
    pub written: u64,
    pub last: u32,
    pub lastcnt: u32,
    pub chan: CSiftTombChan,
    pub keys: CSiftTombKeys,
    pub keys_cover: bool,
    pub _pad2: [u8; 3],
    pub seqbase: u32,
    pub followed: bool,
    pub _pad3: [u8; 7],
    pub ents: *mut CSiftTomb,
    pub nents: u32,
    pub capents: u32,
    pub recent: *mut CSiftTomb,
    pub nrecent: u32,
    pub caprecent: u32,
    pub dvecs: u64,
    pub dv_oldest: u32,
    pub _pad4: u32,
    pub foldable: u64,
    pub foldable_dv: u64,
    pub fold_due: bool,
    pub _pad5: [u8; 7],
    pub hotm: *mut c_void,
    pub run: *mut CSiftTomb,
    pub caprun: u32,
    pub _pad6: u32,
    pub spilled: CTombSortRunSet,
    pub hotspilled: CTombSortRunSet,
    pub found: *mut CSiftTomb,
    pub nfound: u32,
    pub capfound: u32,
    pub cleanup: [usize; 3],
}

const _: () = assert!(size_of::<CSiftTombLog>() == 368);
const _: () = assert!(offset_of!(CSiftTombLog, generation) == 40);
const _: () = assert!(offset_of!(CSiftTombLog, chan) == 104);
const _: () = assert!(offset_of!(CSiftTombLog, ents) == 152);
const _: () = assert!(offset_of!(CSiftTombLog, hotm) == 224);
const _: () = assert!(offset_of!(CSiftTombLog, spilled) == 248);
const _: () = assert!(offset_of!(CSiftTombLog, found) == 328);

/// C-ABI `SiftTombMemo` matching `src/core/f1/tomb/tomb.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombMemo {
    pub xid: [u32; SIFT_TOMB_MEMO],
    pub verdict: [u8; SIFT_TOMB_MEMO],
    pub ring: u32,
}

const _: () = assert!(size_of::<CSiftTombMemo>() == 24);

/// C-ABI `SiftTombWalk` matching `src/core/f1/tomb/tomb.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombWalk {
    pub t: *mut CSiftTombLog,
    pub cur: *mut CTombSortRunCur,
    pub i: u32,
    pub _pad0: u32,
    pub copy: CSiftTomb,
    pub heap: *mut u32,
    pub nheap: u32,
    pub _pad1: u32,
}

const _: () = assert!(size_of::<CSiftTombWalk>() == 72);
const _: () = assert!(offset_of!(CSiftTombWalk, copy) == 24);
const _: () = assert!(offset_of!(CSiftTombWalk, heap) == 56);

/// C-ABI `SiftTombKeyWalk` matching `src/core/f1/tomb/tomb.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombKeyWalk {
    pub t: *const CSiftTombLog,
    pub key: u64,
    pub stage: u32,
    pub _pad0: u32,
    pub cur: CTombSortRunCur,
    pub arr: *const CSiftTomb,
    pub n: u32,
    pub _pad1: u32,
}

const _: () = assert!(size_of::<CSiftTombKeyWalk>() == 80);

/// C-ABI `SiftTombEach` matching `src/core/f1/tomb/tomb.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombEach {
    pub t: *const CSiftTombLog,
    pub arrays: u32,
    pub run: u32,
    pub cur: CTombSortRunCur,
}

const _: () = assert!(size_of::<CSiftTombEach>() == 56);

/// C-ABI `SiftTombPageRead` matching `src/core/f1/tomb/int.h` (8136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombPageRead {
    pub next: u32,
    pub nent: u32,
    pub entries: [CSiftTomb; SIFT_TOMB_CAP],
}

const _: () = assert!(size_of::<CSiftTombPageRead>() == 8136);

/// C-ABI header info returned by `sift_f1lt_read_tomb_hdr_try`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTombHdrInfo {
    pub nentries: u64,
    pub head: u32,
    pub tail: u32,
    pub dir_head: u32,
    pub dir_tail: u32,
    pub chan: CSiftTombChan,
    pub keys: CSiftTombKeys,
    pub has_chan: bool,
    pub keys_cover: bool,
}

/// C-ABI `HotLink` matching `lane_tomb_pg.c` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHotLink {
    pub succ: u64,
    pub pred: u64,
}

#[inline]
pub(crate) unsafe fn sift_srun_reset(s: *mut CTombSortRunSet) {
    // SAFETY: caller upholds `sift_srun_reset` pointer contract.
    unsafe { crate::r3_core_ffi::sortruns::sift_srun_reset(s.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_dv_slots_of(e: *const CSiftTomb, avail: u32) -> u32 {
    // SAFETY: caller upholds `sift_dv_slots_of` pointer contract.
    unsafe { crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_slots_of(e.cast(), avail) }
}

#[inline]
pub(crate) unsafe fn sift_dv_decode(e: *const CSiftTomb, nslots: u32, r: *mut c_void) {
    // SAFETY: caller upholds `sift_dv_decode` pointer contract.
    unsafe { crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_decode(e.cast(), nslots, r.cast()) }
}
