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
    S3Config, S3RequestBuilder, ValidateRangeFieldsArgs, parse_content_range_full,
    validate_range_fields,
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

    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 206,
            has_content_range: true,
            bad_content_range: false,
            cr_start: 10,
            cr_end: 19,
            content_length: 10,
            received: 10,
            key: "k",
            off: 10,
            len: 10
        })
        .is_ok()
    );
    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 416,
            has_content_range: false,
            bad_content_range: false,
            cr_start: 0,
            cr_end: 0,
            content_length: u64::MAX,
            received: 0,
            key: "k",
            off: 10,
            len: 10
        })
        .is_err()
    );
    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 206,
            has_content_range: false,
            bad_content_range: false,
            cr_start: 0,
            cr_end: 0,
            content_length: 10,
            received: 10,
            key: "k",
            off: 10,
            len: 10
        })
        .is_err()
    );
    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 206,
            has_content_range: true,
            bad_content_range: false,
            cr_start: 10,
            cr_end: 18,
            content_length: 10,
            received: 10,
            key: "k",
            off: 10,
            len: 10
        })
        .is_err()
    );
    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 206,
            has_content_range: true,
            bad_content_range: false,
            cr_start: 10,
            cr_end: 19,
            content_length: 9,
            received: 10,
            key: "k",
            off: 10,
            len: 10
        })
        .is_err()
    );
    assert!(
        validate_range_fields(ValidateRangeFieldsArgs {
            status: 206,
            has_content_range: true,
            bad_content_range: false,
            cr_start: 10,
            cr_end: 19,
            content_length: 10,
            received: 9,
            key: "k",
            off: 10,
            len: 10
        })
        .is_err()
    );

    let (sch, host) = S3Config::parse_endpoint("https://s3.example.com:9000").expect("ep");
    assert_eq!(
        (sch.as_str(), host.as_str()),
        ("https", "s3.example.com:9000")
    );
    assert_eq!(S3RequestBuilder::current_amz_date().len(), 16);
}
