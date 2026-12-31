use std::collections::{BTreeMap, BTreeSet};

use sift_bm25::bitmap::blob::encode_blob;
use sift_bm25::bitmap::{BlobKind, ContainerType, EncodeOpts, sift_tid};
use sift_bm25::read::GroupRows;

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// Key, rank, count and payload of each group of a grouped blob with short offsets.
fn stored_groups(blob: &[u8]) -> Vec<(u32, u32, u32, &[u8])> {
    assert_eq!(blob[0], 2, "a grouped blob without frequencies");
    let n = u32_at(blob, 8) as usize;
    let (keys, ends) = (12, 12 + 4 * n);
    let bases = ends + 4 * (n + 1);
    let payload = &blob[bases + 4 * (n + 1)..];
    (0..n)
        .map(|g| {
            let [lo, hi] = [g, g + 1].map(|g| u32_at(blob, ends + 4 * g) as usize);
            let [rank, next] = [g, g + 1].map(|g| u32_at(blob, bases + 4 * g));
            (u32_at(blob, keys + 4 * g), rank, next - rank, &payload[lo..hi])
        })
        .collect()
}

fn documents(group: &GroupRows<'_>) -> BTreeSet<(u32, u32)> {
    let pages = (0..256u32).filter(|p| group.pages[*p as usize / 64] >> (p % 64) & 1 != 0);
    pages
        .zip(group.rows.chunks_exact(group.width))
        .flat_map(|(page, row)| {
            let offsets = (0..row.len() as u32 * 8).filter(|o| row[*o as usize / 8] >> (o % 8) & 1 != 0);
            offsets.map(move |o| (page, o)).collect::<Vec<_>>()
        })
        .collect()
}

fn term(seed: u64, density: u64, offsets: u64) -> BTreeMap<u32, BTreeSet<(u32, u32)>> {
    let mut state = seed | 1;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let mut groups = BTreeMap::new();
    for sb in [0, 1, 9, 700] {
        let rows = (0..density).map(|_| (below(256) as u32, below(offsets) as u32)).collect();
        groups.insert(sb, rows);
    }
    groups
}

fn encoded(groups: &BTreeMap<u32, BTreeSet<(u32, u32)>>, ctype: ContainerType) -> Vec<u8> {
    let tids =
        groups.iter().flat_map(|(sb, rows)| rows.iter().map(move |(p, o)| sift_tid(sb * 256 + p, *o as u16 + 1)));
    encode_blob(
        &tids.collect::<Vec<_>>(),
        None,
        None,
        &EncodeOpts { kind: Some(BlobKind::Grouped), ctype, ..Default::default() },
    )
}

#[test]
fn groups_of_every_kind_and_width_come_back() {
    let mut scratch = Vec::new();
    for ctype in [ContainerType::Auto, ContainerType::Bitmap, ContainerType::Array, ContainerType::Packed] {
        for (seed, offsets) in [7, 13, 30, 60, 100, 200, 291].into_iter().enumerate() {
            for density in [1, 40, 3000] {
                let groups = term(seed as u64 + density, density, offsets);
                let blob = encoded(&groups, ctype);
                let mut rank = 0;
                for ((key, at, count, payload), (sb, rows)) in stored_groups(&blob).into_iter().zip(&groups) {
                    let group = GroupRows::decode(key, at, count, payload, &mut scratch).unwrap();
                    assert_eq!((group.sb, group.rank, group.count as usize), (*sb, rank, rows.len()));
                    assert!(documents(&group) == *rows, "{ctype:?} {offsets} {density}");
                    rank += count;
                }
                assert_eq!(rank as usize, groups.values().map(BTreeSet::len).sum::<usize>());
            }
        }
    }
}

#[test]
fn damaged_groups_never_panic() {
    let (mut scratch, mut refused) = (Vec::new(), 0);
    for ctype in [ContainerType::Bitmap, ContainerType::Array, ContainerType::Packed] {
        let blob = encoded(&term(3, 40, 291), ctype);
        for (key, rank, count, payload) in stored_groups(&blob) {
            for len in 0..payload.len() {
                assert!(GroupRows::decode(key, rank, count, &payload[..len], &mut scratch).is_err());
            }
            for at in 0..payload.len() {
                for bit in 0..8 {
                    let mut bad = payload.to_vec();
                    bad[at] ^= 1 << bit;
                    refused += u32::from(GroupRows::decode(key, rank, count, &bad, &mut scratch).is_err());
                }
            }
            for kind in 0..=255 {
                let _ = GroupRows::decode(key & !0xFF | kind, rank, count, payload, &mut scratch);
            }
            for wrong in [0, count - 1, count + 1, u32::MAX] {
                let _ = GroupRows::decode(key, rank, wrong, payload, &mut scratch);
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
