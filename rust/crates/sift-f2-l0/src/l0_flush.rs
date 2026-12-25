//! Sharded `L0SD` directory scan, totals calculation, and two-phase CoW flush/retire
//! state machine (`src/col/f2/l0/{shard_dir,shard_retire}.c`).

use std::sync::atomic::Ordering;

use sift_f2_fsm::BlockLifecycleHooks;
use sift_f2_wire::page::{PageReader, PageWriter};
use sift_host::{BlockNo, Host, MAX_GENERIC_XLOG_PAGES, SiftError, SiftPageValidator, XlogGuard};

use crate::l0_href::{href_seal_page, href_verify_and_read};
use crate::l0_shard::{
    FsmL0Store, L0GroupCommit, L0ShardShm, dir_create, dir_read, update_flush_wanted,
};
use crate::l0_wire::{
    L0BatchHeader, L0HeapRef, L0ShardDirData, L0SlabPageHeader, L0Totals, SIFT_L0_FLUSH_NONE,
    SIFT_L0_SLAB_HDR_SIZE, format_dir_page, read_dir_from_page, seal_slab_page,
};
use crate::pend_del::{
    PendDelPageHeader, PendDelRec, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_HDR_SIZE,
    SIFT_PEND_DEL_REC_SIZE, SIFT_PEND_DEL_SEALED,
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

/// Computes totals under `dir` by reading shard tails (`sift_l0_dir_totals`).
pub fn dir_totals<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    dir: &L0ShardDirData,
    follow_draining: bool,
) -> Result<L0Totals, SiftError> {
    let mut tot = L0Totals {
        rows: 0,
        pages: 1,
        pd_pages: 0,
    };
    for s in 0..usize::from(dir.nshards) {
        if dir.slab_tail[s] != INVALID_BLOCK_NO {
            let pg = store.read_page(dir.slab_tail[s])?;
            let hdr = L0SlabPageHeader::decode(PageReader::open(&pg)?.payload())?;
            tot.rows += u64::from(hdr.chain_rows);
            tot.pages += u32::from(hdr.chain_pages);
        }
        tot.pd_pages += u32::from(dir.pd_pages[s]);
    }
    if follow_draining && dir.draining_slab_blk != INVALID_BLOCK_NO {
        let dr = dir_read(store, BlockNo::new(dir.draining_slab_blk))?;
        let sub = dir_totals(store, &dr, true)?;
        tot.rows += sub.rows;
        tot.pages += sub.pages;
        tot.pd_pages += sub.pd_pages;
    }
    Ok(tot)
}

/// Two-phase CoW flush state machine (`SiftL0Flush`: seal -> scan/write part -> publish -> retire).
#[derive(Debug)]
pub struct L0FlushState {
    pub old_dir: BlockNo,
    pub active_dir: Option<BlockNo>,
    pub replacement: Option<BlockNo>,
    pub floor_fxid: u64,
    pub flush_now_pages: u32,
}

impl L0FlushState {
    pub fn new(old_dir: BlockNo, floor_fxid: u64) -> Self {
        Self {
            old_dir,
            active_dir: None,
            replacement: None,
            floor_fxid,
            flush_now_pages: 0,
        }
    }

