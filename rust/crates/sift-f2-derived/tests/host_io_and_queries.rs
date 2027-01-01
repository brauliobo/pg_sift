#![forbid(unsafe_code)]

#[allow(dead_code, unused_imports)]
mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use sift_f2_derived::v4::Lz4Codec;
use sift_f2_wire::abi_consts::derived_cube::SIFT_DREBUILD_NEW_PART;

use sift_f2_derived::host_io::dir::write_v2_v3_dir_io;
use sift_f2_derived::host_io::dir::{CountDirTouchedPagesArgs, count_dir_touched_pages};
use sift_f2_derived::host_io::dir_read::{DerivedRecSink, DirReadOut, read_cursor_node_io, read_dir_io};
use sift_f2_derived::host_io::epochs::{
    OldEpochTree, read_epoch_chain_io, read_epoch_tree_io, write_epoch_chain_io, write_epoch_tree_io,
};
use sift_f2_derived::host_io::ledger_queries::{
    ComputeFinishSourceArgs, EvalReclaimPreCoarseArgs, EvalTailCutFinalArgs, RetireDiffSink, compute_finish_source,
    compute_full_part_dirty_rows, eval_reclaim_pre_coarse, eval_tail_cut_final, granule_record_pos_io, is_fresh_tail,
    ledgers_payloads_identical_io, ledgers_same_records_io, lower_bound_io, records_unsettled_carry_ok,
    retirement_diff_io,
};
use sift_f2_derived::host_io::v4_write::{OldV4Dir, V4RootMeta, write_v4_dir_io, write_v4_dir_stream_io};
use sift_f2_derived::host_io::{DerivedPageHost, DerivedRecReader, DerivedRecStream};
use sift_f2_derived::record::{DerivedRecord, INVALID_BLOCK_NUMBER};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{
    DIR_HEADER, DerivedRootV4, SiftConnStamp, SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark,
    V4_BRANCH_ENTRY_V2_BYTES, V4_FLAG_LEAF_HASH, v4_leaf_content_hash,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, PageWriter, SiftPageType};
use sift_host::{MemHost, SiftError};

#[derive(Default)]
struct MemPageHost {
    next_blk: u32,
    pages: HashMap<u32, [u8; BLCKSZ]>,
}

impl DerivedPageHost for MemPageHost {
    fn read_page(&mut self, blk: u32, out: &mut [u8; BLCKSZ]) -> Result<(), SiftError> {
        let Some(p) = self.pages.get(&blk) else {
            return Err(SiftError::corrupt_index(format!("missing block {blk}")));
        };
        *out = *p;
        Ok(())
    }

    fn alloc_meta(&mut self) -> Result<u32, SiftError> {
        self.next_blk += 1;
        Ok(self.next_blk)
    }

    fn write_pages(&mut self, blks: &[u32], images: &[[u8; BLCKSZ]]) -> Result<(), SiftError> {
        for (&b, img) in blks.iter().zip(images.iter()) {
            self.pages.insert(b, *img);
        }
        Ok(())
    }
}

struct VecReader(Vec<[u8; 384]>);
impl DerivedRecReader for VecReader {
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
        Ok(self.0[idx])
    }
}

struct VecStream {
    items: Vec<[u8; 384]>,
    pos: usize,
}
impl DerivedRecStream for VecStream {
    fn next_raw(&mut self) -> Result<Option<[u8; 384]>, SiftError> {
        if self.pos < self.items.len() {
            let r = self.items[self.pos];
            self.pos += 1;
            Ok(Some(r))
        } else {
            Ok(None)
        }
    }
}

struct VecSink(Vec<[u8; 384]>);
impl DerivedRecSink for VecSink {
    fn put_record(&mut self, rec: &DerivedRecord) -> Result<(), SiftError> {
        let mut raw = [0u8; 384];
        rec.encode(&mut raw)?;
        self.0.push(raw);
        Ok(())
    }
}

fn make_raw_rec(src_gen: u64, derived_gen: u64, granule: u32, ngranules: u32) -> [u8; 384] {
    let mut r = DerivedRecord::default();
    r.link.src_gen = src_gen;
    r.link.derived_gen = derived_gen;
    r.part.part_gen = derived_gen;
    r.part.header_blk = 10 + (derived_gen as u32);
    r.part.ngranules = ngranules;
    r.part.nrows = 100;
    r.part.nbytes = 4096;
    r.granule = granule;
    let mut raw = [0u8; 384];
    r.encode(&mut raw).expect("encode");
    raw
}

