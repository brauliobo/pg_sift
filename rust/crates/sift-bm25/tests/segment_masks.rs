use sift_bm25::segment::masks::{OffsetMask, PageMasks};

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
    assert_eq!(m.count(), pages.iter().map(|&p| (u32::from(p) + 1).count_ones()).sum::<u32>());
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
fn retain_drops_empty_pages_and_leaves_all_on_an_error() {
    let mut m = masks(&[3, 64, 200]);
    m.retain(|page, rows| {
        if page == 64 {
            *rows = [0; 8];
        }
        Ok::<_, ()>(())
    })
    .unwrap();
    assert_eq!(m, masks(&[3, 200]));
    assert_eq!(
        m.retain(|page, rows| if page == 200 {
            Err(page)
        } else {
            *rows = [0; 8];
            Ok(())
        }),
        Err(200)
    );
    assert_eq!(m, masks(&[3, 200]));
}
