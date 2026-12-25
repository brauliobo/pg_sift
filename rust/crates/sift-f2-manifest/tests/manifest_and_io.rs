//! Unit tests for safe-Rust manifest edit, PartDir/PartList/PartTail,
//! PackOwners, io_stream, extlist, meta CRC, block_walk, vm_page, tierdir, and
//! col_delta varint helpers (`sift-f2-manifest`).
#![allow(clippy::expect_used)]

use sift_f2_manifest::block_walk::{dedup_sorted_blocks, mark_pool_seen};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::col_delta::{
    align8_usize, decode_varint_u32, decode_varint_u64, put_varint_u64, unzigzag_u64,
    varint_len_u64, zigzag_i64,
};
use sift_f2_manifest::io::{
    SiftBlockReq, decode_extlist_page, extent_stream_next_range, extent_stream_next_req,
    extent_stream_seek, format_extlist_page, max_block_no,
};
use sift_f2_manifest::manifest::edit::{
    apply_part_updates_in_place, check_expected_part, check_part_in_partition,
    drop_parts_from_slice, merge_partition_bounds, merge_preserved_part_flags,
    split_partition_entry,
};
use sift_f2_manifest::meta::{check_compat_flags, meta_seal_buf, page_seal_buf, page_sum_ok_buf};
use sift_f2_manifest::owners::{
    OWNER_MAGIC, OWNER_NODE_HDR_SIZE, OwnerNode, format_owner_node, owner_entry_size,
    owner_node_size, owner_prefix_of, trimmed_owner_node_used, validate_owner_node_buf,
};
use sift_f2_manifest::part_tail::{format_part_tail_page, validate_part_tail_payload};
use sift_f2_manifest::partdir::{
    dedup_sorted_leaves, dir_pack_count_from_page, format_partdir_leaf, validate_partdir_page_buf,
};
use sift_f2_manifest::partlist::{
    decode_checkpoint_parts_from_page, decode_partlist_anchor_from_page,
    format_partlist_checkpoint_page,
};
use sift_f2_manifest::tierdir::{
    apply_tier_compat_flags, merge_tier_leaf_ops, tier_grace_us, tier_int_route,
};
use sift_f2_manifest::vm_page::{
    vm_page_bits, vm_page_blank, vm_page_clear_block, vm_page_clear_words, vm_page_nonzero_words,
    vm_page_or_words, vm_page_word,
};
use sift_f2_manifest::wire::{
    SIFT_PART_DESC_EXACT_MASK, SIFT_PART_DESC_MEMBER_BLOOM, SIFT_PART_EXT_REMOTE,
    SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_VER, SiftColDeltaAnchor, SiftL0Bounds, SiftPartDesc,
    SiftPartTailPageData, SiftPartitionEntry, SiftTierDirKey, SiftTierPartRef,
};
use sift_f2_wire::caps::{SIFT_COMPAT_REMOTE_PARTS, SIFT_F2_FMT_2_4, SIFT_F24_REMOTE_OBJECT_V2};
use sift_f2_wire::page::{BLCKSZ, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::BlockNo;

fn bound_u8(v: u8) -> BoundBytes {
    let mut b = [0u8; 40];
    b[0] = v;
    b
}

fn make_part(gen_id: u64, lo: u8, hi: u8, hdr: u32) -> SiftPartDesc {
    SiftPartDesc {
        part_gen: gen_id,
        header_blk: hdr,
        key_lo: bound_u8(lo),
        key_hi: bound_u8(hi),
        nbytes: 1024,
        ..SiftPartDesc::default()
    }
}

#[test]
fn manifest_edit_drop_update_split_and_merge() {
    let mut ent = SiftPartitionEntry::empty(1, bound_u8(10), bound_u8(100), true);
    let mut p1 = make_part(10, 10, 30, 50);
    p1.section_flags = SIFT_PART_DESC_EXACT_MASK | SIFT_PART_DESC_MEMBER_BLOOM;
    p1.variant_exact_mask = 0xAB;
    p1.member_min = 1;
    p1.member_max = 99;
    p1.member_bloom = [1, 2, 3, 4];

    let mut p2 = make_part(20, 31, 40, BlockNo::INVALID.as_u32());
    p2.ext_flags = SIFT_PART_EXT_REMOTE;

    check_part_in_partition(&ent, &p1).expect("p1 in ent");
    check_part_in_partition(&ent, &p2).expect("remote p2 in ent");
    assert!(check_part_in_partition(&ent, &make_part(30, 5, 20, 60)).is_err());

    // Drop remote part p2 and verify expired_remote + dropped.
    let drop_res = drop_parts_from_slice(&[p1, p2], &[20], 1).expect("drop p2");
    assert_eq!(drop_res.kept.len(), 1);
    assert_eq!(drop_res.dropped.len(), 1);
    assert_eq!(drop_res.expired_remote, vec![20]);
    assert!(drop_parts_from_slice(&[p1], &[999], 1).is_err());

    // Update p1 preserving sticky EXACT_MASK and MEMBER_BLOOM flags.
    let mut parts = vec![p1];
    let mut upd = make_part(10, 10, 30, 50);
    upd.ndead = 7;
    let merged = merge_preserved_part_flags(&p1, upd);
    assert_eq!(merged.variant_exact_mask, 0xAB);
    assert_eq!(merged.member_bloom, [1, 2, 3, 4]);

    check_expected_part(&p1, &p1).expect("expected matches");
    let applied =
        apply_part_updates_in_place(&ent, &mut parts, &[upd], Some(&[p1])).expect("apply update");
    assert_eq!(applied.len(), 1);
    assert_eq!(parts[0].ndead, 7);
    assert_eq!(parts[0].variant_exact_mask, 0xAB);

    // Split & merge partition bounds.
    let (right, retired_tail) =
        split_partition_entry(&mut ent, &bound_u8(50), 2, &parts).expect("split");
    assert_eq!(retired_tail, None);
    assert_eq!(ent.key_hi, bound_u8(50));
    assert_eq!(right.key_lo, bound_u8(50));
    assert_eq!(right.key_hi, bound_u8(100));
    assert!(split_partition_entry(&mut ent, &bound_u8(20), 3, &parts).is_err());

    merge_partition_bounds(&mut ent, &right, true).expect("merge right");
    assert_eq!(ent.key_hi, bound_u8(100));
}

#[test]
fn partdir_partlist_tail_and_owner_validation() {
    let ent = SiftPartitionEntry::empty(1, bound_u8(0), bound_u8(0), true);
    let mut pdir_img = [0u8; BLCKSZ];
    format_partdir_leaf(&mut pdir_img, 1, &[ent]).expect("format leaf");
    assert_eq!(dir_pack_count_from_page(&pdir_img).expect("pack count"), 0);
    validate_partdir_page_buf(&pdir_img, BlockNo::new(2), 0).expect("valid dir");
    assert!(validate_partdir_page_buf(&pdir_img, BlockNo::new(2), 1).is_err());

    let mut leaves = [5, 2, 5, 1, 2];
    let distinct = dedup_sorted_leaves(&mut leaves);
    assert_eq!(&leaves[..distinct], &[1, 2, 5]);

    // PartList checkpoint decode + anchor decode.
    let part = make_part(7, 1, 2, 42);
    let mut pl_img = [0u8; BLCKSZ];
    let anc = SiftColDeltaAnchor::none();
    format_partlist_checkpoint_page(&mut pl_img, 1, 5, &[part], BlockNo::INVALID, Some(&anc))
        .expect("format pl");
    let dec_parts = decode_checkpoint_parts_from_page(&pl_img).expect("decode parts");
    assert_eq!(dec_parts.len(), 1);
    assert_eq!(dec_parts[0].part_gen, 7);
    let dec_anc = decode_partlist_anchor_from_page(&pl_img).expect("decode anchor");
    assert!(!dec_anc.has_chain());

    // PartTail payload validation.
    let mut pt_img = [0u8; BLCKSZ];
    let pt_data = SiftPartTailPageData {
        magic: SIFT_PART_TAIL_MAGIC,
        version: SIFT_PART_TAIL_VER,
        flags: 0,
        crc32c: 0,
        reserved: 0,
        tail_seq: 1,
        l0_head: BlockNo::INVALID.as_u32(),
        l0_pages: 0,
        l0_rows: 0,
        pd_head: BlockNo::INVALID.as_u32(),
        pd_pages: 0,
        pd_recs: 0,
        col_delta: SiftColDeltaAnchor::none(),
        l0_bounds: SiftL0Bounds::empty(),
    };
    format_part_tail_page(&mut pt_img, 1, 1, &pt_data, true).expect("format pt");
    assert_eq!(validate_part_tail_payload(&pt_img), Ok(()));

    // Owner node validation and trailing-zero trimming.
    let mut own_img = [0u8; BLCKSZ];
    let mut slots = Box::new([[0u64; 16]; 32]);
    slots[0][0] = 77;
    let node = OwnerNode::Leaf { prefix: 0, slots };
    format_owner_node(&mut own_img, 9, &node).expect("format owner");
    let used = validate_owner_node_buf(&own_img, BlockNo::new(15), 9, 0, 0, 0).expect("valid own");
    assert_eq!(used, owner_node_size(0));
    assert_eq!(owner_prefix_of(35, 0), 32);
    assert_eq!(owner_entry_size(0), 128);
    let mut raw = vec![0u8; owner_node_size(0)];
    raw[0..4].copy_from_slice(&OWNER_MAGIC.to_le_bytes());
    raw[OWNER_NODE_HDR_SIZE] = 1;
    assert_eq!(trimmed_owner_node_used(&raw, 0), OWNER_NODE_HDR_SIZE + 128);
}

#[test]
fn io_stream_extlist_meta_walk_vm_tier_and_varints() {
    // io_stream seek + range + req cursors.
    let starts = [100u32, 200];
    let ps = [0u64, 4];
    assert_eq!(extent_stream_seek(&ps, 5), 1);
    let mut ec = 0usize;
    let mut cl = 3u64;
    let m1 = extent_stream_next_range(&starts, &ps, &mut ec, &mut cl, 6).expect("m1");
    assert_eq!((m1.req_idx, m1.blkno.as_u32()), (3, 103));
    let m2 = extent_stream_next_range(&starts, &ps, &mut ec, &mut cl, 6).expect("m2");
    assert_eq!((m2.req_idx, m2.blkno.as_u32()), (4, 200));

    let reqs = [SiftBlockReq {
        blkno: 77,
        logical_page: 0,
        slice_first: 0,
        slice_count: 1,
        tag: 0,
    }];
    let mut rc = 0usize;
    let r1 = extent_stream_next_req(&reqs, &mut rc).expect("r1");
    assert_eq!(r1.blkno.as_u32(), 77);
    assert!(extent_stream_next_req(&reqs, &mut rc).is_none());
    assert_eq!(max_block_no(&[3, 99, 12]), 99);

    // ExtList encode + decode.
    let mut ext_img = [0u8; BLCKSZ];
    format_extlist_page(&mut ext_img, 42, 7, &[(10, 4), (20, 8)], 999).expect("format extlist");
    let (next_blk, dec_exts) = decode_extlist_page(5, &ext_img, 42, 10).expect("decode extlist");
    assert_eq!(next_blk, 999);
    assert_eq!(dec_exts, vec![(10, 4), (20, 8)]);

    // Page seal / sum_ok / meta_seal / compat flags.
    let mut pg = [0u8; BLCKSZ];
    {
        let mut pw = PageWriter::init(&mut pg, SiftPageType::Meta, 0, 0);
        pw.set_used(64).expect("set used");
        pw.payload_area_mut()[20] = 0x5A;
    }
    page_seal_buf(&mut pg);
    assert!(page_sum_ok_buf(&pg));
    pg[SIFT_PAGE_DATA_OFFSET + 20] ^= 1;
    assert!(!page_sum_ok_buf(&pg));
    meta_seal_buf(&mut pg, 64);
    assert_eq!(
        u16::from_ne_bytes([
            pg[SIFT_PAGE_DATA_OFFSET + 10],
            pg[SIFT_PAGE_DATA_OFFSET + 11]
        ]),
        64
    );
    assert!(check_compat_flags(1, 0, 3, 1, true).is_ok());
    assert!(check_compat_flags(4, 0, 3, 1, false).is_err());

    // BlockWalk dedup + pool_seen.
    let mut blks = [9, 3, 9, 1, 3];
    let n = dedup_sorted_blocks(&mut blks);
    assert_eq!(&blks[..n], &[1, 3, 9]);
    let mut seen = 0u32;
    mark_pool_seen(10, 32, 8, 5, &mut seen);
    assert_eq!(seen, 0b111);

    // VM page helpers.
    let mut vm = [0u8; BLCKSZ];
    assert!(vm_page_blank(&vm));
    assert_eq!(vm_page_nonzero_words(&vm), 0);
    vm_page_or_words(&mut vm, &[0, 2], &[0b11, 0b01]);
    assert!(!vm_page_blank(&vm));
    assert_eq!(vm_page_word(&vm, 0), 0b11);
    assert_eq!(vm_page_nonzero_words(&vm), 3);
    assert_eq!(vm_page_bits(&vm, 0), 0b11);
    vm_page_clear_block(&mut vm, 0, 0b01);
    assert_eq!(vm_page_bits(&vm, 0), 0b10);
    assert!(vm_page_clear_words(&mut vm, &[1u64, 0, 1]));
    assert!(vm_page_blank(&vm));

    // TierDir helpers + ColDelta varints.
    assert!(tier_grace_us(-1) > tier_grace_us(0));
    let keys = [
        SiftTierDirKey {
            min_gen: 1,
            max_gen: 10,
            child_blk: 1,
            nrefs: 2,
        },
        SiftTierDirKey {
            min_gen: 20,
            max_gen: 30,
            child_blk: 2,
            nrefs: 2,
        },
    ];
    assert_eq!(tier_int_route(&keys, 15), 0);
    assert_eq!(tier_int_route(&keys, 25), 1);

    let r1 = SiftTierPartRef {
        part_gen: 10,
        ..SiftTierPartRef::default()
    };
    let r2 = SiftTierPartRef {
        part_gen: 20,
        ..SiftTierPartRef::default()
    };
    let (merged, changed) = merge_tier_leaf_ops(&[r1], &[(20, false, r2)]);
    assert!(changed);
    assert_eq!(merged.len(), 2);

    let mut cf = 0u64;
    let mut fm = 3u16;
    apply_tier_compat_flags(&mut cf, &mut fm, 1, true);
    assert_eq!(cf, SIFT_COMPAT_REMOTE_PARTS | SIFT_F24_REMOTE_OBJECT_V2);
    assert_eq!(fm, SIFT_F2_FMT_2_4);
    apply_tier_compat_flags(&mut cf, &mut fm, 0, false);
    assert_eq!(cf, 0);

    for v in [0i64, 1, -1, 123456, -987654321, i64::MAX, i64::MIN] {
        let z = zigzag_i64(v);
        assert_eq!(unzigzag_u64(z), v);
        let mut buf = [0u8; 16];
        let mut pos = 0usize;
        put_varint_u64(z, &mut buf, &mut pos);
        assert_eq!(pos as u32, varint_len_u64(z));
        let (used, dec) = decode_varint_u64(&buf[..pos]).expect("decode varint64");
        assert_eq!((used, dec), (pos, z));
    }
    let mut b32 = [0u8; 8];
    let mut p32 = 0;
    put_varint_u64(12345, &mut b32, &mut p32);
    assert_eq!(decode_varint_u32(&b32[..p32]), Some((p32, 12345)));
    assert_eq!(align8_usize(9), 16);
}

#[test]
fn partlist_stream_and_inspect_ops_helpers() {
    use sift_f2_manifest::block_walk::{
        c_block_kind_extent_name, c_block_kind_label, lost_pool_blocks, validate_walk_dir_page,
    };
    use sift_f2_manifest::inspect_ops::{
        compute_maintain_result, compute_status_bytes, due_name, summarize_free_classes,
        tally_l0_backlog,
    };
    use sift_f2_manifest::partlist::format_partlist_delta_page;
    use sift_f2_manifest::partlist_stream::{
        apply_source_delta_edit, extract_source_window, format_and_summarize_interior,
        format_and_summarize_leaf, least_part_gen, ordered_part_ids, summarize_source_delta,
    };
    use sift_f2_wire::caps::SIFT_COMPAT_PACK_OWNERS;

    // Source delta summarize + edit + window extraction.
    let p1 = make_part(10, 1, 2, 100);
    let p2 = make_part(20, 3, 4, 101);
    let mut p2_upd = p2;
    p2_upd.ndead = 5;
    let p3 = make_part(30, 5, 6, 102);
    let mut delta_img = [0u8; BLCKSZ];
    format_partlist_delta_page(
        &mut delta_img,
        1,
        9,
        BlockNo::new(50),
        8,
        1,
        &[10],
        &[p3],
        &[p2_upd],
        None,
    )
    .expect("format delta");
    let (mut info, next_blk, prev_gen) =
        summarize_source_delta(60, 9, &delta_img).expect("summarize delta");
    assert_eq!((next_blk, prev_gen, info.low, info.high), (50, 8, 10, 20));
    let mut win = vec![p1, p2];
    let kept = apply_source_delta_edit(&delta_img, &mut info, &mut win).expect("apply edit");
    assert_eq!(kept, 1);
    assert_eq!(win[0].ndead, 5);
    let (adds, total, _, lo, hi) =
        extract_source_window(&delta_img, 60, false, 0, 16).expect("extract adds");
    assert_eq!((adds.len(), total, lo, hi), (1, 1, 30, 30));

    // PartDir leaf + interior format & summarize + walk validation.
    let ent = SiftPartitionEntry::empty(1, bound_u8(0), bound_u8(0), true);
    let mut leaf_img = [0u8; BLCKSZ];
    let lk = format_and_summarize_leaf(&mut leaf_img, BlockNo::new(10), 2, &[ent]).expect("leaf");
    assert_eq!(validate_walk_dir_page(&leaf_img, 0), Ok(1));
    let mut int_img = [0u8; BLCKSZ];
    let ik =
        format_and_summarize_interior(&mut int_img, BlockNo::new(11), 1, 2, &[lk]).expect("int");
    assert_eq!(ik.child_blk, 11);
    assert_eq!(least_part_gen(&[p2, p1, p3]), 10);
    assert_eq!(ordered_part_ids(&[9, 3]), vec![3, 9]);
    assert_eq!(ordered_part_ids(&[5, 5]), vec![5]);

    // BlockWalk & inspect helpers.
    assert_eq!(c_block_kind_label(0), "metapage");
    assert_eq!(c_block_kind_extent_name(1), "partdir");
    assert_eq!(lost_pool_blocks(10, 0b1011, 0b0010, 32, 13), vec![10]);
    let mut cb = [0u64; 11];
    let mut ce = [0u32; 11];
    cb[0] = 3;
    ce[0] = 3;
    cb[3] = 16;
    ce[3] = 2;
    assert_eq!(summarize_free_classes(&cb, &ce), (19, 5, 8));
    assert_eq!(tally_l0_backlog(&[p1, p2]), (2, 2048, 0));
    assert_eq!(compute_maintain_result(100, 40, 5, 2, 10, 8), (60, 3, 5));
    let (tail_due, meta_b, _, _) =
        compute_status_bytes(SIFT_COMPAT_PACK_OWNERS, 100, 100, 30, 25, 10, 1000, 0, 0, 0);
    assert!(tail_due);
    assert!(meta_b > 0);
    assert_eq!(due_name(1), Some("slab_flush"));
    assert_eq!(due_name(0), None);
}

#[test]
fn owners_batch_tree_edit_walk_and_inspect_state_machines() {
    use sift_f2_manifest::batch_ops::{ManifestBatchState, split_empty_entries};
    use sift_f2_manifest::block_walk_ops::{
        WalkChainSpec, check_page_expect, default_known_compat, page_is_recycled_by_gen,
        validate_meta_compat, validate_store_open_meta, walk_check_and_decode_tail,
        walk_linked_chain, walk_partdir_all, walk_partlist_chain_blks,
    };
    use sift_f2_manifest::edit_ops::{
        apply_combined_entry_delta, apply_fast_add_fold, apply_full_partlist_edit,
        build_in_place_tail_xlog_rec, combine_is_entry_only, eval_tail_chain_move,
        plan_needs_hydration_all, snapshot_entries_match_slice,
    };
    use sift_f2_manifest::inspect_ops::{
        CSecDirEntry, compute_space_f2_blocks, extract_live_pend_tids, extract_quarantine_info,
        f2_build_phase_name, f2_codec_class, io_stream_mode_policy, part_section_sizes,
        preagg_section_bytes, stamp_quarantine_meta_page, tally_part_levels, vm_xlog_identify,
    };
    use sift_f2_manifest::owners_ops::{
        MemOwnerSpill, OWNER_SCRATCH_BYTES, OwnerEditSet, OwnerRewriteHost, rewrite_owner_tree,
        rewrite_owner_tree_spilled, walk_owner_tree_ops,
    };
    use sift_f2_manifest::tree_tail_ops::{
        PartDirTreeState, can_commit_heads_in_place, eval_fast_add_path, eval_widen_l0_bounds,
        match_partdir_range, pad_l0_time_bounds, plan_tail_edit, summarize_plan_tail_stats,
    };
    use sift_f2_manifest::vm_page::{vm_page_filter_set, vm_page_redo_set_payload};
    use sift_f2_manifest::wire::{
        SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_VER, SIFT_PARTENTRY_TAIL_BACKED, SiftColMetaPageData,
        SiftOwnerRoot,
    };
    use sift_f2_wire::caps::{SIFT_F2_FMT_2_3, SIFT_FORMAT2_MAJOR, SIFT_MAGIC, SiftMetaCommon};
    use sift_f2_wire::page::SiftPageType;
    use std::collections::HashMap;

    // 1. PackOwners radix CoW rewrite + tree walk.
    struct MemOwnerHost {
        pages: std::cell::RefCell<HashMap<u32, [u8; BLCKSZ]>>,
        next_blk: std::cell::Cell<u32>,
        next_gen: std::cell::Cell<u64>,
        retired: std::cell::RefCell<Vec<(u32, bool)>>,
    }
    impl OwnerRewriteHost for MemOwnerHost {
        fn read_owner_page(
            &self,
            blk: u32,
            _gen: u64,
        ) -> Result<[u8; BLCKSZ], sift_host::SiftError> {
            Ok(self.pages.borrow()[&blk])
        }
        fn read_packed_page(&self, blk: u32) -> Result<[u8; BLCKSZ], sift_host::SiftError> {
            Ok(self.pages.borrow()[&blk])
        }
        fn alloc_and_write_owner_node(
            &self,
            img: &[u8; BLCKSZ],
            _gen: u64,
        ) -> Result<u32, sift_host::SiftError> {
            let b = self.next_blk.get();
            self.next_blk.set(b + 1);
            self.pages.borrow_mut().insert(b, *img);
            Ok(b)
        }
        fn new_gen(&self) -> Result<u64, sift_host::SiftError> {
            let g = self.next_gen.get();
            self.next_gen.set(g + 1);
            Ok(g)
        }
        fn retire_block(&self, blk: u32, structural: bool) -> Result<(), sift_host::SiftError> {
            self.retired.borrow_mut().push((blk, structural));
            Ok(())
        }
    }
    let mut packed_pg = [0u8; BLCKSZ];
    {
        let mut pw = PageWriter::init(&mut packed_pg, SiftPageType::PackedPart, 0, 0);
        let p = pw.payload_area_mut();
        p[0..4].copy_from_slice(&0x5346_504Bu32.to_le_bytes());
        p[4..6].copy_from_slice(&1u16.to_le_bytes());
        p[6..8].copy_from_slice(&2u16.to_le_bytes());
        p[12..14].copy_from_slice(&304u16.to_le_bytes());
        // Slot 0: gen=49, off=272, len=16; Slot 1: gen=50, off=288, len=16
        p[16..24].copy_from_slice(&49u64.to_le_bytes());
        p[28..30].copy_from_slice(&272u16.to_le_bytes());
        p[30..32].copy_from_slice(&16u16.to_le_bytes());
        p[32..40].copy_from_slice(&50u64.to_le_bytes());
        p[44..46].copy_from_slice(&288u16.to_le_bytes());
        p[46..48].copy_from_slice(&16u16.to_le_bytes());
        pw.set_used(304).expect("packed used");
    }
    let host = MemOwnerHost {
        pages: std::cell::RefCell::new(HashMap::from([(100, packed_pg)])),
        next_blk: std::cell::Cell::new(10),
        next_gen: std::cell::Cell::new(1),
        retired: Default::default(),
    };
    let mut edits = OwnerEditSet::new();
    edits.push(100, 0, true, 49);
    edits.push(100, 1, true, 50);
    let (root1, st1) = rewrite_owner_tree(&host, SiftOwnerRoot::empty(), &mut edits).expect("ow1");
    assert_ne!(root1.blk, BlockNo::INVALID.as_u32());
    assert!(st1.writes >= 1);
    assert_eq!(st1.peak, OWNER_SCRATCH_BYTES);
    assert_eq!(st1.spill_written, 0);
    assert_eq!(st1.spill_read, 0);
    let mut del_edits = OwnerEditSet::new();
    del_edits.push(100, 1, false, 50);
    del_edits.push(100, 0, false, 49);
    let (root_empty, st_spill) =
        rewrite_owner_tree_spilled(&host, &mut MemOwnerSpill, root1, &mut del_edits, 1)
            .expect("ow_spill");
    assert_eq!(root_empty.blk, BlockNo::INVALID.as_u32());
    assert_eq!(st_spill.peak, OWNER_SCRATCH_BYTES);
    assert!(st_spill.spill_written > 0);
    assert_eq!(st_spill.spill_read, st_spill.spill_written);
    assert_eq!(st_spill.packed_retired, 1);
    let mut visited = Vec::new();
    let walk = walk_owner_tree_ops(
        root1,
        0,
        10,
        true,
        |b, _| Ok(host.pages.borrow()[&b]),
        || Ok(()),
        |b| visited.push(b),
    )
    .expect("walk owners");
    assert!(!visited.is_empty());
    assert!(walk.nodes_visited >= 1);

    // 2. ManifestBatchState + split_empty_entries.
    let e0 = SiftPartitionEntry::empty(1, bound_u8(0), bound_u8(0), true);
    let split =
        split_empty_entries(1, &e0, &[bound_u8(10), bound_u8(20)], 10).expect("split empty");
    assert_eq!(split.len(), 3);
    assert_eq!(split[1].key_lo, bound_u8(10));
    assert_eq!(split[1].key_hi, bound_u8(20));

    let mut batch = ManifestBatchState::begin(e0, 2, 0x1234, 9, SiftColDeltaAnchor::none());
    let p1 = make_part(10, 1, 5, 100);
    batch.push_part(p1).expect("push");
    let (wblk, img) = batch
        .format_flush_page(Some(55), BlockNo::INVALID.as_u32())
        .expect("flush");
    assert_eq!(wblk, 55);
    let decoded = decode_checkpoint_parts_from_page(&img).expect("dec ckpt");
    assert_eq!(decoded.len(), 1);
    assert!(batch.entry_still_current(&e0, 2));

    // 3. PartDirTreeState load + CoW directory build + match_partdir_range + walk_partdir_all.
    let mut dir_pages: HashMap<u32, [u8; BLCKSZ]> = HashMap::new();
    let mut next_dir_blk = 20u32;
    let mut leaf0 = [0u8; BLCKSZ];
    format_partdir_leaf(&mut leaf0, 1, &split).expect("leaf0");
    dir_pages.insert(10, leaf0);
    let mut tree = PartDirTreeState::load(10, 0, &[], |b, _| Ok(dir_pages[&b])).expect("load tree");
    let (new_root, new_lvl, dead) = tree
        .build_cow_directory(
            2,
            0,
            1,
            None,
            &split,
            || {
                let b = next_dir_blk;
                next_dir_blk += 1;
                Ok(b)
            },
            |blks, imgs| {
                for (i, &b) in blks.iter().enumerate() {
                    let mut p = [0u8; BLCKSZ];
                    p.copy_from_slice(&imgs[i * BLCKSZ..(i + 1) * BLCKSZ]);
                    dir_pages.insert(b, p);
                }
                Ok(())
            },
        )
        .expect("cow build");
    assert_eq!((new_lvl, dead), (0, vec![]));
    assert_ne!(new_root, 10);
    let mut matched = 0;
    let (found, _) = match_partdir_range(
        new_root,
        new_lvl,
        Some(&bound_u8(10)),
        Some(&bound_u8(15)),
        false,
        &mut |b, _| Ok(dir_pages[&b]),
        &mut |_| {
            matched += 1;
            Ok(true)
        },
    )
    .expect("match range");
    assert!(found && matched >= 1);
    let walked_dir = walk_partdir_all(new_root, u32::from(new_lvl), 100, |b| Ok(dir_pages[&b]))
        .expect("walk dir")
        .expect("valid dir");
    assert_eq!(walked_dir.entries.len(), 3);

    // 4. PartEdit & PartTail state machines + combiner helpers.
    let mut ent = SiftPartitionEntry::empty(1, bound_u8(0), bound_u8(100), true);
    let edited = apply_full_partlist_edit(
        true,
        false,
        &mut ent,
        Vec::new(),
        &[],
        &[],
        None,
        &[p1],
        false,
        SiftColDeltaAnchor::none(),
        SiftColDeltaAnchor::none(),
        0,
    )
    .expect("full edit");
    assert_eq!(edited.parts.len(), 1);
    assert_eq!(edited.least_gen, 10);
    ent.manifest_blk = 55;
    let mut large_ent = ent;
    large_ent.nparts = 100;
    assert!(
        eval_fast_add_path(
            true,
            &large_ent,
            false,
            0,
            0,
            &[make_part(11, 6, 9, 101)],
            0,
            false,
            0
        )
        .expect("fast add")
        .is_some()
    );
    apply_fast_add_fold(&mut ent, &[make_part(11, 6, 9, 101)], false);
    assert_eq!(ent.nparts, 2);

    let b_cur = SiftL0Bounds {
        flags: 1,
        time_min: [100, 0],
        time_max: [200, 0],
        ..SiftL0Bounds::default()
    };
    let b_add = SiftL0Bounds {
        flags: 1,
        time_min: [50, 0],
        time_max: [250, 0],
        ..SiftL0Bounds::default()
    };
    let mut padded = b_add;
    pad_l0_time_bounds(&b_cur, &mut padded);
    assert!(padded.time_min[0] <= b_add.time_min[0] && padded.time_max[0] >= b_add.time_max[0]);
    let widen = eval_widen_l0_bounds(
        true,
        10,
        20,
        SIFT_PART_TAIL_VER,
        SIFT_F2_FMT_2_3,
        &b_cur,
        &b_add,
    );
    assert!(matches!(widen, Some((_, true))));
    assert!(can_commit_heads_in_place(
        true,
        20,
        SIFT_PART_TAIL_VER,
        SIFT_PARTENTRY_TAIL_BACKED,
        SIFT_F2_FMT_2_3,
        0,
        false,
        false,
        10,
        BlockNo::INVALID.as_u32(),
        false,
        &SiftColDeltaAnchor::none(),
    ));
    assert_eq!(
        summarize_plan_tail_stats(&[(100, 10, BlockNo::INVALID.as_u32(), false)]),
        (true, 0.0)
    );
    assert_eq!(
        summarize_plan_tail_stats(&[(100, 10, BlockNo::INVALID.as_u32(), true)]),
        (true, 1.0)
    );

    let tv_none = sift_f2_manifest::part_tail::PartTailView::empty(false);
    let tplan = plan_tail_edit(
        &ent,
        tv_none,
        SIFT_F2_FMT_2_3,
        0,
        true,
        30,
        1,
        5,
        false,
        SiftL0Bounds::default(),
        false,
        BlockNo::INVALID.as_u32(),
        0,
        0,
        false,
        SiftColDeltaAnchor::none(),
        7,
    )
    .expect("tail plan");
    assert!(tplan.need_new_tail);
    let walked_tail = walk_check_and_decode_tail(&tplan.new_tail_img, 40, 1).expect("walk tail");
    assert_eq!(walked_tail.l0_head.as_u32(), 30);
    let rec = build_in_place_tail_xlog_rec(
        &tplan.new_tail_img,
        40,
        1,
        true,
        31,
        2,
        10,
        false,
        0,
        0,
        0,
        false,
        None,
        false,
        None,
    )
    .expect("inplace rec");
    assert_eq!((rec.l0_head, rec.l0_pages), (31, 2));
    assert!(snapshot_entries_match_slice(&[ent], &[ent]));
    assert_eq!(eval_tail_chain_move(&ent, &ent, 0, false, 10), 0);
    assert!(!plan_needs_hydration_all(&[ent]));
    assert!(combine_is_entry_only(
        false, false, false, false, false, false, 0, 0
    ));
    let mut ent_after = ent;
    ent_after.total_rows += 5;
    assert_eq!(apply_combined_entry_delta(&ent, &ent_after).0, 5);

    // 5. BlockWalk, meta validation, VM page helpers, and inspect helpers.
    let mut pl_blks = Vec::new();
    walk_partlist_chain_blks(55, 1, 1, 100, |_| Ok(img), || Ok(()), &mut pl_blks)
        .expect("walk pl")
        .expect("valid pl");
    assert_eq!(pl_blks, vec![55]);
    let mut chain_blks = Vec::new();
    walk_linked_chain(
        BlockNo::INVALID.as_u32(),
        10,
        WalkChainSpec {
            page_type: SiftPageType::PartList as u16,
            magic: SIFT_PART_TAIL_MAGIC,
            verify_sum: false,
            link_off: 16,
            flags_off: None,
            unsupported_flags: 0,
        },
        |_| unreachable!(),
        || Ok(()),
        &mut chain_blks,
    )
    .expect("empty chain")
    .expect("ok");
    assert!(chain_blks.is_empty());
    assert!(page_is_recycled_by_gen(SiftPageType::PartTail as u16));
    assert!(
        check_page_expect(
            &tplan.new_tail_img,
            SiftPageType::PartTail as u16,
            7,
            1,
            u32::MAX
        )
        .is_ok()
    );

    let mut meta_pg = [0u8; BLCKSZ];
    let cm_size = core::mem::size_of::<SiftColMetaPageData>();
    {
        let mut pw = PageWriter::init(&mut meta_pg, SiftPageType::Meta, 0, 0);
        let mut cm = SiftColMetaPageData::default();
        cm.common.magic = SIFT_MAGIC;
        cm.common.format_major = SIFT_FORMAT2_MAJOR;
        cm.common.format_minor = SIFT_F2_FMT_2_3;
        cm.common.am_kind = 2;
        cm.common.struct_size = cm_size as u16;
        let mut raw_cm = vec![0u8; cm_size];
        cm.common
            .encode(&mut raw_cm[0..SiftMetaCommon::WIRE_SIZE])
            .expect("enc common");
        pw.payload_area_mut()[..cm_size].copy_from_slice(&raw_cm);
        pw.set_used(cm_size).expect("set used");
    }
    meta_seal_buf(&mut meta_pg, cm_size);
    validate_store_open_meta(
        &meta_pg,
        2,
        cm_size,
        default_known_compat(),
        true,
        "t",
        false,
        "idx",
    )
    .expect("open meta");
    assert!(validate_meta_compat("t", 1 << 63, 0, default_known_compat(), false).is_err());

    stamp_quarantine_meta_page(&mut meta_pg, 123, "boom");
    let q_off = SIFT_PAGE_DATA_OFFSET + core::mem::offset_of!(SiftColMetaPageData, state_flags);
    let e_off = SIFT_PAGE_DATA_OFFSET + core::mem::offset_of!(SiftColMetaPageData, maint_errcode);
    let m_off = SIFT_PAGE_DATA_OFFSET + core::mem::offset_of!(SiftColMetaPageData, maint_errmsg);
    let q_info = extract_quarantine_info(
        u32::from_le_bytes(meta_pg[q_off..q_off + 4].try_into().expect("sf")),
        u32::from_le_bytes(meta_pg[e_off..e_off + 4].try_into().expect("ec")),
        &meta_pg[m_off..m_off + 96],
    )
    .expect("quarantined");
    assert_eq!(q_info.0, 123);
    assert_eq!(q_info.1, b"boom");

    // Pend-del TID filtering: bit 62 is SIFT_PD_TID_SUCC, lower 48 bits are TID.
    let tids = extract_live_pend_tids(&[0x1234, (1u64 << 63) | 0x5678, (1u64 << 62) | 0x9999]);
    assert_eq!(tids, vec![0x1234, 0x5678]);

    let sec = CSecDirEntry {
        tag: 0x0201,
        flags: 0,
        crc32c: 0,
        off: 0,
        len: 64,
    };
    assert_eq!(preagg_section_bytes(&[sec]), 64);
    assert_eq!(part_section_sizes(&[sec], 100), (0, 0, 8128));
    assert_eq!(tally_part_levels(&[p1]), (1, 0, 0, 0, 0));
    assert_eq!(f2_build_phase_name(1), Some("initializing"));
    assert_eq!(vm_xlog_identify(0x10), Some("VM_SET"));
    assert_eq!(f2_codec_class(15), 2);
    assert_eq!(io_stream_mode_policy(1, 100, 16), (2, true, 2));
    assert_eq!(
        compute_space_f2_blocks(10, 2, 5, 1, 3, 100, 100, 0),
        (6, 8, 18, 82)
    );
    assert_eq!(
        compute_space_f2_blocks(4, 1, 0, 0, 0, 15, 11, 0),
        (1, 0, 4, 11)
    );

    // VM page filter + redo roundtrip.
    let mut vm = [0u8; BLCKSZ];
    let (fi, fb, blank) = vm_page_filter_set(&vm, &[0, 2], &[0x5, 0x0]);
    assert!(blank && fi == vec![0] && fb == vec![0x5]);
    let mut pay = Vec::new();
    pay.extend_from_slice(&0u16.to_le_bytes());
    pay.extend_from_slice(&0x5u64.to_le_bytes());
    assert_eq!(vm_page_redo_set_payload(&mut vm, 1, &pay), Ok(()));
    assert_eq!(vm_page_word(&vm, 0), 0x5);
}
