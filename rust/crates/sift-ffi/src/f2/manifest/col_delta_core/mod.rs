//! Live C-ABI cutover replacing `src/core/f2/col_delta/col_delta.c`.
//!
//! Policy admission, record encoding/decoding/validation, batch management,
//! page init/append/summary/check, chain append/read/free, MVCC judgement,
//! and per-transaction staging tables.

pub(crate) mod chain;
pub(crate) mod stage;

pub use chain::sift_col_delta_chain_free;

use crate::f2::manifest::col_delta_batch::sift_col_delta_batch_check;
use crate::f2::manifest::col_delta_batch::sift_col_delta_rec_rows;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::pg::FROZEN_XID;

use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_manifest::wire::SiftColDeltaAnchor;
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;

use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaBatch, CSiftColDeltaCol, CSiftColDeltaPatch, CSiftColDeltaTarget,
    SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_HAS_TAG, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KEY_ABSENT,
    SIFT_CDCOL_KIND_MASK, SIFT_CDENT_FLAG_BATCH, SIFT_CDENT_FLAG_DIRTY_SCOPE,
    SIFT_CDENT_FLAG_HAS_TIME0, SIFT_CDENT_FLAG_HAS_TIME1, SIFT_CDENT_FLAG_LEAF_ADDR,
    SIFT_CDENT_FLAG_NOOP, SIFT_CDENT_FLAG_SUBXID, SIFT_CDPG_LEAVES, SIFT_CELL_F8, SIFT_CELL_INT,
    SIFT_CELL_STR, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR, SIFT_COL_DELTA_MAX_COLS_PER_REC,
    SIFT_COL_DELTA_MAX_PAYLOAD, SIFT_COL_DELTA_MAX_REC_BYTES, SIFT_COL_DELTA_MAX_ROW_ORDINAL,
    align8, col_kind, get_varint32_n, get_varint64_n, hdr_tid, pack_col_flags, put_varint,
    unzigzag, varint_len, zigzag,
};

use super::{INVALID_BLOCK_NUMBER, SIFT_FIB64, internal_err, sift_tid_block_bit};

#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CDDIR_FLAT_PAGES;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_COL_DELTA_MAGIC;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_DELTA_MAX_PAGES;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_COL_DELTA_VERSION;
use crate::f2::manifest::common::SIFT_COL_DELTA_ANCHOR_MAGIC;
use crate::f2::manifest::common::SIFT_COL_DELTA_ANCHOR_VER;
use crate::f2::manifest::common::SIFT_COL_DELTA_MIN_LIVE_ATTRS;
pub(super) const SIFT_CDD_FLAG_HAS_BATCH: u16 = 1 << 1;
pub(super) const TOP_SUBTRANSACTION_ID: u32 = 1;
pub(super) const SIFT_CDPG_SEALED: u16 = 1 << 0;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CDPG_CHAIN_MASK;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDPG_DIRTY_SCOPE;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDPG_DIRTY_TIME0;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDPG_DIRTY_TIME1;
pub(super) const SIFT_CDPG_KNOWN: u16 = SIFT_CDPG_SEALED
    | SIFT_CDPG_DIRTY_TIME0
    | SIFT_CDPG_DIRTY_TIME1
    | SIFT_CDPG_LEAVES
    | SIFT_CDPG_DIRTY_SCOPE
    | SIFT_CDPG_CHAIN_MASK;

use crate::f2::manifest::common::SIFT_CDENT_FLAG_TAG_BYTE;
const SIFT_CDENT_KNOWN: u8 = SIFT_CDENT_FLAG_SUBXID
    | SIFT_CDENT_FLAG_NOOP
    | SIFT_CDENT_FLAG_HAS_TIME0
    | SIFT_CDENT_FLAG_HAS_TIME1
    | SIFT_CDENT_FLAG_LEAF_ADDR
    | SIFT_CDENT_FLAG_TAG_BYTE
    | SIFT_CDENT_FLAG_DIRTY_SCOPE;