fn make_link_hdr(mode: SiftDerivedLinkMode) -> [u8; 48] {
    let mut lh = [0u8; 48];
    lh[16] = SiftDerivedState::Ready as u8;
    lh[17] = mode as u8;
    lh
}

fn default_v4_meta(nrecords: usize) -> V4RootMeta<'static> {
    V4RootMeta {
        link_header_bytes: make_link_hdr(SiftDerivedLinkMode::GranuleLinks),
        link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
        nrecords,
        has_dv: false,
        lookup_certified: false,
        certified_lookup: [SiftConnStamp::default(); 2],
        has_diag: true,
        diag_flags: 0,
        diag_dirty_granules: 0,
        total_slack_bytes: 0,
        corr_ack_seq: 0,
        next_slice_id: 1,
        resume: SiftDerivedResumeCursor::default(),
        validated: SiftDerivedWatermark::default(),
        epochs: &[],
        epoch_digest: 0,
        ext_write_allowed: true,
    }
}

fn read_v4_all<C: Lz4Codec>(
    host: &mut MemPageHost,
    lz4: &C,
    root_blk: u32,
    gen_no: u64,
    n: usize,
) -> (DirReadOut, Vec<[u8; 384]>) {
    let mut sink = VecSink(Vec::with_capacity(n));
    let r =
        read_dir_io(host, lz4, &mut sink, root_blk, gen_no, n, true, true, true, true, false, false).expect("read v4");
    (r, sink.0)
}

fn old_v4_dir<'a>(nrecords: usize, r: &'a DirReadOut, root_blk: u32) -> OldV4Dir<'a> {
    OldV4Dir {
        nrecords,
        leaf_ends: &r.leaf_ends,
        blocks: &r.blocks,
        root_blk,
        validate_only: false,
        old_epoch_tree: None,
    }
}

/// Converts a 2-level `V4_FLAG_LEAF_HASH` root page in `host` into a legacy
/// `v4_flags == 0` 24-byte-branch root page for backward-compat testing.
fn downgrade_v4_root_to_v0_flags(host: &mut MemPageHost, root_blk: u32, generation: u64) {
    let raw = *host.pages.get(&root_blk).expect("root page");
    let pr = PageReader::open(&raw).expect("open root");
    let old = pr.payload();
    let n = u16::from_le_bytes([old[6], old[7]]) as usize;
    let body_off = DIR_HEADER + DerivedRootV4::WIRE_SIZE;
    let mut new_payload = Vec::with_capacity(body_off + n * 24);
    new_payload.extend_from_slice(&old[..body_off]);
    new_payload[DIR_HEADER + 106..DIR_HEADER + 108].copy_from_slice(&0u16.to_le_bytes());
    for i in 0..n {
        let off = body_off + i * V4_BRANCH_ENTRY_V2_BYTES;
        new_payload.extend_from_slice(&old[off..off + 24]);
    }
    let mut img = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(&mut img, SiftPageType::DerivedLink, generation, 0);
    pw.write_payload_at(0, &new_payload).expect("write payload");
    pw.seal().expect("seal");
    host.pages.insert(root_blk, img);
}

#[test]
fn epoch_chain_and_epoch_tree_io_roundtrip_and_cow() {
    let mut host = MemPageHost::default();
    let lz4 = MemHost::new();
    let epochs: Vec<SiftDerivedEpoch> = (1..=300u64)
        .map(|i| SiftDerivedEpoch { src_gen: i * 10, dv_gen: 0, ndead: 0, part_id: (i / 150) as u32, settled: 1 })
        .collect();

    // PGE2 chain write + read + CoW reuse.
    let (head, blks) =
        write_epoch_chain_io(&mut host, &epochs, None, None, false, 1, INVALID_BLOCK_NUMBER).expect("write chain");
    let wm = SiftDerivedWatermark { version: 1, head, count: epochs.len() as u32 };
    let rd = read_epoch_chain_io(&mut host, &wm, Some(&epochs), true).expect("read chain");
    assert!(rd.same);
    assert!(rd.is_rev);
    assert_eq!(rd.epochs, epochs);
    assert_eq!(rd.blocks, blks);

    let (head2, blks2) =
        write_epoch_chain_io(&mut host, &epochs, Some(&epochs), Some(&blks), true, 2, INVALID_BLOCK_NUMBER)
            .expect("cow chain");
    assert_eq!(head2, head);
    assert_eq!(blks2, blks);

    // PGE3 EpochTree write + read + CoW reuse.
    let tw = write_epoch_tree_io(&mut host, &lz4, &epochs, None, 3, INVALID_BLOCK_NUMBER, false).expect("write tree");
    let twm = SiftDerivedWatermark { version: 1, head: tw.root_blk, count: epochs.len() as u32 };
    let tr = read_epoch_tree_io(&mut host, &lz4, &twm, tw.levels, tw.npages, Some(&epochs), true).expect("read tree");
    assert!(tr.same);
    assert_eq!(tr.epochs, epochs);
    assert_eq!(tr.blocks, tw.pages);

    let tw2 = write_epoch_tree_io(
        &mut host,
        &lz4,
        &epochs,
        Some(OldEpochTree {
            epochs: &epochs,
            leaf_ends: &tr.leaf_ends,
            blocks: &tr.blocks,
            levels: usize::from(tw.levels),
        }),
        4,
        INVALID_BLOCK_NUMBER,
        false,
    )
    .expect("cow tree");
    assert_eq!(tw2.root_blk, tw.root_blk);
}

