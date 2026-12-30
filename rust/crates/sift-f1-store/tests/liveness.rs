use sift_abi::bytes::{fnv1a_32, put_u32_at, put_u64_at};
use sift_abi::format::{SIFT_MAX_FIELDS, SIFT_PAGE_PAYLOAD};
use sift_f1_store::live::{
    LiveRun, RankLive, RegionLive, SIFT_LIVE2_BOUNDS_MAGIC, fill_rank_page, live2_bounds_cap, region_bounds_off,
};
use sift_f1_store::live_audit::{live_start, live_total_bytes_of};
use sift_host::{SiftError, SiftErrorKind};

const ENTRY: usize = 32;

#[derive(Clone)]
struct MemRun {
    bytes: Vec<u8>,
    npages: u32,
    /// Flips a byte of the first bound after this many more reads.
    tear_after: Option<(usize, u64)>,
}

impl MemRun {
    fn new(bytes: Vec<u8>) -> Self {
        let npages = bytes.len().div_ceil(SIFT_PAGE_PAYLOAD) as u32;
        Self { bytes, npages, tear_after: None }
    }
}

impl LiveRun for MemRun {
    fn npages(&self) -> u32 {
        self.npages
    }
    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if let Some((reads, at)) = self.tear_after {
            self.tear_after = reads.checked_sub(1).map(|left| (left, at));
            if reads == 0 {
                self.bytes[at as usize] ^= 1;
            }
        }
        let (off, len) = (off as usize, dst.len());
        let src = self.bytes.get(off..off + len).ok_or_else(|| self.corrupt("past the end".to_owned()))?;
        dst.copy_from_slice(src);
        Ok(())
    }
    fn written(&mut self) -> Result<u64, SiftError> {
        Ok(self.bytes.len() as u64)
    }
    fn corrupt(&self, detail: String) -> SiftError {
        SiftError::new(SiftErrorKind::CorruptIndex { msg: String::new(), detail })
    }
}

fn detail<T>(res: Result<T, SiftError>) -> String {
    match res.err().expect("an error").into_kind() {
        SiftErrorKind::CorruptIndex { detail, .. } => detail,
        other => panic!("{other:?}"),
    }
}

fn rank_run(nsb: u32, nbits: u64) -> MemRun {
    let npages = live_total_bytes_of(nsb, nbits).div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32;
    let pages = (0..npages).map(|page| {
        let mut payload = vec![0xAA; SIFT_PAGE_PAYLOAD];
        let used = fill_rank_page(page, nsb, nbits, &mut payload);
        payload.truncate(used);
        payload
    });
    MemRun::new(pages.flatten().collect())
}

#[test]
fn a_new_rank_run_has_every_row_live_and_no_superblock_dirty() {
    let payload = SIFT_PAGE_PAYLOAD as u64;
    let rows = [0, 1, 7, 8, 9, 64, 65, (payload - 16) * 8, (payload - 16) * 8 + 1, payload * 8 * 2 + 3];
    for nsb in [0, 1, 8, 9, 64, 65, 300, SIFT_PAGE_PAYLOAD as u32 * 8 + 40] {
        for nbits in rows {
            let mut live = RankLive::open(rank_run(nsb, nbits), nsb, nbits).unwrap();
            assert_eq!(live.run.bytes.len() as u64, live_total_bytes_of(nsb, nbits), "{nsb} {nbits}");
            assert_eq!(live.ndead().unwrap(), 0);
            let mut dirty = vec![1; nsb.div_ceil(8) as usize];
            live.dirty(&mut dirty).unwrap();
            assert!(dirty.iter().all(|&b| b == 0));
            let ones: u64 = live.run.bytes[live_start(nsb)..].iter().map(|b| u64::from(b.count_ones())).sum();
            assert_eq!(ones, nbits, "{nsb} {nbits}");
        }
    }
}