const SIFT_CDCOL_FLAGS_KNOWN: u8 = SIFT_CDCOL_IS_NULL
    | SIFT_CDCOL_KIND_MASK
    | SIFT_CDCOL_HAS_TAG
    | SIFT_CDCOL_KEY_ABSENT
    | SIFT_CDCOL_GROUP_REPLACE;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDLA_DIRTY_SCOPE;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDLA_DIRTY_TIME0;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDLA_DIRTY_TIME1;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CDLA_TID_ONLY;
pub(super) use crate::f2::manifest::common::SIFT_CDLA_INDEXED_DIR;
const SIFT_CDLA_KNOWN: u16 = SIFT_CDLA_DIRTY_TIME0
    | SIFT_CDLA_DIRTY_TIME1
    | SIFT_CDLA_TID_ONLY
    | SIFT_CDLA_DIRTY_SCOPE
    | SIFT_CDLA_INDEXED_DIR;

use crate::f2::manifest::common::SIFT_CD_ATT_TID_REMAP;

// SiftColDeltaReason enum values
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CD_OK;
const SIFT_CD_DISABLED: c_int = 1;
const SIFT_CD_NARROW_TABLE: c_int = 2;
const SIFT_CD_NOT_IN_PART: c_int = 3;
const SIFT_CD_AFTER_TRIGGER: c_int = 4;
const SIFT_CD_INDEXED_COLUMN: c_int = 5;
const SIFT_CD_PROTECTED_COLUMN: c_int = 6;
const SIFT_CD_TOO_MANY_COLUMNS: c_int = 7;
const SIFT_CD_PAYLOAD_TOO_LARGE: c_int = 8;
const SIFT_CD_CHAIN_FULL: c_int = 9;

// PG TM_Result enum values
#[allow(unused_imports)]
pub(super) use crate::abi::consts::TM_BEING_MODIFIED;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::TM_OK;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::TM_SELF_MODIFIED;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::TM_UPDATED;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageData {
    pub magic: u32,
    pub flags: u16,
    pub nentries: u16,
    pub crc32c: u32,
    pub prev_blk: u32,
    pub version: u16,
    pub chain_pages: u16,
    pub chain_mask: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaPageData>() == 64);
pub(super) const SIFT_COL_DELTA_PAGE_ROOM: usize =
    SIFT_PAGE_PAYLOAD - size_of::<CSiftColDeltaPageData>();

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaColHdr {
    pub attnum: i16,
    pub flags: u8,
    pub pad: u8,
}

