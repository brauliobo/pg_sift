use sift_bm25::segment::live::Live2BoundEntry;
use sift_bm25::write::{RegionEnd, write_rank_rows, write_region_rows};
use sift_f1_store::live::{LiveRun, RankLive, RegionLive, live2_bounds_cap};
use sift_host::SiftError;
use sift_page::{ByteSource, Extent, MemPages, PageId, StreamReader};

const LIVE: u16 = 5;
const GENERATION: u64 = 77;

/// The written pages through the reader of the pages, as the readers of the liveness want them.
struct Run {
    pages: Extent,
    bytes: StreamReader<MemPages>,
}

impl LiveRun for Run {
    fn npages(&self) -> u32 {
        self.pages.nblocks
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.bytes.read(off, dst)
    }

    fn written(&mut self) -> Result<u64, SiftError> {
        Ok(self.bytes.len())
    }

    fn corrupt(&self, detail: String) -> SiftError {
        SiftError::corrupt_index(detail)
    }
}

fn run(sink: &MemPages, pages: Extent) -> Result<Run, SiftError> {
    let bytes = StreamReader::open(sink.clone(), vec![pages], PageId::new(LIVE, GENERATION))?;
    Ok(Run { pages, bytes })
}

#[test]
fn every_document_of_a_new_segment_lives() {
    for (superblocks, docs) in [(1, 1), (1, 64), (3, 65), (40, 8191), (9000, 300_001)] {
        let mut sink = MemPages::new();
        let pages = write_rank_rows(&mut sink, GENERATION, superblocks, docs).expect("written");
        let mut live = RankLive::open(run(&sink, pages).expect("readable"), superblocks, docs).expect("opened");
        assert_eq!(live.ndead().expect("counted"), 0);
        let mut dirty = vec![9; (superblocks as usize).div_ceil(8)];
        live.dirty(&mut dirty).expect("read");
        assert!(dirty.iter().all(|&byte| byte == 0));
        let last = docs.saturating_sub(200);
        let bits = live.bits(last, (docs - last) as u32).expect("read");
        assert_eq!(bits.map(|word| u64::from(word.count_ones())).sum::<u64>(), docs - last, "{docs} documents");
    }
}

#[test]
fn regions_and_counts_of_a_new_segment_are_found() {
    for (superblocks, slots, with_fields) in [(1, 0, false), (1, 1, true), (10, 700, false), (3000, 9000, true)] {
        let mut rows = Vec::new();
        let mut ends = Vec::new();
        let mut expected = Vec::new();
        for superblock in 0..superblocks {
            let start = rows.len() as u64;
            // every third superblock has no documents
            if superblock % 3 != 1 {
                rows.extend((0..40 + superblock % 7 * 8).map(|i| (superblock + i) as u8));
                ends.extend_from_slice(&RegionEnd { after: superblock + 1, end: rows.len() as u64 }.encode());
            }
            expected.push((start, rows.len() as u64));
        }
        let mut sink = MemPages::new();
        let sources = (&mut ends.as_slice(), &mut rows.as_slice());
        let pages = write_region_rows(&mut sink, GENERATION, superblocks, slots, with_fields, sources.0, sources.1)
            .expect("written");
        let mut live = RegionLive::open(run(&sink, pages).expect("readable"), superblocks, 1 << 20).expect("opened");
        assert_eq!((live.header.nslots, live.header.ndead), (slots, 0));
        assert_eq!(live.dead_fields().expect("read").is_some(), with_fields);
        for (superblock, &(start, end)) in expected.iter().enumerate() {
            let region = live.region(superblock as u32).expect("read");
            assert_eq!((region.start, region.end), (live.header.rows_off + start, live.header.rows_off + end));
            let mut stored = vec![0; (end - start) as usize];
            live.run.read(region.start, &mut stored).expect("read");
            assert_eq!(stored, rows[start as usize..end as usize]);
        }
        let mut dead = vec![7; slots as usize];
        live.slots_dead(&mut dead).expect("read");
        assert!(dead.iter().all(|&count| count == 0));
        let bounds = live.bounds_header::<{ size_of::<Live2BoundEntry>() }>().expect("read");
        assert_eq!(bounds.map_or(0, |bounds| bounds.cap), live2_bounds_cap(superblocks, slots));
    }
}
