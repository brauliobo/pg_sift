//! Behavioral tests for local sharded `FileCache` (LRU eviction, 1-chunk gap
//! coalesced batch reads, verify-before-publish staging, corrupt `.chk`
//! recovery) and persistent `NvmeSegCache` (`SNVM`/`SNVF` wire sizes, segment
//! rolling & LRU eviction, crash-safe recovery, per-chunk bit-rot detection).

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_f2_tier::{
    ChunkTrailer, FileCache, InMemoryObjectStore, NVME_SEG_UNIT, NvmeSegCache, NvmeSegEntry,
    NvmeSegFooter, NvmeSegHeader, ObjectStore, ReadStage, SIFT_TIER_REMOTE_ONLY, TierPartRef,
    TierReadReq, TierRefTail, TierResult,
};

static CACHE_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TierResult<Self> {
        let seq = CACHE_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "sift-tier-cache-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pattern_bytes(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(131) + (i >> 8).wrapping_mul(17)) & 0xFF) as u8)
        .collect()
}

fn dummy_ref(byte_len: u64, hi: u64, lo: u64) -> TierPartRef {
    TierPartRef {
        part_gen: 1,
        part_id: 0,
        flags: SIFT_TIER_REMOTE_ONLY,
        byte_len,
        header_len: 64,
        stream_crc32c: 0,
        obj_hash: [hi, lo],
        policy_id: 1,
        rel_number: 1,
        tiered_at: 0,
        expires_at: 0,
        tail: TierRefTail::BaseEtag([0u8; 24]),
    }
}

#[test]
fn file_cache_lru_eviction_and_unlinking() -> TierResult<()> {
    let dir = TempDir::new("lru")?;
    let chunk = 4096u32;
    let obj_len = u64::from(chunk) * 10;
    let payload = pattern_bytes(obj_len as usize);

    let store = InMemoryObjectStore::new();
    store.put("r1/obj.siftpart", &payload, "")?;
    let pref = dummy_ref(obj_len, 0x1111, 0x2222);

    // Budget holds at most 3 chunks (each file is 4096 + 8 = 4104 B).
    let budget = 3 * (u64::from(chunk) + ChunkTrailer::WIRE_SIZE as u64);
    let mut cache = FileCache::open(&dir.0, budget, chunk)?;

    // Populate chunks 0, 1, 2.
    for idx in 0..3u64 {
        let got = cache.read(&store, "r1/obj.siftpart", &pref, idx * 4096, 64)?;
        assert_eq!(got, payload[idx as usize * 4096..idx as usize * 4096 + 64]);
    }
    assert_eq!(cache.stats().resident_chunks, 3);
    assert_eq!(cache.stats().evictions, 0);

    // Touch chunk 0 (hit -> becomes MRU; chunk 1 is now LRU).
    store.reset_stats();
    let hit0 = cache.read(&store, "r1/obj.siftpart", &pref, 10, 32)?;
    assert_eq!(hit0, payload[10..42]);
    assert_eq!(store.stats().gets, 0);
    assert_eq!(cache.stats().hits, 1);

    // Insert chunk 3 -> must evict chunk 1 (LRU), keeping 0, 2, 3 resident!
    let _ = cache.read(&store, "r1/obj.siftpart", &pref, 3 * 4096, 32)?;
    assert_eq!(cache.stats().resident_chunks, 3);
    assert_eq!(cache.stats().evictions, 1);
    assert!(cache.has_range(&pref, 0, 4096));
    assert!(!cache.has_range(&pref, 4096, 4096));
    assert!(cache.has_range(&pref, 2 * 4096, 4096));
    assert!(cache.has_range(&pref, 3 * 4096, 4096));
    assert!(!cache.chunk_path(0x1111, 0x2222, 1).exists());
    Ok(())
}

