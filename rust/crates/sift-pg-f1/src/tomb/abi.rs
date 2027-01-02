use crate::store::ops::Directory;
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::write::CSiftTombChan;
use core::mem::{offset_of, size_of};
use core::ptr::NonNull;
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
use super::runtime::TombArray;
/// C-ABI `SiftTombLog` matching `src/core/f1/tomb/tomb.h` (256 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTombLog {
    pub(super) cxt: Option<NonNull<sift_abi::HostMemCtx>>,
    pub(super) dir: Option<NonNull<Option<Directory>>>,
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
    pub(super) journal_pages: Option<NonNull<super::journal::JournalPages>>,
    pub(super) synced: u64,
    pub(super) written: u64,
    pub(super) last: u32,
    pub(super) lastcnt: u32,
    pub(crate) chan: CSiftTombChan,
    pub(crate) keys: CSiftTombKeys,
    pub(crate) keys_cover: bool,
    pub(super) _pad2: [u8; 3],
    pub(super) seqbase: u32,
    pub(super) followed: bool,
    pub(super) _pad3: [u8; 7],
    pub(super) ents: TombArray,
    pub(super) recent: TombArray,
    pub(crate) dvecs: u64,
    pub(crate) dv_oldest: u32,
    pub(super) _pad4: u32,
    pub(crate) foldable: u64,
    pub(crate) foldable_dv: u64,
    pub(crate) fold_due: bool,
    pub(super) _pad5: [u8; 7],
    pub(super) hotm: Option<NonNull<sift_pg_base::sys::pg::HTAB>>,
    pub(super) run: Option<NonNull<CSiftTomb>>,
    pub(super) caprun: u32,
    pub(super) _pad6: u32,
    pub(super) runs: super::runs::RunSlot,
}
const _: () = assert!(size_of::<CSiftTombLog>() == 256);
const _: () = assert!(offset_of!(CSiftTombLog, generation) == 40);
const _: () = assert!(offset_of!(CSiftTombLog, chan) == 104);
const _: () = assert!(offset_of!(CSiftTombLog, ents) == 152);
const _: () = assert!(offset_of!(CSiftTombLog, hotm) == 224);
const _: () = assert!(offset_of!(CSiftTombLog, run) == 232);
const _: () = assert!(offset_of!(CSiftTombLog, caprun) == 240);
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
    pub(super) fn context<'a>(&self) -> Result<&'a sift_abi::HostMemCtx, sift_host::SiftError> {
        self.cxt
            .map(|p| unsafe { p.as_ref() })
            .ok_or_else(|| sift_host::SiftError::invariant("missing tombstone context"))
    }
    pub(super) fn directory_slot(&self) -> Result<&core::cell::UnsafeCell<Option<Directory>>, sift_host::SiftError> {
        self.dir
            .map(|p| unsafe { p.cast().as_ref() })
            .ok_or_else(|| sift_host::SiftError::invariant("missing tombstone directory slot"))
    }

    pub(crate) fn has_deletions(&self) -> bool {
        self.dvecs != 0
    }
    pub(crate) fn record_write(&mut self) {
        self.written += 1;
    }
    pub(crate) fn enable_spill(&mut self) {
        self.spill = true;
    }
    #[cfg(feature = "testing")]
    pub fn chan_copy(&self) -> CSiftTombChan {
        self.chan
    }
    #[cfg(feature = "testing")]
    pub fn test_info(&self) -> (*mut core::ffi::c_void, *mut core::ffi::c_void, u64, u64, u64) {
        let ents = self.ents.entries();
        let recent = self.recent.entries();
        (
            if ents.is_empty() { core::ptr::null_mut() } else { ents.as_ptr().cast_mut().cast() },
            if recent.is_empty() { core::ptr::null_mut() } else { recent.as_ptr().cast_mut().cast() },
            ents.len() as u64,
            recent.len() as u64,
            self.generation,
        )
    }
}
