//! Wire-format and behavioral tests for `.siftpart` v1 (`SFP2`/`SFPF`),
//! Format 2.4 `.siftpart` v2 (`SFR2`/`SF2T`/`SF2I`, compat bit 49
//! `SIFT_F24_REMOTE_OBJECT_V2`), `TRDR` tier directory pages, selective
//! range-coalescing reads (asserting exact GET counts & byte counts),
//! `LocalDirObjectStore`, and corruption rejection.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_f2_tier::{
    ByteRange, FileCache, InMemoryObjectStore, LocalDirObjectStore, ObjectStore, PartBuildInput,
    RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader, RemotePartReader,
    RemoteRange, RemoteRootMeta, RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC, SIFT_REMOTE_PART_MAGIC,
    SIFT_REMOTE_TRAILER_V2_MAGIC, SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX,
    SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY, SIFT_TIERDIR_CAP, SiftPartVersion, TierDirPage,
    TierPartRef, TierRefTail, TierRefV2, TierResult, TierStatus, build_siftpart, check_object,
    key_ok, object_key, parse_object_key, ref_key, refs_check, refs_find, upload_part,
    v2_index_plan,
};
use sift_f2_wire::caps::SIFT_F24_REMOTE_OBJECT_V2;
use sift_f2_wire::page::BLCKSZ;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> TierResult<Self> {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sift-f2-tier-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn synthetic_stream_and_ranges(nranges: usize, range_len: u32) -> (Vec<u8>, Vec<RemoteRange>) {
    let total = nranges * range_len as usize;
    let mut stream = vec![0u8; total];
    for (i, b) in stream.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(131) ^ (i >> 8).wrapping_mul(17) ^ 0x5A) & 0xFF) as u8;
    }
    let mut ranges = Vec::with_capacity(nranges);
    for i in 0..nranges {
        ranges.push(RemoteRange {
            col: (i % 4) as u32,
            granule: (i / 4) as u32,
            off: (i as u64) * u64::from(range_len),
            len: range_len,
            crc32c: 0,
        });
    }
    (stream, ranges)
}

#[test]
fn wire_sizes_and_trdr_page_roundtrip() -> TierResult<()> {
    // Exact C ABI wire sizes matching src/core/f2/tier.h and src/col/f2/tier/tier.h.
    assert_eq!(TierRefV2::WIRE_SIZE, 24);
    assert_eq!(TierPartRef::WIRE_SIZE, 96);
    assert_eq!(SIFT_TIERDIR_CAP, 84);
    assert_eq!(RemotePartHeader::WIRE_SIZE, 64);
    assert_eq!(RemoteRange::WIRE_SIZE, 24);
    assert_eq!(RemoteFooter::WIRE_SIZE, 16);
    assert_eq!(RemoteIdxEntry::WIRE_SIZE, 32);
    assert_eq!(RemoteIdxBlockHdr::WIRE_SIZE, 16);
    assert_eq!(RemoteRootMeta::WIRE_SIZE, 32);
    assert_eq!(RemoteTrailerV2::WIRE_SIZE, 32);
    assert_eq!(SIFT_F24_REMOTE_OBJECT_V2, 1u64 << 49);

    let r1 = TierPartRef {
        part_gen: 10,
        part_id: 1,
        flags: SIFT_TIER_REMOTE_ONLY,
        byte_len: 12_345,
        header_len: 512,
        stream_crc32c: 0x1122_3344,
        obj_hash: [0xAABB, 0xCCDD],
        policy_id: 7,
        rel_number: 99,
        tiered_at: 1_000_000,
        expires_at: 0,
        tail: TierRefTail::BaseEtag(*b"etag-1234567890abcdef\0\0\0"),
    };
    let r2 = TierPartRef {
        part_gen: 25,
        part_id: 2,
        flags: SIFT_TIER_REMOTE_ONLY | SIFT_TIER_OBJ_V2,
        byte_len: 65_536,
        header_len: 1024,
        stream_crc32c: 0x5566_7788,
        obj_hash: [0x1111, 0x2222],
        policy_id: 7,
        rel_number: 99,
        tiered_at: 2_000_000,
        expires_at: 0,
        tail: TierRefTail::V2(TierRefV2 {
            root_off: 60_000,
            root_len: 5_536,
            root_crc32c: 0xCAFE_BABE,
            root_digest: 0xDEAD_BEEF_1234_5678,
        }),
    };
    let refs = [r1, r2];
    refs_check(&refs)?;
    assert_eq!(refs_find(&refs, 10), Some(&r1));
    assert_eq!(refs_find(&refs, 25), Some(&r2));
    assert_eq!(refs_find(&refs, 15), None);

    let mut page = [0u8; BLCKSZ];
    TierDirPage::fill_page(&mut page, 42, 777, 123, &refs)?;
    let decoded = TierDirPage::parse_and_check_page(&page, 42)?;
    assert_eq!(decoded.next_blk, 123);
    assert_eq!(decoded.manifest_version, 777);
    assert_eq!(decoded.tier_dir_gen, 42);
    assert_eq!(decoded.refs, refs);

    // Wrong generation or flipped bit is rejected.
    assert_eq!(
        TierDirPage::parse_and_check_page(&page, 43)
            .err()
            .map(|e| e.status),
        Some(TierStatus::Corrupt)
    );
    page[80] ^= 0x01;
    assert_eq!(
        TierDirPage::parse_and_check_page(&page, 42)
            .err()
            .map(|e| e.status),
        Some(TierStatus::Corrupt)
    );

    // Canonical keys round-trip.
    let k1 = ref_key(0x1234, &r1);
    let k2 = ref_key(0x1234, &r2);
    assert_eq!(k1, "r0000000000001234/n99-p1-g10.siftpart");
    assert_eq!(k2, "r0000000000001234/n99-p2-g25-v2.siftpart");
    assert!(key_ok(&k1) && key_ok(&k2));
    assert!(!key_ok("../escape.siftpart"));
    assert!(!key_ok("/leading/slash"));
    let p2 = parse_object_key(0x1234, &k2).ok_or_else(|| sift_f2_tier::TierError::arg("parse"))?;
    assert!(p2.is_v2 && p2.part_gen == 25 && p2.part_id == 2 && p2.rel_number == 99);
    Ok(())
}

