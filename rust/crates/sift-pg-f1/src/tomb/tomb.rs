pub use crate::abi::consts::SIFT_TOMB_UPDATE;
pub use crate::consts::{SIFT_TBL_SEG_TOMB, SIFT_TOMB_LOCK};
use crate::guard::opt_slice;
use crate::store::types::CSiftSegEntry;
use core::mem::size_of;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, AtomicU64};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_maint::tomb::TombExtra;
use sift_maint::tomb_alg::TombRec;
pub const SIFT_TOMB_HOT: u16 = 0x0001;
pub const SIFT_TOMB_ENTRY_BYTES: u64 = 64;
pub const SIFT_TOMB_PRESSURE_ENTRIES: u64 = (8_388_608u64 * 1024) / SIFT_TOMB_ENTRY_BYTES / 4;
pub const SIFT_TOMB_SYNC_ENTRIES: u64 = (8_388_608u64 * 1024) / SIFT_TOMB_ENTRY_BYTES;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_tomb_hot_probes: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_clog_horizon: AtomicI32 = AtomicI32::new(0);
pub use sift_abi::ffi::CSiftTomb;
const _: () = assert!(size_of::<CSiftTomb>() == 32);
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TombEntry(pub CSiftTomb);
#[inline]
pub(crate) fn as_tomb_slice(s: &[CSiftTomb]) -> &[TombEntry] {
    unsafe {
        {
            let ptr: *const TombEntry = s.as_ptr().cast();
            crate::guard::opt_slice(ptr, s.len())
        }
    }
}
#[inline]
pub(crate) fn as_tomb_slice_mut(s: &mut [CSiftTomb]) -> &mut [TombEntry] {
    unsafe {
        {
            let ptr: *mut TombEntry = s.as_mut_ptr().cast();
            crate::guard::opt_slice_mut(ptr, s.len())
        }
    }
}
impl TombRec for TombEntry {
    #[inline]
    fn tomb_key(&self) -> u64 {
        self.0.key
    }
    #[inline]
    fn tomb_seq(&self) -> u32 {
        self.0.seq
    }
    #[inline]
    fn tomb_xid(&self) -> u32 {
        self.0.xid
    }
    #[inline]
    fn tomb_kind(&self) -> u16 {
        self.0.kind
    }
}
impl TombExtra for TombEntry {
    #[inline]
    fn tomb_cid(&self) -> u32 {
        self.0.cid
    }
    #[inline]
    fn tomb_succ(&self) -> u64 {
        self.0.succ
    }
    #[inline]
    fn tomb_flags(&self) -> u16 {
        self.0.flags
    }
}
pub unsafe fn sift_tomb_is_seg(e: *const CSiftSegEntry) -> bool {
    unsafe { e.as_ref() }.is_some_and(|seg| {
        seg.kind != SiftSegKind::Immutable as u8 && (seg.flags & SIFT_TBL_SEG_TOMB) != 0
    })
}
pub fn sift_tomb_over(entries: u64) -> bool {
    entries > SIFT_TOMB_SYNC_ENTRIES
}
pub fn sift_tomb_pressure(entries: u64) -> bool {
    entries >= SIFT_TOMB_PRESSURE_ENTRIES
}
pub unsafe fn sift_rs_f1_tomb_fit_whole(
    ents: *const CSiftTomb,
    n: i32,
    room: i32,
    dv_slots_fn: unsafe extern "C" fn(*const CSiftTomb, u32) -> u32,
) -> i32 {
    unsafe {
        if n <= 0 || room <= 0 || ents.is_null() {
            return 0;
        }
        let s = opt_slice(ents, n.max(0) as usize);
        let (mut k, room_u) = (0usize, room as usize);
        loop {
            if k >= s.len() {
                break;
            }
            let len = if s[k].kind == 6 {
                dv_slots_fn(ents.add(k), (s.len() - k) as u32) as usize
            } else {
                1
            };
            if k + len > room_u {
                break;
            }
            k += len;
        }
        k as i32
    }
}
