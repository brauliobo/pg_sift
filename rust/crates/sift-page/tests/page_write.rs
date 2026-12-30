use sift_host::SiftError;
use sift_page::{
    ByteSink, ByteSource, Extent, MAX_EDIT_PAGES, MemPages, PageAt, PageEdit, PageEditor, PageId, PageSink, PageSource,
    PinnedPage, SIFT_PAGE_PAYLOAD, StreamReader, StreamWriter,
};

const ID: PageId = PageId::new(5, 9);
const DATA: usize = sift_host::SIFT_PAGE_DATA_OFFSET as usize;

fn written(pages: &MemPages, len: usize) -> Result<u32, SiftError> {
    let mut writer = StreamWriter::new(pages.clone(), ID);
    writer.write(&vec![7; len])?;
    Ok(writer.finish()?[0].start)
}

fn byte(pages: &MemPages, block: u32) -> Result<u8, SiftError> {
    Ok(pages.pin(PageAt::main(block))?.read()?[DATA])
}

#[test]
fn small_writes_give_the_same_bytes_as_one_write() {
    let data: Vec<u8> = (0..SIFT_PAGE_PAYLOAD * 5 + 77).map(|i| (i % 253) as u8).collect();
    let pages = MemPages::with_runs_of(2);
    let mut writer = StreamWriter::new(pages.clone(), ID);
    for chunk in data.chunks(1009) {
        writer.write(chunk).unwrap();
    }
    assert_eq!(writer.tell(), data.len() as u64);
    let extents = writer.finish().unwrap();
    assert_eq!(extents.iter().map(|e| e.nblocks).sum::<u32>(), 6);
    let mut out = vec![0; data.len()];
    StreamReader::open(pages, extents, ID).unwrap().read(0, &mut out).unwrap();
    assert!(out == data);
}

#[test]
fn finish_returns_unused_blocks_for_the_next_reservation() {
    let mut pages = MemPages::new();
    let first = written(&pages, 10).unwrap();
    let free = pages.free_blocks();
    assert!(free > 0);
    let run = pages.reserve(1000, 1).unwrap();
    assert_eq!((run.start, run.nblocks), (first + 1, free));
    assert_eq!(pages.free_blocks(), 0);
    assert!(StreamWriter::new(pages, ID).finish().unwrap().is_empty());
}

#[test]
fn reserved_runs_stay_separate_extents() {
    let run = |start, nblocks| Extent { start, nblocks };
    let runs = vec![run(3, 2), run(5, 1), run(9, 1)];
    let mut writer = StreamWriter::over(MemPages::new(), ID, runs.clone());
    writer.write(&vec![7; 4 * SIFT_PAGE_PAYLOAD]).unwrap();
    assert!(writer.write(&[7]).is_err());
    let mut writer = StreamWriter::over(MemPages::new(), ID, runs.clone());
    writer.write(&vec![7; 4 * SIFT_PAGE_PAYLOAD]).unwrap();
    let extents = writer.finish().unwrap();
    let pairs = |runs: &[Extent]| runs.iter().map(|e| (e.start, e.nblocks)).collect::<Vec<_>>();
    assert_eq!(pairs(&extents), pairs(&runs));
}

#[test]
fn align_counts_from_the_start_of_the_page() {
    for before in [0, 1, 7, 8, SIFT_PAGE_PAYLOAD - 1, SIFT_PAGE_PAYLOAD, SIFT_PAGE_PAYLOAD + 3] {
        for align in [1, 8, 64] {
            let mut writer = StreamWriter::new(MemPages::new(), ID);
            writer.write(&vec![1; before]).unwrap();
            writer.align(align).unwrap();
            let at = writer.tell() as usize;
            assert!(at >= before && at < before + 2 * align, "{before} {align} {at}");
            assert_eq!((DATA + at % SIFT_PAGE_PAYLOAD) % align, 0, "{before} {align}");
        }
    }
    let mut bytes = Vec::new();
    assert!(bytes.align(3).is_err());
    assert!(bytes.align(128).is_err());
}

#[test]
fn append_copies_a_whole_source() {
    let data: Vec<u8> = (0..200_000).map(|i| (i % 241) as u8).collect();
    let pages = MemPages::new();
    let mut writer = StreamWriter::new(pages.clone(), ID);
    writer.append(&mut data.as_slice()).unwrap();
    let extents = writer.finish().unwrap();
    let mut out = vec![0; data.len()];
    StreamReader::open(pages, extents, ID).unwrap().read(0, &mut out).unwrap();
    assert!(out == data);
}

#[test]
fn an_edit_changes_all_pages_at_commit_or_none() {
    let pages = MemPages::new();
    let first = written(&pages, SIFT_PAGE_PAYLOAD * 2).unwrap();
    for commit in [false, true] {
        let mut edit = pages.edit().unwrap();
        for block in [first, first + 1] {
            let slot = edit.change(PageAt::main(block)).unwrap();
            assert_eq!(edit.page(slot)[DATA], 7);
            edit.page_mut(slot)[DATA] = 8;
        }
        if commit {
            edit.commit().unwrap();
        } else {
            drop(edit);
        }
        let want = if commit { 8 } else { 7 };
        assert_eq!([byte(&pages, first).unwrap(), byte(&pages, first + 1).unwrap()], [want; 2]);
    }
}

#[test]
fn a_replaced_page_starts_from_zeros() {
    let pages = MemPages::new();
    let block = written(&pages, 10).unwrap();
    let mut edit = pages.edit().unwrap();
    let slot = edit.replace(PageAt::main(block)).unwrap();
    assert!(edit.page(slot).iter().all(|&b| b == 0));
    edit.commit().unwrap();
    assert_eq!(byte(&pages, block).unwrap(), 0);
}

#[test]
fn edits_respect_page_locks() {
    let pages = MemPages::new();
    let block = written(&pages, 10).unwrap();
    let pinned = pages.pin(PageAt::main(block)).unwrap();
    let locked = pinned.read().unwrap();
    assert!(pages.edit().unwrap().change(PageAt::main(block)).is_err());
    drop(locked);
    let mut edit = pages.edit().unwrap();
    edit.change(PageAt::main(block)).unwrap();
    assert!(edit.change(PageAt::main(block)).is_err());
    assert!(pinned.read().is_err());
    drop(edit);
    assert!(pinned.read().is_ok());
}

#[test]
fn an_edit_takes_a_limited_number_of_pages() {
    let pages = MemPages::new();
    let first = written(&pages, SIFT_PAGE_PAYLOAD * (MAX_EDIT_PAGES + 1)).unwrap();
    let mut edit = pages.edit().unwrap();
    for i in 0..MAX_EDIT_PAGES as u32 {
        edit.change(PageAt::main(first + i)).unwrap();
    }
    assert!(edit.change(PageAt::main(first + MAX_EDIT_PAGES as u32)).is_err());
}