#[test]
fn v3_and_v4_dir_write_read_cursor_and_cow_roundtrip() {
    let mut host = MemPageHost::default();
    let lz4 = MemHost::new();
    let recs: Vec<[u8; 384]> = (1..=60u64).map(|i| make_raw_rec(i * 10, 1000 + i, 0, 1)).collect();
    let meta = default_v4_meta(recs.len());

    // V3 write -> read_dir_io -> cursor read.
    let mut cur = VecReader(recs.clone());
    let w3 = write_v2_v3_dir_io::<_, _, VecStream, VecReader>(
        &mut host,
        &mut cur,
        None,
        None,
        &meta,
        None,
        true,
        false,
        10,
        INVALID_BLOCK_NUMBER,
    )
    .expect("write v3");
    let mut sink3 = VecSink(Vec::new());
    let r3 =
        read_dir_io(&mut host, &lz4, &mut sink3, w3.root_blk, 10, recs.len(), true, false, true, false, false, false)
            .expect("read v3");
    assert_eq!(sink3.0, recs);
    assert_eq!(r3.nrecords, recs.len());
    assert!(
        count_dir_touched_pages(CountDirTouchedPagesArgs {
            nrecords: recs.len(),
            nleaves: r3.leaf_ends.len(),
            leaf_ends: Some(&r3.leaf_ends),
            blocks: &r3.blocks,
            lookup_certified: false,
            v3: true,
            v4: false,
            rec_derived_gens: None,
            moved_gens: &[],
            below: w3.root_blk
        }) >= 1
    );

    // V4 stream write -> read_dir_io -> V4 CoW write -> cursor read.
    let mut st = VecStream { items: recs.clone(), pos: 0 };
    let w4 = write_v4_dir_stream_io(&mut host, &mut st, &lz4, &meta, 20, false).expect("v4 stream");
    let (r4, out4) = read_v4_all(&mut host, &lz4, w4.root_blk, 20, recs.len());
    assert_eq!(out4, recs);

    let mut cur4 = VecReader(recs.clone());
    let mut prev4 = VecReader(recs.clone());
    let w4_cow = write_v4_dir_io(
        &mut host,
        &mut cur4,
        Some(&mut prev4),
        &lz4,
        &meta,
        Some(old_v4_dir(recs.len(), &r4, w4.root_blk)),
        21,
        INVALID_BLOCK_NUMBER,
        false,
    )
    .expect("v4 cow");
    let cnode = read_cursor_node_io(
        &mut host,
        &lz4,
        w4_cow.root_blk,
        21,
        recs.len(),
        0,
        0,
        &[0; 4],
        true,
        true,
        true,
        meta.link_mode,
        true,
        true,
        None,
        0,
        10,
        0,
    )
    .expect("cursor root");
    assert!(cnode.root.is_some());
}

