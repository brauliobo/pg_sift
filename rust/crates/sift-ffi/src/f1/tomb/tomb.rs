//! Thin C-ABI shim for `src/core/f1/tomb/{tomb.c, iter.c}`,
//! delegating sort/merge/search algorithms to `sift_maint::tomb_alg`.

use core::mem::size_of;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, AtomicU64};

use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_maint::tomb_alg::TombRec;
use sift_maint::tomb_ops::TombExtra;

use crate::f1::store::types::CSiftSegEntry;
use crate::guard::opt_slice;

pub use crate::abi::consts::SIFT_TOMB_UPDATE;
pub use crate::f1::consts::SIFT_TBL_SEG_TOMB;
pub use crate::f1::consts::SIFT_TOMB_LOCK;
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

/// C-ABI `SiftTomb` matching `src/core/f1/tomb/tomb.h` (32 bytes).
pub use sift_abi::ffi::CSiftTomb;

const _: () = assert!(size_of::<CSiftTomb>() == 32);

#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TombEntry(pub CSiftTomb);

#[inline]
pub(crate) fn as_tomb_slice(s: &[CSiftTomb]) -> &[TombEntry] {
    // SAFETY: `TombEntry` is `#[repr(transparent)]` over `CSiftTomb`.
    unsafe { core::slice::from_raw_parts(s.as_ptr().cast::<TombEntry>(), s.len()) }
}

#[inline]
pub(crate) fn as_tomb_slice_mut(s: &mut [CSiftTomb]) -> &mut [TombEntry] {
    // SAFETY: `TombEntry` is `#[repr(transparent)]` over `CSiftTomb`.
    unsafe { core::slice::from_raw_parts_mut(s.as_mut_ptr().cast::<TombEntry>(), s.len()) }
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

/// Direct C export: `sift_tomb_is_seg`.
///
/// # Safety
/// `e` must point to a valid `CSiftSegEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_is_seg(e: *const CSiftSegEntry) -> bool {
    // SAFETY: `e` is valid.
    unsafe { e.as_ref() }.is_some_and(|seg| {
        seg.kind != SiftSegKind::Immutable as u8 && (seg.flags & SIFT_TBL_SEG_TOMB) != 0
    })
}

/// Direct C export: `sift_tomb_over`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tomb_over(entries: u64) -> bool {
    entries > SIFT_TOMB_SYNC_ENTRIES
}

/// Direct C export: `sift_tomb_pressure`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tomb_pressure(entries: u64) -> bool {
    entries >= SIFT_TOMB_PRESSURE_ENTRIES
}

/// Counts entries in `ents[0..n]` that fit within `room` slots without splitting a DVEC record.
///
/// # Safety
/// `ents` must hold `n` readable `CSiftTomb` entries.
pub unsafe extern "C" fn sift_rs_f1_tomb_fit_whole(
    ents: *const CSiftTomb,
    n: i32,
    room: i32,
    dv_slots_fn: unsafe extern "C" fn(*const CSiftTomb, u32) -> u32,
) -> i32 {
    if n <= 0 || room <= 0 || ents.is_null() {
        return 0;
    }
    // SAFETY: `ents` holds `n` readable entries.
    let s = unsafe { opt_slice(ents, n as usize) };
    let mut k = 0usize;
    let room_u = room as usize;
    while k < s.len() {
        let len = if s[k].kind == 6 {
            // SAFETY: `ents.add(k)` has `n - k` readable entries.
            unsafe { dv_slots_fn(ents.add(k), (s.len() - k) as u32) as usize }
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
