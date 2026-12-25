//! Wide blob spilling and reclamation (`src/table/f2/blob.{h,c}`).
//!
//! Values larger than [`SIFT_TBL_WIDE_THRESHOLD`] (4 KiB, up to 1 GiB) stay raw
//! in stage memory under [`SIFT_COLTAG_WIDE_RAW`] and spill into FSM-allocated
//! extents (or inline inside [`BlobRef`] when LZ4 compresses them down to
//! `<= SIFT_TBL_WIDE_THRESHOLD`) when a stage flushes, turning the cell tag into
//! [`SIFT_COLTAG_WIDE_BLOB`].

use core::mem::{offset_of, size_of};
use sift_abi::bytes::put_u16_at;
use sift_abi::bytes::put_u32_at;
use sift_abi::bytes::put_u64_at;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_l0::{ColValues, RowBuf};
use sift_f2_part::SiftExtent;
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SIFT_PART_ID_ANY, SiftPageType, crc32c,
};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, CommitProof, Host, RelHandle, SiftError,
    SiftPageValidator, XlogGuard,
};

/// Threshold above which a value spills into a wide blob (`4 KiB`, matches `SIFT_F2_WIDE_THRESHOLD`).
pub const SIFT_TBL_WIDE_THRESHOLD: usize = 4096;
/// Magic word of `SiftTblBlobRef` (`"BLOB"`).
pub const SIFT_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;
/// Maximum wide blob size (`MaxAllocSize`, ~1 GiB).
pub const SIFT_TBL_BLOB_MAX: usize = 0x3FFF_FFFF;

/// Cell tag marking a persisted wide-blob reference (`0xFE`).
pub use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
/// Cell tag marking an in-memory staged raw wide value (`0xFD`).
pub const SIFT_COLTAG_WIDE_RAW: u8 = 0xFD;

/// Stored bytes are LZ4-compressed.
pub const SIFT_BLOB_FLAG_LZ4: u16 = 1 << 0;
/// Stored bytes follow the 32-byte header inline (no extents allocated).
pub const SIFT_BLOB_FLAG_INLINE: u16 = 1 << 1;
const SIFT_BLOB_FLAGS_KNOWN: u16 = SIFT_BLOB_FLAG_LZ4 | SIFT_BLOB_FLAG_INLINE;

/// 32-byte wire header of `SiftTblBlobRef`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTblBlobRefHdr {
    pub magic: u32,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub flags: u16,
    pub nextents: u16,
    pub pad: u32,
    pub generation: u64,
}

const _: () = assert!(size_of::<SiftTblBlobRefHdr>() == 32);
const _: () = assert!(offset_of!(SiftTblBlobRefHdr, generation) == 24);

/// Wire size of `SiftTblBlobRefHdr`.
pub const BLOB_REF_HDR_SIZE: usize = 32;
/// Wire size of one `SiftExtent` entry (`start: u32, nblocks: u32`).
pub const BLOB_EXTENT_SIZE: usize = 8;

/// Decoded wide-blob reference (`SiftTblBlobRef`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlobRef {
    pub hdr: SiftTblBlobRefHdr,
    pub extents: Vec<SiftExtent>,
    pub inline_bytes: Vec<u8>,
}

