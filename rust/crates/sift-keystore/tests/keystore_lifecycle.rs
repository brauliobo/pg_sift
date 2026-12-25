#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_codec::CcPolicy;
use sift_f1_store::dir_substrate::store::read_dir;
use sift_f1_store::dir_substrate::wire::SiftPageType;
use sift_host::{
    BlockNo, BlockOwnerKind, RelHandle, ShadowDisk, SiftPageValidator, XlogGuard, init_sift_page,
};
use sift_keystore::{
    DropQueue, Keystore, KeystoreCatalog, KeystoreNeed, SIFT_KEYSTORE_MAX_KEY_BYTES,
    SIFT_KEYSTORE_MERGE_LOCK_BLKNO, VRunHead, ValuesAmOp, check_set_new_filelocator,
    check_values_am_op, estimate_values_size, init_keystore_store, keystore_relation_name,
    member_hash_bytes,
};

fn alloc_block_on_shadow(disk: &ShadowDisk) -> BlockNo {
    let ext = disk.alloc_extent(1).unwrap();
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let s = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(s), SiftPageType::Free as u16, 0, 0, 0);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::Custom(6), 0);
    blk
}

fn init_shadow_keystore(disk: &ShadowDisk) {
    let ext01 = disk.alloc_extent(2).unwrap();
    let proof = init_keystore_store(disk, RelHandle::null()).unwrap();
    disk.promote_to_live(ext01, &proof, BlockOwnerKind::Meta, 0);
}

#[test]
fn values_am_policy_refuses_dml_and_allows_cluster_copy() {
    assert_eq!(SIFT_KEYSTORE_MERGE_LOCK_BLKNO, 6);
    for allowed in [
        ValuesAmOp::Scan,
        ValuesAmOp::Analyze,
        ValuesAmOp::Sample,
        ValuesAmOp::Vacuum,
        ValuesAmOp::EstimateSize,
        ValuesAmOp::CopyForCluster,
    ] {
        assert!(check_values_am_op("orders_tenant_sift_values", allowed).is_ok());
    }
    for refused in [
        ValuesAmOp::Insert,
        ValuesAmOp::SpeculativeInsert,
        ValuesAmOp::MultiInsert,
        ValuesAmOp::Update,
        ValuesAmOp::Delete,
        ValuesAmOp::Truncate,
        ValuesAmOp::IndexBuild,
        ValuesAmOp::IndexValidate,
    ] {
        assert!(check_values_am_op("orders_tenant_sift_values", refused).is_err());
    }
    assert!(check_set_new_filelocator("ks", true, 10).is_ok());
    assert!(check_set_new_filelocator("ks", false, 0).is_ok());
    assert!(check_set_new_filelocator("ks", false, 2).is_err());
    let est = estimate_values_size(12);
    assert_eq!(est.pages, 12);
    assert_eq!(est.tuples, 0.0);
}

#[test]
fn epoch_interning_multi_run_merge_and_word_codes_on_shadow_disk() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    init_shadow_keystore(&disk);

    let pol = CcPolicy::default();
    let mut ks0 = Keystore::open(&disk, rel, 5001, 0);
    ks0.merge_above = 4;

    // Intern 6 small batches -> triggers adjacent run merge once > 4 runs exist.
    let mut all_expected: Vec<(Vec<u8>, u32)> = Vec::new();
    let mut merged_seen = false;
    for batch_idx in 0..6u32 {
        let s1 = format!("tenant_{batch_idx:02}_alpha").into_bytes();
        let s2 = format!("tenant_{batch_idx:02}_beta").into_bytes();
        let res = ks0
            .intern(&[&s1, &s2, &s1], pol, || Ok(alloc_block_on_shadow(&disk)))
            .unwrap();
        assert_eq!(res.appended, 2);
        assert_eq!(res.codes[0], res.codes[2]);
        if res.merged_runs > 0 {
            merged_seen = true;
            assert!(!res.retired_extents.is_empty());
        }
        all_expected.push((s1, res.codes[0]));
        all_expected.push((s2, res.codes[1]));
    }
    assert!(
        merged_seen,
        "expected multi-run merge to trigger above 4 runs"
    );

    // Verify codes never moved across merges!
    for (val, code) in &all_expected {
        assert_eq!(ks0.find_code(val).unwrap(), Some(*code));
        assert_eq!(ks0.string_of(*code).unwrap(), *val);
    }

    // Journal word -> code resolution.
    let w0 = member_hash_bytes(&all_expected[0].0) as i64;
    let w1 = member_hash_bytes(&all_expected[5].0) as i64;
    let wm = ks0.word_codes(&[w0, w1], 64).unwrap();
    assert!(wm.all_matched);
    assert!(wm.within_limit);
    assert!(wm.codes.contains(&i64::from(all_expected[0].1)));
    assert!(wm.codes.contains(&i64::from(all_expected[5].1)));

    // Separate epoch 1 shares the same relation without interfering with epoch 0 codes.
    let mut ks1 = Keystore::open(&disk, rel, 5001, 1);
    let r1 = ks1
        .intern(&[b"epoch1_a", b"epoch1_b"], pol, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    assert_eq!(r1.codes, vec![0, 1]);
    assert_eq!(ks1.string_of(1).unwrap(), b"epoch1_b");
    assert_eq!(ks0.verify().unwrap(), all_expected.len() as u64);
    assert_eq!(ks1.verify().unwrap(), 2);

    // Oversized key (> 255 bytes) rejected.
    let too_long = vec![b'x'; SIFT_KEYSTORE_MAX_KEY_BYTES + 1];
    assert!(
        ks0.intern(&[&too_long], pol, || Ok(alloc_block_on_shadow(&disk)))
            .is_err()
    );

    // Wire round-trip check for VRunHead.
    let vh = VRunHead::new(2, 100, 50);
    let mut vb = Vec::new();
    vh.encode(&mut vb);
    assert_eq!(vb.len(), VRunHead::WIRE_SIZE);
    assert_eq!(VRunHead::decode(&vb).unwrap(), vh);
}

