pub(crate) use crate::store::shims::{
    sift_f1c_rel_name, sift_f1lt_dir_segs, sift_f1lt_hotm_destroy, sift_f1lt_hotm_enter_try, sift_f1lt_hotm_find,
    sift_f1lt_read_tomb_hdr_try, sift_f1lt_read_tomb_page_try, sift_f1lt_regrow_huge_try, sift_f1lt_rel_nblocks_try,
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
/// C-ABI `SiftTombLog` matching `src/core/f1/tomb/tomb.h` (256 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTombLog {
    pub cxt: *mut sift_abi::HostMemCtx,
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
    pub hotm: *mut sift_pg_base::sys::pg::HTAB,
    pub run: *mut CSiftTomb,
    pub caprun: u32,
    pub _pad6: u32,
    pub runs: *mut c_void,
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