#[test]
fn siftpart_base_selective_ranged_reads_and_corruption_rejection() -> TierResult<()> {
    let image = vec![0xABu8; 512];
    let (stream, ranges) = synthetic_stream_and_ranges(16, 4096);
    let input = PartBuildInput {
        part_gen: 101,
        part_id: 3,
        rel_number: 55,
        image: &image,
        stream: &stream,
        ranges: &ranges,
    };

    let built = build_siftpart(&input, SiftPartVersion::V1)?;
    assert_eq!(built.header.magic, SIFT_REMOTE_PART_MAGIC);
    let foot_start = built.bytes.len() - RemoteFooter::WIRE_SIZE;
    let foot = RemoteFooter::decode(&built.bytes[foot_start..])?;
    assert_eq!(foot.magic, SIFT_REMOTE_FOOTER_MAGIC);
    assert_eq!(foot.nranges, 16);

    let store = InMemoryObjectStore::new();
    let key = object_key(1, 55, 3, 101, false);
    let pref = upload_part(&store, &key, &input, 1, 10_000, SiftPartVersion::V1)?;
    check_object(&store, &key, &pref)?;

    // Measure exact GETs and bytes for v1 open + selective reads (uncached).
    store.reset_stats();
    let mut reader = RemotePartReader::open(&store, None, &key, &pref)?;
    let open_stats = store.stats();
    assert_eq!(open_stats.gets, 2, "v1 open = header+image GET + tail GET");
    let expected_open_bytes =
        RemotePartHeader::WIRE_SIZE as u64 + 512 + 16 * RemoteRange::WIRE_SIZE as u64 + 16;
    assert_eq!(open_stats.get_bytes, expected_open_bytes);
    assert_eq!(reader.image(), image.as_slice());

    // Read a slice spanning contiguous ranges 3 and 4 -> 1 single coalesced GET of 8192 B.
    store.reset_stats();
    let slice = reader.read(&store, None, 3 * 4096 + 100, 4096)?;
    assert_eq!(slice, stream[3 * 4096 + 100..4 * 4096 + 100]);
    let s1 = store.stats();
    assert_eq!(s1.gets, 1);
    assert_eq!(s1.get_bytes, 2 * 4096);

    // Coalesced batch read of ranges [1, 2] and [12] -> 2 range GETs (1 batch), 12,288 B.
    store.reset_stats();
    let reqs = [
        ByteRange {
            off: 4096 + 10,
            len: 200,
        },
        ByteRange {
            off: 2 * 4096 + 50,
            len: 300,
        },
        ByteRange {
            off: 12 * 4096 + 500,
            len: 128,
        },
    ];
    let got = reader.read_ranges(&store, None, &reqs)?;
    assert_eq!(got[0], stream[4096 + 10..4096 + 210]);
    assert_eq!(got[1], stream[2 * 4096 + 50..2 * 4096 + 350]);
    assert_eq!(got[2], stream[12 * 4096 + 500..12 * 4096 + 628]);
    let s2 = store.stats();
    assert_eq!(s2.batch_calls, 1);
    assert_eq!(s2.gets, 2);
    assert_eq!(s2.get_bytes, 3 * 4096);

    // Corruption rejection: flip 1 byte in range 7 of the stream.
    let tmp = TempDirGuard::new("v1-corrupt")?;
    let mut cache = FileCache::open(&tmp.0, 256 * 1024, 4096)?;
    let stream_base = RemotePartHeader::WIRE_SIZE + image.len();
    assert!(store.corrupt_byte(&key, stream_base + 7 * 4096 + 42, 0x80));
    let err = reader.read(&store, Some(&mut cache), 7 * 4096, 128).err();
    assert_eq!(err.map(|e| e.status), Some(TierStatus::Corrupt));
    // Verify corrupted bytes were NOT committed to cache!
    assert!(!cache.has_range(&pref, (stream_base + 7 * 4096) as u64, 4096));
    // Full check_object also rejects the corrupted object.
    assert_eq!(
        check_object(&store, &key, &pref).err().map(|e| e.status),
        Some(TierStatus::Mismatch)
    );
    Ok(())
}

