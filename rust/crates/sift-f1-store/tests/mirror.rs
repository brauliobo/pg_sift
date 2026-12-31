use sift_f1_store::mirror::{MIRROR_HEAD, MIRROR_RANGE, Mirror, MirrorDamage, MirrorRange, seal_mirror};

const STREAM: u64 = 1000;

fn block(ranges: &[(u64, u32)]) -> Vec<u8> {
    let mut block = vec![0u8; MIRROR_HEAD + ranges.len() * MIRROR_RANGE];
    let mut dir = Vec::new();
    for &(off, len) in ranges {
        dir.push(MirrorRange { off, len, at: block.len() as u32 });
        block.extend((off..off + u64::from(len)).map(|b| b as u8));
    }
    seal_mirror(&mut block, &dir);
    block
}

#[test]
fn finds_what_one_range_covers() {
    let mut page = block(&[(8, 16), (24, 8), (100, 50)]);
    page.resize(page.len() + 40, 0xEE);
    let mirror = Mirror::parse(&page, STREAM).unwrap().unwrap();
    assert!(mirror.is_sound());
    assert_eq!(mirror.bytes().len(), page.len() - 40);
    for off in 0..160u64 {
        for len in 1..60u64 {
            let covered = [(8, 24), (24, 32), (100, 150)].iter().any(|&(from, to)| from <= off && off + len <= to);
            let want: Vec<u8> = (off..off + len).map(|b| b as u8).collect();
            assert_eq!(mirror.find(off, len as usize), covered.then_some(&want[..]), "{off} {len}");
        }
    }
    let ranges: Vec<_> = mirror.ranges().map(|(r, copy)| (r.off, r.len, copy[0])).collect();
    assert_eq!(ranges, [(8, 16, 8), (24, 8, 24), (100, 50, 100)]);
}

#[test]
fn a_page_without_the_magic_has_no_mirror() {
    let page = block(&[(8, 16)]);
    assert!(Mirror::parse(&page[..MIRROR_HEAD - 1], STREAM).unwrap().is_none());
    assert!(Mirror::parse(&[0; 64], STREAM).unwrap().is_none());
}

#[test]
fn refuses_a_block_that_does_not_fit() {
    let page = block(&[(8, 16)]);
    let len = page.len() as u64;
    let size = |page: &[u8]| Mirror::parse(page, STREAM).unwrap_err();
    assert_eq!(size(&page[..page.len() - 1]), MirrorDamage::Size { len, nranges: 1 });
    let mut many = page.clone();
    many[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(size(&many), MirrorDamage::Size { len, nranges: u32::MAX });
}

#[test]
fn refuses_ranges_outside_the_stream_or_the_block() {
    let refused = |ranges: &[(u64, u32)], at: usize, bytes: &[u8]| {
        let mut page = block(ranges);
        page[at..at + bytes.len()].copy_from_slice(bytes);
        Mirror::parse(&page, STREAM).unwrap_err()
    };
    let second = MIRROR_HEAD + MIRROR_RANGE;
    let two = [(8, 16), (24, 8)];
    assert_eq!(refused(&two, second, &23u64.to_le_bytes()), MirrorDamage::Range(1));
    assert_eq!(refused(&two, second, &993u64.to_le_bytes()), MirrorDamage::Range(1));
    assert_eq!(refused(&two, second, &u64::MAX.to_le_bytes()), MirrorDamage::Range(1));
    assert_eq!(refused(&two, MIRROR_HEAD + 8, &0u32.to_le_bytes()), MirrorDamage::Range(0));
    assert_eq!(refused(&two, second + 12, &73u32.to_le_bytes()), MirrorDamage::Range(1));
}

#[test]
fn a_changed_byte_is_not_sound() {
    let mut page = block(&[(8, 16)]);
    *page.last_mut().unwrap() ^= 1;
    assert!(!Mirror::parse(&page, STREAM).unwrap().unwrap().is_sound());
}
