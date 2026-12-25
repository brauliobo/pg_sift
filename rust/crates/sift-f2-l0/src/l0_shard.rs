//! Sharded L0 Slab Chains (`L0SD`), `FsmL0Store` adapter over `FsmEngine` + `XlogGuard`,
//! lock-striped `L0GroupCommit` batching, directory scan, and two-phase CoW flush/retire
//! matching `src/col/f2/l0/{shard_dir,shard_retire,group_commit}.{h,c}`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_f2_fsm::{BlockLifecycleHooks, FsmEngine, FsmHorizons};
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType,
};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, CommitProof, ExtentRange, Host,
    MAX_GENERIC_XLOG_PAGES, RelHandle, SiftError, SiftPageValidator, XlogGuard,
};

use crate::l0_href::{href_add_to_page, href_format_page, href_page_room, href_seal_page};
use crate::l0_wire::{
    L0BatchHeader, L0HeapRef, L0ShardDirData, L0SlabPageHeader, SIFT_L0_DIR_HEAPREF,
    SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE, SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_RUNNING,
    SIFT_L0_HEAPREF_HARD_PAGES, SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_SHARD_ABS_MAX,
    SIFT_L0_SLAB_FLUSH_ROWS, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_WATCHDOG_PAGES,
    append_batch_to_slab_page, format_batch_slab_page, format_dir_page, read_dir_from_page,
    seal_slab_page,
};
use crate::pend_del::{
    PendDelPageHeader, PendDelRec, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_MAGIC,
    SIFT_PEND_DEL_PLAIN, SIFT_PEND_DEL_REC_SIZE, SIFT_PEND_DEL_REV, SIFT_PEND_DEL_SEALED,
    SIFT_PEND_DEL_SHARD_DIR, pd_set_chain_pages,
};
use crate::wire::{INVALID_BLOCK_NO, INVALID_FULL_XID, XidOracle, fxid_is_valid, xid_is_normal};

pub const SIFT_L0_GC_MAX_BATCH: usize = 16;
pub const SIFT_L0_GC_MAX_DELS: usize = 32;
pub const SIFT_L0_GC_MAX_BYTES: usize = 3584;
pub const SIFT_L0_GC_SHARD_MASK: u16 = 0x00FF;
pub const SIFT_L0_GC_SHARD_HEAPREF: u16 = 0x8000;

/// Group-commit outcome (`SIFT_L0_GC_*`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum L0GcResult {
    Applied,
    Stale,
    NoPages,
    NotHot,
    OtherKind,
    Moved,
}

/// One request submitted to a shard's group commit (`SiftL0GcReq`).
#[derive(Clone, Debug)]
pub struct L0GcReq {
    pub part_id: u32,
    pub shard_id: u16,
    pub expect_dir_blk: u32,
    pub slab_payload: Vec<u8>,
    pub dels: Vec<PendDelRec>,
    pub is_heapref: bool,
}

/// Atomic per-partition hot shard cache line (`SiftL0ShardShm`).
#[derive(Debug)]
pub struct L0ShardShm {
    pub rel_id: u64,
    pub part_id: u64,
    pub write_epoch: AtomicU64,
    pub dir_blk: AtomicU32,
    pub nshards: AtomicU32,
    pub tail: [AtomicU32; SIFT_L0_SHARD_ABS_MAX],
    pub pd_tail: [AtomicU32; SIFT_L0_SHARD_ABS_MAX],
    pub flush_wanted: AtomicU32,
    pub claimed: AtomicU32,
    pub heapref: AtomicU32,
    pub active: AtomicU32,
}

impl L0ShardShm {
    pub fn new() -> Self {
        Self {
            rel_id: 0,
            part_id: 0,
            write_epoch: AtomicU64::new(0),
            dir_blk: AtomicU32::new(INVALID_BLOCK_NO),
            nshards: AtomicU32::new(0),
            tail: core::array::from_fn(|_| AtomicU32::new(INVALID_BLOCK_NO)),
            pd_tail: core::array::from_fn(|_| AtomicU32::new(INVALID_BLOCK_NO)),
            flush_wanted: AtomicU32::new(SIFT_L0_FLUSH_NONE),
            claimed: AtomicU32::new(0),
            heapref: AtomicU32::new(0),
            active: AtomicU32::new(0),
        }
    }