    /// Phase 1 (`sift_l0_flush_seal`): creates fresh `active_dir` pointing `draining_slab_blk`
    /// to `old_dir`, installs it in `shm`, invokes `commit_anchor`, and seals `old_dir` and all
    /// its shard tails.
    pub fn seal<H, L, F>(
        &mut self,
        store: &FsmL0Store<'_, H, L>,
        gc: &L0GroupCommit,
        shm: Option<&L0ShardShm>,
        mut commit_anchor: F,
    ) -> Result<BlockNo, SiftError>
    where
        H: Host,
        L: BlockLifecycleHooks,
        F: FnMut(BlockNo, L0Totals) -> Result<(), SiftError>,
    {
        let old = dir_read(store, self.old_dir)?;
        let active = dir_create(
            store,
            old.nshards,
            self.old_dir.as_u32(),
            old.dir_gen.saturating_add(1),
            old.dir_flags,
            self.floor_fxid,
        )?;
        let v1 = dir_read(store, active)?;
        if let Some(s) = shm {
            gc.with_all_shards(usize::from(old.nshards), || s.unload());
        }
        let totals = dir_totals(store, &v1, true)?;
        commit_anchor(active, totals)?;
        self.active_dir = Some(active);
        if let Some(s) = shm {
            gc.with_all_shards(usize::from(v1.nshards), || {
                s.install(active.as_u32(), &v1);
            });
        }
        let old_now = dir_read(store, self.old_dir)?;
        let mut targets: Vec<(BlockNo, bool)> = Vec::new();
        for s in 0..usize::from(old_now.nshards) {
            if old_now.slab_tail[s] != INVALID_BLOCK_NO {
                targets.push((BlockNo::new(old_now.slab_tail[s]), false));
            }
            if old_now.pd_tail[s] != INVALID_BLOCK_NO {
                targets.push((BlockNo::new(old_now.pd_tail[s]), true));
            }
        }
        targets.push((self.old_dir, false));

        for chunk in targets.chunks(MAX_GENERIC_XLOG_PAGES) {
            let mut tx = XlogGuard::start(store.host, store.rel)?;
            for &(blk, is_pd) in chunk {
                let slot = tx.register_delta(blk)?;
                if is_pd {
                    let mut ph =
                        PendDelPageHeader::decode(&tx.page(slot)[24..24 + SIFT_PEND_DEL_HDR_SIZE])?;
                    ph.flags |= SIFT_PEND_DEL_SEALED;
                    let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
                    ph.encode(&mut hbuf);
                    let mut pw = PageWriter::from_existing(tx.page_mut(slot))?;
                    pw.write_payload_at(0, &hbuf)?;
                    pw.seal()?;
                } else {
                    let sl =
                        L0SlabPageHeader::decode(&tx.page(slot)[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
                    if sl.is_heapref() {
                        href_seal_page(tx.page_mut(slot))?;
                    } else {
                        seal_slab_page(tx.page_mut(slot))?;
                    }
                }
            }
            let _ = tx.commit(&SiftPageValidator)?;
        }
        Ok(active)
    }

    /// Phase 3 (`sift_l0_flush_publish`): drops the `draining_slab_blk` pointer once the
    /// sealed `old_dir` has been flushed into a part. Returns `None` if `active_dir` is empty
    /// (partition returns to cold state), or `Some(v2_dir_blk)` otherwise.
    pub fn publish<H, L, F>(
        &mut self,
        store: &FsmL0Store<'_, H, L>,
        gc: &L0GroupCommit,
        shm: Option<&L0ShardShm>,
        mut publish_anchor: F,
    ) -> Result<Option<BlockNo>, SiftError>
    where
        H: Host,
        L: BlockLifecycleHooks,
        F: FnMut(Option<BlockNo>, L0Totals) -> Result<(), SiftError>,
    {
        let active = self.active_dir.ok_or_else(|| SiftError::Invariant {
            msg: "L0FlushState::publish called before seal".to_owned(),
        })?;
        let mut live = dir_read(store, active)?;
        if let Some(s) = shm {
            gc.with_all_shards(usize::from(live.nshards), || s.unload());
        }
        let totals = dir_totals(store, &live, false)?;
        let cold = totals.rows == 0 && totals.pd_pages == 0;
        let v2 = if cold {
            None
        } else {
            let (ext, g) = store.alloc_page()?;
            let blk = ext.range().start;
            live.draining_slab_blk = INVALID_BLOCK_NO;
            live.dir_gen = live.dir_gen.saturating_add(1);
            let mut tx = XlogGuard::start(store.host, store.rel)?;
            let slot = tx.register_full(blk)?;
            format_dir_page(tx.page_mut(slot), g, store.part_id, &live, self.floor_fxid)?;
            let proof = tx.commit(&SiftPageValidator)?;
            store.promote_live(ext, &proof, g);
            Some(blk)
        };
        self.replacement = v2;
        publish_anchor(v2, if cold { L0Totals::default() } else { totals })?;
        if let Some(s) = shm {
            s.flush_wanted.store(SIFT_L0_FLUSH_NONE, Ordering::Release);
            if let Some(v2_blk) = v2 {
                update_flush_wanted(&live, s, self.flush_now_pages);
                s.install(v2_blk.as_u32(), &live);
            }
        }
        Ok(v2)
    }

    /// Phase 4 (`sift_l0_flush_retire`): retires all drained blocks of `old_dir` (and `active_dir`
    /// itself once superseded by `v2` or cold transition) into FSM quarantine.
    pub fn retire<H: Host, L: BlockLifecycleHooks>(
        &self,
        store: &FsmL0Store<'_, H, L>,
        safe_xid: u64,
    ) -> Result<usize, SiftError> {
        let mut to_retire = l0_scan(store, self.old_dir, true)?.pages;
        if let Some(active) = self.active_dir {
            if self.replacement.is_none() {
                let mut act_pages = l0_scan(store, active, false)?.pages;
                to_retire.append(&mut act_pages);
            } else {
                to_retire.push(active);
            }
        }
        to_retire.sort_unstable_by_key(|b| b.as_u32());
        to_retire.dedup();
        store.retire_blocks(&to_retire, safe_xid)?;
        Ok(to_retire.len())
    }
}