impl BlobRef {
    /// Serializes this blob reference into wire bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = if (self.hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
            Vec::with_capacity(BLOB_REF_HDR_SIZE + self.inline_bytes.len())
        } else {
            Vec::with_capacity(BLOB_REF_HDR_SIZE + self.extents.len() * BLOB_EXTENT_SIZE)
        };
        let mut hdr = [0u8; BLOB_REF_HDR_SIZE];
        put_u32_at(&mut hdr, 0, self.hdr.magic);
        put_u32_at(&mut hdr, 4, self.hdr.raw_len);
        put_u32_at(&mut hdr, 8, self.hdr.stored_len);
        put_u32_at(&mut hdr, 12, self.hdr.crc32c);
        put_u16_at(&mut hdr, 16, self.hdr.flags);
        put_u16_at(&mut hdr, 18, self.hdr.nextents);
        put_u32_at(&mut hdr, 20, self.hdr.pad);
        put_u64_at(&mut hdr, 24, self.hdr.generation);
        out.extend_from_slice(&hdr);

        if (self.hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
            out.extend_from_slice(&self.inline_bytes);
        } else {
            for ext in &self.extents {
                out.extend_from_slice(&ext.start.to_le_bytes());
                out.extend_from_slice(&ext.nblocks.to_le_bytes());
            }
        }
        out
    }

    /// Decodes and validates a wire `SiftTblBlobRef`.
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < BLOB_REF_HDR_SIZE {
            return Err(crate::corrupt_data("wide blob ref header truncated"));
        }
        let hdr = SiftTblBlobRefHdr {
            magic: u32_at(bytes, 0),
            raw_len: u32_at(bytes, 4),
            stored_len: u32_at(bytes, 8),
            crc32c: u32_at(bytes, 12),
            flags: u16_at(bytes, 16),
            nextents: u16_at(bytes, 18),
            pad: u32_at(bytes, 20),
            generation: u64_at(bytes, 24),
        };
        if hdr.magic != SIFT_TBL_BLOB_MAGIC {
            return Err(crate::corrupt_data(format!(
                "wide blob ref bad magic 0x{:08x}",
                hdr.magic
            )));
        }
        if (hdr.flags & !SIFT_BLOB_FLAGS_KNOWN) != 0 || hdr.pad != 0 {
            return Err(crate::corrupt_data("wide blob ref unknown flags or pad"));
        }
        if (hdr.raw_len as usize) > SIFT_TBL_BLOB_MAX
            || (hdr.stored_len as usize) > SIFT_TBL_BLOB_MAX
        {
            return Err(crate::corrupt_data("wide blob ref length exceeds max"));
        }

        if (hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
            if hdr.nextents != 0 {
                return Err(crate::corrupt_data("inline wide blob ref has extents"));
            }
            let expected = BLOB_REF_HDR_SIZE + hdr.stored_len as usize;
            if bytes.len() != expected {
                return Err(crate::corrupt_data("inline wide blob ref length mismatch"));
            }
            return Ok(Self {
                hdr,
                extents: Vec::new(),
                inline_bytes: bytes[BLOB_REF_HDR_SIZE..expected].to_vec(),
            });
        }

        let expected = BLOB_REF_HDR_SIZE + usize::from(hdr.nextents) * BLOB_EXTENT_SIZE;
        if bytes.len() != expected || hdr.nextents == 0 {
            return Err(crate::corrupt_data(
                "external wide blob ref extent mismatch",
            ));
        }
        let mut extents = Vec::with_capacity(usize::from(hdr.nextents));
        for i in 0..usize::from(hdr.nextents) {
            let off = BLOB_REF_HDR_SIZE + i * BLOB_EXTENT_SIZE;
            extents.push(SiftExtent {
                start: u32_at(bytes, off),
                nblocks: u32_at(bytes, off + 4),
            });
        }
        Ok(Self {
            hdr,
            extents,
            inline_bytes: Vec::new(),
        })
    }
}

