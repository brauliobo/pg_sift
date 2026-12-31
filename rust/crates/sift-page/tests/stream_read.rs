use sift_host::{BlockNo, SiftError};
use sift_page::{
    ByteSink, ByteSource, Extent, Fork, Lent, MemPages, PageAt, PageEdit, PageEditor, PageId, PageSource, PinnedPage,
    SIFT_PAGE_PAYLOAD, StreamReader, StreamWriter, prefetch_ranges,
};

const ID: PageId = PageId::new(5, 77);
const PAGE: u64 = SIFT_PAGE_PAYLOAD as u64;

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn stored(pages: &MemPages, data: &[u8], id: PageId) -> Result<Vec<Extent>, SiftError> {
    let mut writer = StreamWriter::new(pages.clone(), id);
    writer.write(data)?;
    writer.finish()
}

fn open(pages: &MemPages, extents: &[Extent]) -> Result<StreamReader<MemPages>, SiftError> {
    StreamReader::open(pages.clone(), extents.to_vec(), ID)
}

fn text(error: &SiftError) -> String {
    format!("{error:?}")
}

fn poke(pages: &MemPages, block: u32, at: usize, value: u8) -> Result<(), SiftError> {
    let mut edit = pages.edit()?;
    let slot = edit.change(PageAt::main(block))?;
    edit.page_mut(slot)[at] = value;
    edit.commit().map(drop)
}

type Refuse = fn(&MemPages, Option<PageAt>, PageId, &SiftError) -> SiftError;

struct Refusing(MemPages, Refuse);

impl PageSource for Refusing {
    type Page = <MemPages as PageSource>::Page;

    fn blocks(&self, fork: Fork) -> Result<u32, SiftError> {
        self.0.blocks(fork)
    }

    fn pin(&self, at: PageAt) -> Result<Self::Page, SiftError> {
        self.0.pin(at)
    }

    fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError> {
        self.0.prefetch(fork, blocks)
    }

    fn misses(&self) -> u64 {
        self.0.misses()
    }

    fn refuse(&self, at: Option<PageAt>, id: PageId, found: SiftError) -> SiftError {
        self.1(&self.0, at, id, &found)
    }
}

#[test]
fn reads_any_range_across_pages_and_extents() {
    let data = sample(SIFT_PAGE_PAYLOAD * 40 + 123);
    let pages = MemPages::with_runs_of(3);
    let extents = stored(&pages, &data, ID).unwrap();
    assert!(extents.len() > 10);
    let mut reader = open(&pages, &extents).unwrap();
    for off in [0, 1, PAGE - 1, PAGE, 3 * PAGE - 5, 17 * PAGE + 9] {
        for len in [0, 1, 7, SIFT_PAGE_PAYLOAD, SIFT_PAGE_PAYLOAD + 1, 9 * SIFT_PAGE_PAYLOAD + 3] {
            let mut out = vec![0; len];
            reader.read(off, &mut out).unwrap();
            assert!(out == data[off as usize..][..len], "offset {off} length {len}");
        }
    }
    let mut whole = vec![0; data.len()];
    reader.read(0, &mut whole).unwrap();
    assert!(whole == data);
}

#[test]
fn a_read_fails_past_the_used_bytes_and_past_the_last_page() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD + 10), ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    reader.read(PAGE, &mut [0; 10]).unwrap();
    let error = text(&reader.read(PAGE, &mut [0; 11]).unwrap_err());
    assert!(error.contains("past the 10 written bytes"), "{error}");
    let error = text(&reader.read(2 * PAGE - 1, &mut [0; 2]).unwrap_err());
    assert!(error.contains("past the end of segment 77"), "{error}");
    assert!(reader.read(u64::MAX, &mut [0; 2]).is_err());
}

#[test]
fn a_long_read_fails_past_the_used_bytes() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD * 6 + 10), ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    let error = text(&reader.read(0, &mut vec![0; SIFT_PAGE_PAYLOAD * 6 + 11]).unwrap_err());
    assert!(error.contains("past the 10 written bytes"), "{error}");
}

#[test]
fn a_page_of_another_stream_is_refused() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(100), ID).unwrap();
    for id in [PageId::new(6, 77), PageId::new(5, 78), ID.in_part(3)] {
        let mut reader = StreamReader::open(pages.clone(), extents.clone(), id).unwrap();
        assert!(reader.read(0, &mut [0; 4]).is_err(), "{id:?}");
        let mut page = [0; SIFT_PAGE_PAYLOAD];
        assert!(pages.copy_page(PageAt::main(extents[0].start), id, &mut page).is_err(), "{id:?}");
    }
}