const _: () = assert!(size_of::<CSiftColDeltaColHdr>() == 4);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPolicyIn {
    pub live_attrs: c_int,
    pub row_in_part: bool,
    pub after_update_triggers: bool,
    pub nchanged: c_int,
    pub hits_index: bool,
    pub hits_protected: bool,
    pub payload_bytes: u32,
    pub chain_pages: u32,
    pub staged_pages: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaChain {
    pub npages: c_int,
    pub arena: *mut u8,
    pub blks: *mut u32,
    pub ndir: c_int,
    pub dir_blks: *mut u32,
    pub nchain: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaLast {
    pub found: bool,
    pub xid: u32,
    pub cid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaVerdict {
    pub result: c_int,
    pub xmax: u32,
    pub cmax: u32,
    pub acked: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCdPartBytes {
    pub part_id: u64,
    pub bytes: u64,
    pub used: bool,
}

const _: () = assert!(size_of::<CSiftCdPartBytes>() == 24);

pub(super) use super::fm_leaf::{
    sift_r3_cd_ops_judge_try, sift_r3_cd_reader_read_try, sift_r3_cd_writer_append_head_try,
    sift_r3_cd_writer_commit_anchor_try, sift_r3_cd_writer_dir_add_try,
    sift_r3_cd_writer_dir_data_head_try, sift_r3_cd_writer_dir_promote_try,
    sift_r3_cd_writer_new_page_try, sift_r3_cd_writer_reserve_gens_try,
    sift_r3_cddir_chain_read_try, sift_r3_col_delta_enabled,
};

#[inline]
pub(crate) const fn cd_part_bit(part_gen: u64) -> u64 {
    1u64 << (part_gen.wrapping_mul(SIFT_FIB64) >> 58)
}

#[inline]
pub(crate) const fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

#[inline]
const fn cd_chain_mask(bloom: u64) -> u32 {
    (bloom | (bloom >> 32)) as u32
}

#[inline]
const fn cd_prefix(h: &CSiftColDeltaPageData) -> u32 {
    if (h.flags & SIFT_CDPG_CHAIN_MASK) != 0 {
        h.chain_mask
    } else if h.chain_pages == 1 {
        cd_chain_mask(h.attnum_bloom)
    } else {
        u32::MAX
    }
}

#[inline]
const fn anchor_has_chain(a: &SiftColDeltaAnchor) -> bool {
    a.delta_head_blkno != INVALID_BLOCK_NUMBER
}

#[inline]
const fn anchor_sane(a: &SiftColDeltaAnchor) -> bool {
    a.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
        && a.version == SIFT_COL_DELTA_ANCHOR_VER
        && a.pad == 0
        && (a.flags & !SIFT_CDLA_KNOWN) == 0
        && if anchor_has_chain(a) {
            a.npages >= 1
        } else {
            a.npages == 0
        }
}

#[inline]
const fn anchor_flags_of(page_flags: u16) -> u16 {
    (if (page_flags & SIFT_CDPG_DIRTY_TIME0) != 0 {
        SIFT_CDLA_DIRTY_TIME0
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_TIME1) != 0 {
        SIFT_CDLA_DIRTY_TIME1
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_SCOPE) != 0 {
        SIFT_CDLA_DIRTY_SCOPE
    } else {
        0
    })
}

#[inline]
const fn fxid_max(a: u64, b: u64) -> u64 {
    if a == 0 || b > a { b } else { a }
}

#[inline]
const fn fxid_min(a: u64, b: u64) -> u64 {
    if a == 0 || b < a { b } else { a }
}

#[inline]
const fn xid_precedes_or_equals(id1: u32, id2: u32) -> bool {
    if id1 < FIRST_NORMAL_XID || id2 < FIRST_NORMAL_XID {
        return id1 <= id2;
    }
    (id1.wrapping_sub(id2) as i32) <= 0
}

#[inline]
pub(super) fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    let next_xid = next as u32;
    let next_epoch = (next >> 32) as u32;
    if xid < FIRST_NORMAL_XID {
        return u64::from(FROZEN_XID);
    }
    if xid_precedes_or_equals(xid, next_xid) {
        let mut epoch = next_epoch;
        if xid > next_xid {
            epoch = epoch.wrapping_sub(1);
        }
        return (u64::from(epoch) << 32) | u64::from(xid);
    }
    let epoch = next_epoch.wrapping_add(u32::from(xid < next_xid));
    (u64::from(epoch) << 32) | u64::from(xid)
}

#[inline]
fn value_bytes(c: &CSiftColDeltaCol) -> u32 {
    if c.cell.isnull {
        return 0;
    }
    if c.kind == SIFT_CELL_INT {
        return varint_len(zigzag(c.cell.i));
    }
    if c.kind == SIFT_CELL_F8 {
        return 8;
    }
    varint_len(u64::from(c.cell.slen)) + c.cell.slen
}

#[inline]
fn payload_bytes_slice(cols: &[CSiftColDeltaCol]) -> u32 {
    let mut n = 0u32;
    for c in cols {
        n = n.wrapping_add(size_of::<CSiftColDeltaColHdr>() as u32 + value_bytes(c));
    }
    n
}

#[inline]
fn rec_fits(cap: u32, flags: u8, cols: &[CSiftColDeltaCol]) -> u32 {
    let payload = payload_bytes_slice(cols);
    let rec_bytes = align8(size_of::<SiftColDeltaEntryHdr>() + payload as usize) as u32;
    let max_cols = if (flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 {
        SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR
    } else {
        SIFT_COL_DELTA_MAX_COLS_PER_REC
    };
    if payload as usize > SIFT_COL_DELTA_MAX_PAYLOAD
        || cols.len() > max_cols
        || rec_bytes > cap
        || rec_bytes as usize > SIFT_COL_DELTA_MAX_REC_BYTES
    {
        return 0;
    }
    rec_bytes
}

/// Direct C-ABI export replacing `sift_col_delta_admit`.
///
/// # Safety
/// `in_` must point to a valid `CSiftColDeltaPolicyIn`.
pub(crate) unsafe extern "C" fn sift_col_delta_admit(in_: *const CSiftColDeltaPolicyIn) -> c_int {
    // SAFETY: non-throwing C helper reading bool GUC/flag.
    if !unsafe { sift_r3_col_delta_enabled() } {
        return SIFT_CD_DISABLED;
    }
    // SAFETY: caller passes a valid `CSiftColDeltaPolicyIn` pointer.
    let p = unsafe { &*in_ };
    if p.live_attrs < SIFT_COL_DELTA_MIN_LIVE_ATTRS {
        return SIFT_CD_NARROW_TABLE;
    }
    if !p.row_in_part {
        return SIFT_CD_NOT_IN_PART;
    }
    if p.after_update_triggers {
        return SIFT_CD_AFTER_TRIGGER;
    }
    if p.hits_index {
        return SIFT_CD_INDEXED_COLUMN;
    }
    if p.hits_protected {
        return SIFT_CD_PROTECTED_COLUMN;
    }
    if p.nchanged as usize > SIFT_COL_DELTA_MAX_COLS_PER_REC {
        return SIFT_CD_TOO_MANY_COLUMNS;
    }
    if p.payload_bytes as usize > SIFT_COL_DELTA_MAX_PAYLOAD {
        return SIFT_CD_PAYLOAD_TOO_LARGE;
    }
    if p.chain_pages.wrapping_add(p.staged_pages) >= SIFT_COL_DELTA_MAX_PAGES {
        return SIFT_CD_CHAIN_FULL;
    }
    SIFT_CD_OK
}

/// Direct C-ABI export replacing `sift_col_delta_payload_bytes`.
///
/// # Safety
/// `cols` must point to `ncols` valid `CSiftColDeltaCol` entries when `ncols > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_payload_bytes(
    cols: *const CSiftColDeltaCol,
    ncols: c_int,
) -> u32 {
    if ncols <= 0 || cols.is_null() {
        return 0;
    }
    // SAFETY: caller passes `ncols` valid entries.
    let s = unsafe { slice::from_raw_parts(cols, ncols as usize) };
    payload_bytes_slice(s)
}

/// Direct C-ABI export replacing `sift_col_delta_encode`.
///
/// # Safety
/// `dst` must have `cap` writable bytes; `t` must be valid; `cols` valid for `ncols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_encode(
    dst: *mut u8,
    cap: u32,
    t: *const CSiftColDeltaTarget,
    xmin: u32,
    cid: u32,
    flags: u8,
    cols: *const CSiftColDeltaCol,
    ncols: c_int,
) -> u32 {
    let col_slice = if ncols <= 0 || cols.is_null() {
        &[]
    } else {
        // SAFETY: caller passes `ncols` valid `CSiftColDeltaCol` entries.
        unsafe { slice::from_raw_parts(cols, ncols as usize) }
    };
    let rec_bytes = rec_fits(cap, flags, col_slice);
    if rec_bytes == 0 {
        return 0;
    }
    // SAFETY: `t` is valid; `dst` has at least `rec_bytes <= cap` writable bytes.
    let target = unsafe { &*t };
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let buf = unsafe { slice::from_raw_parts_mut(dst, rec_bytes as usize) };
    buf.fill(0);
    let h = SiftColDeltaEntryHdr {
        part_gen: target.part_gen,
        granule_id: target.granule_id,
        tid_blk: (target.tid >> 16) as u32,
        tid_off: (target.tid & 0xFFFF) as u16,
        row_ordinal: target.row_ordinal,
        rec_bytes: rec_bytes as u16,
        ncols: ncols as u8,
        flags,
        xmin,
        cid,
    };
    // SAFETY: `SiftColDeltaEntryHdr` is `#[repr(C)]` POD of 32 bytes.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const h).cast::<u8>(),
            buf.as_mut_ptr(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
    }
    let mut pos = size_of::<SiftColDeltaEntryHdr>();
    for c in col_slice {
        let tag = if (flags & SIFT_CDENT_FLAG_TAG_BYTE) != 0 {
            c.cell.tag
        } else {
            0
        };
        let cflags = pack_col_flags(c.cell.isnull, c.kind)
            | if tag != 0 { SIFT_CDCOL_HAS_TAG } else { 0 }
            | if c.key_absent {
                SIFT_CDCOL_KEY_ABSENT
            } else {
                0
            }
            | if c.group_replace {
                SIFT_CDCOL_GROUP_REPLACE
            } else {
                0
            };
        let ch = CSiftColDeltaColHdr {
            attnum: c.attnum,
            flags: cflags,
            pad: tag,
        };
        // SAFETY: `pos + 4 <= rec_bytes` because `rec_fits` checked exact size.
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const ch).cast::<u8>(),
                buf.as_mut_ptr().add(pos),
                size_of::<CSiftColDeltaColHdr>(),
            );
        }
        pos += size_of::<CSiftColDeltaColHdr>();
        if !c.cell.isnull {
            if c.kind == SIFT_CELL_INT {
                put_varint(zigzag(c.cell.i), buf, &mut pos);
            } else if c.kind == SIFT_CELL_F8 {
                buf[pos..pos + 8].copy_from_slice(&c.cell.f.to_ne_bytes());
                pos += 8;
            } else {
                let slen = c.cell.slen as usize;
                put_varint(slen as u64, buf, &mut pos);
                if slen > 0 {
                    // SAFETY: `c.cell.s` has `slen` readable bytes; `pos + slen <= rec_bytes`.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            c.cell.s.cast::<u8>(),
                            buf.as_mut_ptr().add(pos),
                            slen,
                        );
                    }
                    pos += slen;
                }
            }
        }
    }
    rec_bytes
}