#[test]
fn siftpart_v2_inline_one_get_open_and_corruption_rejection() -> TierResult<()> {
    let image = vec![0xCDu8; 1024];
    let (stream, ranges) = synthetic_stream_and_ranges(20, 4096);
    let input = PartBuildInput {
        part_gen: 202,
        part_id: 5,
        rel_number: 88,
        image: &image,
        stream: &stream,
        ranges: &ranges,
    };

    let built = build_siftpart(&input, SiftPartVersion::V2)?;
    let v2 = built
        .v2_ref
        .ok_or_else(|| sift_f2_tier::TierError::arg("v2"))?;
    assert!(v2.root_len <= SIFT_REMOTE_V2_ROOT_MAX);
    assert_eq!(v2.root_off, stream.len() as u64);

    // Check SFR2 and SF2T magics directly on wire bytes.
    let rmeta_off = v2.root_off as usize + RemotePartHeader::WIRE_SIZE + image.len();
    let rmeta = RemoteRootMeta::decode(&built.bytes[rmeta_off..rmeta_off + 32])?;
    assert_eq!(rmeta.magic, SIFT_REMOTE_V2_ROOT_MAGIC);
    assert_eq!(rmeta.index_levels, 0);
    let tr = RemoteTrailerV2::decode(&built.bytes[built.bytes.len() - 32..])?;
    assert_eq!(tr.magic, SIFT_REMOTE_TRAILER_V2_MAGIC);

    let store = InMemoryObjectStore::new();
    let key = object_key(9, 88, 5, 202, true);
    let pref = upload_part(&store, &key, &input, 2, 20_000, SiftPartVersion::V2)?;
    assert!(pref.is_v2());
    check_object(&store, &key, &pref)?;

    // 1-GET cold open for v2!
    store.reset_stats();
    let mut reader = RemotePartReader::open(&store, None, &key, &pref)?;
    let open_stats = store.stats();
    assert_eq!(open_stats.gets, 1, "v2 cold open must take exactly 1 GET");
    assert_eq!(open_stats.get_bytes, u64::from(v2.root_len));
    assert_eq!(reader.index_levels(), 0);
    assert_eq!(reader.image(), image.as_slice());

    // Selective read of range 15 -> 1 GET of exact 4096 B.
    store.reset_stats();
    let got = reader.read(&store, None, 15 * 4096 + 7, 500)?;
    assert_eq!(got, stream[15 * 4096 + 7..15 * 4096 + 507]);
    assert_eq!(store.stats().gets, 1);
    assert_eq!(store.stats().get_bytes, 4096);

    // Corrupting root metadata fails v2 open with Corrupt.
    assert!(store.corrupt_byte(&key, v2.root_off as usize + 12, 0x01));
    assert_eq!(
        RemotePartReader::open(&store, None, &key, &pref)
            .err()
            .map(|e| e.status),
        Some(TierStatus::Corrupt)
    );
    Ok(())
}