#[test]
fn ledger_queries_retirement_and_tail_decisions() {
    let recs = vec![make_raw_rec(10, 100, 0, 2), make_raw_rec(10, 101, 2, 2), make_raw_rec(30, 102, 0, 1)];
    let mut r = VecReader(recs.clone());
    assert_eq!(lower_bound_io(&mut r, 3, false, 0, 0, 10).expect("lb"), 0);
    assert_eq!(lower_bound_io(&mut r, 3, true, 0, 10, 30).expect("lb2"), 2);
    assert_eq!(granule_record_pos_io(&mut r, 3, 10, 3).expect("gp"), 1);

    let mut ra = VecReader(recs.clone());
    let mut rb = VecReader(recs);
    assert!(ledgers_payloads_identical_io(&mut ra, &mut rb, 3).expect("pid"));
    assert!(ledgers_same_records_io(&mut ra, &mut rb, 3).expect("same"));
    assert!(records_unsettled_carry_ok(&mut ra, 3, 0, 10, true).expect("uc"));

    let prev_recs = vec![make_raw_rec(10, 99, 0, 2), make_raw_rec(20, 105, 0, 1)];
    let mut p = VecReader(prev_recs);
    struct DiffRec(Vec<u64>, Vec<u64>);
    impl RetireDiffSink for DiffRec {
        fn put_live_gen(&mut self, g: u64) -> Result<(), SiftError> {
            self.0.push(g);
            Ok(())
        }
        fn put_retired_part(&mut self, g: u64, _part: &[u8; 312]) -> Result<(), SiftError> {
            self.1.push(g);
            Ok(())
        }
    }
    let mut sink = DiffRec(Vec::new(), Vec::new());
    retirement_diff_io(&mut ra, 3, &mut p, 2, SiftDerivedLinkMode::GranuleLinks as u8, &mut sink).expect("diff");
    assert_eq!(sink.0, vec![100, 101, 102]);
    assert_eq!(sink.1, vec![99, 105]);

    let fs = compute_finish_source(ComputeFinishSourceArgs {
        is_preagg: true,
        link_mode: 3,
        src_gen: 10,
        src_nbytes: 4096,
        src_ngranules: 4,
        has_old: true,
        delta_bytes: 2048,
        delta_written: 0,
        before_scanned: 0,
        cur_scanned: 0,
        merged: true,
        build_yielded: false,
        yield_granule: 0,
        budget_hit: false,
    });
    assert!(fs.inc_reused_batches);
    assert_eq!(fs.preagg_stat_merges, 1);
    assert_eq!(fs.preagg_stat_granules, 4);

    assert_eq!(
        eval_reclaim_pre_coarse(EvalReclaimPreCoarseArgs {
            blocks: 100,
            is_preagg: true,
            reusable: 0,
            quarantine: 0,
            struct_pending: 0,
            total: 0,
            min_blocks: 8,
            pre_bloat_pct: 25,
            free_pct: 20
        }),
        (true, false, false)
    );
    assert!(is_fresh_tail(200, 100, 200, 10, 8));
    assert_eq!(
        eval_tail_cut_final(EvalTailCutFinalArgs {
            eff_hw: 1000,
            reusable: 200,
            avail2: 200,
            top: u32::MAX,
            rehome_cut: u32::MAX,
            min_blocks: 8,
            pieces_pct: 10,
            free_pct: 20,
            move_blocks: 128
        }),
        Some(872)
    );
    let (dr, reasons) = compute_full_part_dirty_rows(false, 500, 0, 0, 0, 0, false);
    assert_eq!(dr, 500);
    assert_eq!(reasons, SIFT_DREBUILD_NEW_PART);
}

#[derive(Default)]
struct CountingLz4 {
    compress_calls: AtomicUsize,
    decompress_calls: AtomicUsize,
}

impl Lz4Codec for CountingLz4 {
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        self.compress_calls.fetch_add(1, Ordering::Relaxed);
        common::lz4_block_compress(src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        self.decompress_calls.fetch_add(1, Ordering::Relaxed);
        common::lz4_block_decompress(src, dst)
    }
}

struct CountingReader {
    items: Vec<[u8; 384]>,
    get_raw_calls: usize,
}

impl DerivedRecReader for CountingReader {
    fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
        self.get_raw_calls += 1;
        Ok(self.items[idx])
    }
}

fn make_compact_raw_rec(src_gen: u64, derived_gen: u64, granule: u32, ngranules: u32) -> [u8; 384] {
    let mut r = DerivedRecord::default();
    r.link.src_gen = src_gen;
    r.link.derived_gen = derived_gen;
    r.part.part_gen = derived_gen;
    r.part.header_blk = 10 + (derived_gen as u32);
    r.part.dv_blk = INVALID_BLOCK_NUMBER;
    r.part.col_delta_blk = INVALID_BLOCK_NUMBER;
    r.part.tid_min = u64::MAX;
    r.part.ngranules = ngranules;
    r.part.nrows = 100;
    r.part.nbytes = 4096;
    r.granule = granule;
    let mut raw = [0u8; 384];
    r.encode(&mut raw).expect("encode");
    raw
}