    pub fn install(&self, dir_blk: u32, dir: &L0ShardDirData) {
        for s in 0..SIFT_L0_SHARD_ABS_MAX {
            self.tail[s].store(dir.slab_tail[s], Ordering::Relaxed);
            self.pd_tail[s].store(dir.pd_tail[s], Ordering::Relaxed);
        }
        self.nshards
            .store(u32::from(dir.nshards), Ordering::Relaxed);
        self.heapref
            .store(u32::from(dir.is_heapref()), Ordering::Relaxed);
        self.dir_blk.store(dir_blk, Ordering::Release);
    }

    pub fn unload(&self) {
        self.dir_blk.store(INVALID_BLOCK_NO, Ordering::Release);
    }
}

impl Default for L0ShardShm {
    fn default() -> Self {
        Self::new()
    }
}

/// Lock-striped group commit coordinator for sharded L0 appends (`SiftL0GroupCommit`).
#[derive(Debug)]
pub struct L0GroupCommit {
    stripes: [Mutex<()>; SIFT_L0_SHARD_ABS_MAX],
}

impl L0GroupCommit {
    pub fn new() -> Self {
        Self {
            stripes: core::array::from_fn(|_| Mutex::new(())),
        }
    }

    /// Acquires shard lock `shard` and invokes `f`.
    pub fn with_shard<T>(&self, shard: usize, f: impl FnOnce() -> T) -> T {
        let _guard = self.stripes[shard % SIFT_L0_SHARD_ABS_MAX]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        f()
    }

    /// Acquires all shard locks `0..nshards` in canonical ascending order (for flush seal/publish).
    pub fn with_all_shards<T>(&self, nshards: usize, f: impl FnOnce() -> T) -> T {
        let count = nshards.min(SIFT_L0_SHARD_ABS_MAX);
        let mut guards = Vec::with_capacity(count);
        for s in 0..count {
            guards.push(self.stripes[s].lock().unwrap_or_else(|e| e.into_inner()));
        }
        f()
    }
}

impl Default for L0GroupCommit {
    fn default() -> Self {
        Self::new()
    }
}

/// Storage adapter connecting `L0ShardDir` to `FsmEngine` + `XlogGuard` + `BlockLifecycleHooks`.
#[derive(Debug)]
pub struct FsmL0Store<'a, H: Host, L: BlockLifecycleHooks> {
    pub fsm: &'a FsmEngine<'a, H, L>,
    pub host: &'a H,
    pub lifecycle: &'a L,
    pub rel: RelHandle,
    pub part_id: u32,
    pub horizons: FsmHorizons,
    next_gen: AtomicU64,
}

impl<'a, H: Host, L: BlockLifecycleHooks> FsmL0Store<'a, H, L> {
    pub fn new(
        fsm: &'a FsmEngine<'a, H, L>,
        host: &'a H,
        lifecycle: &'a L,
        rel: RelHandle,
        part_id: u32,
        horizons: FsmHorizons,
    ) -> Self {
        Self {
            fsm,
            host,
            lifecycle,
            rel,
            part_id,
            horizons,
            next_gen: AtomicU64::new(1),
        }
    }

    pub fn next_gen(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }

    pub fn alloc_page(&self) -> Result<(AllocatedExtent, u64), SiftError> {
        let ext = self.fsm.alloc_meta_page(&self.horizons)?;
        Ok((ext, self.next_gen()))
    }

    pub fn promote_live(&self, ext: AllocatedExtent, proof: &CommitProof, generation: u64) {
        let _ = self
            .lifecycle
            .on_promote_live(ext, proof, BlockOwnerKind::L0Slab, generation);
    }

    pub fn read_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        self.host.read_page(self.rel, blk, &mut buf)?;
        Ok(buf)
    }

    pub fn retire_blocks(&self, blocks: &[BlockNo], safe_xid: u64) -> Result<(), SiftError> {
        for &blk in blocks {
            let range = ExtentRange::single(blk)?;
            let _ = self
                .fsm
                .quarantine_extent(range, safe_xid, &self.horizons)?;
        }
        Ok(())
    }
}

/// Creates a fresh `L0SD` directory with `nshards` initialized shard slab tails
/// (`sift_l0_dir_create`).
pub fn dir_create<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    nshards: u16,
    draining: u32,
    dir_gen: u64,
    dir_flags: u16,
    floor_fxid: u64,
) -> Result<BlockNo, SiftError> {
    let ns = usize::from(nshards);
    if ns == 0 || ns > SIFT_L0_SHARD_ABS_MAX {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid L0 shard count {nshards}"),
        });
    }
    let mut d = L0ShardDirData::fresh(nshards, dir_gen, draining, dir_flags);
    let href = d.is_heapref();
    alloc_and_commit_dir_shards(store, &mut d, 0, ns, href, floor_fxid)
}