/// Direct C-ABI export replacing `sift_col_delta_decode_col`.
///
/// # Safety
/// `[p, end)` must be a valid readable byte range and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_decode_col(
    mut p: *const u8,
    end: *const u8,
    out: *mut CSiftColDeltaPatch,
) -> *const u8 {
    // SAFETY: caller provides valid `[p, end)` range.
    let avail = unsafe { end.offset_from(p) };
    if avail < size_of::<CSiftColDeltaColHdr>() as isize {
        return ptr::null();
    }
    let mut ch = CSiftColDeltaColHdr {
        attnum: 0,
        flags: 0,
        pad: 0,
    };
    // SAFETY: `avail >= 4`.
    unsafe {
        ptr::copy_nonoverlapping(
            p,
            (&raw mut ch).cast::<u8>(),
            size_of::<CSiftColDeltaColHdr>(),
        );
        p = p.add(size_of::<CSiftColDeltaColHdr>());
    }
    let kind = col_kind(ch.flags);
    if ch.attnum < 0
        || (ch.pad != 0) != ((ch.flags & SIFT_CDCOL_HAS_TAG) != 0)
        || (ch.flags & !SIFT_CDCOL_FLAGS_KNOWN) != 0
        || (kind != SIFT_CELL_INT && kind != SIFT_CELL_STR && kind != SIFT_CELL_F8)
        || ((ch.flags & SIFT_CDCOL_KEY_ABSENT) != 0 && (ch.flags & SIFT_CDCOL_IS_NULL) == 0)
        || ch.pad == SIFT_COLTAG_WIDE_BLOB
    {
        return ptr::null();
    }
    let mut patch = CSiftColDeltaPatch {
        row_ordinal: 0,
        attnum: ch.attnum,
        flags: ch.flags,
        tag: ch.pad,
        vlen: 0,
        val_bits: 0,
    };
    if (ch.flags & SIFT_CDCOL_IS_NULL) != 0 {
        // SAFETY: `out` is writable.
        unsafe { *out = patch };
        return p;
    }
    if kind == SIFT_CELL_INT {
        // SAFETY: `[p, end)` is valid.
        let Some((next, x)) = (unsafe { get_varint64_n(p, end) }) else {
            return ptr::null();
        };
        patch.val_bits = unzigzag(x) as u64;
        // SAFETY: `out` is writable.
        unsafe { *out = patch };
        return next;
    }
    if kind == SIFT_CELL_F8 {
        // SAFETY: `[p, end)` is valid.
        if unsafe { end.offset_from(p) } < 8 {
            return ptr::null();
        }
        let mut bits = [0u8; 8];
        // SAFETY: at least 8 bytes remain in `[p, end)`.
        unsafe {
            ptr::copy_nonoverlapping(p, bits.as_mut_ptr(), 8);
            p = p.add(8);
        }
        patch.val_bits = u64::from_ne_bytes(bits);
        // SAFETY: `out` is writable.
        unsafe { *out = patch };
        return p;
    }
    // SAFETY: `[p, end)` is valid.
    let Some((next, x)) = (unsafe { get_varint32_n(p, end) }) else {
        return ptr::null();
    };
    // SAFETY: `next <= end`.
    if x as usize > SIFT_COL_DELTA_MAX_PAYLOAD || (unsafe { end.offset_from(next) } as u64) < x {
        return ptr::null();
    }
    patch.vlen = x as u16;
    patch.val_bits = next as usize as u64;
    // SAFETY: `out` is writable.
    unsafe { *out = patch };
    // SAFETY: `x <= end - next`.
    unsafe { next.add(x as usize) }
}

