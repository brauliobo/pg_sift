//! A job of the device and its answer.
use crate::vk_consts::{SiftVkAgg, SiftVkTimes, SiftVkTopk};
use crate::vk_types::{
    SIFT_VK_GRANULE_ROWS, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_RETRY_WORDS, SiftVkKey,
    SiftVkTabKey,
};

/// How a job ended.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Status {
    #[default]
    Ok = 0,
    /// The device is gone, or did not answer in time: it runs no more jobs.
    Lost = 1,
    Timeout = 2,
    Failed = 3,
    /// A chunk is not what its header says.
    Decode = 4,
    /// The groups or the candidates do not fit.
    Overflow = 5,
    /// The program of the job fails on a row that [`Answer`] names.
    ProgramError = 6,
    /// A chunk without bytes is not on the device any more.
    NeedBytes = 7,
    NotFinite = 8,
    Cancelled = 9,
    /// The groups fit, but not those of the rows in the retry masks.
    Partial = 10,
}
impl Status {
    pub const fn has_data(self) -> bool {
        matches!(self, Self::Ok | Self::Partial)
    }
}
/// Why the device gives no answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fault {
    pub status: Status,
    pub why: String,
}
impl Fault {
    pub fn failed(why: impl Into<String>) -> Self {
        Self { status: Status::Failed, why: why.into() }
    }
    pub const fn of(status: Status) -> Self {
        Self { status, why: String::new() }
    }
}

/// A column of a granule, as the storage encodes it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Chunk<'a> {
    pub key: SiftVkKey,
    /// `None` for one that the device is said to hold.
    pub bytes: Option<&'a [u8]>,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    /// The bytes of the validity in front of the values, and of the whole once it is unpacked.
    pub vlen: u32,
    pub rawlen: u32,
    /// The bytes of a value on the device, which adds `base` to it.
    pub w: u32,
    pub base: i64,
}
/// One bit for each dead row of a granule.
pub type DeadRows = [u32; SIFT_VK_GRANULE_ROWS / 32];
/// The rows that the kernels take at once.
#[derive(Clone, Copy, Debug)]
pub struct Granule<'a> {
    pub id: u32,
    pub nrows: u32,
    pub dead: Option<&'a DeadRows>,
    /// Where the columns are in the chunks of the job; [`NO_CHUNK`] for one that is NULL in every row.
    pub cols: [u32; SIFT_VK_MAXCOLS],
}
pub const NO_CHUNK: u32 = u32::MAX;

/// What a job computes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JobSpec {
    pub mode: u32,
    pub finish: u32,
    pub ncols: u32,
    pub where_slot: u32,
    pub nkeys: u32,
    pub naggs: u32,
    pub key_reg: [u8; SIFT_VK_MAXKEYS],
    pub agg: [SiftVkAgg; SIFT_VK_MAXAGGS],
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
    pub est_groups: u64,
    /// The bytes of the tables that the device must have room for beside its cache.
    pub tables: u64,
    pub host_budget: u64,
    pub topk: SiftVkTopk,
    pub topn_k: u32,
    pub topn_desc: bool,
    pub topn_nulls: bool,
    pub sort_float: bool,
    /// Leaves the rows whose groups do not fit to the caller.
    pub partial: bool,
    pub sort_reg: u32,
    pub max_cand: u32,
    pub tab: SiftVkTabKey,
}
/// A program over some granules.
#[derive(Clone, Copy, Debug)]
pub struct Job<'a> {
    pub spec: JobSpec,
    pub ops: &'a [u32],
    pub pool: &'a [u32],
    pub granules: &'a [Granule<'a>],
    pub chunks: &'a [Chunk<'a>],
}
impl<'a> Job<'a> {
    pub fn chunk(&self, granule: &Granule<'_>, column: usize) -> Option<&'a Chunk<'a>> {
        self.chunks.get(granule.cols[column] as usize)
    }
}

/// A row on which the program of a job fails, and the action and the error.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProgramError {
    pub granule: u32,
    pub row: u32,
    pub action: u32,
    pub code: u32,
}
/// The numbers of an answer.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Answer {
    pub groups: u32,
    /// The words of a group of a hash job.
    pub group_words: u32,
    pub distinct: u64,
    pub error: ProgramError,
    pub is_fast: bool,
    pub found_table: bool,
    pub chunks_resident: u32,
    pub chunks_uploaded: u32,
    pub batches: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub times: SiftVkTimes,
}
/// The sort key of a candidate of a top N, and where its row is: NULL at bit 62, then the granule and the row.
pub type Candidate = [i64; 2];
/// The answer of the last job, in the memory of the device's host side.
#[derive(Clone, Debug)]
pub struct Outcome<'a> {
    pub status: Status,
    pub why: String,
    pub answer: Answer,
    pub accs: &'a [i64],
    pub candidates: &'a [Candidate],
    /// One bit for each row left to the caller, granule by granule.
    pub retry: &'a [u64],
}
/// The rows of a granule that are left to the caller, one bit for each.
pub type RowMask = [u64; SIFT_VK_RETRY_WORDS];
/// An answer that no longer needs the memory of the device.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub status: Status,
    pub why: String,
    pub answer: Answer,
    /// The groups, the candidates and the rows left to the caller.
    words: Vec<i64>,
    accs: usize,
    candidates: usize,
}
impl Report {
    /// `words` starts with `accs` words of groups and those of `candidates` candidates.
    pub fn new(
        status: Status,
        why: String,
        answer: Answer,
        words: Vec<i64>,
        accs: usize,
        candidates: usize,
    ) -> Option<Self> {
        (accs + 2 * candidates <= words.len()).then_some(Self { status, why, answer, words, accs, candidates })
    }
    pub fn accs(&self) -> &[i64] {
        &self.words[..self.accs]
    }
    /// The bytes of the words, for an answer that is no table.
    pub fn bytes(&self) -> impl Iterator<Item = u8> + '_ {
        self.words.iter().flat_map(|word| word.to_ne_bytes())
    }
    pub fn candidates(&self) -> &[Candidate] {
        self.words[self.accs..self.accs + 2 * self.candidates].as_chunks().0
    }
    /// One mask for each granule, or none at all.
    pub fn retry(&self) -> impl Iterator<Item = RowMask> + '_ {
        let masks = self.words[self.accs + 2 * self.candidates..].as_chunks::<SIFT_VK_RETRY_WORDS>().0;
        masks.iter().map(|mask| mask.map(|word| word as u64))
    }
}
impl From<Fault> for Report {
    fn from(Fault { status, why }: Fault) -> Self {
        Self { status, why, ..Self::default() }
    }
}
impl From<Outcome<'_>> for Report {
    fn from(from: Outcome<'_>) -> Self {
        let mut words = Vec::with_capacity(from.accs.len() + 2 * from.candidates.len() + from.retry.len());
        words.extend_from_slice(from.accs);
        words.extend_from_slice(from.candidates.as_flattened());
        words.extend(from.retry.iter().map(|&word| word as i64));
        let (accs, candidates) = (from.accs.len(), from.candidates.len());
        Self { status: from.status, why: from.why, answer: from.answer, words, accs, candidates }
    }
}
