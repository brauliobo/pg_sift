mod stored;

use std::collections::BTreeSet;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::read::{Liveness, Segment, SegmentMeta, StoredLiveness};
use sift_host::SiftError;
use sift_page::MemPages;
use stored::{Docs, Rng, docmap, random_docs, store, superblock};

const COVERED: u32 = 6;

type Dead = BTreeSet<(u32, u8, u16)>;

fn dirty_bits(dead: &Dead) -> u8 {
    dead.iter().fold(0, |bits, &(sb, ..)| bits | 1 << (sb - 2))
}

/// One bit for each document in order.
fn rank_run(docs: &Docs, dead: &Dead) -> Vec<u8> {
    let mut out = [COVERED, dead.len() as u32].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
    out.push(dirty_bits(dead));
    out.resize(sift_f1_store::live_audit::live_start(COVERED) as usize, 0);
    let at = out.len();
    out.resize(at + docs.len().div_ceil(8), 0);
    for (rank, _) in docs.keys().enumerate().filter(|(_, key)| !dead.contains(key)) {
        out[at + rank / 8] |= 1 << (rank % 8);
    }
    out
}

/// One region of live rows for each superblock the segment covers.
fn region_run(docs: &Docs, dead: &Dead) -> Vec<u8> {
    let (mut offsets, mut rows) = (vec![0u64], Vec::new());
    for sb in 2..2 + COVERED {
        let (mut mask, mut masks) = ([0u64; 4], Vec::new());
        for (page, stored) in superblock(docs, sb) {
            let mut row = [0u64; 5];
            stored
                .keys()
                .filter(|&&o| !dead.contains(&(sb, page, o)))
                .for_each(|&o| row[usize::from(o) / 64] |= 1 << (o % 64));
            if row != [0; 5] {
                mask[usize::from(page) / 64] |= 1 << (page % 64);
                masks.extend(row);
            }
        }
        if !masks.is_empty() {
            rows.extend([40u32, masks.len() as u32 / 5].iter().flat_map(|v| v.to_le_bytes()));
            rows.extend(mask.iter().chain(&masks).flat_map(|v| v.to_le_bytes()));
        }
        offsets.push(rows.len() as u64);
    }
    let region_off = 48 + 8;
    let rows_off = region_off + offsets.len() as u64 * 8;
    let mut out = [COVERED, dead.len() as u32, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
    out.extend([region_off, rows_off, rows_off + rows.len() as u64].iter().flat_map(|v| v.to_le_bytes()));
    out.push(dirty_bits(dead));
    out.resize(region_off as usize, 0);
    out.extend(offsets.iter().flat_map(|v| v.to_le_bytes()));
    out.extend(rows);
    out
}

fn live_docs(pages: &MemPages, entry: &CSiftSegEntry) -> Result<(BTreeSet<(u32, u8, u16)>, u64), SiftError> {
    let meta = SegmentMeta::open(pages.clone(), entry)?;
    let mut segment = Segment::new(pages.clone(), &meta)?;
    let mut live = StoredLiveness::new(pages.clone(), &meta, entry)?;
    let (mut found, mut from) = (BTreeSet::new(), 0);
    while let Some(docs) = segment.docs_from(from)? {
        let (sb, mask, mut rows) = (docs.sb, *docs.pages(), docs.rows().to_vec());
        let stored = rows.clone();
        live.retain(sb, &mask, &mut rows)?;
        assert!(rows.iter().flatten().zip(stored.iter().flatten()).all(|(left, all)| left & !all == 0));
        if live.is_clean(sb)? {
            rows = stored;
        }
        let listed = (0..=255u8).filter(|p| mask[usize::from(*p) / 64] >> (p % 64) & 1 != 0);
        for (page, row) in listed.zip(rows) {
            found.extend((0..512u16).filter(|o| row[usize::from(*o) / 64] >> (o % 64) & 1 != 0).map(|o| (sb, page, o)));
        }
        from = sb + 1;
    }
    Ok((found, live.dead_docs()?))
}

fn random_dead(rng: &mut Rng, docs: &Docs) -> Dead {
    let share = [0, 1, 50, 100][rng.below(4) as usize];
    docs.keys().filter(|key| key.0 != 3 && rng.below(100) < share).copied().collect()
}

#[test]
fn both_layouts_drop_the_dead_documents() {
    let mut rng = Rng(0xDEAD);
    for round in 0..60 {
        let docs = random_docs(&mut rng, 300, 100);
        let dead = random_dead(&mut rng, &docs);
        let want = docs.keys().filter(|key| !dead.contains(key)).copied().collect::<BTreeSet<_>>();
        for (format, run) in [(1, rank_run(&docs, &dead)), (2, region_run(&docs, &dead))] {
            let (pages, entry) = store(&docs, &docmap(&docs, false), format, &run);
            assert!(
                live_docs(&pages, &entry).unwrap() == (want.clone(), dead.len() as u64),
                "round {round} format {format}"
            );
            assert_eq!(pages.pinned(), 0);
        }
    }
}

#[test]
fn the_flag_of_the_entry_decides_and_not_the_opened_meta() {
    let docs = random_docs(&mut Rng(5), 300, 9);
    let dead = Dead::from([*docs.keys().next().unwrap()]);
    let (pages, dirty) = store(&docs, &docmap(&docs, false), 2, &region_run(&docs, &dead));
    let clean = CSiftSegEntry { flags: 0, ..dirty };
    let meta = SegmentMeta::open(pages.clone(), &clean).unwrap();
    let dead_docs = |entry| StoredLiveness::new(pages.clone(), &meta, entry).unwrap().dead_docs().unwrap();
    assert_eq!((dead_docs(&clean), dead_docs(&dirty)), (0, 1));
}

#[test]
fn damaged_liveness_never_panics() {
    let docs = random_docs(&mut Rng(6), 30, 9);
    let dead = random_dead(&mut Rng(2), &docs);
    let mut refused = 0;
    for (format, run) in [(1, rank_run(&docs, &dead)), (2, region_run(&docs, &dead))] {
        for at in 0..run.len() {
            for damage in [0xFF, 0x80, 0x01] {
                let mut bad = run.clone();
                bad[at] ^= damage;
                let (pages, entry) = store(&docs, &docmap(&docs, false), format, &bad);
                refused += u32::from(live_docs(&pages, &entry).is_err());
            }
        }
        for len in 1..run.len() {
            let (pages, entry) = store(&docs, &docmap(&docs, false), format, &run[..len]);
            refused += u32::from(live_docs(&pages, &entry).is_err());
        }
    }
    assert!(refused > 100, "{refused}");
}
