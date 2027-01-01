//! Granules of known values, their chunks as the storage encodes them, and jobs over them.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
pub mod chunks;
pub mod oracle;
pub mod program;

use chunks::{Encoding, StoredChunk};
use program::Case;
use sift_codec::f8_key;
use sift_gpu::job::{Chunk, DeadRows, Granule, Job, NO_CHUNK, Outcome, Status};
use sift_gpu::vk_types::*;
use sift_vulkan::Gpu;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn range(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next() % (high - low + 1) as u64) as i64
    }
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The device of `SIFT_TEST_GPU`, or the best one. A test without a device fails: it would prove nothing.
pub fn open(cache_mib: u64) -> Gpu {
    let selector = std::env::var("SIFT_TEST_GPU").unwrap_or_default();
    let gpu = Gpu::open(&selector, true, cache_mib << 20).expect("a Vulkan device");
    println!("device: {}", gpu.caps().name());
    gpu
}

/// The rows of a column; a double is its key of the order.
pub type Column = Vec<Option<i64>>;
pub struct Rows {
    pub count: usize,
    pub dead: Option<Box<DeadRows>>,
    pub columns: Vec<Column>,
    pub chunks: Vec<StoredChunk>,
}
impl Rows {
    pub fn is_dead(&self, row: usize) -> bool {
        self.dead.as_ref().is_some_and(|dead| dead[row / 32] >> (row % 32) & 1 == 1)
    }
}
/// Granules, and what a job reads of them.
pub struct Data {
    pub granules: Vec<Rows>,
}
/// The chunks and the granules in the form of a job.
pub struct View<'a> {
    pub chunks: Vec<Chunk<'a>>,
    pub granules: Vec<Granule<'a>>,
}
impl<'a> View<'a> {
    pub fn job(&'a self, case: &'a Case) -> Job<'a> {
        Job { spec: case.spec, ops: &case.ops, pool: &case.pool, granules: &self.granules, chunks: &self.chunks }
    }
}
static PARTS: AtomicU64 = AtomicU64::new(1);
impl Data {
    /// Encodes `columns` of each granule as `encoding` says for the granule and the column.
    pub fn new(granules: Vec<Vec<Column>>, mut encoding: impl FnMut(usize, usize) -> Encoding) -> Self {
        let generation = PARTS.fetch_add(1, Ordering::Relaxed);
        let granules = granules.into_iter().enumerate().map(|(id, columns)| {
            let chunk = |(at, column): (usize, &Column)| {
                let key = SiftVkKey {
                    rel: 1,
                    col_id: at as u32,
                    part_gen: generation,
                    granule_id: id as u32,
                    ..SiftVkKey::default()
                };
                StoredChunk::new(key, column, encoding(id, at))
            };
            let chunks = columns.iter().enumerate().map(chunk).collect();
            Rows { count: columns[0].len(), dead: None, columns, chunks }
        });
        Self { granules: granules.collect() }
    }
    pub fn view(&self, granules: usize) -> View<'_> {
        let mut view = View { chunks: Vec::new(), granules: Vec::new() };
        for (id, rows) in self.granules[..granules].iter().enumerate() {
            let mut cols = [NO_CHUNK; SIFT_VK_MAXCOLS];
            for (col, stored) in cols.iter_mut().zip(&rows.chunks) {
                *col = view.chunks.len() as u32;
                view.chunks.push(stored.chunk());
            }
            view.granules.push(Granule { id: id as u32, nrows: rows.count as u32, dead: rows.dead.as_deref(), cols });
        }
        view
    }
    pub fn run<R>(&self, gpu: &mut Gpu, case: &Case, read: impl FnOnce(Outcome<'_>) -> R) -> R {
        read(gpu.run(&self.view(self.granules.len()).job(case), &|| false))
    }
    /// The job on the fast kernel when it has the shape for one, and always on the expression machine, against the oracle.
    /// Gives whether a fast kernel ran it.
    pub fn check(&self, gpu: &mut Gpu, name: &str, case: &Case) -> bool {
        let expected = oracle::expect(self, case);
        let pass = |gpu: &mut Gpu| {
            self.run(gpu, case, |out| {
                oracle::compare(name, case, &expected, &out);
                out.answer.is_fast
            })
        };
        let is_fast = pass(gpu);
        if is_fast {
            gpu.only_machine = true;
            assert!(!pass(gpu), "{name}: a fast kernel ran although only the machine may");
            gpu.only_machine = false;
        }
        is_fast
    }
}

