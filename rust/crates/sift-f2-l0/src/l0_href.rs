//! Heap-reference L0 slab pages and reverse-linked chains (`src/col/f2/l0/href.{h,c}`).

use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::{
    BlockNo, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError, SiftPageValidator, XlogGuard,
};

use crate::l0_wire::{
    L0HeapRef, L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE,
    SIFT_L0_SLAB_ADAPT_MAX_PAGES, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_NOCRC_OPEN, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SHARD_DIR, seal_slab_page,
};
use crate::wire::{INVALID_BLOCK_NO, XidOracle, xid_is_normal};

/// Formats an empty reverse-linked heap-reference L0 slab page (`sift_l0_href_format`).
pub fn href_format_page(
    page: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
) -> Result<(), SiftError> {
    let flags = SIFT_L0_SLAB_REV | SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_NOCRC_OPEN;
    crate::l0_wire::format_slab_page_with_flags(
        page,
        generation,
        part_id,
        prev_blk,
        chain_pages,
        chain_rows,
        flags,
    )
}

/// Remaining reference slots on an href page (`sift_l0_href_room`).
pub fn href_page_room(page: &[u8; BLCKSZ]) -> Result<usize, SiftError> {
    let pr = PageReader::open(page)?;
    let hdr = L0SlabPageHeader::decode(pr.payload())?;
    if hdr.is_sealed() {
        return Ok(0);
    }
    Ok(SIFT_L0_HEAPREF_CAP.saturating_sub(usize::from(hdr.page_rows)))
}

/// Appends `refs` onto an open heap-reference page (`sift_l0_href_add`).
pub fn href_add_to_page<O: XidOracle + ?Sized>(
    page: &mut [u8; BLCKSZ],
    refs: &[L0HeapRef],
    oracle: &O,
) -> Result<(), SiftError> {
    if refs.is_empty() {
        return Ok(());
    }
    let mut pw = PageWriter::from_existing(page)?;
    let mut hdr = L0SlabPageHeader::decode(&pw.as_bytes()[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
    if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || (hdr.flags & SIFT_L0_SLAB_HEAPREF) == 0 {
        return Err(SiftError::Invariant {
            msg: "cannot append hrefs to non-open or non-href page".to_owned(),
        });
    }
    let cur = usize::from(hdr.page_rows);
    if cur + refs.len() > SIFT_L0_HEAPREF_CAP {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "href append {} exceeds room {}",
                refs.len(),
                SIFT_L0_HEAPREF_CAP - cur
            ),
        });
    }
    let mut raw = vec![0u8; refs.len() * SIFT_L0_HREF_WIRE_SIZE];
    for (i, &r) in refs.iter().enumerate() {
        if !r.is_valid() {
            return Err(SiftError::InvalidParam {
                msg: "invalid L0HeapRef (zero offset or reserved flags)".to_owned(),
            });
        }
        r.encode(&mut raw[i * SIFT_L0_HREF_WIRE_SIZE..(i + 1) * SIFT_L0_HREF_WIRE_SIZE]);
        if xid_is_normal(r.xmin) {
            hdr.widen_xid(oracle.full_xid(r.xmin));
        }
    }
    pw.write_payload_at(SIFT_L0_SLAB_HDR_SIZE + cur * SIFT_L0_HREF_WIRE_SIZE, &raw)?;
    hdr.page_rows = (cur + refs.len()) as u16;
    hdr.chain_rows = hdr.chain_rows.saturating_add(refs.len() as u32);
    let mut hbuf = [0u8; SIFT_L0_SLAB_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)
}

/// Seals a heap-reference page (`sift_l0_href_seal`).
pub fn href_seal_page(page: &mut [u8; BLCKSZ]) -> Result<u32, SiftError> {
    seal_slab_page(page)
}

/// Verifies a heap-reference slab page (`sift_l0_href_verify`) and decodes its references.
pub fn href_verify_and_read(
    page: &[u8; BLCKSZ],
) -> Result<(L0SlabPageHeader, Vec<L0HeapRef>), SiftError> {
    let pr = PageReader::open(page)?;
    if pr.page_type() != Some(SiftPageType::L0Slab) {
        return Err(corrupt("href page wrong SiftPageType"));
    }
    let pay = pr.payload();
    let hdr = L0SlabPageHeader::decode(pay)?;
    if hdr.magic != SIFT_L0_SLAB_MAGIC {
        return Err(corrupt("href page wrong magic"));
    }
    let req_mask = SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV | SIFT_L0_SLAB_SHARD_DIR;
    if (hdr.flags & req_mask) != (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV) {
        return Err(corrupt("page is not a reverse-chain heap-reference page"));
    }
    let nrows = usize::from(hdr.page_rows);
    let expect_used = SIFT_L0_SLAB_HDR_SIZE + nrows * SIFT_L0_HREF_WIRE_SIZE;
    if nrows > SIFT_L0_HEAPREF_CAP || pay.len() != expect_used {
        return Err(corrupt("href page pd_lower does not match page_rows"));
    }
    if hdr.is_sealed() {
        if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0 || !pr.sum_ok() {
            return Err(corrupt("sealed href page checksum mismatch"));
        }
    } else if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || hdr.crc32c != 0 {
        return Err(corrupt(
            "open href page missing NOCRC_OPEN or has nonzero crc",
        ));
    }
    let mut out = Vec::with_capacity(nrows);
    for i in 0..nrows {
        let off = SIFT_L0_SLAB_HDR_SIZE + i * SIFT_L0_HREF_WIRE_SIZE;
        let r = L0HeapRef::decode(&pay[off..off + SIFT_L0_HREF_WIRE_SIZE])?;
        if !r.is_valid() {
            return Err(corrupt("href entry has invalid ctid or reserved flags"));
        }
        out.push(r);
    }
    let _ = SIFT_PAGE_DATA_OFFSET;
    Ok((hdr, out))
}