/// Spills a single raw wide value into either an inline `BlobRef` (if LZ4 shrinks
/// it to `<= SIFT_TBL_WIDE_THRESHOLD`) or FSM-allocated `SiftPageType::Data`
/// extents, returning `(encoded_ref, allocated_extents)`.
#[allow(clippy::too_many_arguments)]
pub fn spill_blob<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    generation: u64,
    raw: &[u8],
) -> Result<(Vec<u8>, Vec<SiftExtent>), SiftError> {
    if raw.len() > SIFT_TBL_BLOB_MAX {
        return Err(SiftError::limit(
            "wide blob exceeds 1 GiB maximum",
            "Split values larger than 1 GiB across multiple rows.",
        ));
    }

    let mut flags = 0u16;
    let compressed_buf: Vec<u8>;
    let stored: &[u8] = {
        let cap = raw.len().saturating_add(raw.len() / 255).saturating_add(16);
        let mut dst = vec![0u8; cap];
        match host.lz4_compress(raw, &mut dst) {
            Ok(clen) if clen > 0 && clen < raw.len() => {
                dst.truncate(clen);
                compressed_buf = dst;
                flags |= SIFT_BLOB_FLAG_LZ4;
                &compressed_buf
            }
            _ => raw,
        }
    };

    let crc = crc32c(stored);
    if stored.len() <= SIFT_TBL_WIDE_THRESHOLD {
        flags |= SIFT_BLOB_FLAG_INLINE;
        let bref = BlobRef {
            hdr: SiftTblBlobRefHdr {
                magic: SIFT_TBL_BLOB_MAGIC,
                raw_len: raw.len() as u32,
                stored_len: stored.len() as u32,
                crc32c: crc,
                flags,
                nextents: 0,
                pad: 0,
                generation,
            },
            extents: Vec::new(),
            inline_bytes: stored.to_vec(),
        };
        return Ok((bref.encode(), Vec::new()));
    }

    let npages = stored.len().div_ceil(SIFT_PAGE_PAYLOAD) as u32;
    let mut allocs: Vec<AllocatedExtent> = Vec::new();
    let mut extents = Vec::new();
    let mut remaining_pages = npages;
    while remaining_pages > 0 {
        let want = remaining_pages.min(1024);
        let alloc = fsm.alloc_extent(want, horizons)?;
        extents.push(SiftExtent {
            start: alloc.start().as_u32(),
            nblocks: alloc.nblocks(),
        });
        remaining_pages = remaining_pages.saturating_sub(alloc.nblocks());
        allocs.push(alloc);
    }

    if extents.len() > usize::from(u16::MAX) {
        return Err(SiftError::limit(
            "wide blob requires too many extents",
            "Compact free space before inserting extremely large blobs.",
        ));
    }

    let mut byte_pos = 0usize;
    let mut batch: Vec<(BlockNo, [u8; BLCKSZ])> = Vec::new();
    let mut last_proof = None;
    for ext in &extents {
        for off in 0..ext.nblocks {
            let blk = BlockNo::new(ext.start + off);
            let take = stored.len().saturating_sub(byte_pos).min(SIFT_PAGE_PAYLOAD);
            let mut img = [0u8; BLCKSZ];
            let mut pw = PageWriter::init(&mut img, SiftPageType::Data, generation, 0);
            pw.set_used(take)?;
            if take > 0 {
                pw.payload_area_mut()[..take].copy_from_slice(&stored[byte_pos..byte_pos + take]);
            }
            byte_pos += take;
            batch.push((blk, img));
            if batch.len() == sift_host::MAX_GENERIC_XLOG_PAGES {
                last_proof = Some(commit_blob_pages(host, rel, &batch)?);
                batch.clear();
            }
        }
    }
    if !batch.is_empty() {
        last_proof = Some(commit_blob_pages(host, rel, &batch)?);
    }
    if let Some(proof) = last_proof {
        for alloc in allocs {
            let _ = lifecycle.on_promote_live(alloc, &proof, BlockOwnerKind::PartData, generation);
        }
    }

    let bref = BlobRef {
        hdr: SiftTblBlobRefHdr {
            magic: SIFT_TBL_BLOB_MAGIC,
            raw_len: raw.len() as u32,
            stored_len: stored.len() as u32,
            crc32c: crc,
            flags,
            nextents: extents.len() as u16,
            pad: 0,
            generation,
        },
        extents: extents.clone(),
        inline_bytes: Vec::new(),
    };
    Ok((bref.encode(), extents))
}

fn commit_blob_pages<H: Host>(
    host: &H,
    rel: RelHandle,
    pages: &[(BlockNo, [u8; BLCKSZ])],
) -> Result<CommitProof, SiftError> {
    let mut tx = XlogGuard::start(host, rel)?;
    for &(blk, ref img) in pages {
        let slot = tx.register_full(blk)?;
        tx.page_mut(slot).copy_from_slice(img);
    }
    tx.commit(&SiftPageValidator)
}