#[test]
fn file_cache_coalesced_batch_read_matches_c_tier_coalesce() -> TierResult<()> {
    let dir = TempDir::new("coalesce")?;
    let chunk = 4096u32;
    let nchunks = 128u64;
    let obj_len = u64::from(chunk) * nchunks;
    let payload = pattern_bytes(obj_len as usize);

    let store = InMemoryObjectStore::new();
    store.put("obj/p1.siftpart", &payload, "")?;
    let pref = dummy_ref(obj_len, 0xABCD_1234, 0x5678_EF90);

    let mut cache = FileCache::open(&dir.0, u64::from(chunk) * 256, chunk)?;

    // Exact cluster layout from test/unit/col/f2/tier_coalesce.c:
    // 17 scattered requests across 4 clusters of adjacent/1-gap chunks -> 1 batch of 4 GETs!
    let chunks = [
        0u64, 1, 3, 4, 5, 7, 20, 21, 22, 24, 50, 52, 53, 90, 91, 93, 94,
    ];
    let reqs: Vec<TierReadReq> = chunks
        .iter()
        .map(|&c| TierReadReq {
            off: c * u64::from(chunk) + 123,
            len: 256,
        })
        .collect();

    store.reset_stats();
    let out = cache.read_batch(&store, "obj/p1.siftpart", &pref, &reqs)?;
    assert_eq!(store.stats().batch_calls, 1);
    assert_eq!(store.stats().gets, 4);
    assert_eq!(cache.stats().coalesced_batches, 1);
    for (req, got) in reqs.iter().zip(out.iter()) {
        assert_eq!(
            got.as_slice(),
            &payload[req.off as usize..(req.off + req.len) as usize]
        );
    }

    // Second pass is 100% warm cache hits with zero remote GETs.
    store.reset_stats();
    let out2 = cache.read_batch(&store, "obj/p1.siftpart", &pref, &reqs)?;
    assert_eq!(store.stats().gets, 0);
    assert_eq!(store.stats().batch_calls, 0);
    assert_eq!(out2, out);
    Ok(())
}

#[test]
fn file_cache_staged_commit_abort_slot_gen_and_corrupt_chk_refetch() -> TierResult<()> {
    let dir = TempDir::new("staged")?;
    let chunk = 4096u32;
    let payload = pattern_bytes(16_384);
    let store = InMemoryObjectStore::new();
    store.put("r1/s.siftpart", &payload, "")?;
    let pref = dummy_ref(payload.len() as u64, 0xAAAA, 0xBBBB);

    let mut cache = FileCache::open(&dir.0, 65_536, chunk)?;
    let mut stage = ReadStage::new();
    let got = cache.read_staged(&store, "r1/s.siftpart", &pref, 0, 128, &mut stage)?;
    assert_eq!(got, payload[..128]);
    assert!(stage.had_miss);
    assert!(!cache.has_range(&pref, 0, 128));

    // Abort leaves cache empty.
    cache.stage_abort(&pref, &mut stage, 0, 128);
    assert!(stage.is_empty());
    assert_eq!(cache.slot_gen(&pref, 0, 128), 0);

    // Stage and commit assigns a non-zero slot_gen.
    let _ = cache.read_staged(&store, "r1/s.siftpart", &pref, 0, 128, &mut stage)?;
    cache.stage_commit(&pref, &mut stage);
    let gen1 = cache.slot_gen(&pref, 0, 128);
    assert_ne!(gen1, 0);

    // Corrupt the on-disk .chk file, then reopen cache (fresh=false) ->
    // cache detects bad CRC32C and transparently refetches clean bytes from store!
    let chk_path = cache.chunk_path(0xAAAA, 0xBBBB, 0);
    drop(cache);
    {
        let mut f = OpenOptions::new().read(true).write(true).open(&chk_path)?;
        f.seek(SeekFrom::Start(20))?;
        f.write_all(&[0xFF, 0x00, 0xAA])?;
    }

    store.reset_stats();
    let mut reopened = FileCache::open(&dir.0, 65_536, chunk)?;
    let clean = reopened.read(&store, "r1/s.siftpart", &pref, 0, 128)?;
    assert_eq!(clean, payload[..128]);
    assert_eq!(
        store.stats().gets,
        1,
        "corrupt .chk must trigger clean refetch"
    );
    Ok(())
}