/// Appends `refs` to a reverse-linked href chain (or creates a fresh chain if `tail == INVALID_BLOCK_NO`),
/// committing at most `MAX_GENERIC_XLOG_PAGES` (4) pages per WAL record (`sift_l0_href_chain_append`).
/// Returns `(new_tail, newly_allocated_blocks)`.
pub fn href_chain_append<H, F, O>(
    host: &H,
    rel: RelHandle,
    part_id: u32,
    mut tail: u32,
    refs: &[L0HeapRef],
    oracle: &O,
    mut alloc_page: F,
) -> Result<(u32, Vec<BlockNo>), SiftError>
where
    H: Host,
    F: FnMut() -> Result<(BlockNo, u64), SiftError>,
    O: XidOracle + ?Sized,
{
    let mut allocated = Vec::new();
    let mut offset = 0usize;

    while offset < refs.len() {
        if tail == INVALID_BLOCK_NO {
            let (blk, page_gen) = alloc_page()?;
            let mut tx = XlogGuard::start(host, rel)?;
            let slot = tx.register_full(blk)?;
            href_format_page(tx.page_mut(slot), page_gen, part_id, INVALID_BLOCK_NO, 1, 0)?;
            let take = (refs.len() - offset).min(SIFT_L0_HEAPREF_CAP);
            href_add_to_page(tx.page_mut(slot), &refs[offset..offset + take], oracle)?;
            let _ = tx.commit(&SiftPageValidator)?;
            tail = blk.as_u32();
            allocated.push(blk);
            offset += take;
            continue;
        }

        let mut cur_img = [0u8; BLCKSZ];
        host.read_page(rel, tail, &mut cur_img)?;
        let cur_hdr = L0SlabPageHeader::decode(PageReader::open(&cur_img)?.payload())?;
        let sealed = cur_hdr.is_sealed();
        let room = if sealed {
            0
        } else {
            SIFT_L0_HEAPREF_CAP.saturating_sub(usize::from(cur_hdr.page_rows))
        };
        let rem = refs.len() - offset;
        let max_new = MAX_GENERIC_XLOG_PAGES - usize::from(!sealed);
        let nfresh = if rem <= room {
            0
        } else {
            (rem - room).div_ceil(SIFT_L0_HEAPREF_CAP).min(max_new)
        };

        let mut fresh = Vec::with_capacity(nfresh);
        for _ in 0..nfresh {
            fresh.push(alloc_page()?);
        }

        let mut tx = XlogGuard::start(host, rel)?;
        let mut last_blk = tail;
        let mut prev_pages = cur_hdr.chain_pages;
        let mut prev_rows = cur_hdr.chain_rows;
        let mut prev_slot = None;

        if !sealed {
            let s = tx.register_delta(BlockNo::new(tail))?;
            let take = rem.min(room);
            if take > 0 {
                href_add_to_page(tx.page_mut(s), &refs[offset..offset + take], oracle)?;
                offset += take;
            }
            prev_slot = Some(s);
        }

        for &(nb, page_gen) in &fresh {
            if offset >= refs.len() {
                break;
            }
            if let Some(ps) = prev_slot {
                href_seal_page(tx.page_mut(ps))?;
                let p_hdr = L0SlabPageHeader::decode(&tx.page(ps)[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
                prev_pages = p_hdr.chain_pages;
                prev_rows = p_hdr.chain_rows;
            }
            let ns = tx.register_full(nb)?;
            href_format_page(
                tx.page_mut(ns),
                page_gen,
                part_id,
                last_blk,
                prev_pages.saturating_add(1),
                prev_rows,
            )?;
            let take = (refs.len() - offset).min(SIFT_L0_HEAPREF_CAP);
            href_add_to_page(tx.page_mut(ns), &refs[offset..offset + take], oracle)?;
            offset += take;
            last_blk = nb.as_u32();
            prev_slot = Some(ns);
            allocated.push(nb);
        }

        let _ = tx.commit(&SiftPageValidator)?;
        tail = last_blk;
    }

    Ok((tail, allocated))
}

/// Reads all heap references from a reverse-linked chain starting at `tail`, returned
/// oldest-first along with the visited page blocks (`sift_l0_href_chain_read`).
pub fn href_chain_read<H: Host>(
    host: &H,
    rel: RelHandle,
    tail: u32,
) -> Result<(Vec<L0HeapRef>, Vec<BlockNo>), SiftError> {
    let limit = (2 * SIFT_L0_SLAB_ADAPT_MAX_PAGES) as usize;
    let mut segs: Vec<(BlockNo, Vec<L0HeapRef>)> = Vec::new();
    let mut cur = tail;
    let mut page = [0u8; BLCKSZ];

    while cur != INVALID_BLOCK_NO {
        if segs.len() >= limit {
            return Err(corrupt("href chain exceeds adaptive page limit (cycle)"));
        }
        host.read_page(rel, cur, &mut page)?;
        let (hdr, refs) = href_verify_and_read(&page)?;
        segs.push((BlockNo::new(cur), refs));
        cur = hdr.link_blk;
    }

    segs.reverse();
    let mut all_refs = Vec::new();
    let mut pages = Vec::with_capacity(segs.len());
    for (blk, mut r) in segs {
        pages.push(blk);
        all_refs.append(&mut r);
    }
    Ok((all_refs, pages))
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_index(format!("sift l0 href: {msg}"))
}