#[test]
fn a_damaged_page_is_refused() {
    let special = usize::from(sift_host::SIFT_PAGE_SPECIAL_OFFSET);
    for (at, value) in [(12, 0), (13, 0xff), (14, 0), (16, 0), (special + 2, 1)] {
        let pages = MemPages::new();
        let extents = stored(&pages, &sample(100), ID).unwrap();
        poke(&pages, extents[0].start, at, value).unwrap();
        assert!(open(&pages, &extents).unwrap().read(0, &mut [0; 4]).is_err(), "byte {at}");
    }
}

#[test]
fn bad_extents_are_refused_on_open() {
    for (start, nblocks) in [(100, 0), (0, 1), (u32::MAX - 4, 10)] {
        let opened = StreamReader::open(MemPages::new(), vec![Extent { start, nblocks }], ID);
        assert!(text(&opened.unwrap_err()).contains("invalid extent"), "{start}+{nblocks}");
    }
}

#[test]
fn reads_leave_no_page_locked_and_keep_few_pins() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD * 30), ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    for page in 0..30 {
        reader.read(page * PAGE, &mut [0; 8]).unwrap();
    }
    assert_eq!(pages.pinned(), 8);
    poke(&pages, extents[0].start + 29, 100, 1).unwrap();
    reader.release();
    assert_eq!(pages.pinned(), 0);
    reader.read(0, &mut [0; 8]).unwrap();
    assert_eq!(pages.pinned(), 1);
    drop(reader);
    assert_eq!(pages.pinned(), 0);
}

#[test]
fn a_failed_read_leaves_no_page_locked() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(10), ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    let mut scratch = Vec::new();
    assert!(reader.read(0, &mut [0; 11]).is_err());
    assert!(reader.lend(0, 11, &mut scratch).is_err());
    poke(&pages, extents[0].start, 100, 1).unwrap();
}

#[test]
fn bytes_on_one_page_are_lent_in_place() {
    let data = sample(SIFT_PAGE_PAYLOAD * 2);
    let pages = MemPages::new();
    let extents = stored(&pages, &data, ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    let mut scratch = Vec::new();
    let lent = reader.lend(PAGE + 5, 20, &mut scratch).unwrap();
    assert!(matches!(lent, Lent::Page(..)));
    assert_eq!(*lent, data[SIFT_PAGE_PAYLOAD + 5..][..20]);
    assert!(pages.edit().unwrap().change(PageAt::main(extents[0].start + 1)).is_err());
    drop(lent);
    let lent = reader.lend(PAGE - 5, 20, &mut scratch).unwrap();
    assert!(matches!(lent, Lent::Copied(_)));
    assert_eq!(*lent, data[SIFT_PAGE_PAYLOAD - 5..][..20]);
}

#[test]
fn one_page_is_copied_while_others_stay_locked() {
    let data = sample(SIFT_PAGE_PAYLOAD + 10);
    let pages = MemPages::new();
    let first = stored(&pages, &data, ID).unwrap()[0].start;
    let held = pages.pin(PageAt::main(first)).unwrap();
    let locked = held.read().unwrap();
    let mut page = [0; SIFT_PAGE_PAYLOAD];
    assert_eq!(pages.copy_page(PageAt::main(first + 1), ID, &mut page).unwrap(), 10);
    assert_eq!(page[..10], data[SIFT_PAGE_PAYLOAD..]);
    assert_eq!(pages.copy_page(PageAt::main(first), ID, &mut page).unwrap(), SIFT_PAGE_PAYLOAD);
    drop(locked);
}

#[test]
fn prefetched_pages_are_counted_once_and_do_not_miss_again() {
    let pages = MemPages::new();
    let [one, two] = [6, 4].map(|n| stored(&pages, &sample(SIFT_PAGE_PAYLOAD * n), ID).unwrap());
    let (mut one, two) = (open(&pages, &one).unwrap(), open(&pages, &two).unwrap());
    pages.evict();
    let ranges = [(&one, 0..3 * PAGE), (&two, PAGE..PAGE + 1), (&one, 2 * PAGE..4 * PAGE), (&two, 5..5)];
    assert_eq!(prefetch_ranges(&pages, &ranges).unwrap(), 5);
    assert_eq!(pages.pinned(), 0);
    one.read(0, &mut vec![0; SIFT_PAGE_PAYLOAD * 4]).unwrap();
    assert_eq!(pages.misses(), 5);
}

#[test]
fn neighbouring_misses_read_ahead() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD * 64), ID).unwrap();
    let mut reader = open(&pages, &extents).unwrap();
    pages.evict();
    reader.read(0, &mut [0; 8]).unwrap();
    assert_eq!(pages.misses(), 1);
    reader.read(PAGE, &mut [0; 8]).unwrap();
    assert_eq!(pages.misses(), 5);
    reader.read(40 * PAGE, &mut [0; 8]).unwrap();
    assert_eq!(pages.misses(), 6);
}