#[test]
fn nvme_seg_cache_wire_sizes_lru_eviction_recovery_and_bitrot() -> TierResult<()> {
    assert_eq!(NvmeSegHeader::WIRE_SIZE, 64);
    assert_eq!(NvmeSegEntry::WIRE_SIZE, 40);
    assert_eq!(NvmeSegFooter::WIRE_SIZE, 32);
    assert_eq!(ChunkTrailer::WIRE_SIZE, 8);

    let dir = TempDir::new("nvme")?;
    // Target segment = 64 KiB, budget = 140 KiB (fits ~2 full 64 KiB segments).
    let chunk_data = |idx: u32| -> Vec<u8> {
        let mut v = vec![0u8; 32_768];
        for (i, b) in v.iter_mut().enumerate() {
            *b = ((i as u32 ^ idx.wrapping_mul(29)) & 0xFF) as u8;
        }
        v
    };

    {
        let mut cache = NvmeSegCache::open_with_target(&dir.0, 140 * 1024, NVME_SEG_UNIT)?;
        // Segment 1: chunk 0 (32 KiB)
        let loc0 = cache.store_chunk(1, 2, 0, &chunk_data(0))?;
        assert_eq!(loc0.seg_id, 1);
        // Segment 2: chunk 1 (32 KiB) + chunk 2 (32 KiB) rolls into seg 2 / 3.
        let loc1 = cache.store_chunk(1, 2, 1, &chunk_data(1))?;
        let loc2 = cache.store_chunk(1, 2, 2, &chunk_data(2))?;
        assert!(loc2.seg_id >= loc1.seg_id);

        // Touch segment 1 (chunk 0) so it becomes MRU.
        let read0 = cache.read_chunk(1, 2, 0, 100, 256)?;
        assert_eq!(read0.as_deref(), Some(&chunk_data(0)[100..356]));
        assert_eq!(cache.stats().hits, 1);

        // Store more chunks to force segment rolling & LRU eviction past 140 KiB budget.
        for idx in 3..7u32 {
            let _ = cache.store_chunk(1, 2, idx, &chunk_data(idx))?;
        }
        assert!(cache.stats().evictions >= 1);
        assert!(cache.stats().resident_bytes <= 140 * 1024);

        // Inject a corrupted/truncated segment file and an orphan .tmp file before restart.
        fs::write(dir.0.join("seg-000000ff.nvme"), b"truncated-garbage")?;
        fs::write(dir.0.join("seg-000000fe.nvme.tmp.999999.1"), b"orphan")?;
    }

    // Reopen and verify crash-safe incremental recovery!
    let mut recovered = NvmeSegCache::open_with_target(&dir.0, 140 * 1024, NVME_SEG_UNIT)?;
    assert!(recovered.stats().recovered_segments >= 1);
    assert!(recovered.stats().recovered_chunks >= 1);
    assert_eq!(recovered.stats().corrupt_segments_unlinked, 1);
    assert!(!dir.0.join("seg-000000ff.nvme").exists());
    assert!(!dir.0.join("seg-000000fe.nvme.tmp.999999.1").exists());

    // Verify a recovered chunk reads back identically.
    let got6 = recovered.read_chunk(1, 2, 6, 0, 512)?;
    assert_eq!(got6.as_deref(), Some(&chunk_data(6)[..512]));

    // Simulate silent bit-rot inside the segment file holding chunk 6 -> read returns None (miss).
    let seg_ids = recovered.segment_ids();
    let last_seg = *seg_ids
        .last()
        .ok_or_else(|| sift_f2_tier::TierError::arg("no seg"))?;
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(recovered.seg_path(last_seg))?;
        f.seek(SeekFrom::Start(NvmeSegHeader::WIRE_SIZE as u64 + 16))?;
        f.write_all(&[0xDE, 0xAD, 0xBE, 0xEF])?;
    }
    let corrupted_read = recovered.read_chunk(1, 2, 6, 0, 512)?;
    assert_eq!(corrupted_read, None);
    assert!(recovered.stats().misses >= 1);
    Ok(())
}