#[test]
fn v4_cow_20k_records_lz4_incremental_publish_parity_and_perf() {
    const N: usize = 20_000;
    const MUTATED_IDXS: [usize; 10] = [0, 100, 2_500, 5_000, 7_500, 10_000, 12_500, 15_000, 17_500, 19_999];

    let old_recs: Vec<[u8; 384]> = (0..N)
        .map(|i| {
            let src_gen = ((i / 20) + 1) as u64 * 10;
            let granule = (i % 20) as u32;
            let derived_gen = 1_000 + i as u64;
            make_compact_raw_rec(src_gen, derived_gen, granule, 1)
        })
        .collect();

    let mut new_recs = old_recs.clone();
    for &idx in &MUTATED_IDXS {
        let src_gen = ((idx / 20) + 1) as u64 * 10;
        let granule = (idx % 20) as u32;
        let derived_gen = 200_000 + idx as u64;
        new_recs[idx] = make_compact_raw_rec(src_gen, derived_gen, granule, 1);
    }

    let meta = default_v4_meta(N);

    let mut host = MemPageHost::default();
    let lz4 = CountingLz4::default();

    let mut stream = VecStream { items: old_recs.clone(), pos: 0 };
    let w_old = write_v4_dir_stream_io(&mut host, &mut stream, &lz4, &meta, 100, true).expect("old v4");
    let (r_old, out_old) = read_v4_all(&mut host, &lz4, w_old.root_blk, 100, N);
    assert_eq!(out_old, old_recs);

    lz4.compress_calls.store(0, Ordering::Relaxed);
    lz4.decompress_calls.store(0, Ordering::Relaxed);

    let mut cur = CountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev = CountingReader { items: old_recs, get_raw_calls: 0 };

    let t0 = Instant::now();
    let w_new = write_v4_dir_io(
        &mut host,
        &mut cur,
        Some(&mut prev),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_old, w_old.root_blk)),
        101,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("new v4 cow");
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let compress_calls = lz4.compress_calls.load(Ordering::Relaxed);
    let get_raw_calls = cur.get_raw_calls + prev.get_raw_calls;

    eprintln!(
        "v4_cow_20k_bench: nleaves_old={} reused_pages={} lz4_compress={} cur_get_raw={} prev_get_raw={} total_get_raw={} elapsed_ms={:.2}",
        r_old.leaf_ends.len(),
        w_new.reused_pages,
        compress_calls,
        cur.get_raw_calls,
        prev.get_raw_calls,
        get_raw_calls,
        elapsed_ms,
    );

    let (r_new, out_new) = read_v4_all(&mut host, &lz4, w_new.root_blk, 101, N);
    assert_eq!(r_new.nrecords, N);
    assert_eq!(out_new, new_recs);
    assert_eq!(
        w_new.reused_pages,
        (r_old.leaf_ends.len() - MUTATED_IDXS.len()) as u64,
        "every untouched leaf should be CoW-reused"
    );
    assert!(compress_calls <= 150, "expected <= 150 LZ4 compress calls for 10 dirty leaves, got {compress_calls}");

    // Also verify compaction `below` threshold forces rewrite of high blocks
    // while preserving byte-exact parity, and verify insertions/deletions
    // shifting leaf boundaries.
    let mut shifted_recs = new_recs;
    shifted_recs.drain(500..520);
    shifted_recs.insert(10_000, make_compact_raw_rec(5_005, 500_001, 0, 1));
    shifted_recs.sort_by_key(|raw| {
        let r = DerivedRecord::decode(raw).expect("decode");
        (r.link.src_gen, r.granule, r.link.derived_gen)
    });
    let mut meta_shifted = meta;
    meta_shifted.nrecords = shifted_recs.len();
    let mut cur_s = CountingReader { items: shifted_recs.clone(), get_raw_calls: 0 };
    let mut prev_s = CountingReader { items: out_new, get_raw_calls: 0 };
    let below_cut = r_new.blocks[r_new.blocks.len() / 2];
    let w_shifted = write_v4_dir_io(
        &mut host,
        &mut cur_s,
        Some(&mut prev_s),
        &lz4,
        &meta_shifted,
        Some(old_v4_dir(N, &r_new, w_new.root_blk)),
        102,
        below_cut,
        true,
    )
    .expect("shifted v4 cow");
    let (r_shifted, out_shifted) = read_v4_all(&mut host, &lz4, w_shifted.root_blk, 102, shifted_recs.len());
    assert_eq!(r_shifted.nrecords, shifted_recs.len());
    assert_eq!(out_shifted, shifted_recs);
}

