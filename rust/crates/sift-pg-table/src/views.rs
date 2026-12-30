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
}

impl<'a> CDictView<'a> {
    /// Constructs a borrowed view over `d`.
    ///
    /// # Safety
    /// `d.off` must be null or valid for `d.n + 1` elements; `d.bytes` must be null or valid
    /// for `d.nbytes` bytes; `d.slots` must be null or valid for `d.nslots` elements for `'a`.
    #[inline]
    pub unsafe fn from_ref(d: &'a SiftCDictC) -> Self {
        let off_len = if d.off.is_null() {
            0
        } else {
            (d.n as usize).saturating_add(1)
        };
        Self {
            raw: d,
            // SAFETY: caller guarantees `d.off` is valid for `d.n + 1` entries.
            off: unsafe { opt_slice(d.off, off_len) },
            // SAFETY: caller guarantees `d.bytes` is valid for `d.nbytes` bytes.
            bytes: unsafe { opt_slice(d.bytes, d.nbytes as usize) },
            // SAFETY: caller guarantees `d.slots` is valid for `d.nslots` entries.
            slots: unsafe { opt_slice(d.slots, d.nslots as usize) },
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
        if e <= s {
            &[]
        } else {
            self.bytes.get(s..e).unwrap_or(&[])
        }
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
        Self {
            raw: pm,
            part_gen: pm.part_gen,
            dirty_attnum_bloom: pm.dirty_attnum_bloom,
            dirty_tid_bloom: pm.dirty_tid_bloom,
            delta_cut: pm.delta_cut,
            ndirty_granules: pm.ndirty_granules,
            nlayers: pm.nlayers,
            bytes: pm.bytes,
            // SAFETY: caller guarantees `granule_dirty_bits` has `ngran.div_ceil(64)` words.
            granule_dirty_bits: unsafe { opt_slice(pm.granule_dirty_bits, nwords) },
            // SAFETY: caller guarantees `grans` has `ngran` entries.
            grans: unsafe { opt_slice(pm.grans, ngran) },
            // SAFETY: caller guarantees `patch_pool` has `npatches` entries.
            patches: unsafe { opt_slice(pm.patch_pool, pm.npatches as usize) },
            // SAFETY: caller guarantees `under` is null or valid for `'a`.
            under: unsafe { pm.under.as_ref() },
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

    /// Returns `true` if `granule_id` is marked dirty in the bitmap.
    #[inline]
    pub fn is_granule_dirty(&self, granule_id: u32) -> bool {
        let g = granule_id as usize;
        self.granule_dirty_bits
            .get(g / 64)
            .is_some_and(|&w| ((w >> (g & 63)) & 1) != 0)
    }

    /// Returns `true` if any bit in `attnum_mask` intersects `dirty_attnum_bloom`.
    #[inline]
    pub fn has_dirty_attnum(&self, attnum_mask: u64) -> bool {
        (self.dirty_attnum_bloom & attnum_mask) != 0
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
    pub unsafe fn from_ref(part: &'a CSiftPart) -> Self {
        Self {
            raw: part,
            hdr: &part.hdr,
            // SAFETY: caller guarantees `secdir` is valid for `hdr.nsec`.
            secdir: unsafe { opt_slice(part.secdir, usize::from(part.hdr.nsec)) },
            // SAFETY: caller guarantees `extents` is valid for `hdr.total_extents`.
            extents: unsafe { opt_slice(part.extents, part.hdr.total_extents as usize) },
            // SAFETY: caller guarantees `extlist_pages` is valid for `nextlist_pages`.
            extlist_pages: unsafe {
                opt_slice(part.extlist_pages, part.nextlist_pages.max(0) as usize)
            },
            // SAFETY: caller guarantees `inline_payload` is valid for `inline_len`.
            inline_payload: unsafe {
                opt_slice(part.inline_payload.cast::<u8>(), part.inline_len as usize)
            },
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
        let ht_len = if gb.tid_ht.is_null() || gb.tid_ht_mask == 0 {
            0
        } else {
            (gb.tid_ht_mask as usize).saturating_add(1)
        };
        Self {
            raw: gb,
            granule_id: gb.granule_id,
            nrows,
            ncols,
            // SAFETY: caller guarantees `tids` is valid for `nrows` when non-null.
            tids: unsafe { opt_slice(gb.tids, nrows) },
            // SAFETY: caller guarantees `vers` is valid for `nrows` when non-null.
            vers: unsafe { opt_slice(gb.vers, nrows) },
            // SAFETY: caller guarantees `col_decoded` is valid for `ncols` when non-null.
            col_decoded: unsafe { opt_slice(gb.col_decoded, ncols) },
            // SAFETY: caller guarantees `col_i` is valid for `ncols` when non-null.
            col_i: unsafe { opt_slice(gb.col_i, ncols) },
            // SAFETY: caller guarantees `col_f` is valid for `ncols` when non-null.
            col_f: unsafe { opt_slice(gb.col_f, ncols) },
            // SAFETY: caller guarantees `col_s` is valid for `ncols` when non-null.
            col_s: unsafe { opt_slice(gb.col_s, ncols) },
            // SAFETY: caller guarantees `col_tag` is valid for `ncols` when non-null.
            col_tag: unsafe { opt_slice(gb.col_tag, ncols) },
            // SAFETY: caller guarantees `col_isnull` is valid for `ncols` when non-null.
            col_isnull: unsafe { opt_slice(gb.col_isnull, ncols) },
            // SAFETY: caller guarantees `tid_ht` is valid for `tid_ht_mask + 1` when non-null.
            tid_ht: unsafe { opt_slice(gb.tid_ht, ht_len) },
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

    /// Returns the decoded `i64` column slice for physical column `phys`, if allocated.
    ///
    /// # Safety
    /// If `self.col_i[phys]` is non-null, it must be valid for `self.nrows` elements for `'a`.
    #[inline]
    pub unsafe fn col_i64(&self, phys: usize) -> Option<&'a [i64]> {
        let p = *self.col_i.get(phys)?;
        if p.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `p` is valid for `self.nrows`.
            Some(unsafe { opt_slice(p, self.nrows) })
        }
    }

    /// Returns the decoded `f64` column slice for physical column `phys`, if allocated.
    ///
    /// # Safety
    /// If `self.col_f[phys]` is non-null, it must be valid for `self.nrows` elements for `'a`.
    #[inline]
    pub unsafe fn col_f64(&self, phys: usize) -> Option<&'a [f64]> {
        let p = *self.col_f.get(phys)?;
        if p.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `p` is valid for `self.nrows`.
            Some(unsafe { opt_slice(p, self.nrows) })
        }
    }

    /// Returns the decoded `CSiftStrCell` column slice for physical column `phys`, if allocated.
    ///
    /// # Safety
    /// If `self.col_s[phys]` is non-null, it must be valid for `self.nrows` elements for `'a`.
    #[inline]
    pub unsafe fn col_str(&self, phys: usize) -> Option<&'a [CSiftStrCell]> {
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
    pub unsafe fn col_isnull_slice(&self, phys: usize) -> Option<&'a [bool]> {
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
