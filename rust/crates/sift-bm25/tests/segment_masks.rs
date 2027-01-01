use sift_bm25::segment::masks::{OffsetMask, PageMasks, PageUnion, pages_of};

const fn row(word: usize, bits: u64) -> OffsetMask {
    let mut rows = [0; 8];
    rows[word] = bits;
    rows
}

fn masks(pages: &[u8]) -> PageMasks {
    let mut m = PageMasks::default();
    pages.iter().for_each(|&page| assert!(m.push(page, row(1, u64::from(page) + 1))));
    m
}

#[test]
fn each_page_finds_its_own_rows() {
    let pages = [0, 1, 63, 64, 127, 128, 255];
    let m = masks(&pages);
    for page in 0..=255 {
        assert_eq!(m.page(page).copied(), pages.contains(&page).then(|| row(1, u64::from(page) + 1)), "page {page}");
    }
    assert_eq!(m.iter().map(|(page, _)| page).collect::<Vec<_>>(), pages);
    assert_eq!(m.count(), pages.iter().map(|&p| u64::from((u32::from(p) + 1).count_ones())).sum::<u64>());
}

#[test]
fn pages_only_ascend() {
    let mut m = masks(&[5, 70]);
    for page in [0, 5, 69, 70] {
        assert!(!m.push(page, row(0, 1)), "page {page}");
    }
    assert!(m.push(71, row(0, 1)));
}

#[test]
fn edit_drops_empty_pages() {
    let mut m = masks(&[3, 64, 200]);
    m.edit(|pages, rows| {
        assert_eq!(pages_of(*pages).collect::<Vec<_>>(), [3, 64, 200]);
        rows[1] = [0; 8];
        Ok::<_, ()>(())
    })
    .unwrap();
    assert_eq!(m, masks(&[3, 200]));
    assert_eq!(m.edit(|_, _| Err(7)), Err(7));
}

#[test]
fn sets_of_rows_combine() {
    let (all, some) = (masks(&[1, 5, 70, 255]), masks(&[5, 9, 255]));
    let mut both = all.clone();
    both.intersect(&some);
    assert_eq!(both, masks(&[5, 255]));
    let mut rest = all.clone();
    rest.subtract(&some);
    assert_eq!(rest, masks(&[1, 70]));
    let mut same = all.clone();
    same.subtract(&all);
    assert!(same.is_empty() && *same.pages() == [0; 4]);
    let mut union = PageUnion::default();
    [&some, &rest, &both].into_iter().for_each(|part| union.add(part));
    let mut gathered = PageMasks::default();
    union.copy_to(&mut gathered);
    assert_eq!(gathered, masks(&[1, 5, 9, 70, 255]));
}

#[test]
fn packed_rows_preserve_neighbors_at_every_alignment() {
    for slot in 0..16 {
        for rows in [0, 1, 1 << 63, 0x1050_0f00_b001_00ff, u64::MAX] {
            let mut bytes = [0x42; 16];
            let want = u128::from_le_bytes(bytes) | (u128::from(rows) << slot);
            let end = (slot + (64 - rows.leading_zeros()) as usize).div_ceil(8);
            sift_bm25::segment::masks::insert_rows(&mut bytes[..end], slot, rows);
            assert_eq!(u128::from_le_bytes(bytes), want);
        }
    }
}