fn alloc_and_commit_dir_shards<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    d: &mut L0ShardDirData,
    start_shard: usize,
    ns: usize,
    href: bool,
    min_xid: u64,
) -> Result<BlockNo, SiftError> {
    let (dir_ext, dir_page_gen) = store.alloc_page()?;
    let dir_blk = dir_ext.range().start;
    let mut shard_exts = Vec::with_capacity(ns.saturating_sub(start_shard));
    for s in start_shard..ns {
        let (ext, g) = store.alloc_page()?;
        d.slab_tail[s] = ext.range().start.as_u32();
        d.slab_pages[s] = 1;
        shard_exts.push((ext, g));
    }
    commit_shard_slabs(store, &mut shard_exts, href)?;

    let mut tx = XlogGuard::start(store.host, store.rel)?;
    let slot = tx.register_full(dir_blk)?;
    format_dir_page(tx.page_mut(slot), dir_page_gen, store.part_id, d, min_xid)?;
    let proof = tx.commit(&SiftPageValidator)?;
    store.promote_live(dir_ext, &proof, dir_page_gen);
    Ok(dir_blk)
}

fn commit_shard_slabs<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    shard_exts: &mut Vec<(sift_host::AllocatedExtent, u64)>,
    href: bool,
) -> Result<(), SiftError> {
    while !shard_exts.is_empty() {
        let take = shard_exts.len().min(MAX_GENERIC_XLOG_PAGES);
        let mut tx = XlogGuard::start(store.host, store.rel)?;
        for (ext, g) in &shard_exts[..take] {
            let slot = tx.register_full(ext.range().start)?;
            if href {
                href_format_page(tx.page_mut(slot), *g, store.part_id, INVALID_BLOCK_NO, 1, 0)?;
            } else {
                format_batch_slab_page(
                    tx.page_mut(slot),
                    *g,
                    store.part_id,
                    INVALID_BLOCK_NO,
                    1,
                    0,
                )?;
            }
        }
        let proof = tx.commit(&SiftPageValidator)?;
        for (ext, g) in shard_exts.drain(..take) {
            store.promote_live(ext, &proof, g);
        }
    }
    Ok(())
}

/// Promotes a cold slab chain at `cold_tail` into shard 0 of a new `L0SD` directory
/// (`sift_l0_dir_promote`).
pub fn dir_promote<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    cold_tail: BlockNo,
    nshards: u16,
    floor_fxid: u64,
) -> Result<BlockNo, SiftError> {
    let ns = usize::from(nshards);
    if ns == 0 || ns > SIFT_L0_SHARD_ABS_MAX {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid L0 shard count {nshards}"),
        });
    }
    let mut min_xid = floor_fxid;
    let mut cur = cold_tail.as_u32();
    let mut d = L0ShardDirData::default();
    let mut href = false;
    let mut steps = 0u32;

    while cur != INVALID_BLOCK_NO {
        if steps >= SIFT_L0_HEAPREF_HARD_PAGES {
            return Err(SiftError::CorruptIndex {
                msg: "sift l0: cold chain exceeds hard page limit on promote".to_owned(),
                detail: format!("tail={}", cold_tail.as_u32()),
            });
        }
        let pg = store.read_page(cur)?;
        let hdr = L0SlabPageHeader::decode(PageReader::open(&pg)?.payload())?;
        if steps == 0 {
            href = hdr.is_heapref();
            d = L0ShardDirData::fresh(
                nshards,
                1,
                INVALID_BLOCK_NO,
                if href { SIFT_L0_DIR_HEAPREF } else { 0 },
            );
            d.slab_tail[0] = cold_tail.as_u32();
            d.slab_pages[0] = hdr.chain_pages;
            d.slab_rows[0] = hdr.chain_rows;
        }
        if fxid_is_valid(hdr.min_xid) && (!fxid_is_valid(min_xid) || hdr.min_xid < min_xid) {
            min_xid = hdr.min_xid;
        }
        cur = hdr.link_blk;
        steps += 1;
    }

    alloc_and_commit_dir_shards(store, &mut d, 1, ns, href, min_xid)
}

