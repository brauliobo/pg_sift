//! Live C-ABI FFI exports for `KeyJournal` (`src/col/f2/journal*.c`),
//! small-part bin-packing (`src/col/f2/pack.c`), and tail relocation helpers
//! (`src/col/f2/tail*.c`), backed by `sift-f2-manifest::journal` & `sift-f2-wire`.

use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::journal::{
    SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_SLOTS, SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2,
    SiftKeyJrnlHeader, SiftKeyJrnlPageHdr,
};
use sift_f2_manifest::meta::MetaPage;
use sift_f2_wire::page::{PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_f2_wire::tags::{SIFT_PACKED_MAX_SLOTS, SiftPackedPageData};
use sift_host::{BlockNo, Host, SiftError};

use crate::c_host::CAbiHost;
use crate::ffi_guard;

use super::{page_mut, require_rel};

/// PostgreSQL on-disk key-journal generation constant (`KJ_GEN`).
const KJ_GEN: u64 = 1;
const SIFT_KJ_VER_MASK: u16 = 0x3FFF;
const SIFT_KJ_PAGE_HDR_SIZE: usize = 24;

const _: () = assert!(SIFT_PACKED_MAX_SLOTS == 16);
const _: () = assert!(SiftPackedPageData::WIRE_SIZE == 272);

#[inline]
const fn maxalign(v: u32) -> u32 {
    (v + 7) & !7
}

/// Direct C-ABI export replacing `sift_f2_journal_init_page` (`src/col/f2/journal.c`).
///
/// Formats a fresh `SIFT_PT_KEYJRNL` header or empty slot page with `KJ_GEN = 1`
/// and CRC32C seal.
///
/// # Safety
/// `page` must be a writable BLCKSZ buffer; `h` must point to a valid `SiftKeyJrnlHeader`.
pub unsafe extern "C" fn sift_f2_journal_init_page(
    page: *mut u8,
    h: *const SiftKeyJrnlHeader,
    header: bool,
) {
    // SAFETY: caller provides a writable BLCKSZ page and valid header.
    let (Ok(buf), Some(hdr)) = (
        unsafe { page_mut(page, "sift_f2_journal_init_page") },
        unsafe { h.as_ref() },
    ) else {
        return;
    };
    let mut pw = PageWriter::init(buf, SiftPageType::KeyJrnl, KJ_GEN, 0);
    if header {
        if pw.set_used(SIFT_KJ_HEADER_SIZE).is_ok() {
            let _ = hdr.encode(&mut pw.payload_area_mut()[..SIFT_KJ_HEADER_SIZE]);
            let _ = pw.seal();
        }
    } else if pw.set_used(SIFT_KJ_PAGE_HDR_SIZE).is_ok() {
        let slot_hdr = SiftKeyJrnlPageHdr {
            magic: SIFT_KJ_MAGIC,
            version: hdr.version,
            nrec: 0,
            crc32c: 0,
            trim: 0,
            lineage: hdr.lineage,
        };
        slot_hdr.encode(&mut pw.payload_area_mut()[..SIFT_KJ_PAGE_HDR_SIZE]);
        let _ = pw.seal();
    }
}

/// Live `sift_f2_journal_read_header` backed by `sift-f2-manifest::journal` + `CAbiHost`.
///
/// # Safety
/// `rel` must be valid; `out_hdr` and `out_present` writable; `err` null or writable.
pub(crate) unsafe fn sift_rs_journal_read_header(
    rel: *mut HostRel,
    out_hdr: *mut SiftKeyJrnlHeader,
    out_present: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_hdr.is_null() || out_present.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_journal_read_header: output pointers must not be null".to_owned(),
            });
        }
        let rel_h = require_rel(rel, "sift_rs_journal_read_header")?;
        let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
        let blk = BlockNo::new(meta.data.jrnl_blk);
        if !blk.is_valid() {
            // SAFETY: `out_present` checked non-null above.
            unsafe { *out_present = false };
            return Ok(());
        }
        let mut page = [0u8; sift_abi::SIFT_RS_BLCKSZ];
        CAbiHost.read_page(rel_h, blk.as_u32(), &mut page)?;
        let pr = PageReader::open(&page)?;
        pr.expect(SiftPageType::KeyJrnl, KJ_GEN, 0)?;
        pr.verify_sum()?;
        if pr.payload().len() != SIFT_KJ_HEADER_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {}: invalid key journal slot length.", blk.as_u32()),
                detail: String::new(),
            });
        }
        let hdr = SiftKeyJrnlHeader::decode(pr.payload())?;
        let ver = hdr.version & SIFT_KJ_VER_MASK;
        if hdr.magic != SIFT_KJ_MAGIC
            || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2)
        {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {}: the key journal page is damaged.", blk.as_u32()),
                detail: String::new(),
            });
        }
        if usize::from(hdr.nslots) != SIFT_KJ_SLOTS || hdr.lineage == 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "Block {}: the key journal header names {} record pages.",
                    blk.as_u32(),
                    hdr.nslots
                ),
                detail: String::new(),
            });
        }
        // SAFETY: `out_hdr` and `out_present` checked non-null above.
        unsafe {
            *out_hdr = hdr;
            *out_present = true;
        }
        Ok(())
    })
}

/// First-fit-decreasing (FFD) segment-tree bin packing for small parts
/// (`src/col/f2/pack.c:assign_bins`).
///
/// Given `lens[0..n]` (already sorted descending by length, matching `cand_len_desc`),
/// writes each item's assigned 0-based bin index into `out_bins[0..n]` and returns
/// the number of bins used.
///
/// # Safety
/// When `n > 0`, `lens` must hold `n` readable `u16`s and `out_bins` `n` writable `i32`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pack_assign_bins(
    lens: *const u16,
    n: i32,
    out_bins: *mut i32,
) -> i32 {
    if n <= 0 || lens.is_null() || out_bins.is_null() {
        return 0;
    }
    let count = n as usize;
    // SAFETY: caller guarantees `lens` holds `count` readable u16s.
    let len_slice = unsafe { slice::from_raw_parts(lens, count) };
    // SAFETY: caller guarantees `out_bins` holds `count` writable i32s.
    let bin_slice = unsafe { slice::from_raw_parts_mut(out_bins, count) };

    let leaves = count.next_power_of_two();
    let mut room = vec![0u32; 2 * leaves];
    let mut used = vec![0u32; count];
    let mut slot_cnt = vec![0usize; count];
    let mut nbins = 0usize;
    let payload_cap = SIFT_PAGE_PAYLOAD as u32;
    let hdr_size = SiftPackedPageData::WIRE_SIZE as u32;

    for (i, &len_u16) in len_slice.iter().enumerate() {
        let len = u32::from(len_u16);
        let b = if room[1] < len {
            let idx = nbins;
            nbins += 1;
            used[idx] = hdr_size;
            slot_cnt[idx] = 0;
            idx
        } else {
            let mut v = 1usize;
            while v < leaves {
                v = if room[v << 1] >= len {
                    v << 1
                } else {
                    (v << 1) | 1
                };
            }
            v - leaves
        };
        used[b] = maxalign(used[b]) + len;
        slot_cnt[b] += 1;
        bin_slice[i] = b as i32;

        let aligned = maxalign(used[b]);
        let rem = if slot_cnt[b] < SIFT_PACKED_MAX_SLOTS && aligned < payload_cap {
            payload_cap - aligned
        } else {
            0
        };
        let mut v = leaves + b;
        room[v] = rem;
        while v > 1 {
            room[v >> 1] = room[v].max(room[v ^ 1]);
            v >>= 1;
        }
    }
    nbins as i32
}