/// Reads and verifies the raw bytes of a stored wide blob reference (`sift_tbl_blob_read`).
pub fn read_blob<H: Host>(
    host: &H,
    rel: RelHandle,
    ref_bytes: &[u8],
) -> Result<Vec<u8>, SiftError> {
    let bref = BlobRef::decode(ref_bytes)?;
    let stored = if (bref.hdr.flags & SIFT_BLOB_FLAG_INLINE) != 0 {
        bref.inline_bytes
    } else {
        let need = bref.hdr.stored_len as usize;
        let mut buf = Vec::with_capacity(need);
        let mut page = [0u8; BLCKSZ];
        'outer: for ext in &bref.extents {
            for off in 0..ext.nblocks {
                if buf.len() >= need {
                    break 'outer;
                }
                host.read_page(rel, ext.start + off, &mut page)?;
                let pr = PageReader::open(&page)?;
                pr.expect(SiftPageType::Data, bref.hdr.generation, SIFT_PART_ID_ANY)?;
                let avail = pr.payload().len().min(need - buf.len());
                buf.extend_from_slice(&pr.payload()[..avail]);
            }
        }
        if buf.len() != need {
            return Err(crate::corrupt_data(
                "wide blob extents shorter than stored_len",
            ));
        }
        buf
    };

    if crc32c(&stored) != bref.hdr.crc32c {
        return Err(crate::corrupt_data("wide blob CRC32C mismatch"));
    }

    if (bref.hdr.flags & SIFT_BLOB_FLAG_LZ4) != 0 {
        let mut raw = vec![0u8; bref.hdr.raw_len as usize];
        host.lz4_decompress(&stored, &mut raw)?;
        Ok(raw)
    } else {
        if stored.len() != bref.hdr.raw_len as usize {
            return Err(crate::corrupt_data(
                "uncompressed wide blob stored_len != raw_len",
            ));
        }
        Ok(stored)
    }
}

/// Extracts all external extents referenced by a `SiftTblBlobRef` for reclamation.
pub fn release_blob_ref(ref_bytes: &[u8], release: &mut Vec<SiftExtent>) -> Result<(), SiftError> {
    let bref = BlobRef::decode(ref_bytes)?;
    if (bref.hdr.flags & SIFT_BLOB_FLAG_INLINE) == 0 {
        release.extend_from_slice(&bref.extents);
    }
    Ok(())
}

/// Spills every [`SIFT_COLTAG_WIDE_RAW`] string cell in `rb` into wide blobs,
/// replacing cell bytes in-place with [`BlobRef`] bytes and tag [`SIFT_COLTAG_WIDE_BLOB`].
#[allow(clippy::too_many_arguments)]
pub fn spill_rowbuf_blobs<H: Host, L: BlockLifecycleHooks>(
    host: &H,
    rel: RelHandle,
    fsm: &FsmEngine<'_, H, L>,
    lifecycle: &L,
    horizons: &FsmHorizons,
    rb: &mut RowBuf,
    next_gen: &mut u64,
) -> Result<Vec<SiftExtent>, SiftError> {
    let mut spilled_extents = Vec::new();
    for col in &mut rb.cols {
        if let ColValues::Str(vals) = &mut col.values {
            for (r, val) in vals.iter_mut().enumerate() {
                let is_raw = col.tags.get(r).copied() == Some(SIFT_COLTAG_WIDE_RAW);
                if !is_raw && val.len() <= SIFT_TBL_WIDE_THRESHOLD {
                    continue;
                }
                if col.isnull[r] {
                    continue;
                }
                let gen_id = *next_gen;
                *next_gen = next_gen.saturating_add(1);
                let (encoded, exts) = spill_blob(host, rel, fsm, lifecycle, horizons, gen_id, val)?;
                *val = encoded;
                if r < col.tags.len() {
                    col.tags[r] = SIFT_COLTAG_WIDE_BLOB;
                }
                col.has_tags = true;
                spilled_extents.extend(exts);
            }
        }
    }
    Ok(spilled_extents)
}

/// Reclaims external blob extents for every dropped row (`dropped_mask` bit set)
/// whose string cell carries [`SIFT_COLTAG_WIDE_BLOB`].
pub fn reclaim_dead_blobs(
    rb: &RowBuf,
    dropped_mask: &[u64],
    release: &mut Vec<SiftExtent>,
) -> Result<usize, SiftError> {
    let mut reclaimed = 0usize;
    for col in &rb.cols {
        if !col.has_tags {
            continue;
        }
        let ColValues::Str(vals) = &col.values else {
            continue;
        };
        for (r, &tag) in col.tags.iter().enumerate() {
            if tag != SIFT_COLTAG_WIDE_BLOB || col.isnull[r] {
                continue;
            }
            let word = r / 64;
            let bit = r % 64;
            if dropped_mask
                .get(word)
                .is_some_and(|w| (w & (1u64 << bit)) != 0)
            {
                let before = release.len();
                release_blob_ref(&vals[r], release)?;
                reclaimed += release.len() - before;
            }
        }
    }
    Ok(reclaimed)
}