#[test]
fn rank_bits_match_a_bit_by_bit_reading() {
    let (nsb, nbits) = (5, 1000);
    let mut run = rank_run(nsb, nbits);
    let start = live_start(nsb);
    (start..run.bytes.len()).for_each(|i| run.bytes[i] = (i * 37 + 11) as u8);
    let stored = |rank: u64| run.bytes[start + (rank / 8) as usize] >> (rank % 8) & 1 != 0;
    let mut live = RankLive::open(run.clone(), nsb, nbits).unwrap();
    for rank in 0..20 {
        for n in [0, 1, 7, 8, 63, 64, 65, 127, 128, 129, 500] {
            let words: Vec<u64> = live.bits(rank, n).unwrap().collect();
            assert_eq!(words.len(), n.div_ceil(64) as usize);
            for i in 0..words.len() as u64 * 64 {
                let got = words[i as usize / 64] >> (i % 64) & 1 != 0;
                assert_eq!(got, i < u64::from(n) && stored(rank + i), "rank {rank} n {n} bit {i}");
            }
        }
    }
}

#[test]
fn damaged_rank_headers_are_reported() {
    let mut live = RankLive::open(rank_run(2, 10), 2, 10).unwrap();
    put_u32_at(&mut live.run.bytes, 4, 11);
    assert_eq!(detail(live.ndead()), "Liveness header counts 11 dead of 10 rows.");
    let short = RankLive::open(rank_run(2, 10), 2, 1 << 20);
    assert_eq!(detail(short), "1 LIVE pages cannot hold 2 dirty bits and 1048576 liveness bits.");
}

struct Regions {
    nsb: u32,
    nslots: u32,
    fields: bool,
    lens: Vec<u64>,
}

impl Regions {
    fn build(&self) -> RegionLive<MemRun> {
        let dirty = u64::from(self.nsb).div_ceil(8).next_multiple_of(8);
        let reg_off = 48 + dirty + if self.fields { SIFT_MAX_FIELDS as u64 * 8 } else { 0 };
        let rows_off = reg_off + (u64::from(self.nsb) + 1) * 8;
        let tbl_off = rows_off + self.lens.iter().sum::<u64>();
        let mut b = vec![0; (tbl_off + u64::from(self.nslots) * 4) as usize];
        put_u32_at(&mut b, 0, self.nsb);
        put_u32_at(&mut b, 16, self.nslots);
        [(24, reg_off), (32, rows_off), (40, tbl_off)].iter().for_each(|&(at, v)| put_u64_at(&mut b, at, v));
        let mut end = 0;
        for (sb, len) in self.lens.iter().enumerate() {
            end += len;
            put_u64_at(&mut b, reg_off as usize + (sb + 1) * 8, end);
        }
        if self.fields {
            (0..SIFT_MAX_FIELDS).for_each(|f| put_u64_at(&mut b, 48 + f * 8, f as u64 + 100));
        }
        (0..self.nslots as usize).for_each(|s| put_u32_at(&mut b, tbl_off as usize + s * 4, s as u32 * 3));
        RegionLive::open(MemRun::new(b), self.nsb, 1000).unwrap()
    }

    fn with_bounds(&self, entries: &[[u8; ENTRY]]) -> RegionLive<MemRun> {
        let mut live = self.build();
        let (off, cap) = (region_bounds_off(&live.header) as usize, live2_bounds_cap(self.nsb, self.nslots));
        let b = &mut live.run.bytes;
        b.resize(off + 24 + cap as usize * ENTRY, 0);
        let sum = fnv1a_32(entries.as_flattened());
        let words = [SIFT_LIVE2_BOUNDS_MAGIC, cap, entries.len() as u32, 7, sum];
        words.iter().enumerate().for_each(|(i, &w)| put_u32_at(b, off + i * 4, w));
        b[off + 24..off + 24 + entries.len() * ENTRY].copy_from_slice(entries.as_flattened());
        live.run.npages = live.run.bytes.len().div_ceil(SIFT_PAGE_PAYLOAD) as u32;
        live
    }
}