#[test]
fn siftpart_v2_hierarchical_sf2i_btree_and_leaf_cache() -> TierResult<()> {
    // 2500 ranges > 2048 inline cap -> 1-level external SF2I index (2 leaf blocks).
    let (levels, _idx_bytes, root_n) = v2_index_plan(2500);
    assert_eq!(levels, 1);
    assert_eq!(root_n, 2);

    let image = vec![0x33u8; 256];
    let (stream, ranges) = synthetic_stream_and_ranges(2500, 128);
    let input = PartBuildInput {
        part_gen: 303,
        part_id: 9,
        rel_number: 12,
        image: &image,
        stream: &stream,
        ranges: &ranges,
    };

    let store = InMemoryObjectStore::new();
    let key = object_key(7, 12, 9, 303, true);
    let pref = upload_part(&store, &key, &input, 3, 30_000, SiftPartVersion::V2)?;
    let v2 = pref
        .v2()
        .ok_or_else(|| sift_f2_tier::TierError::arg("v2"))?;
    assert!(v2.root_len <= SIFT_REMOTE_V2_ROOT_MAX);

    // Cold open still takes exactly 1 GET!
    store.reset_stats();
    let mut reader = RemotePartReader::open(&store, None, &key, &pref)?;
    assert_eq!(store.stats().gets, 1);
    assert_eq!(reader.index_levels(), 1);

    // First read in leaf 1 (range 2200): 1 GET for SF2I leaf block + 1 GET for stream range.
    store.reset_stats();
    let r2200 = reader.read(&store, None, 2200 * 128, 128)?;
    assert_eq!(r2200, stream[2200 * 128..2201 * 128]);
    assert_eq!(store.stats().gets, 2);

    // Second read in the SAME leaf 1 (range 2205): leaf is cached -> only 1 GET (128 B)!
    store.reset_stats();
    let r2205 = reader.read(&store, None, 2205 * 128, 128)?;
    assert_eq!(r2205, stream[2205 * 128..2206 * 128]);
    assert_eq!(store.stats().gets, 1);
    assert_eq!(store.stats().get_bytes, 128);

    // Corrupting external SF2I leaf 0 block (at stream.len()) fails read of range 10 with Corrupt.
    assert!(store.corrupt_byte(&key, stream.len() + 20, 0xFF));
    assert_eq!(
        reader
            .read(&store, None, 10 * 128, 128)
            .err()
            .map(|e| e.status),
        Some(TierStatus::Corrupt)
    );
    Ok(())
}

#[test]
fn local_dir_object_store_atomic_roundtrip_and_listing() -> TierResult<()> {
    let tmp = TempDirGuard::new("local-dir")?;
    let store = LocalDirObjectStore::open(&tmp.0)?;
    assert!(store.is_local());

    let image = vec![0x77u8; 256];
    let (stream, ranges) = synthetic_stream_and_ranges(8, 2048);
    let input = PartBuildInput {
        part_gen: 77,
        part_id: 1,
        rel_number: 4,
        image: &image,
        stream: &stream,
        ranges: &ranges,
    };
    let key = object_key(0xABCD, 4, 1, 77, true);
    let pref = upload_part(&store, &key, &input, 1, 50_000, SiftPartVersion::V2)?;
    check_object(&store, &key, &pref)?;

    let mut reader = RemotePartReader::open(&store, None, &key, &pref)?;
    let got = reader.read(&store, None, 2048, 4096)?;
    assert_eq!(got, stream[2048..6144]);

    let listed = store.list_prefix("r000000000000abcd/", None, 16)?;
    assert_eq!(listed.keys, vec![key.clone()]);

    store.delete(&key)?;
    store.delete(&key)?; // Deleting a missing object succeeds.
    assert_eq!(
        store.head(&key).err().map(|e| e.status),
        Some(TierStatus::NotFound)
    );
    Ok(())
}