#[inline]
fn bloom_of_hdr(b: &mut CSiftColDeltaBatch, h: &SiftColDeltaEntryHdr) {
    if b.part_gen_bloom == 0 {
        b.part_gen = h.part_gen;
        b.granule_lo = h.granule_id;
        b.granule_hi = h.granule_id;
    } else {
        b.part_gen = if b.part_gen == h.part_gen {
            h.part_gen
        } else {
            0
        };
        b.granule_lo = b.granule_lo.min(h.granule_id);
        b.granule_hi = b.granule_hi.max(h.granule_id);
    }
    b.part_gen_bloom |= cd_part_bit(h.part_gen);
    b.tid_bloom |= sift_tid_block_bit(hdr_tid(h));
    if (h.flags & SIFT_CDENT_FLAG_DIRTY_SCOPE) != 0 {
        b.page_flags |= SIFT_CDPG_DIRTY_SCOPE;
    }
    if (h.flags & SIFT_CDENT_FLAG_HAS_TIME0) != 0 {
        b.page_flags |= SIFT_CDPG_DIRTY_TIME0;
    }
    if (h.flags & SIFT_CDENT_FLAG_HAS_TIME1) != 0 {
        b.page_flags |= SIFT_CDPG_DIRTY_TIME1;
    }
}

