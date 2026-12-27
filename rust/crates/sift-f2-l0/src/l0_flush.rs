//! Sharded `L0SD` directory scan, totals calculation, and two-phase CoW flush/retire
//! state machine (`src/col/f2/l0/{shard_dir,shard_retire}.c`).

use sift_f2_fsm::BlockLifecycleHooks;
use sift_f2_wire::page::PageReader;
use sift_host::{BlockNo, Host, SiftError};

use crate::l0_href::href_verify_and_read;
use crate::l0_shard::FsmL0Store;
use crate::l0_wire::{
    L0BatchHeader, L0HeapRef, L0SlabPageHeader, SIFT_L0_SLAB_HDR_SIZE, read_dir_from_page,
};
use crate::pend_del::{
    PendDelPageHeader, PendDelRec, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_HDR_SIZE,
    SIFT_PEND_DEL_REC_SIZE,
};
use crate::wire::INVALID_BLOCK_NO;

/// Result collected by scanning an `L0SD` directory or cold slab anchor (`sift_l0_scan`).
#[derive(Clone, Debug, Default)]
pub struct L0ScanOutput {
    pub pages: Vec<BlockNo>,
    pub batches: Vec<Vec<u8>>,
    pub refs: Vec<L0HeapRef>,
    pub dels: Vec<PendDelRec>,
}

/// Scans an anchor (either a cold slab chain or an `L0SD` directory and all its shards,
/// optionally following `draining_slab_blk`), enforcing cycle detection (`sift_l0_scan`).
pub fn l0_scan<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    anchor: BlockNo,
    follow_draining: bool,
) -> Result<L0ScanOutput, SiftError> {
    let mut out = L0ScanOutput::default();
    let mut cur_dir = anchor.as_u32();
    let mut dir_steps = 0usize;

    while cur_dir != INVALID_BLOCK_NO {
        dir_steps += 1;
        if dir_steps > 65_536 {
            return Err(SiftError::CorruptIndex {
                msg: "sift l0: directory draining chain loops".to_owned(),
                detail: String::new(),
            });
        }
        let pg = store.read_page(cur_dir)?;
        let pr = PageReader::open(&pg)?;
        let hdr = L0SlabPageHeader::decode(pr.payload())?;
        if !hdr.is_dir() {
            scan_slab_chain(store, cur_dir, &mut out)?;
            break;
        }
        let (_, dir) = read_dir_from_page(&pg)?;
        out.pages.push(BlockNo::new(cur_dir));
        for s in 0..usize::from(dir.nshards) {
            scan_slab_chain(store, dir.slab_tail[s], &mut out)?;
            scan_pd_chain(store, dir.pd_tail[s], &mut out)?;
        }
        cur_dir = if follow_draining {
            dir.draining_slab_blk
        } else {
            INVALID_BLOCK_NO
        };
    }
    Ok(out)
}

fn walk_l0_chain<H: Host, L: BlockLifecycleHooks, F>(
    store: &FsmL0Store<'_, H, L>,
    tail: u32,
    loop_msg: &str,
    out: &mut L0ScanOutput,
    mut visit: F,
) -> Result<(), SiftError>
where
    F: FnMut(&[u8; sift_f2_wire::page::BLCKSZ], &[u8], &mut L0ScanOutput) -> Result<u32, SiftError>,
{
    let mut cur = tail;
    let mut steps = 0usize;
    while cur != INVALID_BLOCK_NO {
        steps += 1;
        if steps > 65_536 {
            return Err(SiftError::corrupt_index(loop_msg).with_detail(format!("blk={cur}")));
        }
        let pg = store.read_page(cur)?;
        let pr = PageReader::open(&pg)?;
        out.pages.push(BlockNo::new(cur));
        cur = visit(&pg, pr.payload(), out)?;
    }
    Ok(())
}

fn scan_slab_chain<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    tail: u32,
    out: &mut L0ScanOutput,
) -> Result<(), SiftError> {
    walk_l0_chain(
        store,
        tail,
        "sift l0: slab chain loops",
        out,
        |pg, pay, out| {
            let hdr = L0SlabPageHeader::decode(pay)?;
            if hdr.is_heapref() {
                let (_, refs) = href_verify_and_read(pg)?;
                out.refs.extend_from_slice(&refs);
            } else {
                let mut off = SIFT_L0_SLAB_HDR_SIZE;
                while off < pay.len() {
                    let bh = L0BatchHeader::decode(&pay[off..])?;
                    let end = off + bh.bytes as usize;
                    out.batches.push(pay[off..end].to_vec());
                    off = end;
                }
            }
            Ok(hdr.link_blk)
        },
    )
}

fn scan_pd_chain<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    tail: u32,
    out: &mut L0ScanOutput,
) -> Result<(), SiftError> {
    walk_l0_chain(
        store,
        tail,
        "sift l0: shard pending delete chain loops",
        out,
        |_pg, pay, out| {
            let hdr = PendDelPageHeader::decode(pay)?;
            let n = usize::from(hdr.nrecs);
            if n > SIFT_PEND_DEL_CAP {
                return Err(SiftError::corrupt_index(
                    "sift l0: shard pending delete nrecs exceeds cap",
                ));
            }
            for i in 0..n {
                let off = SIFT_PEND_DEL_HDR_SIZE + i * SIFT_PEND_DEL_REC_SIZE;
                out.dels
                    .push(PendDelRec::decode(&pay[off..off + SIFT_PEND_DEL_REC_SIZE])?);
            }
            Ok(hdr.link_blk)
        },
    )
}
