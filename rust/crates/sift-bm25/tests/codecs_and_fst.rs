use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_bm25::posting::SiftBmw128;
use sift_bm25::posting::postw_logic::{CGroupScore, CListRestart, CTfCkpt, CWinDirEnt};
use sift_bm25::segment::live::{Live2BoundEntry, live2_bounds_checksum};
use sift_bm25::varint::{fnv1a_32, get_u24, get_varint64_n, put_u24, term_hash, term_hash64};

#[test]
fn wire_struct_sizes_and_roundtrips_match_c_spec() {
    assert_eq!(SiftBmw128::WIRE_SIZE, 4);
    assert_eq!(size_of::<CGroupScore>(), 12);
    assert_eq!(size_of::<CWinDirEnt>(), 8);
    assert_eq!(size_of::<CTfCkpt>(), 24);
    assert_eq!(size_of::<CListRestart>(), 24);
    assert_eq!(Live2BoundEntry::WIRE_SIZE, if cfg!(feature = "sb-shift-3") { 24 } else { 32 });

    // Varint & zigzag edge values
    for &v in &[0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX] {
        let mut buf = Vec::new();
        put_varint(&mut buf, v);
        assert_eq!(get_varint64_n(&buf), Some((v, buf.len())));
    }
    for &s in &[0i64, -1, 1, -2, 2, i32::MIN as i64, i32::MAX as i64, i64::MIN, i64::MAX] {
        assert_eq!(unzigzag(zigzag(s)), s);
    }
    for &v in &[0u32, 1, 0x12_3456, 0xFF_FFFF] {
        assert_eq!(get_u24(put_u24(v)), v);
    }

    // Stable term hash determinism
    let h64 = term_hash64(b"hospitality");
    assert_eq!(term_hash(b"hospitality"), (h64 >> 32) as u32);
    assert_ne!(term_hash64(b"hospitality"), term_hash64(b"hospitaliti"));

    // BND2 FNV-1a checksum sensitivity
    let mut e = Live2BoundEntry { post_off: 4096, sb: 7, pad: 0, blk: [120; sift_bm25::SIFT_BLKS_PER_SB] };
    let c1 = live2_bounds_checksum(&[e]);
    assert_eq!(c1, fnv1a_32(&e.to_le_bytes()));
    assert_eq!(Live2BoundEntry::from_le_bytes(e.to_le_bytes()), e);
    e.blk[0] = 119;
    assert_ne!(live2_bounds_checksum(&[e]), c1);
}

#[test]
fn galloping_matches_lower_bound_from_every_start() {
    let keys: Vec<_> = (0..257u32).map(|i| i / 3 * 5).collect();
    let encoded: Vec<_> = keys.iter().copied().map(u32::to_le_bytes).collect();
    for start in 0..=keys.len() {
        for target in (0..435u64).chain([u64::MAX]) {
            let expected = start + keys[start..].partition_point(|&k| u64::from(k) < target);
            assert_eq!(sift_bm25::bitmap::gallop32(&encoded, start, target), expected);
        }
    }
}

fn chunk_of(pages: &[u32], offs: &[u32], ctype: sift_bm25::bitmap::ContainerType) -> Vec<u8> {
    let mut pm = [0u64; 4];
    let mut om = vec![0u64; pages.len() * sift_bm25::SIFT_OFFMASK_WORDS];
    for (i, &pg) in pages.iter().enumerate() {
        pm[(pg / 64) as usize] |= 1u64 << (pg % 64);
        for &o in offs {
            om[i * sift_bm25::SIFT_OFFMASK_WORDS + (o / 64) as usize] |= 1u64 << (o % 64);
        }
    }
    sift_bm25::bitmap::chunk::chunk_encode(&pm, &om, ctype)
}

#[test]
fn chunk_roundtrip_check_count_pagemask_offsets() {
    use sift_bm25::bitmap::chunk::{chunk_count, chunk_offsets, chunk_pagemask};
    use sift_bm25::bitmap::{ContainerType, chunk_check_cstr};
    let pages = [0u32, 17, 255];
    let offs = [0u32, 7, 511];
    for ctype in [ContainerType::Auto, ContainerType::Bitmap, ContainerType::Array, ContainerType::Packed] {
        let chunk = chunk_of(&pages, &offs, ctype);
        assert!(chunk_check_cstr(&chunk).is_none());
        assert!(chunk_check_cstr(&chunk[..chunk.len() - 1]).is_some());
        assert_eq!(chunk_count(&chunk), (pages.len() * offs.len()) as u32);
        let mut pm = [0u64; 4];
        for &pg in &pages {
            pm[(pg / 64) as usize] |= 1u64 << (pg % 64);
        }
        assert_eq!(chunk_pagemask(&chunk), pm);
        let mut om = vec![0u64; pages.len() * sift_bm25::SIFT_OFFMASK_WORDS];
        assert_eq!(chunk_offsets(&chunk, &[!0, !0, !0, !0], &mut om), pages.len());
    }
}

#[test]
fn chunk_edges_and_offset_widths() {
    use sift_bm25::bitmap::{ContainerType, chunk_check_cstr};
    let all_pages: Vec<u32> = (0..256).collect();
    let all_offs: Vec<u32> = (0..512).collect();
    for ctype in [ContainerType::Auto, ContainerType::Bitmap, ContainerType::Array, ContainerType::Packed] {
        for chunk in [
            chunk_of(&[], &[], ctype),
            chunk_of(&[0], &[0], ctype),
            chunk_of(&[255], &[511], ctype),
            chunk_of(&[0, 255], &[0, 511], ctype),
            chunk_of(&all_pages, &all_offs, ctype),
        ] {
            assert!(chunk_check_cstr(&chunk).is_none());
            if !chunk.is_empty() {
                assert!(chunk_check_cstr(&chunk[..chunk.len() - 1]).is_some());
            }
        }
        for w in [7u32, 8, 15, 16, 31, 32, 63, 64, 255, 256, 257, 511] {
            let chunk = chunk_of(&[17], &[0, w], ctype);
            assert!(chunk_check_cstr(&chunk).is_none());
        }
    }
}
