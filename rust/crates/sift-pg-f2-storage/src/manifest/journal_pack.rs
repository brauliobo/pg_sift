use super::{page_mut, require_rel};
use crate::c::CAbiHost;
use sift_abi::HostRel;
use sift_f2_manifest::journal::{
    SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_SLOTS, SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2,
    SiftKeyJrnlHeader, SiftKeyJrnlPageHdr,
};
use sift_f2_manifest::meta::MetaPage;
use sift_f2_wire::page::{PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType};
use sift_f2_wire::tags::{SIFT_PACKED_MAX_SLOTS, SiftPackedPageData};
use sift_host::{BlockNo, Host, SiftError};
const KJ_GEN: u64 = 1;
const SIFT_KJ_VER_MASK: u16 = 0x3FFF;
const SIFT_KJ_PAGE_HDR_SIZE: usize = 24;
const _: () = assert!(SIFT_PACKED_MAX_SLOTS == 16);
const _: () = assert!(SiftPackedPageData::WIRE_SIZE == 272);
#[inline]
const fn maxalign(v: u32) -> u32 {
    (v + 7) & !7
}
pub unsafe fn sift_f2_journal_init_page(page: *mut u8, h: *const SiftKeyJrnlHeader, header: bool) {
    unsafe {
        let (Ok(buf), Some(hdr)) = (page_mut(page, "sift_f2_journal_init_page"), h.as_ref()) else {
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
}
pub(crate) fn sift_rs_journal_read_header(
    rel: *mut HostRel,
    out_hdr: &mut SiftKeyJrnlHeader,
    out_present: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let rel_h = require_rel(rel, "sift_rs_journal_read_header")?;
    let meta = MetaPage::read(&CAbiHost, rel_h, None, false)?;
    let blk = BlockNo::new(meta.data.jrnl_blk);
    if !blk.is_valid() {
        *out_present = false;
        return Ok(());
    }
    let mut page = [0u8; sift_abi::SIFT_RS_BLCKSZ];
    CAbiHost.read_page(rel_h, blk.as_u32(), &mut page)?;
    let pr = PageReader::open(&page)?;
    pr.check_header(SiftPageType::KeyJrnl, KJ_GEN, 0)?;
    pr.verify_sum()?;
    if pr.payload().len() != SIFT_KJ_HEADER_SIZE {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: invalid key journal slot length.",
            blk.as_u32()
        )));
    }
    let hdr = SiftKeyJrnlHeader::decode(pr.payload())?;
    let ver = hdr.version & SIFT_KJ_VER_MASK;
    if hdr.magic != SIFT_KJ_MAGIC || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2) {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: the key journal page is damaged.",
            blk.as_u32()
        )));
    }
    if usize::from(hdr.nslots) != SIFT_KJ_SLOTS || hdr.lineage == 0 {
        return Err(SiftError::corrupt_index(format!(
            "Block {}: the key journal header names {} record pages.",
            blk.as_u32(),
            hdr.nslots
        )));
    }
    *out_hdr = hdr;
    *out_present = true;
    Ok(())
}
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
    let (len_slice, bin_slice) = unsafe {
        (
            sift_pg_base::guard::opt_slice(lens, count),
            sift_pg_base::guard::opt_slice_mut(out_bins, count),
        )
    };
    let leaves = count.next_power_of_two();
    let mut room = vec![0u32; 2 * leaves];
    let mut used = vec![0u32; count];
    let mut slot_cnt = vec![0usize; count];
    let (mut nbins, payload_cap) = (0usize, SIFT_PAGE_PAYLOAD as u32);
    let hdr_size = SiftPackedPageData::WIRE_SIZE as u32;
    for (bin_slot, &len_u16) in bin_slice.iter_mut().zip(len_slice.iter()) {
        let len = u32::from(len_u16);
        let b = if room.get(1).copied().unwrap_or(0) < len {
            let idx = nbins;
            nbins += 1;
            if let Some(u) = used.get_mut(idx) {
                *u = hdr_size;
            }
            if let Some(sc) = slot_cnt.get_mut(idx) {
                *sc = 0;
            }
            idx
        } else {
            let mut v = 1usize;
            for _ in 0..leaves.trailing_zeros() {
                v = if room.get(v << 1).copied().unwrap_or(0) >= len {
                    v << 1
                } else {
                    (v << 1) | 1
                };
            }
            v - leaves
        };
        let aligned = if let Some(u) = used.get_mut(b) {
            *u = maxalign(*u) + len;
            maxalign(*u)
        } else {
            payload_cap
        };
        let cur_slots = if let Some(sc) = slot_cnt.get_mut(b) {
            *sc += 1;
            *sc
        } else {
            SIFT_PACKED_MAX_SLOTS
        };
        *bin_slot = b as i32;
        let rem = if cur_slots < SIFT_PACKED_MAX_SLOTS && aligned < payload_cap {
            payload_cap - aligned
        } else {
            0
        };
        let mut v = leaves + b;
        if let Some(rv) = room.get_mut(v) {
            *rv = rem;
        }
        while v > 1 {
            let cur = room.get(v).copied().unwrap_or(0);
            let sib = room.get(v ^ 1).copied().unwrap_or(0);
            if let Some(parent) = room.get_mut(v >> 1) {
                *parent = cur.max(sib);
            }
            v >>= 1;
        }
    }
    nbins as i32
}
