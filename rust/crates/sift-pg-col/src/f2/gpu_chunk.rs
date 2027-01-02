//! The chunks of a granule as the device reads them, and the parts, columns and granules that it can read.
pub use crate::abi::consts::SIFT_CHINT_AUTO;
use crate::abi::consts::{
    SIFT_CHINT_BOOL, SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS,
    SIFT_CHUNK_HAS_KINDS, SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_KEY_ANY, SIFT_ENC_NONNULL_SPARSE, SIFT_ENC_NULL_SPARSE,
    SIFT_ENC_PART_DICT,
};
use crate::common::{SIFT_CHINT_NUM64, SIFT_ENC_FRAMED, SIFT_ENC_MASK};
use crate::gran::chunk_api::sift_chunk_validity_len;
use crate::host::types::{CGranuleView, CPartDesc, CZone};
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_PART_EXT_REMOTE, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE};
use sift_gpu::job::Chunk;
use sift_gpu::unwrap::{BlobUnwrapOutcome, unwrap_codec_blob};
use sift_gpu::{
    SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4, SIFT_VK_CF_NONNULL_SPARSE, SIFT_VK_CF_NULL_SPARSE,
    SIFT_VK_ENC_ALL_NULL, SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD, SIFT_VK_ENC_BOOL_BITS, SIFT_VK_ENC_DICT_CODE,
    SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST, SIFT_VK_ENC_INT_DELTA, SIFT_VK_ENC_INT_FOR, SIFT_VK_ENC_NUM64,
    SIFT_VK_ENC_RLE, SiftVkKey, part_refusal,
};
use sift_pg_base::colz;
use sift_pg_core::abi::SiftChunkRef as CChunkRef;
use std::borrow::Cow;

/// A chunk in memory, or only the name of one that the device holds.
#[derive(Debug)]
pub(crate) struct StoredChunk<'a> {
    form: Chunk<'static>,
    bytes: Option<Cow<'a, [u8]>>,
}
impl StoredChunk<'_> {
    pub(crate) fn named(key: SiftVkKey) -> Self {
        Self { form: Chunk { key, ..Chunk::default() }, bytes: None }
    }
    pub(crate) fn chunk(&self) -> Chunk<'_> {
        Chunk { bytes: self.bytes.as_deref(), ..self.form }
    }
    pub(crate) fn len(&self) -> usize {
        self.bytes.as_ref().map_or(0, |bytes| bytes.len())
    }
}