#[test]
fn v4_cow_50k_slice_vs_callback_parity_and_bench() {
    const N: usize = 50_000;
    const MUTATED_IDXS: [usize; 12] =
        [0, 500, 4_000, 9_999, 15_000, 20_500, 25_000, 30_000, 35_000, 40_000, 45_000, 49_999];

    let old_recs: Vec<[u8; 384]> = (0..N)
        .map(|i| {
            let src_gen = ((i / 25) + 1) as u64 * 10;
            let granule = (i % 25) as u32;
            let derived_gen = 1_000 + i as u64;
            make_compact_raw_rec(src_gen, derived_gen, granule, 1)
        })
        .collect();

    let mut new_recs = old_recs.clone();
    for &idx in &MUTATED_IDXS {
        let src_gen = ((idx / 25) + 1) as u64 * 10;
        let granule = (idx % 25) as u32;
        let derived_gen = 500_000 + idx as u64;
        new_recs[idx] = make_compact_raw_rec(src_gen, derived_gen, granule, 1);
    }

    let meta = default_v4_meta(N);

    let mut host = MemPageHost::default();
    let lz4 = CountingLz4::default();
    let mut stream = VecStream { items: old_recs.clone(), pos: 0 };
    let w_old = write_v4_dir_stream_io(&mut host, &mut stream, &lz4, &meta, 200, true).expect("old v4");
    let t_read = Instant::now();
    let (r_old, out_old) = read_v4_all(&mut host, &lz4, w_old.root_blk, 200, N);
    let read_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(out_old, old_recs);

    let mut cur_cb = CountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev_cb = CountingReader { items: old_recs.clone(), get_raw_calls: 0 };
    let t_cb = Instant::now();
    let w_cb = write_v4_dir_io(
        &mut host,
        &mut cur_cb,
        Some(&mut prev_cb),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_old, w_old.root_blk)),
        201,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("cb v4 cow");
    let cb_ms = t_cb.elapsed().as_secs_f64() * 1000.0;

    struct SliceCountingReader {
        items: Vec<[u8; 384]>,
        get_raw_calls: usize,
    }
    impl DerivedRecReader for SliceCountingReader {
        fn get_raw(&mut self, idx: usize) -> Result<[u8; 384], SiftError> {
            self.get_raw_calls += 1;
            Ok(self.items[idx])
        }
        fn raw_slice(&self) -> Option<&[[u8; 384]]> {
            Some(&self.items)
        }
    }

    let mut cur_sl = SliceCountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev_sl = SliceCountingReader { items: old_recs, get_raw_calls: 0 };
    let t_sl = Instant::now();
    let w_sl = write_v4_dir_io(
        &mut host,
        &mut cur_sl,
        Some(&mut prev_sl),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_old, w_old.root_blk)),
        201,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("slice v4 cow");
    let sl_ms = t_sl.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "v4_cow_50k_bench: read_dir_ms={:.2} cb_ms={:.2} sl_ms={:.2} cb_get_raw={} sl_get_raw={} reused_cb={} reused_sl={}",
        read_ms,
        cb_ms,
        sl_ms,
        cur_cb.get_raw_calls + prev_cb.get_raw_calls,
        cur_sl.get_raw_calls + prev_sl.get_raw_calls,
        w_cb.reused_pages,
        w_sl.reused_pages,
    );

    assert_eq!(cur_sl.get_raw_calls, 0);
    assert_eq!(prev_sl.get_raw_calls, 0);
    assert_eq!(w_sl.reused_pages, w_cb.reused_pages);
    assert_eq!(w_sl.blocks.len(), w_cb.blocks.len());

    let (r_cb, out_cb) = read_v4_all(&mut host, &lz4, w_cb.root_blk, 201, N);
    assert_eq!(r_cb.nrecords, N);
    assert_eq!(out_cb, new_recs);

    let (r_sl, out_sl) = read_v4_all(&mut host, &lz4, w_sl.root_blk, 201, N);
    assert_eq!(r_sl.nrecords, N);
    assert_eq!(r_sl.leaf_ends, r_cb.leaf_ends);
    assert_eq!(out_sl, new_recs);
}