#[test]
fn shadow_disk_crash_recovery_preserves_committed_runs() {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    init_shadow_keystore(&disk);
    let pol = CcPolicy::default();

    let mut ks = Keystore::open(&disk, rel, 6001, 0);
    let res = ks
        .intern(&[b"k_one", b"k_two", b"k_three"], pol, || {
            Ok(alloc_block_on_shadow(&disk))
        })
        .unwrap();
    assert_eq!(res.codes, vec![0, 1, 2]);
    let committed_lsn = disk.current_lsn();
    let snap_before = read_dir(&disk, rel, None).unwrap();

    // Simulate an uncommitted WAL transaction writing garbage that crashes before commit.
    let orphan_blk = alloc_block_on_shadow(&disk);
    {
        let mut aborted_tx = XlogGuard::start(&disk, rel).unwrap();
        let slot = aborted_tx.register_full(orphan_blk).unwrap();
        aborted_tx.page_mut(slot).fill(0xAA);
        // Drop without commit -> automatic WAL abort.
    }
    assert!(disk.aborted_xlogs() >= 1);

    // Clone at committed LSN (crash recovery before any later writes).
    let crashed = disk.clone_at_lsn(committed_lsn).unwrap();
    let mut ks_rec = Keystore::open(&crashed, rel, 6001, 0);
    assert_eq!(ks_rec.verify().unwrap(), 3);
    assert_eq!(ks_rec.find_code(b"k_two").unwrap(), Some(1));
    assert_eq!(ks_rec.string_of(2).unwrap(), b"k_three");
    let snap_after = read_dir(&crashed, rel, None).unwrap();
    assert_eq!(snap_before.version, snap_after.version);
}

#[test]
fn deterministic_oid_dependency_lifecycle_and_deferred_drop_queue() {
    let mut cat = KeystoreCatalog::new(20_000);
    cat.register_table(300, 1, "orders", 10, &[(1, "tenant_id"), (2, "region")]);
    cat.register_table(100, 1, "accounts", 10, &[(1, "code")]);
    // Pre-existing unadopted restored-dump relation for accounts.code.
    cat.register_unadopted_store(
        19_999,
        1,
        keystore_relation_name("accounts", "code", 0),
        "code",
        10,
    );

    // Ensure out-of-order needs -> locks MUST be acquired in ascending OID order (100 then 300).
    let ensured = cat.ensure_all(
        vec![
            KeystoreNeed {
                heap_oid: 300,
                attno: 2,
            },
            KeystoreNeed {
                heap_oid: 100,
                attno: 1,
            },
            KeystoreNeed {
                heap_oid: 300,
                attno: 1,
            },
            KeystoreNeed {
                heap_oid: 100,
                attno: 1,
            },
        ],
        9001,
    );
    assert_eq!(cat.lock_order_log(), &[100, 300, 300]);
    assert_eq!(ensured.len(), 3);
    assert_eq!(
        ensured[0], 19_999,
        "should adopt restored-dump relation by name"
    );
    assert_eq!(cat.find(100, 1), Some(19_999));

    // Owner & rename/schema sync.
    cat.follow_owner(300, 77);
    assert_eq!(cat.get(ensured[1]).unwrap().owner_oid, 77);
    cat.follow_names(300, 2, "orders_v2");
    assert_eq!(cat.get(ensured[1]).unwrap().schema_oid, 2);
    assert_eq!(
        cat.get(ensured[1]).unwrap().name,
        "orders_v2_tenant_id_sift_values"
    );

    // Deferred drop queue with subtransaction abort & deduplication.
    let mut dq = DropQueue::new(4);
    dq.note_drop(300, None);
    dq.note_drop(100, Some(50)); // subxact 50 will abort
    dq.note_drop(300, None); // duplicate heap 300
    dq.abort_subxact(50);

    cat.detach_index(9001);
    let mut cleaned = Vec::new();
    let did = dq.finish_drops(
        |xid| xid != 50,
        |heap_oid| {
            cleaned.push(heap_oid);
            let _ = cat.drop_unused(heap_oid);
        },
    );
    assert!(did);
    assert_eq!(cleaned, vec![300]);
    assert_eq!(cat.find(300, 1), None);
    assert_eq!(cat.find(100, 1), Some(19_999));
}
