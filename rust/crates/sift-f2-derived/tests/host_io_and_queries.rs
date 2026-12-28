#![forbid(unsafe_code)]

use std::collections::HashMap;

use sift_f2_derived::host_io::dir::write_v2_v3_dir_io;
use sift_f2_derived::host_io::dir::{CountDirTouchedPagesArgs, count_dir_touched_pages};
use sift_f2_derived::host_io::dir_read::{DerivedRecSink, read_cursor_node_io, read_dir_io};
use sift_f2_derived::host_io::epochs::{
    OldEpochTree, read_epoch_chain_io, read_epoch_tree_io, write_epoch_chain_io,
    write_epoch_tree_io,
};
use sift_f2_derived::host_io::ledger_queries::{
    ComputeFinishSourceArgs, EvalReclaimPreCoarseArgs, EvalTailCutFinalArgs, RetireDiffSink,
    compute_finish_source, compute_full_part_dirty_rows, eval_reclaim_pre_coarse,
    eval_tail_cut_final, granule_record_pos_io, is_fresh_tail, ledgers_payloads_identical_io,
    ledgers_same_records_io, lower_bound_io, records_unsettled_carry_ok, retirement_diff_io,
};
use sift_f2_derived::host_io::v4_write::{
    OldV4Dir, V4RootMeta, write_v4_dir_io, write_v4_dir_stream_io,
};
use sift_f2_derived::host_io::{DerivedPageHost, DerivedRecReader, DerivedRecStream};
use sift_f2_derived::record::{DerivedRecord, INVALID_BLOCK_NUMBER};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{
    SiftConnStamp, SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark,
};
use sift_f2_wire::page::BLCKSZ;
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
    fn put_raw(&mut self, raw: &[u8; 384]) -> Result<(), SiftError> {
        self.0.push(*raw);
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

#[test]
fn epoch_chain_and_epoch_tree_io_roundtrip_and_cow() {
    let mut host = MemPageHost::default();
    let lz4 = MemHost::new();
    let epochs: Vec<SiftDerivedEpoch> = (1..=300u64)
        .map(|i| SiftDerivedEpoch {
            src_gen: i * 10,
            dv_gen: 0,
            ndead: 0,
            part_id: (i / 150) as u32,
            settled: 1,
        })
        .collect();

    // PGE2 chain write + read + CoW reuse.
    let (head, blks) = write_epoch_chain_io(
        &mut host,
        &epochs,
        None,
        None,
        false,
        1,
        INVALID_BLOCK_NUMBER,
    )
    .expect("write chain");
    let wm = SiftDerivedWatermark {
        version: 1,
        head,
        count: epochs.len() as u32,
    };
    let rd = read_epoch_chain_io(&mut host, &wm, Some(&epochs), true).expect("read chain");
    assert!(rd.same);
    assert!(rd.is_rev);
    assert_eq!(rd.epochs, epochs);
    assert_eq!(rd.blocks, blks);

    let (head2, blks2) = write_epoch_chain_io(
        &mut host,
        &epochs,
        Some(&epochs),
        Some(&blks),
        true,
        2,
        INVALID_BLOCK_NUMBER,
    )
    .expect("cow chain");
    assert_eq!(head2, head);
    assert_eq!(blks2, blks);

    // PGE3 EpochTree write + read + CoW reuse.
    let tw = write_epoch_tree_io(
        &mut host,
        &lz4,
        &epochs,
        None,
        3,
        INVALID_BLOCK_NUMBER,
        false,
    )
    .expect("write tree");
    let twm = SiftDerivedWatermark {
        version: 1,
        head: tw.root_blk,
        count: epochs.len() as u32,
    };
    let tr = read_epoch_tree_io(
        &mut host,
        &lz4,
        &twm,
        tw.levels,
        tw.npages,
        Some(&epochs),
        true,
    )
    .expect("read tree");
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
    let recs: Vec<[u8; 384]> = (1..=60u64)
        .map(|i| make_raw_rec(i * 10, 1000 + i, 0, 1))
        .collect();
    let meta = V4RootMeta {
        link_header_bytes: make_link_hdr(SiftDerivedLinkMode::GranuleLinks),
        link_mode: SiftDerivedLinkMode::GranuleLinks as u8,
        nrecords: recs.len(),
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
    };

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
    let r3 = read_dir_io(
        &mut host,
        &lz4,
        &mut sink3,
        w3.root_blk,
        10,
        recs.len(),
        true,
        false,
        true,
        false,
        false,
        false,
    )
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
    let mut st = VecStream {
        items: recs.clone(),
        pos: 0,
    };
    let w4 = write_v4_dir_stream_io(&mut host, &mut st, &lz4, &meta, 20, false).expect("v4 stream");
    let mut sink4 = VecSink(Vec::new());
    let r4 = read_dir_io(
        &mut host,
        &lz4,
        &mut sink4,
        w4.root_blk,
        20,
        recs.len(),
        true,
        true,
        true,
        true,
        false,
        false,
    )
    .expect("read v4");
    assert_eq!(sink4.0, recs);

    let mut cur4 = VecReader(recs.clone());
    let mut prev4 = VecReader(recs.clone());
    let w4_cow = write_v4_dir_io(
        &mut host,
        &mut cur4,
        Some(&mut prev4),
        &lz4,
        &meta,
        Some(OldV4Dir {
            nrecords: recs.len(),
            leaf_ends: &r4.leaf_ends,
            blocks: &r4.blocks,
            root_blk: w4.root_blk,
            validate_only: false,
            root_branches: &[],
            old_epoch_tree: None,
        }),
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
    let recs = vec![
        make_raw_rec(10, 100, 0, 2),
        make_raw_rec(10, 101, 2, 2),
        make_raw_rec(30, 102, 0, 1),
    ];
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
    retirement_diff_io(
        &mut ra,
        3,
        &mut p,
        2,
        SiftDerivedLinkMode::GranuleLinks as u8,
        &mut sink,
    )
    .expect("diff");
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
    assert_ne!(reasons, 0);
}
