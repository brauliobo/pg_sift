//! Unit tests for safe Rust `sift-f2-tier` NVMe segment, S3 range/Content-Range,
//! and cache chunk helpers.

use sift_f2_tier::cache::{
    TierReadReq, chunk_bytes_of, chunk_hash, chunk_shard, format_chunk_path, next_covered_chunk,
};
use sift_f2_tier::nvmeseg::{
    NVME_SEG_MAGIC, NVME_SEG_MIN_BYTES, NVME_SEG_UNIT, NVME_SEG_VERSION, NvmeSegCache,
    NvmeSegEntry, NvmeSegHeader, encode_entries, parse_tmp_pid,
};
use sift_f2_tier::s3::{
    S3Config, S3RequestBuilder, parse_content_range_full, validate_range_fields,
};

#[test]
fn nvme_segment_helpers_and_finalize() {
    assert_eq!(NvmeSegCache::default_target_bytes(0), NVME_SEG_MIN_BYTES);
    assert_eq!(
        NvmeSegCache::default_target_bytes(64 * 1024 * 1024) % NVME_SEG_UNIT,
        0
    );
    assert_eq!(NvmeSegCache::parse_seg_name("seg-0000000a.nvme"), Some(10));
    assert_eq!(NvmeSegCache::parse_seg_name("seg-00000000.nvme"), None);
    assert_eq!(NvmeSegCache::parse_seg_name("seg-123.nvme"), None);
    assert_eq!(parse_tmp_pid("seg-00000001.nvme.tmp.12345"), Some(12345));
    assert_eq!(parse_tmp_pid("seg-00000001.nvme"), None);

    let mut hdr = NvmeSegHeader {
        magic: NVME_SEG_MAGIC,
        version: NVME_SEG_VERSION,
        hdr_size: NvmeSegHeader::WIRE_SIZE as u16,
        seg_id: 7,
        data_end: NvmeSegHeader::WIRE_SIZE as u64,
        ..NvmeSegHeader::default()
    };
    let entries = vec![NvmeSegEntry {
        hash_hi: 1,
        hash_lo: 2,
        idx: 3,
        off: 64,
        bytes: 128,
        payload_crc32c: 0x1234_5678,
        pad: 0,
    }];
    let (raw_e, crc_e) = encode_entries(&entries);
    let (fin_e, ftr) = hdr.finalize_segment(64, 128, &entries);
    assert_eq!(raw_e, fin_e);
    assert_eq!(hdr.index_crc32c, crc_e);
    assert_eq!(hdr.hdr_crc32c, hdr.compute_crc());
    assert_eq!(ftr.footer_crc32c, ftr.compute_crc());
    assert_eq!(ftr.seg_id, 7);
    assert_eq!(ftr.index_count, 1);
}

#[test]
fn content_range_and_s3_range_validation() {
    assert_eq!(
        parse_content_range_full("  BYTES\t10-19/100\r\n"),
        Some((10, 19, 100))
    );
    assert_eq!(
        parse_content_range_full("bytes 0-0/*"),
        Some((0, 0, u64::MAX))
    );
    assert_eq!(parse_content_range_full("bytes 10-5/100"), None);
    assert_eq!(parse_content_range_full("bytes 10-100/100"), None);
    assert_eq!(parse_content_range_full("items 0-5/10"), None);

    assert!(validate_range_fields(206, true, false, 10, 19, 10, 10, "k", 10, 10).is_ok());
    assert!(validate_range_fields(416, false, false, 0, 0, u64::MAX, 0, "k", 10, 10).is_err());
    assert!(validate_range_fields(206, false, false, 0, 0, 10, 10, "k", 10, 10).is_err());
    assert!(validate_range_fields(206, true, false, 10, 18, 10, 10, "k", 10, 10).is_err());
    assert!(validate_range_fields(206, true, false, 10, 19, 9, 10, "k", 10, 10).is_err());
    assert!(validate_range_fields(206, true, false, 10, 19, 10, 9, "k", 10, 10).is_err());

    let (sch, host) = S3Config::parse_endpoint("https://s3.example.com:9000").expect("ep");
    assert_eq!(
        (sch.as_str(), host.as_str()),
        ("https", "s3.example.com:9000")
    );
    assert_eq!(S3RequestBuilder::current_amz_date().len(), 16);
}

#[test]
fn cache_chunk_hashing_paths_and_range_stepping() {
    let h = chunk_hash(0x1122_3344_5566_7788, 0x99AA_BBCC_DDEE_FF00, 5);
    assert_eq!(
        chunk_shard(0x1122_3344_5566_7788, 0x99AA_BBCC_DDEE_FF00, 5),
        (h >> 24) as u8
    );
    let path = format_chunk_path("/var/cache", 1, 2, 3);
    assert!(path.starts_with("/var/cache/"));
    assert!(path.ends_with("/00000000000000010000000000000002-00000003.chk"));

    assert_eq!(chunk_bytes_of(65536, 100_000, 0), 65536);
    assert_eq!(chunk_bytes_of(65536, 100_000, 1), 34_464);
    assert_eq!(chunk_bytes_of(65536, 100_000, 2), 0);

    let reqs = [
        TierReadReq { off: 100, len: 50 },
        TierReadReq {
            off: 200_000,
            len: 1000,
        },
        TierReadReq { off: 500, len: 0 },
    ];
    assert_eq!(next_covered_chunk(&reqs, 65536, 0), 0);
    assert_eq!(next_covered_chunk(&reqs, 65536, 1), 3);
    assert_eq!(next_covered_chunk(&reqs, 65536, 4), u64::MAX);

    use sift_f2_tier::cache::{
        fc_key_hash, fc_shard_and_home, fc_shard_dir_bytes_and_oldest, fc_shard_probe,
        parse_chk_filename, parse_hex_shard, quota_evict_local_cap,
    };
    assert_eq!(parse_hex_shard("0a"), Some(0x0a));
    assert_eq!(parse_hex_shard("GG"), None);
    assert_eq!(
        parse_chk_filename("00000000000000010000000000000002-00000003.chk"),
        Some((1, 2, 3))
    );
    assert_eq!(parse_chk_filename("bad.chk"), None);
    assert_eq!(quota_evict_local_cap(100, 50, 200, 50), None);
    assert_eq!(quota_evict_local_cap(150, 100, 160, 40), Some(70));

    let h = fc_key_hash(42, 1, 2, 3);
    let (sh, home) = fc_shard_and_home(h);
    assert!(sh < 32 && home < 256);
    let mut st = [0u8; 256];
    let mut dh = [0u64; 256];
    let mut hv = [0u64; 256];
    let mut lv = [0u64; 256];
    let mut iv = [0u32; 256];
    let mut bv = [0u32; 256];
    let mut tv = [0u64; 256];
    st[home as usize] = 1;
    dh[home as usize] = 42;
    hv[home as usize] = 1;
    lv[home as usize] = 2;
    iv[home as usize] = 3;
    bv[home as usize] = 4096;
    tv[home as usize] = 7;
    assert_eq!(
        fc_shard_probe(&st, &dh, &hv, &lv, &iv, home, 42, 1, 2, 3, false).0,
        home as i32
    );
    assert_eq!(
        fc_shard_dir_bytes_and_oldest(&st, &dh, &bv, &tv, 42),
        (4104, home as i32)
    );
}