#[test]
fn a_source_can_replace_the_error_of_a_wrong_page() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD * 8), ID).unwrap();
    let source = Refusing(pages, |pages, at, _, _| {
        pages.edit().unwrap().change(at.unwrap()).unwrap();
        SiftError::invariant("recycled, retry")
    });
    let mut reader = StreamReader::open(&source, extents.clone(), PageId::new(5, 78)).unwrap();
    let mut scratch = Vec::new();
    let mut page = [0; SIFT_PAGE_PAYLOAD];
    let errors = [
        reader.read(0, &mut [0; 8]).unwrap_err(),
        reader.lend(0, 8, &mut scratch).unwrap_err(),
        source.copy_page(PageAt::main(extents[0].start), PageId::new(5, 78), &mut page).unwrap_err(),
    ];
    for error in errors {
        assert!(text(&error).contains("recycled, retry"));
    }
}

#[test]
fn a_source_names_errors_that_belong_to_no_page() {
    let pages = MemPages::new();
    let extents = stored(&pages, &sample(10), ID).unwrap();
    let source = Refusing(pages, |_, at, id, found| {
        SiftError::invariant(format!("{} {} {}", at.is_some(), id.generation, text(found)))
    });
    let empty = vec![Extent { start: 100, nblocks: 0 }];
    let opened = StreamReader::open(&source, empty, ID).unwrap_err();
    let mut reader = StreamReader::open(&source, extents, ID).unwrap();
    let past_end = reader.read(PAGE, &mut [0; 1]).unwrap_err();
    let past_used = reader.read(0, &mut [0; 11]).unwrap_err();
    let cases = [
        (opened, "false 77", "invalid extent"),
        (past_end, "false 77", "past the end"),
        (past_used, "true 77", "past the 10 written bytes"),
    ];
    for (error, origin, cause) in cases {
        let error = text(&error);
        assert!(error.contains(origin) && error.contains(cause), "{error}");
    }
}

#[test]
fn a_group_of_sources_is_prefetched_through_the_trait() {
    fn announce<S: ByteSource>(sources: &[S], range: core::ops::Range<u64>) -> Result<(), SiftError> {
        let ranges: Vec<_> = sources.iter().map(|source| (source, range.clone())).collect();
        S::prefetch_group(&ranges)
    }
    let pages = MemPages::new();
    let readers = [6, 4].map(|n| {
        let extents = stored(&pages, &sample(SIFT_PAGE_PAYLOAD * n), ID).unwrap();
        open(&pages, &extents).unwrap()
    });
    pages.evict();
    announce(&readers, PAGE..3 * PAGE).unwrap();
    assert_eq!((pages.misses(), pages.pinned()), (4, 0));
    announce(&readers[..0], 0..PAGE).unwrap();
    announce(&[&[1u8, 2][..]], 0..2).unwrap();
}

#[test]
fn plain_bytes_are_a_source() {
    let mut bytes: &[u8] = &[1, 2, 3];
    let mut out = [0; 2];
    bytes.read(1, &mut out).unwrap();
    assert_eq!(out, [2, 3]);
    assert!(bytes.read(2, &mut out).is_err());
    assert!(bytes.read(u64::MAX, &mut out).is_err());
}

#[test]
fn a_stream_may_not_start_before_the_first_block_of_its_source() {
    let pages = MemPages::new();
    let open = |start| StreamReader::open(pages.clone(), vec![Extent { start, nblocks: 1 }], PageId::new(4, 9));
    let first = pages.first_block();
    assert!(open(first).is_ok());
    assert!(open(first - 1).is_err_and(|why| why.to_string().contains("invalid extent")));
}