#[inline]
fn bloom_of_col(b: &mut CSiftColDeltaBatch, col: &CSiftColDeltaPatch) {
    b.attnum_bloom |= cd_att_bit(col.attnum);
    if col.attnum == SIFT_CD_ATT_TID_REMAP {
        b.tid_bloom |= sift_tid_block_bit(col.val_bits);
    } else {
        b.page_flags |= SIFT_CDPG_LEAVES;
    }
}

unsafe fn check_batch(
    rec: *const u8,
    avail: u32,
    h: &SiftColDeltaEntryHdr,
    summary: *mut CSiftColDeltaBatch,
) -> *const c_char {
    // SAFETY: delegates to Rust `sift_col_delta_batch_check` on valid record slice.
    let why = unsafe { sift_col_delta_batch_check(rec, avail, summary) };
    if why.is_null() && !summary.is_null() {
        // SAFETY: `summary` is non-null writable.
        let s = unsafe { &mut *summary };
        bloom_of_hdr(s, h);
        s.dir_flags |= SIFT_CDD_FLAG_HAS_BATCH;
    }
    why
}

pub(super) unsafe fn record_check(
    rec: *const u8,
    avail: u32,
    summary: *mut CSiftColDeltaBatch,
) -> *const c_char {
    if (avail as usize) < size_of::<SiftColDeltaEntryHdr>() {
        return c"a record is shorter than its header".as_ptr();
    }
    let mut h = SiftColDeltaEntryHdr::default();
    // SAFETY: `avail >= 32`.
    unsafe {
        ptr::copy_nonoverlapping(
            rec,
            (&raw mut h).cast::<u8>(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
    }
    if (h.rec_bytes as usize) < size_of::<SiftColDeltaEntryHdr>()
        || (h.rec_bytes as usize) > SIFT_COL_DELTA_MAX_REC_BYTES
        || !h.rec_bytes.is_multiple_of(8)
    {
        return c"a record has a size the format does not allow".as_ptr();
    }
    if u32::from(h.rec_bytes) > avail {
        return c"a record runs past the bytes of its page".as_ptr();
    }
    if (h.flags & SIFT_CDENT_FLAG_BATCH) != 0 {
        // SAFETY: `rec` has `avail` readable bytes.
        return unsafe { check_batch(rec, avail, &h, summary) };
    }
    let max_cols = if (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 {
        SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR
    } else {
        SIFT_COL_DELTA_MAX_COLS_PER_REC
    };
    if (h.flags & !SIFT_CDENT_KNOWN) != 0
        || (h.ncols as usize) > max_cols
        || ((h.flags & SIFT_CDENT_FLAG_NOOP) != 0) != (h.ncols == 0)
    {
        return c"a record has flags or a column count the format does not allow".as_ptr();
    }
    if i64::from(h.row_ordinal) >= SIFT_COL_DELTA_MAX_ROW_ORDINAL || h.tid_off == 0 {
        return c"a record names a row the format does not have".as_ptr();
    }
    if !summary.is_null() {
        // SAFETY: `summary` is non-null writable.
        bloom_of_hdr(unsafe { &mut *summary }, &h);
    }
    let leaf_addr = (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0;
    // SAFETY: `rec_bytes <= avail`.
    let mut p = unsafe { rec.add(size_of::<SiftColDeltaEntryHdr>()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { rec.add(h.rec_bytes as usize) };
    let mut prev: i16 = -1;
    for _ in 0..h.ncols {
        let mut col = CSiftColDeltaPatch::default();
        // SAFETY: `[p, end)` is within the record.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut col) };
        if p.is_null() {
            return c"a column of a record is not one of the format".as_ptr();
        }
        let kind = col_kind(col.flags);
        if (col.attnum == SIFT_CD_ATT_TID_REMAP
            && (!leaf_addr || kind != SIFT_CELL_INT || (col.flags & SIFT_CDCOL_IS_NULL) != 0))
            || ((col.flags & SIFT_CDCOL_HAS_TAG) != 0 && (h.flags & SIFT_CDENT_FLAG_TAG_BYTE) == 0)
            || (((col.flags & (SIFT_CDCOL_KEY_ABSENT | SIFT_CDCOL_GROUP_REPLACE)) != 0)
                && !leaf_addr)
            || ((col.flags & SIFT_CDCOL_GROUP_REPLACE) != 0
                && (kind != SIFT_CELL_STR || (col.flags & SIFT_CDCOL_IS_NULL) != 0))
        {
            return c"a column of a record is of a kind its flags do not allow".as_ptr();
        }
        if col.attnum <= prev {
            return c"the columns of a record are not in ascending order of attribute".as_ptr();
        }
        if !summary.is_null() {
            // SAFETY: `summary` is non-null writable.
            bloom_of_col(unsafe { &mut *summary }, &col);
        }
        prev = col.attnum;
    }
    // SAFETY: `p <= end`.
    if unsafe { end.offset_from(p) } >= 8 {
        return c"a record has bytes past its columns".as_ptr();
    }
    while p < end {
        // SAFETY: `p < end`.
        if unsafe { *p } != 0 {
            return c"the padding of a record is not zero".as_ptr();
        }
        // SAFETY: advancing within `[p, end)`.
        p = unsafe { p.add(1) };
    }
    ptr::null()
}

/// Direct C-ABI export replacing `sift_col_delta_rec_check`.
///
/// # Safety
/// `rec` must point to `avail` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_rec_check(rec: *const u8, avail: u32) -> *const c_char {
    // SAFETY: caller provides valid `[rec, rec + avail)`.
    unsafe { record_check(rec, avail, ptr::null_mut()) }
}

pub(super) unsafe fn bloom_of_record(
    b: &mut CSiftColDeltaBatch,
    h: &SiftColDeltaEntryHdr,
    rec: *const u8,
) -> Result<(), SiftError> {
    if (h.flags & SIFT_CDENT_FLAG_BATCH) != 0 {
        // SAFETY: `rec` holds a validated record of `h.rec_bytes` bytes.
        let why = unsafe { check_batch(rec, u32::from(h.rec_bytes), h, b) };
        if !why.is_null() {
            // SAFETY: `why` is a static C string.
            let msg = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
            return Err(internal_err(format!("invalid column delta batch: {msg}")));
        }
        return Ok(());
    }
    bloom_of_hdr(b, h);
    // SAFETY: `rec` holds `h.rec_bytes` readable bytes.
    let mut p = unsafe { rec.add(size_of::<SiftColDeltaEntryHdr>()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { rec.add(h.rec_bytes as usize) };
    for _ in 0..h.ncols {
        let mut col = CSiftColDeltaPatch::default();
        // SAFETY: `[p, end)` is within the record.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut col) };
        if p.is_null() {
            return Err(internal_err(
                "a column delta record was added to a batch before it was checked",
            ));
        }
        bloom_of_col(b, &col);
    }
    Ok(())
}

#[inline]
pub(super) fn widen_xids(lo: &mut u64, hi: &mut u64, fx: u64) {
    if *lo == 0 || fx < *lo {
        *lo = fx;
    }
    *hi = fxid_max(*hi, fx);
}

pub(super) unsafe fn batch_note_record(
    b: &mut CSiftColDeltaBatch,
    next: u64,
    rec: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    b.nbytes = b.nbytes.wrapping_add(u32::from(h.rec_bytes));
    // SAFETY: `rec` is a valid column delta record.
    b.nentries = b
        .nentries
        .wrapping_add(unsafe { sift_col_delta_rec_rows(rec) } as u16);
    // SAFETY: `rec` has `h.rec_bytes` readable bytes.
    unsafe { bloom_of_record(b, h, rec)? };
    widen_xids(&mut b.min_xid, &mut b.max_xid, xid_fxid_at(next, h.xmin));
    Ok(())
}

#[inline]
pub(super) const fn empty_batch() -> CSiftColDeltaBatch {
    CSiftColDeltaBatch {
        bytes: ptr::null_mut(),
        nbytes: 0,
        cap: 0,
        nentries: 0,
        page_flags: 0,
        dir_flags: 0,
        part_gen: 0,
        granule_lo: 0,
        granule_hi: 0,
        min_xid: 0,
        max_xid: 0,
        part_gen_bloom: 0,
        attnum_bloom: 0,
        tid_bloom: 0,
    }
}

pub(super) unsafe fn batch_slice(
    b: &CSiftColDeltaBatch,
    mut off: u32,
    room: u32,
    next: u64,
) -> Result<CSiftColDeltaBatch, SiftError> {
    let mut part = empty_batch();
    // SAFETY: `off <= b.nbytes` within `b.bytes`.
    part.bytes = if b.bytes.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { b.bytes.add(off as usize) }
    };
    while off < b.nbytes {
        let mut h = SiftColDeltaEntryHdr::default();
        // SAFETY: `b.bytes + off` holds a valid record.
        let rec = unsafe { b.bytes.add(off as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                rec,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );
        }
        if part.nbytes + u32::from(h.rec_bytes) > room {
            break;
        }
        // SAFETY: `rec` is valid within `b.bytes`.
        unsafe { batch_note_record(&mut part, next, rec, &h)? };
        off += u32::from(h.rec_bytes);
    }
    Ok(part)
}
