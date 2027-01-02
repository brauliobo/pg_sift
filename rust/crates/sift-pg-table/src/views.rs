//! Borrowed boundary views over column-delta part maps, F2 granule buffers, partitions, and dicts.
//!
//! Each view validates null/length invariants once at the FFI boundary and exposes
//! safe Rust slices (`&'a [T]`) and `Option<&'a ...>` accessors.

use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::SiftCDictC;

#[cfg(feature = "host-pg")]
use core::ffi::c_int;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CSiftExtent, CSiftRowVer};
#[cfg(feature = "host-pg")]
use sift_pg_base::abi::sift_types::{CSiftColDeltaPatch, CSiftStrCell};
#[cfg(feature = "host-pg")]
use sift_pg_col::host::types::{CPartHeaderData, CSecDirEntry, CSiftPart};

#[cfg(feature = "host-pg")]
use crate::types::{CSiftColDeltaGranMap, CSiftColDeltaPartMap, CSiftF2GranuleBuf};

/// Borrowed view over a [`SiftCDictC`] columnar string dictionary.
#[derive(Copy, Clone, Debug)]
pub struct CDictView<'a> {
    pub raw: &'a SiftCDictC,
    pub off: &'a [u32],
    pub bytes: &'a [u8],
    pub slots: &'a [u64],
    pub sorted: &'a [u32],
}

impl<'a> CDictView<'a> {
    /// Constructs a borrowed view over `d`.
    ///
    /// # Safety
    /// `d.off` must be null or valid for `d.n + 1` elements; `d.bytes` must be null or valid
    /// for `d.nbytes` bytes; `d.slots` must be null or valid for `d.nslots` elements for `'a`.
    #[inline]
    pub unsafe fn from_ref(d: &'a SiftCDictC) -> Self {
        let off_len = if d.off.is_null() { 0 } else { (d.n as usize).saturating_add(1) };
        // SAFETY: caller guarantees `d.off`, `d.bytes`, `d.slots`, and `d.sorted` match their declared lengths.
        unsafe {
            Self {
                raw: d,
                off: opt_slice(d.off, off_len),
                bytes: opt_slice(d.bytes, d.nbytes as usize),
                slots: opt_slice(d.slots, d.nslots as usize),
                sorted: opt_slice(d.sorted, d.n as usize),
            }
        }
    }

    /// Returns the byte length of entry `code`, or `0` if out of bounds.
    #[inline]
    pub fn entry_len(&self, code: u32) -> u32 {
        let idx = code as usize;
        match (self.off.get(idx), self.off.get(idx + 1)) {
            (Some(&start), Some(&end)) => end.saturating_sub(start),
            _ => 0,
        }
    }

    /// Returns the byte slice of entry `code`, or an empty slice if out of bounds.
    #[inline]
    pub fn entry_bytes(&self, code: u32) -> &'a [u8] {
        let idx = code as usize;
        let (Some(&start), Some(&end)) = (self.off.get(idx), self.off.get(idx + 1)) else {
            return &[];
        };
        let (s, e) = (start as usize, end as usize);
        if e <= s { &[] } else { self.bytes.get(s..e).unwrap_or(&[]) }
    }
}

/// Borrowed view over a [`CSiftColDeltaPartMap`] partition delta map.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct ColDeltaPartView<'a> {
    pub raw: &'a CSiftColDeltaPartMap,
    pub part_gen: u64,
    pub dirty_attnum_bloom: u64,
    pub dirty_tid_bloom: u64,
    pub delta_cut: u64,
    pub ndirty_granules: u32,
    pub nlayers: c_int,
    pub bytes: usize,
    pub granule_dirty_bits: &'a [u64],
    pub grans: &'a [CSiftColDeltaGranMap],
    pub patches: &'a [CSiftColDeltaPatch],
    pub under: Option<&'a CSiftColDeltaPartMap>,
}

#[cfg(feature = "host-pg")]
impl<'a> ColDeltaPartView<'a> {
    /// Constructs a borrowed view over `pm`.
    ///
    /// # Safety
    /// All array pointers on `pm` must be null or valid for their declared lengths for `'a`.
    #[inline]
    pub unsafe fn from_ref(pm: &'a CSiftColDeltaPartMap) -> Self {
        let ngran = pm.ngranules as usize;
        let nwords = ngran.div_ceil(64);
        // SAFETY: caller guarantees all array pointers and `under` on `pm` are valid for `'a`.
        unsafe {
            Self {
                raw: pm,
                part_gen: pm.part_gen,
                dirty_attnum_bloom: pm.dirty_attnum_bloom,
                dirty_tid_bloom: pm.dirty_tid_bloom,
                delta_cut: pm.delta_cut,
                ndirty_granules: pm.ndirty_granules,
                nlayers: pm.nlayers,
                bytes: pm.bytes,
                granule_dirty_bits: opt_slice(pm.granule_dirty_bits, nwords),
                grans: opt_slice(pm.grans, ngran),
                patches: opt_slice(pm.patch_pool, pm.npatches as usize),
                under: pm.under.as_ref(),
            }
        }
    }