#[test]
fn v4_leaf_hash_backward_compat_and_auto_upgrade() {
    const N: usize = 4_000;
    let old_recs: Vec<[u8; 384]> = (0..N)
        .map(|i| make_compact_raw_rec(((i / 20) + 1) as u64 * 10, 1_000 + i as u64, (i % 20) as u32, 1))
        .collect();
    let mut new_recs = old_recs.clone();
    for &idx in &[10usize, 2_500usize] {
        new_recs[idx] = make_compact_raw_rec(((idx / 20) + 1) as u64 * 10, 900_000 + idx as u64, (idx % 20) as u32, 1);
    }

    let meta = default_v4_meta(N);
    let mut host = MemPageHost::default();
    let lz4 = CountingLz4::default();
    let mut st = VecStream { items: old_recs.clone(), pos: 0 };
    let w_v2 = write_v4_dir_stream_io(&mut host, &mut st, &lz4, &meta, 300, true).expect("v2");
    let (r_v2, out_v2) = read_v4_all(&mut host, &lz4, w_v2.root_blk, 300, N);
    assert_eq!(r_v2.root.v4_flags, V4_FLAG_LEAF_HASH);
    assert_eq!(out_v2, old_recs);
    let hashes = r_v2.leaf_hashes.as_ref().expect("v2 leaf hashes");
    assert_eq!(hashes.len(), r_v2.leaf_ends.len());
    let mut prev_end = 0usize;
    for (&end, &h) in r_v2.leaf_ends.iter().zip(hashes.iter()) {
        assert_eq!(h, v4_leaf_content_hash(&old_recs[prev_end..end as usize]));
        prev_end = end as usize;
    }

    // Downgrade root to legacy v4_flags == 0 (24-byte branches) and verify read + auto-upgrade.
    downgrade_v4_root_to_v0_flags(&mut host, w_v2.root_blk, 300);
    let (r_leg, out_leg) = read_v4_all(&mut host, &lz4, w_v2.root_blk, 300, N);
    assert_eq!(r_leg.root.v4_flags, 0);
    assert!(r_leg.leaf_hashes.is_none());
    assert_eq!(out_leg, old_recs);

    let mut cur = CountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev = CountingReader { items: old_recs, get_raw_calls: 0 };
    let w_up = write_v4_dir_io(
        &mut host,
        &mut cur,
        Some(&mut prev),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_leg, w_v2.root_blk)),
        301,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("auto-upgrade write");
    assert_eq!(w_up.reused_pages, (r_leg.leaf_ends.len() - 2) as u64);

    let (r_up, out_up) = read_v4_all(&mut host, &lz4, w_up.root_blk, 301, N);
    assert_eq!(r_up.root.v4_flags, V4_FLAG_LEAF_HASH);
    assert!(r_up.leaf_hashes.is_some());
    assert_eq!(out_up, new_recs);

    let mut wire = [0u8; DerivedRootV4::WIRE_SIZE];
    let bad = DerivedRootV4 { v4_flags: 1 << 1, ..DerivedRootV4::default() };
    bad.encode(&mut wire).expect("encode");
    assert!(DerivedRootV4::decode(&wire).is_err());
}