fn regions() -> Regions {
    Regions { nsb: 3, nslots: 5000, fields: false, lens: vec![16, 0, 24] }
}

#[test]
fn region_runs_return_their_ranges_and_dead_counts() {
    for fields in [false, true] {
        let mut live = Regions { fields, ..regions() }.build();
        let rows = live.header.rows_off;
        let ranges: Vec<_> = (0..3).map(|sb| live.region(sb).unwrap()).collect();
        assert_eq!(ranges, [rows..rows + 16, rows + 16..rows + 16, rows + 16..rows + 40]);
        let mut dead = vec![0; 5000];
        live.slots_dead(&mut dead).unwrap();
        assert!(dead.iter().enumerate().all(|(s, &d)| d == s as u32 * 3));
        assert_eq!(live.slot_dead(4999).unwrap(), 14997);
        assert_eq!(detail(live.slot_dead(5000)), "Slot 5000 of a table of 5000.");
        let sums = live.dead_fields().unwrap();
        assert_eq!(sums, fields.then(|| core::array::from_fn(|f| f as u64 + 100)));
    }
}

#[test]
fn damaged_region_offsets_are_reported() {
    let mut live = regions().build();
    let (reg, rows, tbl) = (live.header.reg_off, live.header.rows_off, live.header.tbl_off);
    put_u64_at(&mut live.run.bytes, reg as usize + 8, tbl - rows + 1);
    assert_eq!(detail(live.region(0)), "Region of SB 0 spans 0 to 41 of 40 bytes.");
    assert_eq!(detail(live.region(1)), "Region of SB 1 spans 41 to 16 of 40 bytes.");
    for (at, value) in [(24, reg + 8), (32, rows + 8), (40, u64::MAX - 3), (40, rows - 8), (24, 0)] {
        let mut run = live.run.clone();
        put_u64_at(&mut run.bytes, at, value);
        assert!(detail(RegionLive::open(run, 3, 1000)).starts_with("Liveness header of 3 SBs"));
    }
    for (at, value) in [(0, 4), (4, 1001), (16, u32::MAX), (20, 1)] {
        let mut run = live.run.clone();
        put_u32_at(&mut run.bytes, at, value);
        assert!(detail(RegionLive::open(run, 3, 1000)).starts_with("Liveness header of "));
    }
}

#[test]
fn bounds_are_absent_until_a_writer_stores_them_whole() {
    let entries = [[1; ENTRY], [2; ENTRY]];
    assert_eq!(regions().build().bounds::<ENTRY>().unwrap(), None);
    assert_eq!(regions().with_bounds(&[]).bounds::<ENTRY>().unwrap(), None);
    let mut live = regions().with_bounds(&entries);
    assert_eq!(live.bounds_header::<ENTRY>().unwrap().unwrap().ndead, 7);
    assert_eq!(live.bounds::<ENTRY>().unwrap(), Some(entries.to_vec()));
    let first = region_bounds_off(&live.header) as usize + 24;
    live.run.bytes[first] ^= 1;
    assert_eq!(live.bounds::<ENTRY>().unwrap(), None);
}

#[test]
fn bounds_changed_during_the_read_are_read_again() {
    let mut live = regions().with_bounds(&[[1; ENTRY]]);
    let first = region_bounds_off(&live.header) + 24;
    live.run.bytes[first as usize] ^= 1;
    live.run.tear_after = Some((3, first));
    assert_eq!(live.bounds::<ENTRY>().unwrap(), Some(vec![[1; ENTRY]]));
}

#[test]
fn a_bounds_header_past_its_capacity_is_reported() {
    let mut live = regions().with_bounds(&[[1; ENTRY]]);
    let off = region_bounds_off(&live.header) as usize;
    put_u32_at(&mut live.run.bytes, off + 8, 5000);
    let cap = live2_bounds_cap(3, 5000);
    let want = format!("Bound override header (5000/{cap} entries) does not fit {} LIVE pages.", live.run.npages);
    assert_eq!(detail(live.bounds::<ENTRY>()), want);
}
