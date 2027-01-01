use crate::storage::root::stor::sift_r3_wide_read_block_try;
mod read;
pub(crate) use self::read::wide_read_ranges;
pub use self::read::{sift_r3_wide_check, sift_r3_wide_open, sift_wide_disk_bytes, wide_prefetch_pages};
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::granule_gp::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, sift_colz_decompress};
use crate::f2::storage::abi::plain::{Plain, records_as_bytes_mut};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::read::alloc_bytes;
use crate::f2::storage::part::base::{
    CWideBlockDesc, CWideChunkLoc, CWideGranIdx, CWideIdxHdr, CWideMeta, CWideNonGranSeg, CWideStreamHdr,
    CWideStreamLoc, SEC_WIDE_STREAMS, SIFT_IOS_MAINT_SEQ, SIFT_PAGE_PAYLOAD, SIFT_WIDE_BLOCK_SIZE,
    SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR,
    SIFT_WIDE_STREAM_MAGIC, sift_r3_wide_colz_require_try, sift_r3_wide_note_disk, sift_r3_wide_note_stream,
};
use core::cell::OnceCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/// The header of one stream of a wide part and its block directory.
#[derive(Debug)]
struct WideStreamDir {
    hdr: CWideStreamHdr,
    blocks: NonNull<CWideBlockDesc>,
}
impl WideStreamDir {
    fn blocks(&self) -> &[CWideBlockDesc] {
        // SAFETY: `stream_dir` read `hdr.nblocks` descriptors into the context of the part.
        unsafe { opt_slice(self.blocks.as_ptr(), self.hdr.nblocks as usize) }
    }
}
/// The index of a wide part. `sift_r3_wide_open` alone makes one: every array has the length next to it, lives in the
/// context of the part and never changes, except that a stream directory is filled once.
#[derive(Debug)]
pub struct CWidePart {
    meta: CWideMeta,
    streams: NonNull<CWideStreamLoc>,
    dirs: NonNull<OnceCell<WideStreamDir>>,
    nongran: NonNull<CWideNonGranSeg>,
    n_nongran: u32,
    granules: NonNull<CWideGranIdx>,
    ngranules: u32,
    chunks: NonNull<CWideChunkLoc>,
    n_chunks: u32,
}
impl CWidePart {
    // SAFETY of the slices below: see the type.
    fn streams(&self) -> &[CWideStreamLoc] {
        unsafe { opt_slice(self.streams.as_ptr(), self.meta.nstreams as usize + 1) }
    }
    fn dirs(&self) -> &[OnceCell<WideStreamDir>] {
        unsafe { opt_slice(self.dirs.as_ptr(), self.meta.nstreams as usize + 1) }
    }
    fn nongran(&self) -> &[CWideNonGranSeg] {
        unsafe { opt_slice(self.nongran.as_ptr(), self.n_nongran as usize) }
    }
    fn granules(&self) -> &[CWideGranIdx] {
        unsafe { opt_slice(self.granules.as_ptr(), self.ngranules as usize) }
    }
    fn chunks(&self) -> &[CWideChunkLoc] {
        unsafe { opt_slice(self.chunks.as_ptr(), self.n_chunks as usize) }
    }
    fn granule_chunks(&self, g: &CWideGranIdx) -> Result<&[CWideChunkLoc], SiftError> {
        let from = g.chunk_base as usize;
        self.chunks()
            .get(from..from + g.nchunks_stored as usize)
            .ok_or_else(|| corrupt_err("A wide granule names chunks past the end of the index.".to_string()))
    }
    /// The first granule that ends after the byte `off` of the stream.
    fn granule_at(&self, off: u64) -> usize {
        self.granules().partition_point(|g| g.virt_off + g.data_len as u64 <= off)
    }
}
#[inline]
fn stream_slot_of(stream_id: u32) -> usize {
    if stream_id == SIFT_WIDE_STREAM_HDR { 0 } else { stream_id as usize + 1 }
}
/// Memory for `len` records in `cx`, or in the current context.
fn alloc_records<T: Plain>(cx: Option<&HostMemCtx>, len: usize) -> Result<sift_pg_base::pg::PgSlice<'_, T>, SiftError> {
    let bytes = alloc_bytes(cx, len * size_of::<T>())?;
    unsafe {
        sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(bytes.into_raw().cast::<T>(), len))
    }
    .ok_or_else(crate::storage::common::oom_err)
}
fn stream_dir<'a>(
    rel: &HostRel,
    part: PartViewRef<'a>,
    wp: &'a CWidePart,
    stream_id: u32,
) -> Result<&'a WideStreamDir, SiftError> {
    let slot = stream_slot_of(stream_id);
    let (Some(cell), Some(loc)) = (wp.dirs().get(slot), wp.streams().get(slot)) else {
        return Err(corrupt_err(format!("Wide stream id {stream_id} out of range.")));
    };
    if let Some(dir) = cell.get() {
        return Ok(dir);
    }
    let hsz = size_of::<CWideStreamHdr>() as u64;
    if loc.phys_len < hsz || loc.phys_off + loc.phys_len > wp.meta.phys_bytes {
        return Err(corrupt_err(format!("Wide stream {stream_id} extent range invalid.")));
    }
    let mut hdr = CWideStreamHdr::default();
    part.read_phys(rel, loc.phys_off, hdr.as_bytes_mut())?;
    if hdr.magic != SIFT_WIDE_STREAM_MAGIC || hdr.version != wp.meta.version || hdr.stream_id != stream_id {
        return Err(corrupt_err(format!("Wide stream {stream_id} has invalid header.")));
    }
    let dir_bytes = (hdr.nblocks as u64) * (size_of::<CWideBlockDesc>() as u64);
    if hsz + dir_bytes > loc.phys_len || (hdr.nblocks as u64) * (wp.meta.block_size as u64) < hdr.raw_bytes {
        return Err(corrupt_err(format!("Wide stream {stream_id} block directory invalid.")));
    }
    let mut blocks = alloc_records::<CWideBlockDesc>(Some(part.context()), hdr.nblocks as usize)?;
    // SAFETY: the memory was just allocated and nothing else names it.
    let block_bytes = records_as_bytes_mut(&mut blocks);
    part.read_phys(rel, loc.phys_off + hsz, block_bytes)?;
    let checked = CWideStreamHdr { crc32c: 0, ..hdr };
    let mut crc = Crc32cHasher::new();
    crc.update(checked.as_bytes());
    if hdr.version >= SIFT_WIDE_FORMAT_VER {
        crc.update(block_bytes);
    }
    if crc.finalize() != hdr.crc32c {
        return Err(corrupt_err(format!("Wide stream {stream_id} header checksum mismatch.")));
    }
    sift_r3_wide_note_stream();
    Ok(cell.get_or_init(|| WideStreamDir { hdr, blocks: NonNull::from(blocks.leak()).cast() }))
}
pub(crate) struct WideBlockLoadCtx<'a> {
    rel: &'a HostRel,
    part: PartViewRef<'a>,
    loc: CWideStreamLoc,
    dir: &'a WideStreamDir,
    block_idx: u32,
    err: Option<SiftError>,
}
fn load_wide_block(c: &WideBlockLoadCtx<'_>, out: &mut [u8]) -> Result<u32, SiftError> {
    let blk = c.block_idx;
    let Some(bd) = c.dir.blocks().get(blk as usize) else {
        return Err(corrupt_err(format!("Wide block {blk} out of range ({}).", c.dir.hdr.nblocks)));
    };
    if bd.raw_len as usize > out.len() || bd.file_off + (bd.comp_len as u64) > c.loc.phys_len {
        return Err(corrupt_err(format!("Wide block {blk} bounds invalid ({} / {}).", bd.raw_len, bd.comp_len)));
    }
    let read_block = |dst: &mut [u8], kind: &str| -> Result<(), SiftError> {
        c.part.read_phys(c.rel, c.loc.phys_off + bd.file_off, dst)?;
        sift_r3_wide_note_disk(bd.comp_len as u64);
        if crc32c(dst) != bd.crc32c {
            return Err(corrupt_err(format!("Wide block {blk} {kind}CRC mismatch.")));
        }
        Ok(())
    };
    let out = &mut out[..bd.raw_len as usize];
    if bd.alg == SIFT_CC_ALG_NONE as u16 {
        if bd.comp_len != bd.raw_len {
            return Err(corrupt_err(format!(
                "Wide block {blk} uncompressed length mismatch ({} / {}).",
                bd.comp_len, bd.raw_len
            )));
        }
        read_block(out, "")?;
        return Ok(bd.raw_len);
    }
    let mut comp = vec![0u8; bd.comp_len as usize];
    read_block(&mut comp, "compressed ")?;
    if bd.alg != SIFT_CC_ALG_LZ4 as u16 && bd.alg != SIFT_CC_ALG_ZSTD as u16 {
        return Err(corrupt_err(format!("Wide block {blk} has invalid compression algorithm {}.", bd.alg)));
    }
    // SAFETY: both slices are borrowed for the call.
    let decoded = unsafe {
        if !colz::available(bd.alg as u8) {
            sift_r3_wide_colz_require_try(i32::from(bd.alg))?;
        }
        sift_colz_decompress(i32::from(bd.alg), comp.as_ptr().cast(), comp.len(), out.as_mut_ptr().cast(), out.len())
    };
    if !decoded {
        return Err(corrupt_err(format!("Wide block {blk} decompression failed.")));
    }
    Ok(bd.raw_len)
}
pub(crate) unsafe extern "C" fn wide_block_loader_cb(arg: *mut c_void, out_buf: *mut c_char, out_cap: u32) -> u32 {
    // SAFETY: `read_stream_span` passes this context and the block cache its own buffer of `out_cap` bytes.
    let (c, out) =
        unsafe { (&mut *arg.cast::<WideBlockLoadCtx<'_>>(), opt_slice_mut(out_buf.cast::<u8>(), out_cap as usize)) };
    load_wide_block(c, out).unwrap_or_else(|e| {
        c.err = Some(e);
        0
    })
}
/// The chunks that end after `rel_lo`, in their order.
fn chunks_from(chunks: &[CWideChunkLoc], rel_lo: u32) -> &[CWideChunkLoc] {
    let start = chunks.partition_point(|c| c.virt_off + c.len <= rel_lo);
    &chunks[start..]
}
/// Fills `dst` from the byte `raw_off` of a stream.
fn read_stream_span(
    rel: &HostRel,
    part: PartViewRef<'_>,
    wp: &CWidePart,
    stream_id: u32,
    mut raw_off: u64,
    mut dst: &mut [u8],
    cache_put: bool,
) -> Result<(), SiftError> {
    let bs = wp.meta.block_size as u64;
    let dir = stream_dir(rel, part, wp, stream_id)?;
    let (len, raw_bytes) = (dst.len() as u64, dir.hdr.raw_bytes);
    if raw_off + len > raw_bytes {
        return Err(corrupt_err(format!("Wide stream {stream_id} read [{raw_off}, +{len}) past {raw_bytes}.")));
    }
    let loc = wp.streams()[stream_slot_of(stream_id)];
    while !dst.is_empty() {
        sift_pg_base::pg::check_interrupts()?;
        let block_idx = (raw_off / bs) as u32;
        let in_block = raw_off % bs;
        let take = (dst.len() as u64).min(bs - in_block);
        let (out, rest) = core::mem::take(&mut dst).split_at_mut(take as usize);
        let mut ctx = WideBlockLoadCtx { rel, part, loc, dir, block_idx, err: None };
        // SAFETY: the callback gets the context it expects, which outlives the call.
        let read = unsafe {
            sift_r3_wide_read_block_try(rel, part, stream_id, block_idx, in_block as u32, out, cache_put, &mut ctx)
        };
        ctx.err.take().map_or(read, Err)?;
        raw_off += take;
        dst = rest;
    }
    Ok(())
}
/// A part of a stream and where in the buffer of the caller its bytes go.
struct Piece {
    stream_id: u32,
    raw_off: u64,
    len: usize,
    to: usize,
}
/// Hands `add` the pieces that hold the bytes `lo..hi` of one granule; the first byte goes to `to`.
fn granule_pieces(
    wp: &CWidePart,
    g: &CWideGranIdx,
    (lo, hi): (u32, u32),
    to: usize,
    mut add: impl FnMut(Piece) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if lo < g.hdr_len {
        let len = (hi.min(g.hdr_len) - lo) as usize;
        add(Piece { stream_id: SIFT_WIDE_STREAM_HDR, raw_off: g.hdr_raw_off + lo as u64, len, to })?;
    }
    if hi <= g.hdr_len || g.nchunks_stored == 0 {
        return Ok(());
    }
    for c in chunks_from(wp.granule_chunks(g)?, lo).iter().take_while(|c| c.virt_off < hi) {
        let (c_lo, c_hi) = (lo.max(c.virt_off), hi.min(c.virt_off + c.len));
        if c_lo < c_hi {
            add(Piece {
                stream_id: c.stream_id as u32,
                raw_off: c.raw_off + (c_lo - c.virt_off) as u64,
                len: (c_hi - c_lo) as usize,
                to: to + (c_lo - lo) as usize,
            })?;
        }
    }
    Ok(())
}
fn wide_read_one(
    rel: &HostRel,
    part: PartViewRef<'_>,
    wp: &CWidePart,
    off: u64,
    dst: &mut [u8],
    cache_put: bool,
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    let end = off + dst.len() as u64;
    dst.fill(0);
    let mut read =
        |p: Piece| read_stream_span(rel, part, wp, p.stream_id, p.raw_off, &mut dst[p.to..p.to + p.len], cache_put);
    for ng in wp.nongran() {
        let (lo, hi) = (off.max(ng.virt_off), end.min(ng.virt_off + ng.len));
        if lo < hi {
            read(Piece {
                stream_id: SIFT_WIDE_STREAM_HDR,
                raw_off: ng.hdr_raw_off + (lo - ng.virt_off),
                len: (hi - lo) as usize,
                to: (lo - off) as usize,
            })?;
        }
    }
    let m = &wp.meta;
    if end <= m.granules_sec_off || off >= m.granules_sec_off + m.granules_sec_len {
        return Ok(());
    }
    for g in wp.granules()[wp.granule_at(off)..].iter().take_while(|g| g.virt_off < end) {
        sift_pg_base::pg::check_interrupts()?;
        let (lo, hi) = (off.max(g.virt_off), end.min(g.virt_off + g.data_len as u64));
        if lo < hi {
            let span = ((lo - g.virt_off) as u32, (hi - g.virt_off) as u32);
            granule_pieces(wp, g, span, (lo - off) as usize, &mut read)?;
        }
    }
    Ok(())
}
pub(crate) fn wide_read_bytes(rel: &HostRel, part: PartViewRef<'_>, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    let Some(wp) = part.wide() else { return part.read_phys(rel, off, dst) };
    let cache_put = part.io_mode() != SIFT_IOS_MAINT_SEQ && dst.len() < 8 * SIFT_PAGE_PAYLOAD;
    wide_read_one(rel, part, wp, off, dst, cache_put)
}