const fn is_decoded(enc: u32) -> bool {
    has_blob(enc)
        || matches!(
            enc,
            SIFT_VK_ENC_INT_CONST
                | SIFT_VK_ENC_FLOAT_RAW
                | SIFT_VK_ENC_ALL_NULL
                | SIFT_VK_ENC_BOOL_BITS
                | SIFT_VK_ENC_ALP_RD
        )
}
const fn has_blob(enc: u32) -> bool {
    matches!(
        enc,
        SIFT_VK_ENC_INT_FOR
            | SIFT_VK_ENC_INT_DELTA
            | SIFT_VK_ENC_DICT_CODE
            | SIFT_VK_ENC_RLE
            | SIFT_VK_ENC_ALP
            | SIFT_VK_ENC_NUM64
    )
}
const fn null_flags(stored: &CChunkRef) -> u32 {
    if stored.flags & SIFT_CHUNK_ALL_NULL != 0 {
        SIFT_VK_CF_ALL_NULL
    } else if stored.flags & SIFT_CHUNK_ALL_VALID != 0 {
        SIFT_VK_CF_ALL_VALID
    } else if stored.enc & SIFT_ENC_NULL_SPARSE != 0 {
        SIFT_VK_CF_NULL_SPARSE
    } else if stored.enc & SIFT_ENC_NONNULL_SPARSE != 0 {
        SIFT_VK_CF_NONNULL_SPARSE
    } else {
        0
    }
}
/// The bytes of a value on the device, and what it adds to one. `None` when the zone does not know the range.
pub(crate) fn width_and_base(zone: &CZone, kind: u32) -> Option<(u32, i64)> {
    let width = match (zone.max as u64).wrapping_sub(zone.min as u64) {
        _ if kind == SIFT_CELL_STR => return Some((4, 0)),
        _ if kind == SIFT_CELL_F8 => return Some((8, 0)),
        _ if zone.flags & SIFT_ZONE_NONE != 0 => return None,
        0 => 0,
        1..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 4,
        _ => 8,
    };
    Some((width, zone.min))
}
/// The chunk with the parts of its blob at `body` that the device cannot read replaced by ones that it can.
fn readable(bytes: &[u8], body: usize) -> Result<Cow<'_, [u8]>, &'static str> {
    let (head, rest) = bytes.split_at_checked(body + 8).ok_or("a chunk is shorter than its blob")?;
    let len = u32_at(head, body) as usize;
    let (blob, tail) =
        rest.split_at_checked(len.next_multiple_of(8)).ok_or("the blob of a chunk is longer than the chunk")?;
    let unwrapped = unwrap_codec_blob(&blob[..len], |from, to| {
        colz::decompress(SIFT_CC_ALG_ZSTD, from, to).map_err(|_| "a zstd wrapper of a chunk does not unwrap")
    })?;
    Ok(match unwrapped {
        BlobUnwrapOutcome::Unchanged => Cow::Borrowed(bytes),
        BlobUnwrapOutcome::Rewritten(blob) => {
            let len = u64::from(blob.len() as u32).to_le_bytes();
            Cow::Owned([&head[..body], &len, &blob, tail].concat())
        }
    })
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    sift_abi::bytes::u32_at(bytes, at)
}
/// A column of a granule and its bytes.
///
/// # Safety
/// The view is loaded with this column, and its memory stays for `'a`.
fn stored<'a>(view: &CGranuleView, column: usize) -> Option<(CChunkRef, &'a [u8])> {
    // SAFETY: a chunk reference for each column follows the header, and each names its bytes in the record or on its own.
    unsafe {
        let nchunks = usize::from((*view.hdr).nchunks);
        if column >= nchunks {
            return None;
        }
        let hdr_len =
            core::mem::size_of::<crate::host::types::CGranuleHeader>() + nchunks * core::mem::size_of::<CChunkRef>();
        let hdr_bytes = sift_pg_base::view::slice_i32(view.hdr.cast::<u8>(), hdr_len as i32);
        let at =
            core::mem::size_of::<crate::host::types::CGranuleHeader>() + column * core::mem::size_of::<CChunkRef>();
        let chunk = hdr_bytes[at..].as_ptr().cast::<CChunkRef>().read_unaligned();
        let slice = if view.chunks.is_null() {
            let rec = sift_pg_base::view::slice_i32(view.rec.cast::<u8>(), view.len as i32);
            rec.get(chunk.off as usize..chunk.off as usize + chunk.len as usize)?
        } else {
            let ptrs = sift_pg_base::view::slice_i32(view.chunks, nchunks as i32);
            sift_pg_base::view::slice_i32(ptrs[column].cast::<u8>(), chunk.len as i32)
        };
        Some((chunk, slice))
    }
}
/// Reads the column `phys`, or says why the device does not take it.
pub(crate) fn read_chunk<'a>(
    view: &CGranuleView,
    key: SiftVkKey,
    phys: u32,
    kind: u32,
    zone: &CZone,
) -> Result<StoredChunk<'a>, &'static str> {
    unsafe {
        let (chunk, bytes) = stored(view, phys as usize + 1).ok_or("the column is not in the granule")?;
        let nrows = u32::from({ (*view.hdr).nrows });
        let (enc, is_text) = (u32::from(chunk.enc & SIFT_ENC_MASK), kind == SIFT_CELL_STR);
        let has_dictionary = chunk.enc & SIFT_ENC_PART_DICT != 0;
        if chunk.flags & (SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_ELEMS) != 0
            || chunk.enc & (SIFT_ENC_KEY_ANY | SIFT_ENC_FRAMED) != 0
            || (!is_text && has_dictionary)
        {
            return Err("a chunk holds exceptions, elements or a dictionary of strings");
        }
        if is_text && !(enc == SIFT_VK_ENC_DICT_CODE && has_dictionary) {
            return Err("a string chunk is not coded by the dictionary of its part");
        }
        if !is_decoded(enc) {
            return Err("a chunk has an encoding the device does not decode");
        }
        if enc == SIFT_VK_ENC_ALP && zone.flags & SIFT_ZONE_HAS_NAN != 0 {
            return Err("a float chunk may hold NaNs apart from its keys, which the device does not patch in");
        }
        let nulls = null_flags(&chunk);
        let is_null = nulls & SIFT_VK_CF_ALL_NULL != 0;
        let (vlen, nnonnull) = match nulls {
            SIFT_VK_CF_ALL_NULL => (0, 0),
            SIFT_VK_CF_ALL_VALID => (0, nrows),
            _ => (sift_chunk_validity_len(&chunk, nrows as i32), chunk.nnonnull),
        };
        let (flags, rawlen, bytes) = if chunk.flags & SIFT_CHUNK_COMPRESSED != 0 {
            if bytes.len() < 8 {
                return Err("a wrapped chunk is shorter than its header");
            }
            if u32_at(bytes, 0) != u32::from(SIFT_CC_ALG_LZ4) {
                return Err("a chunk is wrapped in zstd, which the device does not unwrap");
            }
            (nulls | SIFT_VK_CF_LZ4, u32_at(bytes, 4), Cow::Borrowed(bytes))
        } else {
            let body = vlen as usize + if enc == SIFT_VK_ENC_NUM64 { 8 } else { 0 };
            let bytes = if !is_null && has_blob(enc) { readable(bytes, body)? } else { Cow::Borrowed(bytes) };
            (nulls, bytes.len() as u32, bytes)
        };
        let field = if is_null { Some((0, 0)) } else { width_and_base(zone, kind) };
        let (w, base) = field.ok_or("the zone of a column holds no range of its values")?;
        let form = Chunk { key, bytes: None, enc, flags, nrows, nnonnull, vlen, rawlen, w, base };
        Ok(StoredChunk { form, bytes: Some(bytes) })
    }
}

/// Whether the device decodes the numbers of such a column.
pub(crate) fn is_number_decoded(kind: u32, hint: u8) -> bool {
    match kind {
        SIFT_CELL_F8 => hint == SIFT_CHINT_AUTO,
        SIFT_CELL_INT => matches!(hint, SIFT_CHINT_AUTO | SIFT_CHINT_NUM64 | SIFT_CHINT_BOOL),
        _ => false,
    }
}
/// Why the CPU reads the part, if so.
pub(crate) const fn refusal(part: &CPartDesc) -> Option<&'static str> {
    part_refusal(part.level, part.ext_flags & SIFT_PART_EXT_REMOTE != 0)
}
