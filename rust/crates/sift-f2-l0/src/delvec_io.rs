//! Page-backed `DV20` storage I/O over `FsmEngine` + `XlogGuard` (`SiftPageType::Delvec = 36`).

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SIFT_PART_ID_ANY, SiftPageType,
    payload_pages,
};
use sift_host::{
    BlockNo, BlockOwnerKind, ExtentRange, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError,
    SiftPageValidator, XlogGuard,
};

use crate::delvec::{DelVec, DvHeader, DvMark, SIFT_DV_MAGIC, append_delta_tail};
use crate::wire::XidOracle;

/// Reference to a persisted `DV20` extent on disk.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DvExtentRef {
    pub blk: BlockNo,
    pub nblocks: u32,
    pub dv_gen: u64,
    pub stream_len: u32,
}

/// Writes a serialized `DV20` stream into a newly allocated FSM extent using WAL-logged
/// `SiftPageType::Delvec` pages (`MAX_GENERIC_XLOG_PAGES` per WAL record).
pub fn write_dv_stream<H: Host, L: BlockLifecycleHooks>(
    fsm: &FsmEngine<'_, H, L>,
    host: &H,
    rel: RelHandle,
    part_id: u32,
    dv_gen: u64,
    bytes: &[u8],
    horizons: &FsmHorizons,
    lifecycle: &L,
) -> Result<DvExtentRef, SiftError> {
    let npages = payload_pages(bytes.len() as u64).max(1) as u32;
    let ext = if npages == 1 {
        fsm.alloc_meta_page(horizons)?
    } else {
        fsm.alloc_extent(npages, horizons)?
    };
    let range = ext.range();
    let mut proof = None;
    let mut p = 0u32;
    while p < range.nblocks {
        let batch_end = (p + MAX_GENERIC_XLOG_PAGES as u32).min(range.nblocks);
        let mut tx = XlogGuard::start(host, rel)?;
        for cur in p..batch_end {
            let blk = BlockNo::new(range.start.as_u32() + cur);
            let slot = tx.register_full(blk)?;
            let mut pw = PageWriter::init(tx.page_mut(slot), SiftPageType::Delvec, dv_gen, part_id);
            let from = (cur as usize) * SIFT_PAGE_PAYLOAD;
            if from < bytes.len() {
                let to = (from + SIFT_PAGE_PAYLOAD).min(bytes.len());
                pw.write_payload_at(0, &bytes[from..to])?;
            }
        }
        proof = Some(tx.commit(&SiftPageValidator)?);
        p = batch_end;
    }
    let commit_proof = proof.ok_or_else(|| SiftError::Invariant {
        msg: "empty DV extent write".to_owned(),
    })?;
    let _ = lifecycle.on_promote_live(ext, &commit_proof, BlockOwnerKind::DelVec, dv_gen);
    Ok(DvExtentRef {
        blk: range.start,
        nblocks: range.nblocks,
        dv_gen,
        stream_len: bytes.len() as u32,
    })
}

/// Reads the raw `DV20` stream from `dv_ref`, validating page types and generation.
pub fn read_dv_stream<H: Host>(
    host: &H,
    rel: RelHandle,
    dv_ref: DvExtentRef,
) -> Result<Vec<u8>, SiftError> {
    let mut page = [0u8; BLCKSZ];
    host.read_page(rel, dv_ref.blk.as_u32(), &mut page)?;
    let pr = PageReader::open(&page)?;
    pr.expect(SiftPageType::Delvec, dv_ref.dv_gen, SIFT_PART_ID_ANY)?;
    let hdr = DvHeader::decode(pr.payload())?;
    if hdr.magic != SIFT_DV_MAGIC || !hdr.version_ok() {
        return Err(SiftError::CorruptIndex {
            msg: "sift delvec: invalid magic or version on disk".to_owned(),
            detail: format!("blk={}", dv_ref.blk.as_u32()),
        });
    }
    let need = hdr.stream_len as usize;
    let mut out = Vec::with_capacity(need);
    let first_take = need.min(pr.payload().len());
    out.extend_from_slice(&pr.payload()[..first_take]);

    let mut page_idx = 1u32;
    while out.len() < need {
        if page_idx >= dv_ref.nblocks {
            return Err(SiftError::CorruptIndex {
                msg: "sift delvec: stream truncated before stream_len".to_owned(),
                detail: format!("blk={} have={} need={need}", dv_ref.blk.as_u32(), out.len()),
            });
        }
        host.read_page(rel, dv_ref.blk.as_u32() + page_idx, &mut page)?;
        let pr = PageReader::open(&page)?;
        pr.expect(SiftPageType::Delvec, dv_ref.dv_gen, SIFT_PART_ID_ANY)?;
        let take = (need - out.len()).min(pr.payload().len());
        out.extend_from_slice(&pr.payload()[..take]);
        page_idx += 1;
    }
    Ok(out)
}

/// Attempts an in-place delta-tail append onto a single-page `DV20` block via `XlogGuard`.
/// Returns `Ok(true)` if the delta fit on the page and committed, `Ok(false)` if a CoW
/// rewrite is required.
pub fn try_append_dv_delta_in_place<H: Host, O: XidOracle + ?Sized>(
    host: &H,
    rel: RelHandle,
    dv_ref: &mut DvExtentRef,
    marks: &[DvMark],
    granule_rows: &[u16],
    oracle: &O,
) -> Result<bool, SiftError> {
    if dv_ref.nblocks != 1 {
        return Ok(false);
    }
    let mut stream = read_dv_stream(host, rel, *dv_ref)?;
    append_delta_tail(&mut stream, marks, granule_rows, oracle)?;
    if stream.len() > SIFT_PAGE_PAYLOAD {
        return Ok(false);
    }
    let mut tx = XlogGuard::start(host, rel)?;
    let slot = tx.register_delta(dv_ref.blk)?;
    let mut pw = PageWriter::from_existing(tx.page_mut(slot))?;
    pw.write_payload_at(0, &stream)?;
    let _ = tx.commit(&SiftPageValidator)?;
    dv_ref.stream_len = stream.len() as u32;
    Ok(true)
}

/// Reads and decodes a `DelVec` directly from disk.
pub fn read_delvec<H: Host, O: XidOracle + ?Sized>(
    host: &H,
    rel: RelHandle,
    dv_ref: DvExtentRef,
    part_gen: u64,
    granule_rows: &[u16],
    oracle: &O,
) -> Result<DelVec, SiftError> {
    let raw = read_dv_stream(host, rel, dv_ref)?;
    DelVec::decode(&raw, part_gen, dv_ref.dv_gen, granule_rows, oracle)
}

/// Quarantines a retired `DV20` extent via `FsmEngine::quarantine_extent`.
pub fn retire_dv_extent<H: Host, L: BlockLifecycleHooks>(
    fsm: &FsmEngine<'_, H, L>,
    dv_ref: DvExtentRef,
    safe_xid: u64,
    horizons: &FsmHorizons,
) -> Result<(), SiftError> {
    let range = ExtentRange::new(dv_ref.blk, dv_ref.nblocks)?;
    let _ = fsm.quarantine_extent(range, safe_xid, horizons)?;
    Ok(())
}