/// Reads an `L0SD` directory from disk (`sift_l0_dir_read`).
pub fn dir_read<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    blk: BlockNo,
) -> Result<L0ShardDirData, SiftError> {
    let pg = store.read_page(blk.as_u32())?;
    let (_, dir) = read_dir_from_page(&pg)?;
    Ok(dir)
}

/// Formats a shard pending-delete page (`sift_l0_pd_format`).
fn format_shard_pd_page(
    page: &mut [u8; BLCKSZ],
    generation: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
) -> Result<(), SiftError> {
    let mut pw = PageWriter::init(page, SiftPageType::PendDel, generation, part_id);
    let hdr = PendDelPageHeader {
        magic: SIFT_PEND_DEL_MAGIC,
        flags: pd_set_chain_pages(
            SIFT_PEND_DEL_REV | SIFT_PEND_DEL_SHARD_DIR | SIFT_PEND_DEL_PLAIN,
            chain_pages,
        ),
        nrecs: 0,
        crc32c: 0,
        link_blk: prev_blk,
        min_xid: INVALID_FULL_XID,
        max_xid: INVALID_FULL_XID,
    };
    let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)
}

fn pd_page_free_slots(page: &[u8; BLCKSZ]) -> Result<usize, SiftError> {
    let pr = PageReader::open(page)?;
    let used = pr.used();
    if used < SIFT_PEND_DEL_HDR_SIZE {
        return Err(SiftError::CorruptIndex {
            msg: "sift l0: shard pd page used < header".to_owned(),
            detail: String::new(),
        });
    }
    let held = (used - SIFT_PEND_DEL_HDR_SIZE) / SIFT_PEND_DEL_REC_SIZE;
    Ok(SIFT_PEND_DEL_CAP.saturating_sub(held))
}

fn append_dels_to_shard_pd<O: XidOracle + ?Sized>(
    page: &mut [u8; BLCKSZ],
    dels: &[PendDelRec],
    oracle: &O,
) -> Result<(), SiftError> {
    if dels.is_empty() {
        return Ok(());
    }
    let mut pw = PageWriter::from_existing(page)?;
    let used = usize::from(pw.header().pd_lower) - SIFT_PAGE_DATA_OFFSET;
    let mut hdr = PendDelPageHeader::decode(&pw.as_bytes()[24..24 + SIFT_PEND_DEL_HDR_SIZE])?;
    let mut raw = vec![0u8; dels.len() * SIFT_PEND_DEL_REC_SIZE];
    for (i, &d) in dels.iter().enumerate() {
        d.encode(&mut raw[i * SIFT_PEND_DEL_REC_SIZE..(i + 1) * SIFT_PEND_DEL_REC_SIZE]);
        if !d.is_succ() && xid_is_normal(d.xmax) {
            let fx = oracle.full_xid(d.xmax);
            if !fxid_is_valid(hdr.min_xid) || fx < hdr.min_xid {
                hdr.min_xid = fx;
            }
            if !fxid_is_valid(hdr.max_xid) || fx > hdr.max_xid {
                hdr.max_xid = fx;
            }
        }
    }
    pw.write_payload_at(used, &raw)?;
    hdr.nrecs = hdr.nrecs.saturating_add(dels.len() as u16);
    let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
    hdr.encode(&mut hbuf);
    pw.write_payload_at(0, &hbuf)
}

