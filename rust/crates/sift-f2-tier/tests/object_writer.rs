use sift_f2_tier::obj::{
    ParsedV2IdxBlock, parse_base_tail, parse_header, parse_v2_idx_block, parse_v2_root,
};
use sift_f2_tier::wire::*;
use sift_f2_tier::writer::{
    feed_ranges, hash_stream, initialize_buffers, plan_object, tail_size, write_base_tail,
    write_v2_tail,
};
use sift_f2_tier::{TierStatus, crc32c_extend};

fn ranges(count: u32) -> Vec<RemoteRange> {
    (0..count)
        .map(|i| RemoteRange {
            col: i % 5,
            granule: i,
            off: u64::from(i) * 7,
            len: 5,
            crc32c: 0,
        })
        .collect()
}

#[test]
fn checksums_are_independent_of_chunk_size() {
    let data: Vec<_> = (0..140).collect();
    for size in 1..=data.len() {
        let mut input = ranges(20);
        let mut cursor = 0;
        for (i, chunk) in data.chunks(size).enumerate() {
            cursor += feed_ranges(&mut input[cursor..], (i * size) as u64, chunk);
        }
        assert_eq!(cursor, input.len());
        for r in input {
            assert_eq!(
                r.crc32c,
                crc32c_extend(0, &data[r.off as usize..r.end() as usize])
            );
        }
    }
}

#[test]
fn base_header_and_table_round_trip() {
    for count in [0, 1, 20] {
        let input = ranges(count);
        let hdr = plan_object(7, 1, b"image", 140, &input, false).unwrap();
        let mut bytes = [0; RemotePartHeader::WIRE_SIZE];
        hdr.encode(&mut bytes);
        assert_eq!(parse_header(&bytes).unwrap(), hdr);
        let mut tail = vec![0xff; (hdr.total_len - hdr.footer_off) as usize];
        write_base_tail(&input, &mut tail, false);
        assert_eq!(
            RemoteFooter::decode(&tail[input.len() * RemoteRange::WIRE_SIZE..])
                .unwrap()
                .table_crc32c,
            0
        );
        write_base_tail(&input, &mut tail, true);
        assert_eq!(parse_base_tail(&hdr, &tail).unwrap(), input);
    }
}

#[test]
fn v2_inline_and_external_ranges_round_trip() {
    for count in [
        0,
        1,
        SIFT_REMOTE_V2_LEAF_RANGES,
        SIFT_REMOTE_V2_LEAF_RANGES + 1,
        4096,
    ] {
        let input = ranges(count);
        let stream_len = u64::from(count) * 7;
        let hdr = plan_object(7, 1, b"image", stream_len, &input, true).unwrap();
        let mut tail = vec![0xff; (hdr.total_len - stream_len) as usize];
        let locator = write_v2_tail(&hdr, b"image", &input, &mut tail);
        let reference = TierPartRef {
            flags: SIFT_TIER_OBJ_V2,
            byte_len: hdr.total_len,
            tail: TierRefTail::V2(locator),
            ..Default::default()
        };
        let root = parse_v2_root(
            &tail[(locator.root_off - stream_len) as usize..],
            &reference,
        )
        .unwrap();
        assert_eq!(root.header, hdr);
        assert_eq!(root.image, b"image");
        let mut decoded = root.inline_ranges;
        for entry in root.root_entries {
            let start = (entry.blk_off - stream_len) as usize;
            let block = &tail[start..start + entry.blk_len as usize];
            let ParsedV2IdxBlock::Leaf(items) =
                parse_v2_idx_block(block, 0, entry.blk_crc32c, stream_len).unwrap()
            else {
                panic!("expected leaf");
            };
            decoded.extend(items);
        }
        assert_eq!(decoded, input);
    }
}

#[test]
fn invalid_parts_fail_before_allocation() {
    for v2 in [false, true] {
        let invalid = plan_object(0, 1, b"image", 10, &[], v2).unwrap_err();
        assert_eq!(invalid.status, TierStatus::Arg);
        let overflow = plan_object(1, 1, b"image", u64::MAX, &[], v2).unwrap_err();
        assert_eq!(overflow.status, TierStatus::TooLarge);
        let mut input = ranges(2);
        input[1].off = 4;
        let overlap = plan_object(1, 1, b"image", 20, &input, v2).unwrap_err();
        assert_eq!(
            overlap.msg,
            "range 1 of the part is empty, longer than a read run, overlaps the one before or ends past the stream"
        );
    }
}

#[test]
fn missing_storage_fails_before_writing_either_buffer() {
    for v2 in [false, true] {
        let mut work = ranges(1);
        work[0].crc32c = 123;
        let hdr = plan_object(7, 1, b"image", 7, &work, v2).unwrap();
        let mut tail = vec![0x55; tail_size(&hdr) as usize];
        let err = initialize_buffers(&hdr, &mut work, &mut []).unwrap_err();
        assert_eq!(err.msg, "out of memory");
        assert_eq!(work[0].crc32c, 123);
        let err = initialize_buffers(&hdr, &mut [], &mut tail).unwrap_err();
        assert_eq!(err.msg, "out of memory");
        assert!(tail.iter().all(|&b| b == 0x55));
        initialize_buffers(&hdr, &mut work, &mut tail).unwrap();
        assert_eq!(work[0].crc32c, 0);
    }
}

#[test]
fn failed_read_stops_hashing_before_the_incomplete_chunk() {
    let mut work = ranges(1);
    work[0].crc32c = 42;
    let mut sha = sift_f2_tier::Sha256::new();
    let result = hash_stream(7, &mut work, &mut sha, 17, |_, chunk| {
        chunk[0] = 1;
        Err("read failed")
    });
    assert_eq!(result, Err("read failed"));
    assert_eq!(work[0].crc32c, 0);
    assert_eq!(sha.finalize(), sift_f2_tier::Sha256::new().finalize());
}