#[test]
fn v4_leaf_hash_50k_cow_vs_legacy_bench() {
    const N: usize = 50_000;
    const MUTATED: [usize; 12] = [0, 500, 4_000, 9_999, 15_000, 20_500, 25_000, 30_000, 35_000, 40_000, 45_000, 49_999];
    let old_recs: Vec<[u8; 384]> = (0..N)
        .map(|i| make_compact_raw_rec(((i / 25) + 1) as u64 * 10, 1_000 + i as u64, (i % 25) as u32, 1))
        .collect();
    let mut new_recs = old_recs.clone();
    for &idx in &MUTATED {
        new_recs[idx] = make_compact_raw_rec(((idx / 25) + 1) as u64 * 10, 500_000 + idx as u64, (idx % 25) as u32, 1);
    }

    let meta = default_v4_meta(N);
    let mut host_v2 = MemPageHost::default();
    let lz4 = CountingLz4::default();
    let mut st = VecStream { items: old_recs.clone(), pos: 0 };
    let w_old = write_v4_dir_stream_io(&mut host_v2, &mut st, &lz4, &meta, 400, true).expect("old");
    let (r_old, _) = read_v4_all(&mut host_v2, &lz4, w_old.root_blk, 400, N);
    let nleaves = r_old.leaf_ends.len();

    let mut host_leg = MemPageHost { next_blk: host_v2.next_blk, pages: host_v2.pages.clone() };
    downgrade_v4_root_to_v0_flags(&mut host_leg, w_old.root_blk, 400);

    let mut cur_leg = CountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev_leg = CountingReader { items: old_recs.clone(), get_raw_calls: 0 };
    let t_leg = Instant::now();
    let w_leg = write_v4_dir_io(
        &mut host_leg,
        &mut cur_leg,
        Some(&mut prev_leg),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_old, w_old.root_blk)),
        401,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("legacy cow");
    let leg_ms = t_leg.elapsed().as_secs_f64() * 1000.0;

    let mut cur_v2 = CountingReader { items: new_recs.clone(), get_raw_calls: 0 };
    let mut prev_v2 = CountingReader { items: old_recs, get_raw_calls: 0 };
    let t_v2 = Instant::now();
    let w_v2 = write_v4_dir_io(
        &mut host_v2,
        &mut cur_v2,
        Some(&mut prev_v2),
        &lz4,
        &meta,
        Some(old_v4_dir(N, &r_old, w_old.root_blk)),
        401,
        INVALID_BLOCK_NUMBER,
        true,
    )
    .expect("hash cow");
    let v2_ms = t_v2.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "v4_leaf_hash_50k_bench: nleaves={} legacy_prev_get_raw={} hash_prev_get_raw={} legacy_ms={:.2} hash_ms={:.2} reused={}",
        nleaves, prev_leg.get_raw_calls, prev_v2.get_raw_calls, leg_ms, v2_ms, w_v2.reused_pages,
    );

    assert_eq!(w_v2.reused_pages, w_leg.reused_pages);
    assert_eq!(w_v2.reused_pages, (nleaves - MUTATED.len()) as u64);
    assert!(prev_leg.get_raw_calls > 40_000, "legacy should read old leaf bodies");
    assert!(
        prev_v2.get_raw_calls <= nleaves + 64,
        "V4_FLAG_LEAF_HASH should avoid old-leaf body reads: got {}",
        prev_v2.get_raw_calls
    );

    let (r_v2, out_v2) = read_v4_all(&mut host_v2, &lz4, w_v2.root_blk, 401, N);
    assert_eq!(r_v2.root.v4_flags, V4_FLAG_LEAF_HASH);
    assert_eq!(out_v2, new_recs);
}

#[test]
fn v4_validation_preserves_root_separators() {
    for (legacy, count, levels) in [(false, 4000, 2), (true, 4000, 2), (false, 80000, 3)] {
        let records: Vec<_> = (0..count).map(|i| make_compact_raw_rec(i + 1, 1_000 + i, 0, 1)).collect();
        let meta = default_v4_meta(records.len());
        let mut host = MemPageHost::default();
        let lz4 = CountingLz4::default();
        let mut stream = VecStream { items: records.clone(), pos: 0 };
        let original = write_v4_dir_stream_io(&mut host, &mut stream, &lz4, &meta, 300, false).unwrap();
        let root = original.root_blk;
        if legacy {
            downgrade_v4_root_to_v0_flags(&mut host, root, 300);
        }
        let (directory, _) = read_v4_all(&mut host, &lz4, root, 300, records.len());
        assert_eq!(directory.root.levels, levels, "leaves={}", directory.leaf_ends.len());
        assert!(directory.root.count[levels - 2] >= 3);
        let offset = DIR_HEADER + DerivedRootV4::WIRE_SIZE;
        let page = PageReader::open(&host.pages[&root]).unwrap();
        let before = page.payload()[offset..].to_vec();
        let mut old = old_v4_dir(records.len(), &directory, root);
        old.validate_only = true;
        let rewritten = write_v4_dir_io(
            &mut host,
            &mut VecReader(records.clone()),
            None::<&mut VecReader>,
            &lz4,
            &meta,
            Some(old),
            301,
            INVALID_BLOCK_NUMBER,
            false,
        )
        .unwrap();
        let after = PageReader::open(&host.pages[&rewritten.root_blk]).unwrap();
        assert!(before == after.payload()[offset..], "changed root separators for legacy={legacy}");
        assert_eq!(read_v4_all(&mut host, &lz4, rewritten.root_blk, 301, records.len()).1, records);
    }
}