pub(crate) fn update_flush_wanted(dir: &L0ShardDirData, shm: &L0ShardShm, limit: u32) {
    let mut rows = 0u64;
    let mut pages = 0u32;
    for s in 0..usize::from(dir.nshards) {
        rows += u64::from(dir.slab_rows[s]);
        pages += u32::from(dir.slab_pages[s]) + u32::from(dir.pd_pages[s]);
    }
    let flush_now = if limit != 0 {
        limit
    } else {
        SIFT_L0_SLAB_WATCHDOG_PAGES
    };
    let flush_async = (flush_now / 4).min(512);
    let want = if pages >= flush_now {
        SIFT_L0_FLUSH_NOW
    } else if rows >= 2 * u64::from(SIFT_L0_SLAB_FLUSH_ROWS) || pages >= flush_async {
        SIFT_L0_FLUSH_ASYNC
    } else {
        SIFT_L0_FLUSH_NONE
    };
    let mut cur = shm.flush_wanted.load(Ordering::Acquire);
    while cur < SIFT_L0_FLUSH_RUNNING && want > cur {
        match shm
            .flush_wanted
            .compare_exchange_weak(cur, want, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

/// Applies a batch of group-commit requests to one shard of a hot `L0SD` directory,
/// rotating slab and pending-delete tails atomically with the directory page (`sift_l0_shard_apply`).
pub fn shard_apply_batch<H: Host, L: BlockLifecycleHooks, O: XidOracle + ?Sized>(
    store: &FsmL0Store<'_, H, L>,
    gc: &L0GroupCommit,
    shm: &L0ShardShm,
    reqs: &[L0GcReq],
    flush_now_pages: u32,
    oracle: &O,
) -> Result<Vec<L0GcResult>, SiftError> {
    if reqs.is_empty() {
        return Ok(Vec::new());
    }
    let shard = usize::from(reqs[0].shard_id & SIFT_L0_GC_SHARD_MASK);
    let href = reqs[0].is_heapref;

    gc.with_shard(shard, || {
        let dir_blk = shm.dir_blk.load(Ordering::Acquire);
        if dir_blk == INVALID_BLOCK_NO || reqs[0].expect_dir_blk != dir_blk {
            return Ok(vec![L0GcResult::Stale; reqs.len()]);
        }
        shm.write_epoch.fetch_add(1, Ordering::AcqRel);

        let mut results = vec![L0GcResult::Stale; reqs.len()];
        let mut done = 0usize;

        while done < reqs.len() {
            let tail_blk = shm.tail[shard].load(Ordering::Acquire);
            let pd_blk = shm.pd_tail[shard].load(Ordering::Acquire);

            let mut tx = XlogGuard::start(store.host, store.rel)?;
            let slab_slot = tx.register_delta(BlockNo::new(tail_blk))?;
            let pd_slot = if pd_blk != INVALID_BLOCK_NO {
                Some(tx.register_delta(BlockNo::new(pd_blk))?)
            } else {
                None
            };

            let mut changed = false;
            let mut need_slab_rot = false;
            let mut need_pd_rot = false;
            let from = done;

            while done < reqs.len() {
                let it = &reqs[done];
                let slab_fits = if it.slab_payload.is_empty() {
                    true
                } else if href {
                    let nrefs = it.slab_payload.len() / SIFT_L0_HREF_WIRE_SIZE;
                    href_page_room(tx.page(slab_slot))? >= nrefs
                } else {
                    let used = PageReader::open(tx.page(slab_slot))?.used();
                    SIFT_PAGE_PAYLOAD.saturating_sub(used) >= it.slab_payload.len()
                };
                let pd_fits = if it.dels.is_empty() {
                    true
                } else if let Some(ps) = pd_slot {
                    pd_page_free_slots(tx.page(ps))? >= it.dels.len()
                } else {
                    false
                };
                if !slab_fits || !pd_fits {
                    need_slab_rot = !slab_fits;
                    need_pd_rot = !pd_fits;
                    break;
                }
                if !it.slab_payload.is_empty() {
                    if href {
                        let nrefs = it.slab_payload.len() / SIFT_L0_HREF_WIRE_SIZE;
                        let mut parsed = Vec::with_capacity(nrefs);
                        for k in 0..nrefs {
                            parsed.push(L0HeapRef::decode(
                                &it.slab_payload[k * SIFT_L0_HREF_WIRE_SIZE..],
                            )?);
                        }
                        href_add_to_page(tx.page_mut(slab_slot), &parsed, oracle)?;
                    } else {
                        let bh = L0BatchHeader::decode(&it.slab_payload)?;
                        let fxid = oracle.full_xid(bh.xmin);
                        append_batch_to_slab_page(tx.page_mut(slab_slot), &it.slab_payload, fxid)?;
                    }
                    changed = true;
                }
                if !it.dels.is_empty()
                    && let Some(ps) = pd_slot
                {
                    append_dels_to_shard_pd(tx.page_mut(ps), &it.dels, oracle)?;
                    changed = true;
                }
                done += 1;
            }

            if changed {
                let _ = tx.commit(&SiftPageValidator)?;
                for res in &mut results[from..done] {
                    *res = L0GcResult::Applied;
                }
            } else {
                tx.abort();
            }

            if need_slab_rot {
                rotate_slab(store, shm, dir_blk, shard, href, flush_now_pages)?;
            }
            if need_pd_rot {
                rotate_pd(store, shm, dir_blk, shard, flush_now_pages)?;
            }
        }
        Ok(results)
    })
}

fn rotate_slab<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    shm: &L0ShardShm,
    dir_blk: u32,
    shard: usize,
    href: bool,
    flush_now_pages: u32,
) -> Result<(), SiftError> {
    let old_blk = shm.tail[shard].load(Ordering::Acquire);
    let (new_ext, new_gen) = store.alloc_page()?;
    let new_blk = new_ext.range().start;

    let mut tx = XlogGuard::start(store.host, store.rel)?;
    let np = tx.register_full(new_blk)?;
    let op = tx.register_delta(BlockNo::new(old_blk))?;
    let dp = tx.register_delta(BlockNo::new(dir_blk))?;

    if href {
        href_seal_page(tx.page_mut(op))?;
    } else {
        seal_slab_page(tx.page_mut(op))?;
    }
    let old_hdr = L0SlabPageHeader::decode(&tx.page(op)[24..24 + SIFT_L0_SLAB_HDR_SIZE])?;
    let next_pages = old_hdr.chain_pages.saturating_add(1);
    if href {
        href_format_page(
            tx.page_mut(np),
            new_gen,
            store.part_id,
            old_blk,
            next_pages,
            old_hdr.chain_rows,
        )?;
    } else {
        format_batch_slab_page(
            tx.page_mut(np),
            new_gen,
            store.part_id,
            old_blk,
            next_pages,
            old_hdr.chain_rows,
        )?;
    }

    let (_, mut dir) = read_dir_from_page(tx.page(dp))?;
    dir.slab_tail[shard] = new_blk.as_u32();
    dir.slab_pages[shard] = next_pages;
    dir.slab_rows[shard] = old_hdr.chain_rows;
    let mut dpw = PageWriter::from_existing(tx.page_mut(dp))?;
    dpw.write_payload_at(SIFT_L0_SLAB_HDR_SIZE, &dir.encode())?;
    update_flush_wanted(&dir, shm, flush_now_pages);

    let proof = tx.commit(&SiftPageValidator)?;
    store.promote_live(new_ext, &proof, new_gen);
    shm.tail[shard].store(new_blk.as_u32(), Ordering::Release);
    Ok(())
}

fn rotate_pd<H: Host, L: BlockLifecycleHooks>(
    store: &FsmL0Store<'_, H, L>,
    shm: &L0ShardShm,
    dir_blk: u32,
    shard: usize,
    flush_now_pages: u32,
) -> Result<(), SiftError> {
    let old_blk = shm.pd_tail[shard].load(Ordering::Acquire);
    let (new_ext, new_gen) = store.alloc_page()?;
    let new_blk = new_ext.range().start;

    let mut tx = XlogGuard::start(store.host, store.rel)?;
    let np = tx.register_full(new_blk)?;
    if old_blk != INVALID_BLOCK_NO {
        let op = tx.register_delta(BlockNo::new(old_blk))?;
        let mut ph = PendDelPageHeader::decode(&tx.page(op)[24..24 + SIFT_PEND_DEL_HDR_SIZE])?;
        ph.flags |= SIFT_PEND_DEL_SEALED;
        let mut hbuf = [0u8; SIFT_PEND_DEL_HDR_SIZE];
        ph.encode(&mut hbuf);
        let mut opw = PageWriter::from_existing(tx.page_mut(op))?;
        opw.write_payload_at(0, &hbuf)?;
        opw.seal()?;
    }
    let dp = tx.register_delta(BlockNo::new(dir_blk))?;
    let (_, mut dir) = read_dir_from_page(tx.page(dp))?;
    dir.pd_pages[shard] = dir.pd_pages[shard].saturating_add(1);
    let pages = dir.pd_pages[shard];
    format_shard_pd_page(tx.page_mut(np), new_gen, store.part_id, old_blk, pages)?;
    dir.pd_tail[shard] = new_blk.as_u32();
    let mut dpw = PageWriter::from_existing(tx.page_mut(dp))?;
    dpw.write_payload_at(SIFT_L0_SLAB_HDR_SIZE, &dir.encode())?;
    update_flush_wanted(&dir, shm, flush_now_pages);

    let proof = tx.commit(&SiftPageValidator)?;
    store.promote_live(new_ext, &proof, new_gen);
    shm.pd_tail[shard].store(new_blk.as_u32(), Ordering::Release);
    Ok(())
}
