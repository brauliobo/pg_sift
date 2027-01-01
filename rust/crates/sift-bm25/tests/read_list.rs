use std::collections::BTreeSet;

use sift_bm25::bitmap::blob::{EfBlock, encode_blob};
use sift_bm25::bitmap::{BlobKind, EncodeOpts, sift_tid};
use sift_bm25::read::{GroupRows, ListBlocks};
use sift_bm25::segment::masks::{PageMasks, rows_of};
use sift_host::SiftError;

type Keys = BTreeSet<(u32, u16)>;

fn random_keys(seed: u64, count: usize, blocks: u64, offsets: u64) -> Keys {
    let mut state = seed * 2 + 1;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    (0..count).map(|_| (below(blocks) as u32, below(offsets) as u16 + 1)).collect()
}

/// The blocks of a list blob after its header, with the bits of an offset.
fn stored(keys: &Keys) -> (u32, Vec<u8>) {
    let tids = keys.iter().map(|&(block, offset)| sift_tid(block, offset)).collect::<Vec<_>>();
    let blob = encode_blob(&tids, None, None, &EncodeOpts { kind: Some(BlobKind::List), ..Default::default() });
    let count_len = blob[2..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
    (blob[1].into(), blob[2 + count_len..].to_vec())
}

fn keys_of(group: &GroupRows<'_>) -> Keys {
    let pages = (0..256u32).filter(|p| group.pages[*p as usize / 64] >> (p % 64) & 1 != 0);
    let mut out = Keys::new();
    for (page, row) in pages.zip(group.rows.chunks_exact(group.width)) {
        let set = (0..row.len() * 8).filter(|o| row[o / 8] >> (o % 8) & 1 != 0);
        out.extend(set.map(|o| (group.sb * 256 + page, o as u16 + 1)));
    }
    out
}

fn read(bits: u32, count: usize, bytes: &[u8], step: u32) -> Result<Keys, SiftError> {
    let (mut list, mut rows) = (ListBlocks::new(bits, count as u32, 0), Vec::new());
    let mut direct = list.clone();
    let mut masks = PageMasks::new();
    let (mut found, mut from) = (Keys::new(), 0);
    while let Some(group) = list.seek(bytes, from, &mut rows)? {
        assert!(group.sb >= from && group.count > 0);
        let keys = keys_of(&group);
        assert_eq!(keys.len(), group.count as usize);
        let expected = Some((group.sb, group.rank, group.count));
        assert_eq!(direct.seek_masks(bytes, from, &mut masks)?, expected);
        let mut actual = Keys::new();
        for (page, mask) in masks.iter() {
            actual.extend(rows_of(mask).map(|row| (group.sb * 256 + u32::from(page), row as u16 + 1)));
        }
        assert_eq!(actual, keys);
        found.extend(keys);
        from = group.sb + step;
    }
    assert_eq!(direct.seek_masks(bytes, from, &mut masks)?, None);
    Ok(found)
}

#[test]
fn every_group_comes_back_at_any_step() {
    for (seed, (count, blocks, offsets)) in
        [(1, 9, 1), (300, 100, 30), (2000, 520, 128), (5000, 3000, 8), (900, 4_000_000, 291), (600, 1 << 31, 512)]
            .into_iter()
            .enumerate()
    {
        let keys = random_keys(seed as u64 + 1, count, blocks, offsets);
        let (bits, bytes) = stored(&keys);
        assert!(read(bits, keys.len(), &bytes, 1).unwrap() == keys, "{count} {blocks} {offsets}");
        for step in [2, 7, 5000] {
            let mut from = 0;
            let mut want = Keys::new();
            while let Some(sb) = keys.range((from * 256, 0)..).next().map(|key| key.0 / 256) {
                want.extend(keys.range((sb * 256, 0)..(sb * 256 + 256, 0)));
                from = sb + step;
            }
            assert!(read(bits, keys.len(), &bytes, step).unwrap() == want, "{count} {blocks} {offsets} {step}");
        }
    }
}

#[test]
fn the_rank_counts_the_postings_that_were_skipped() {
    let keys = random_keys(9, 2000, 20_000, 40);
    let (bits, bytes) = stored(&keys);
    let (mut list, mut rows) = (ListBlocks::new(bits, keys.len() as u32, 0), Vec::new());
    for sb in [0, 3, 40, 41, 70] {
        let group = list.seek(&bytes, sb, &mut rows).unwrap().unwrap();
        assert_eq!(group.rank as usize, keys.range(..(group.sb * 256, 0)).count());
    }
    assert!(list.seek(&bytes, 79, &mut rows).is_ok());
    assert!(list.seek(&bytes, 1 << 20, &mut rows).unwrap().is_none());
}

/// Reads all groups of a list that may be damaged. Superblocks still ascend.
fn walk(bits: u32, count: u32, bytes: &[u8]) -> Result<(), SiftError> {
    let (mut list, mut rows, mut from) = (ListBlocks::new(bits, count, 0), Vec::new(), 0);
    while let Some(group) = list.seek(bytes, from, &mut rows)? {
        assert!(group.sb >= from);
        from = group.sb.saturating_add(1);
    }
    Ok(())
}

#[test]
fn damaged_lists_never_panic() {
    let keys = random_keys(4, 700, 9000, 60);
    let (bits, bytes) = stored(&keys);
    let mut refused = 0;
    for len in 0..bytes.len() {
        assert!(read(bits, keys.len(), &bytes[..len], 1).is_err());
    }
    for at in 0..bytes.len() {
        for bit in 0..8 {
            let mut bad = bytes.clone();
            bad[at] ^= 1 << bit;
            refused += u32::from(walk(bits, keys.len() as u32, &bad).is_err());
        }
    }
    for count in [0, 1, keys.len() + 1, u32::MAX as usize] {
        let _ = walk(bits, count as u32, &bytes);
    }
    assert!(refused > 0);
}

#[test]
fn block_windows_resume_at_the_next_high_bit() {
    for (blocks, offsets) in [(2, 512), (100_000, 1), (1 << 32, 512)] {
        let keys = random_keys(7, 1024, blocks, offsets);
        let (bits, bytes) = stored(&keys);
        let expected = keys.iter().map(|&(page, offset)| sift_tid(page, offset)).collect::<Vec<_>>();
        for window in [1, 7, 32, 63, 128, 256] {
            let (mut at, mut prev, mut decoded) = (0, 0, Vec::new());
            while decoded.len() < expected.len() {
                let remaining = (expected.len() - decoded.len()) as u32;
                let block = EfBlock::read(&bytes, at, prev, remaining, 1 << (32 + bits)).unwrap();
                let (mut k, mut pos) = (0, 0);
                while k < block.count {
                    let n = window.min(block.count - k);
                    pos = block.decode_slice(&bytes, bits, k, pos, n, |tid| decoded.push(tid)).unwrap();
                    k += n;
                }
                at = block.end;
                prev = block.last_key();
            }
            assert_eq!(at, bytes.len());
            assert_eq!(decoded, expected);
        }
    }
}
