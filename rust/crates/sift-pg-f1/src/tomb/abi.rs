pub(crate) use crate::store::shims::{
    sift_f1lt_dir_segs, sift_f1lt_hotm_destroy, sift_f1lt_hotm_enter_try, sift_f1lt_hotm_find,
    sift_f1lt_read_tomb_hdr_try, sift_f1lt_read_tomb_page_try, sift_f1lt_regrow_huge_try,
    sift_f1lt_sync_batch_assert_try, sift_f1lt_sync_batch_begin_try, sift_f1lt_sync_batch_end,
    sift_f1lt_sync_batch_grow_try, sift_f1lt_sync_mem_params, sift_f1lt_tomb_table_count_try,
};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::write::CSiftTombChan;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_maint::tomb::{SIFT_TOMB_CAP, SIFT_TOMB_MEMO};
/// C-ABI `SiftTombKeys` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTombKeys {
    pub lineage: u64,
    pub trim: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<CSiftTombKeys>() == 16);
#[repr(C)]
#[derive(Debug, Default)]
pub(super) struct TombArray {
    pub(super) ptr: *mut CSiftTomb,
    pub(super) len: u32,
    pub(super) cap: u32,
}
const _: () = assert!(size_of::<TombArray>() == 16);
/// C-ABI `SiftTombLog` matching `src/core/f1/tomb/tomb.h` (256 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTombLog {
    pub(super) cxt: *mut sift_abi::HostMemCtx,
    pub(crate) dir: *mut *mut c_void,
    pub(super) spill: bool,
    pub(super) _pad0: [u8; 7],
    pub(super) append_gen: u64,
    pub(super) append_tail: u32,
    pub(super) _pad1: u32,
    pub(crate) generation: u64,
    pub(super) hdr: u32,
    pub(super) head: u32,
    pub(super) dir_head: u32,
    pub(super) dir_tail: u32,
    pub(super) published: u64,
    pub(super) journal_pages: *mut c_void,
    pub(super) synced: u64,
    pub(super) written: u64,
    pub(super) last: u32,
    pub(super) lastcnt: u32,
    pub(super) chan: CSiftTombChan,
    pub(crate) keys: CSiftTombKeys,
    pub(crate) keys_cover: bool,
    pub(super) _pad2: [u8; 3],
    pub(super) seqbase: u32,
    pub(super) followed: bool,
    pub(super) _pad3: [u8; 7],
    pub(super) ents: TombArray,
    pub(super) recent: TombArray,
    pub(super) dvecs: u64,
    pub(super) dv_oldest: u32,
    pub(super) _pad4: u32,
    pub(super) foldable: u64,
    pub(super) foldable_dv: u64,
    pub(super) fold_due: bool,
    pub(super) _pad5: [u8; 7],
    pub(super) hotm: *mut sift_pg_base::sys::pg::HTAB,
    pub(super) run: *mut CSiftTomb,
    pub(super) caprun: u32,
    pub(super) _pad6: u32,
    pub(super) runs: super::runs::RunSlot,
}
const _: () = assert!(size_of::<CSiftTombLog>() == 256);
const _: () = assert!(offset_of!(CSiftTombLog, generation) == 40);
const _: () = assert!(offset_of!(CSiftTombLog, chan) == 104);
const _: () = assert!(offset_of!(CSiftTombLog, ents) == 152);
const _: () = assert!(offset_of!(CSiftTombLog, hotm) == 224);
const _: () = assert!(offset_of!(CSiftTombLog, runs) == 248);
/// C-ABI `SiftTombMemo` matching `src/core/f1/tomb/tomb.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombMemo {
    pub xid: [u32; SIFT_TOMB_MEMO],
    pub verdict: [u8; SIFT_TOMB_MEMO],
    pub ring: u32,
}
const _: () = assert!(size_of::<CSiftTombMemo>() == 24);
/// C-ABI `SiftTombPageRead` matching `src/core/f1/tomb/int.h` (8136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombPageRead {
    pub next: u32,
    pub nent: u32,
    pub entries: [CSiftTomb; SIFT_TOMB_CAP],
}
const _: () = assert!(size_of::<CSiftTombPageRead>() == 8136);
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
impl CSiftTombLog {
    pub(crate) fn record_write(&mut self) {
        self.written += 1;
    }
    pub(crate) fn enable_spill(&mut self) {
        self.spill = true;
    }
}
