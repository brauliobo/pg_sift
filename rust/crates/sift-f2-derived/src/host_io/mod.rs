#![forbid(unsafe_code)]

//! Callback-driven Format 2.1–2.5 derived directory and EpochTree I/O engines
//! backing `src/col/f2/derived/{ledger_epochs,ledger_dir_v4_write,ledger_dir}.c`.
//!
//! All page layout, CoW reuse, LZ4 packing, tree shape, and CRC32C sealing run
//! inside safe Rust; PostgreSQL provides only thin `SIFT_HOST_TRY`-guarded
//! page read/alloc/write and record-stream callbacks.

pub mod cursor_read;
pub mod dir;
pub mod dir_read;
pub mod epochs;
pub mod ledger_queries;
pub mod v4_write;

use sift_f2_wire::epoch_wire::DerivedBranchEntry;
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SiftPageType};
use sift_host::SiftError;

/// Host page I/O and block allocation callbacks (`SIFT_HOST_TRY`-guarded in C).
pub trait DerivedPageHost {
    fn read_page(&mut self, blk: u32, out: &mut [u8; BLCKSZ]) -> Result<(), SiftError>;
    fn alloc_meta(&mut self) -> Result<u32, SiftError>;
    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError>;
    fn note_read_epochs(&mut self) {}
    fn note_write_epochs(&mut self) {}
    fn note_v3_check_branch(&mut self) {}
    fn note_v3_branch_summary(&mut self) {}
}

/// Optional previous directory shape passed to [`place_v3_branch_at`] for CoW branch reuse.
pub(crate) struct OldBranchView<'a> {
    pub v3: bool,
    pub levels: usize,
    pub fan: usize,
    pub count: &'a [i32],
    pub offset: &'a [i32],
    pub blocks: &'a [u32],
}

/// Reuses an unchanged V3/V4 branch block when permitted by `below`, or allocates a new
/// metadata block, records the V3 summary phase visit, and updates `pages[slot]` and `seps[slot]`.
/// Returns `Some(blk)` when a new block was allocated (caller writes the page) or `None` if reused.
pub(crate) fn place_v3_branch_at<H: DerivedPageHost>(
    host: &mut H,
    levels: usize,
    fan: usize,
    child_offset: i32,
    level: usize,
    at: usize,
    n: usize,
    lvl_off: usize,
    child_base: usize,
    below: u32,
    old: Option<OldBranchView<'_>>,
    pages: &mut [u32],
    seps: &mut [DerivedBranchEntry],
    reused: &mut u64,
) -> Result<Option<u32>, SiftError> {
    if let Some(o) = old
        && crate::dir_codec::v3_branch_reusable(crate::dir_codec::V3BranchReusableArgs {
            shape_levels: levels as i32,
            shape_fan: fan as i32,
            shape_offset_prev: child_offset,
            old_v3: o.v3,
            old_levels: o.levels as i32,
            old_fan: o.fan as i32,
            old_count_level: o.count[level],
            old_count_prev: o.count[level - 1],
            old_offset_prev: o.offset[level - 1],
            pages,
            old_blocks: o.blocks,
            level: level as i32,
            at: at as i32,
            n: n as i32,
        })
    {
        let ob = o.blocks[o.offset[level] as usize + at];
        if below == crate::record::INVALID_BLOCK_NUMBER || ob < below {
            *reused += 1;
            pages[lvl_off + at] = ob;
            host.note_v3_branch_summary();
            seps[lvl_off + at] =
                crate::dir_codec::summarize_v3_branch(&seps[child_base..child_base + n], ob);
            return Ok(None);
        }
    }
    let blk = host.alloc_meta()?;
    pages[lvl_off + at] = blk;
    host.note_v3_branch_summary();
    seps[lvl_off + at] =
        crate::dir_codec::summarize_v3_branch(&seps[child_base..child_base + n], blk);
    Ok(Some(blk))
}

/// Random-access source of raw 384-byte `SiftDerivedRecord` images.
pub trait DerivedRecReader {
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError>;
}

/// Forward-only stream of raw 384-byte `SiftDerivedRecord` images (e.g. `SiftBlockSort`).
pub trait DerivedRecStream {
    fn next_raw(&mut self) -> Result<Option<[u8; 384]>, SiftError>;
}

/// Builds and seals a `SIFT_PT_DERIVED_LINK` page containing `payload`.
pub(crate) fn seal_derived_page(
    generation: u64,
    payload: &[u8],
) -> Result<[u8; BLCKSZ], SiftError> {
    let mut img = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
    pw.write_payload_at(0, payload)?;
    pw.seal()?;
    Ok(img)
}

/// Validates opaque header + CRC32C of a `SIFT_PT_DERIVED_LINK` page and returns its used payload.
pub(crate) fn open_derived_page<'a>(
    raw: &'a [u8; BLCKSZ],
    blk: u32,
    expected_gen: u64,
    what: &str,
) -> Result<&'a [u8], SiftError> {
    let pr = PageReader::open(raw).map_err(|_| corrupt_blk(blk, what))?;
    pr.expect(SiftPageType::DerivedLink, expected_gen, 0)
        .map_err(|_| corrupt_blk(blk, what))?;
    if !pr.sum_ok() {
        return Err(corrupt_blk(blk, what));
    }
    Ok(pr.payload())
}

#[inline]
pub(crate) fn corrupt_blk(blk: u32, what: &str) -> SiftError {
    SiftError::corrupt_index(format!("Block {blk} has an invalid {what}."))
}