pub const K0: usize = 0;
pub const K1: usize = 1;
/// Near the limits of 64 bits.
pub const BIG: usize = 2;
pub const V32: usize = 3;
pub const DOUBLE: usize = 4;
pub const FLAG: usize = 5;
pub const TIMESTAMP: usize = 6;
pub const DATE: usize = 7;
pub const NUMERIC: usize = 8;
pub const DIVISOR: usize = 9;
/// Near the limits of 32 bits.
pub const NEAR_INT4: usize = 10;
pub const K300: usize = 11;
pub const COLUMNS: usize = 12;
pub const DAY: i64 = 86_400_000_000;

fn base_row(rng: &mut Rng) -> [Option<i64>; COLUMNS] {
    let days = rng.range(-36_524, 36_525);
    let big = match rng.below(20) {
        0 => i64::MAX,
        1 => i64::MIN + rng.range(0, 1000),
        _ => (1 << 62) + rng.range(-1000, 1000),
    };
    let values = [
        (rng.range(0, 9), 10),
        (rng.range(100, 139), 0),
        (big, 20),
        (rng.range(-1000, 1000), 10),
        (f8_key(rng.range(1, 99_999) as f64 / 100.0), 33),
        (rng.range(0, 1), 0),
        (days * DAY + rng.range(0, DAY - 1), 50),
        (days, 50),
        (rng.range(-9_999_999, 9_999_999), 25),
        (rng.range(-3, 3), 10),
        (2_147_483_000 + rng.range(0, 647), 0),
        (rng.range(0, 299), 50),
    ];
    values.map(|(value, null_in)| (null_in == 0 || !rng.one_in(null_in)).then_some(value))
}
/// Columns of every kind in random encodings, NULLs and dead rows among them, `rows` of them in each granule.
pub fn base(rng: &mut Rng, rows: &[usize]) -> Data {
    let granule = |&count: &usize| {
        let mut columns = vec![Vec::with_capacity(count); COLUMNS];
        (0..count).for_each(|_| columns.iter_mut().zip(base_row(rng)).for_each(|(column, value)| column.push(value)));
        columns
    };
    let granules: Vec<_> = rows.iter().map(granule).collect();
    let mut data = Data::new(granules, |_, column| Encoding::any(rng, column));
    for rows in data.granules.iter_mut().skip(1).step_by(3) {
        let mut dead = Box::new([0; SIFT_VK_GRANULE_ROWS / 32]);
        (0..rows.count).filter(|_| rng.one_in(33)).for_each(|row| dead[row / 32] |= 1 << (row % 32));
        rows.dead = Some(dead);
    }
    data
}
/// The value of every row for a program that leaves it in register 1: a top N of all rows gives each as its sort key.
pub fn every_row(gpu: &mut Gpu, data: &Data, mut case: Case, is_float: bool) -> Vec<Column> {
    case.spec.mode = sift_gpu::vk_consts::SIFT_VK_TOPN;
    (case.spec.sort_reg, case.spec.sort_float, case.spec.topn_nulls) = (1, is_float, true);
    case.spec.topn_k = data.granules.iter().map(|rows| rows.count as u32).sum();
    data.run(gpu, &case, |out| {
        assert_eq!(out.status, Status::Ok, "{} {:?}", out.why, out.answer.error);
        assert_eq!(out.candidates.len(), case.spec.topn_k as usize);
        let mut found: Vec<Vec<Option<Option<i64>>>> =
            data.granules.iter().map(|rows| vec![None; rows.count]).collect();
        for &[key, tag] in out.candidates {
            let (is_null, granule, row) = oracle::place(tag);
            let twice = found[granule][row].replace((!is_null).then_some(key));
            assert_eq!(twice, None, "row {row} of granule {granule} is there twice");
        }
        found.into_iter().map(|rows| rows.into_iter().map(|row| row.expect("every row once")).collect()).collect()
    })
}