    /// Constructs a borrowed view from a nullable raw [`CSiftColDeltaPartMap`] pointer.
    ///
    /// # Safety
    /// If non-null, `pm` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(pm: *const CSiftColDeltaPartMap) -> Option<Self> {
        if pm.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `pm` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*pm) })
        }
    }
}

/// Borrowed view over a [`CSiftPart`] partition descriptor.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct PartView<'a> {
    pub raw: &'a CSiftPart,
    pub hdr: &'a CPartHeaderData,
    pub secdir: &'a [CSecDirEntry],
    pub extents: &'a [CSiftExtent],
    pub extlist_pages: &'a [u32],
    pub inline_payload: &'a [u8],
}

#[cfg(feature = "host-pg")]
impl<'a> PartView<'a> {
    /// Constructs a borrowed view over `part`.
    ///
    /// # Safety
    /// All slice pointers on `part` must be null or valid for their header/descriptor lengths for `'a`.
    #[inline]
    pub fn from_ref(part: &'a CSiftPart) -> Self {
        Self {
            raw: part,
            hdr: part.hdr(),
            secdir: part.secdir(),
            extents: part.extents(),
            extlist_pages: part.extlist_pages(),
            inline_payload: part.inline_payload().unwrap_or(&[]),
        }
    }

    /// Constructs a borrowed view from a nullable raw [`CSiftPart`] pointer.
    ///
    /// # Safety
    /// If non-null, `part` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(part: *const CSiftPart) -> Option<Self> {
        if part.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `part` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*part) })
        }
    }
}

/// Borrowed view over a [`CSiftF2GranuleBuf`] decoded granule scan buffer.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct TableScanView<'a> {
    pub raw: &'a CSiftF2GranuleBuf,
    pub granule_id: u32,
    pub nrows: usize,
    pub ncols: usize,
    pub tids: &'a [u64],
    pub vers: &'a [CSiftRowVer],
    pub col_decoded: &'a [bool],
    pub col_i: &'a [*mut i64],
    pub col_f: &'a [*mut f64],
    pub col_s: &'a [*mut CSiftStrCell],
    pub col_tag: &'a [*mut u8],
    pub col_isnull: &'a [*mut bool],
    pub tid_ht: &'a [u16],
}

#[cfg(feature = "host-pg")]
impl<'a> TableScanView<'a> {
    /// Constructs a borrowed view over `gb`.
    ///
    /// # Safety
    /// All column and row array pointers on `gb` must be null or valid for `nrows` / `ncols`
    /// (and `tid_ht_mask + 1` for `tid_ht`) for `'a`.
    #[inline]
    pub unsafe fn from_ref(gb: &'a CSiftF2GranuleBuf) -> Self {
        let nrows = usize::from(gb.nrows);
        let ncols = usize::from(gb.ncols);
        let ht_len =
            if gb.tid_ht.get().is_null() || gb.tid_ht_mask.get() == 0 { 0 } else { gb.tid_ht_mask.get() as usize + 1 };
        // SAFETY: caller guarantees all row, column, and hash-table array pointers on `gb` are valid for `'a`.
        unsafe {
            Self {
                raw: gb,
                granule_id: gb.granule_id,
                nrows,
                ncols,
                tids: opt_slice(gb.tids.get(), nrows),
                vers: opt_slice(gb.vers, nrows),
                col_decoded: opt_slice(gb.col_decoded, ncols),
                col_i: opt_slice(gb.col_i, ncols),
                col_f: opt_slice(gb.col_f, ncols),
                col_s: opt_slice(gb.col_s, ncols),
                col_tag: opt_slice(gb.col_tag, ncols),
                col_isnull: opt_slice(gb.col_isnull, ncols),
                tid_ht: opt_slice(gb.tid_ht.get(), ht_len),
            }
        }
    }

    /// Constructs a borrowed view from a nullable raw [`CSiftF2GranuleBuf`] pointer.
    ///
    /// # Safety
    /// If non-null, `gb` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(gb: *const CSiftF2GranuleBuf) -> Option<Self> {
        if gb.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `gb` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*gb) })
        }
    }

    /// Returns the decoded `CSiftStrCell` column slice for physical column `phys`, if allocated.
    ///
    /// # Safety
    /// If `self.col_s[phys]` is non-null, it must be valid for `self.nrows` elements for `'a`.
    #[inline]
    pub fn col_str(&self, phys: usize) -> Option<&'a [CSiftStrCell]> {
        let p = *self.col_s.get(phys)?;
        if p.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `p` is valid for `self.nrows`.
            Some(unsafe { opt_slice(p, self.nrows) })
        }
    }

    /// Returns the decoded null-bitmap column slice for physical column `phys`, if allocated.
    ///
    /// # Safety
    /// If `self.col_isnull[phys]` is non-null, it must be valid for `self.nrows` elements for `'a`.
    #[inline]
    pub fn col_isnull_slice(&self, phys: usize) -> Option<&'a [bool]> {
        let p = *self.col_isnull.get(phys)?;
        if p.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `p` is valid for `self.nrows`.
            Some(unsafe { opt_slice(p, self.nrows) })
        }
    }

    /// Returns the TID at row `row`, if present.
    #[inline]
    pub fn tid_at(&self, row: usize) -> Option<u64> {
        self.tids.get(row).copied()
    }
}