/// Flushes buffered `(blks, images)` through `host.write_pages` and clears both buffers.
pub(crate) fn flush_batch<H: DerivedPageHost>(
    host: &mut H,
    blks: &mut Vec<u32>,
    imgs: &mut Vec<[u8; BLCKSZ]>,
) -> Result<(), SiftError> {
    if blks.is_empty() {
        return Ok(());
    }
    host.write_pages(blks, imgs)?;
    blks.clear();
    imgs.clear();
    Ok(())
}

/// Extracts `(src_gen, derived_gen, granule, granule_span)` from raw 384-byte `SiftDerivedRecord`.
#[inline]
pub(crate) fn rec_key_fields(raw: &[u8; 384]) -> (u64, u64, u32, u32) {
    if let Ok(r) = crate::record::DerivedRecord::decode(raw) {
        return (
            r.link.src_gen,
            r.link.derived_gen,
            r.granule,
            r.granule_span(),
        );
    }
    let src_gen = u64::from_le_bytes(raw[0..8].try_into().unwrap_or([0; 8]));
    let derived_gen = u64::from_le_bytes(raw[8..16].try_into().unwrap_or([0; 8]));
    let granule = u32::from_le_bytes(raw[344..348].try_into().unwrap_or([0; 4]));
    (src_gen, derived_gen, granule, 1)
}

#[inline]
pub(crate) fn rec_max_subkey(link_mode: u8, raw: &[u8; 384]) -> u64 {
    let (_, derived_gen, granule, span) = rec_key_fields(raw);
    if link_mode == 3 {
        // SIFT_DERIVED_GRANULE_LINKS
        u64::from(granule) + u64::from(span) - 1
    } else if link_mode == 2 {
        // SIFT_DERIVED_MULTI_GEN
        derived_gen
    } else {
        0
    }
}

#[inline]
pub(crate) fn rec_cmp(link_mode: u8, a: &[u8; 384], b: &[u8; 384]) -> i32 {
    let (a_sg, a_dg, a_g, _) = rec_key_fields(a);
    let (b_sg, b_dg, b_g, _) = rec_key_fields(b);
    crate::ledger_ops::compare_ledger_records(link_mode, a_sg, a_dg, a_g, b_sg, b_dg, b_g)
}

pub(crate) fn encode_v3_root_wire(
    meta: &v4_write::V4RootMeta<'_>,
    validated: sift_f2_wire::epoch_wire::SiftDerivedWatermark,
) -> [u8; 96] {
    let r = crate::dir_codec::encode_v3_root(crate::dir_codec::EncodeV3RootArgs {
        validated: &validated,
        resume: &meta.resume,
        lookup_certified: meta.lookup_certified,
        certified_lookup: &meta.certified_lookup,
        has_dv: meta.has_dv,
        next_slice_id: meta.next_slice_id,
        corr_ack_seq: meta.corr_ack_seq,
        has_diag: meta.has_diag,
        total_slack_bytes: meta.total_slack_bytes,
        diag_flags: meta.diag_flags,
        diag_dirty_granules: meta.diag_dirty_granules,
        ext_write_allowed: meta.ext_write_allowed,
    });
    let mut out = [0u8; 96];
    out[0..8].copy_from_slice(&r.validated.version.to_le_bytes());
    out[8..12].copy_from_slice(&r.validated.head.to_le_bytes());
    out[12..16].copy_from_slice(&r.validated.count.to_le_bytes());
    out[16..24].copy_from_slice(&r.resume.src_gen.to_le_bytes());
    out[24..28].copy_from_slice(&r.resume.granule.to_le_bytes());
    out[28..32].copy_from_slice(&r.resume.flags.to_le_bytes());
    for (i, st) in r.certified_lookup.iter().enumerate() {
        let base = 32 + i * 16;
        out[base..base + 8].copy_from_slice(&st.lineage.to_le_bytes());
        out[base + 8..base + 12].copy_from_slice(&st.xmin.to_le_bytes());
        out[base + 12..base + 16].copy_from_slice(&st.reserved.to_le_bytes());
    }
    out[64..68].copy_from_slice(&r.flags.to_le_bytes());
    out[68..72].copy_from_slice(&r.next_slice_id.to_le_bytes());
    out[72..80].copy_from_slice(&r.corr_ack_seq.to_le_bytes());
    out[80..88].copy_from_slice(&r.total_slack_bytes.to_le_bytes());
    out[88..92].copy_from_slice(&r.diag_version.to_le_bytes());
    out[92..96].copy_from_slice(&r.diag_dirty_granules.to_le_bytes());
    out
}

pub(crate) fn append_inline_epochs_bytes(
    epochs: &[sift_f2_wire::epoch_wire::SiftDerivedEpoch],
    count: usize,
    payload: &mut Vec<u8>,
) {
    for e in epochs.iter().take(count) {
        let mut eb = [0u8; sift_f2_wire::epoch_wire::SiftDerivedEpoch::WIRE_SIZE];
        let _ = e.encode(&mut eb);
        payload.extend_from_slice(&eb);
    }
}

pub(crate) fn make_leaf_sep(
    link_mode: u8,
    last: &[u8; 384],
    child_blk: u32,
    n: usize,
) -> sift_f2_wire::epoch_wire::DerivedBranchEntry {
    sift_f2_wire::epoch_wire::DerivedBranchEntry {
        max_src_gen: rec_key_fields(last).0,
        max_subkey: rec_max_subkey(link_mode, last),
        child_blk,
        subtree_records: n as u32,
    }
}

pub(crate) fn recs_match_prior<P: DerivedRecReader>(
    pr: &mut P,
    ostart: usize,
    cur: &[[u8; 384]],
) -> Result<bool, SiftError> {
    for (i, cr) in cur.iter().enumerate() {
        if pr.get_raw(ostart + i)? != *cr {
            return Ok(false);
        }
    }
    Ok(true)
}
