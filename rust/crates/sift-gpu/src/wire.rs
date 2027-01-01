//! A job and its answer as bytes, which a session and the worker hand each other page by page.
use crate::job::{Chunk, DeadRows, Granule, Job, JobSpec, Outcome};
use crate::vk_types::{SIFT_VK_GRANULE_ROWS, SIFT_VK_MAXCOLS, SiftVkKey};
use std::collections::VecDeque;

pub const KEY_BYTES: usize = 40;
pub(crate) const CHUNK_BYTES: usize = KEY_BYTES + 40;
pub(crate) const GRANULE_BYTES: usize = 16 + 4 * SIFT_VK_MAXCOLS;
pub(crate) const DEAD_BYTES: usize = SIFT_VK_GRANULE_ROWS / 8;
/// The length of a chunk that the device is said to hold.
const NO_BYTES: u32 = u32::MAX;

#[derive(Debug)]
enum Piece<'a> {
    Own(Vec<u8>),
    Bytes(&'a [u8]),
    Words(&'a [i64]),
}
impl Piece<'_> {
    /// Its bytes, filled up to whole words.
    fn room(&self) -> usize {
        match self {
            Self::Own(bytes) => bytes.len().next_multiple_of(8),
            Self::Bytes(bytes) => bytes.len().next_multiple_of(8),
            Self::Words(words) => size_of_val(*words),
        }
    }
    fn copy(&self, from: usize, to: &mut [u8]) {
        let bytes = match self {
            Self::Own(bytes) => bytes,
            Self::Bytes(bytes) => *bytes,
            Self::Words(words) => {
                for (to, word) in to.chunks_exact_mut(8).zip(&words[from / 8..]) {
                    to.copy_from_slice(&word.to_ne_bytes());
                }
                return;
            }
        };
        let bytes = bytes.get(from..).unwrap_or_default();
        let (copied, rest) = to.split_at_mut(bytes.len().min(to.len()));
        copied.copy_from_slice(&bytes[..copied.len()]);
        rest.fill(0);
    }
}
/// Bytes on their way through the pages of a slot. A page has whole words.
#[derive(Debug, Default)]
pub struct Parcel<'a> {
    pieces: VecDeque<Piece<'a>>,
    /// What is sent of the first piece.
    sent: usize,
    left: usize,
}
impl<'a> Parcel<'a> {
    fn new(pieces: impl IntoIterator<Item = Piece<'a>>) -> Self {
        let pieces: VecDeque<_> = pieces.into_iter().filter(|piece| piece.room() > 0).collect();
        Self { left: pieces.iter().map(Piece::room).sum(), pieces, sent: 0 }
    }
    pub fn job(job: &Job<'a>) -> Self {
        let head = [Piece::Own(head_of(job))];
        Self::new(head.into_iter().chain(job.chunks.iter().filter_map(|chunk| chunk.bytes).map(Piece::Bytes)))
    }
    pub fn answer(outcome: &Outcome<'a>) -> Self {
        let retry = outcome.retry.iter().flat_map(|word| word.to_ne_bytes()).collect();
        Self::new([Piece::Words(outcome.accs), Piece::Words(outcome.candidates.as_flattened()), Piece::Own(retry)])
    }
    pub fn keys(keys: &[SiftVkKey]) -> Self {
        let mut bytes = Vec::with_capacity(keys.len() * KEY_BYTES);
        keys.iter().for_each(|key| put_key(&mut bytes, key));
        Self::new([Piece::Own(bytes)])
    }
    /// An answer of bytes, which [`Report::bytes`](crate::job::Report::bytes) gives back with zeros after them: it travels in
    /// whole words.
    pub fn bytes(mut bytes: Vec<u8>) -> Self {
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        Self::new([Piece::Own(bytes)])
    }
    /// The bytes that are not sent yet.
    pub const fn left(&self) -> usize {
        self.left
    }
    /// Copies as much as `page` takes, and returns how much that is.
    pub fn fill(&mut self, page: &mut [u8]) -> usize {
        let (size, mut room) = (page.len(), page);
        while !room.is_empty()
            && let Some(piece) = self.pieces.front()
        {
            let (to, rest) = room.split_at_mut((piece.room() - self.sent).min(room.len()));
            piece.copy(self.sent, to);
            (self.sent, room) = (self.sent + to.len(), rest);
            if self.sent == piece.room() {
                self.pieces.pop_front();
                self.sent = 0;
            }
        }
        let used = size - room.len();
        self.left -= used;
        used
    }
}

/// How many of each part are in the bytes of a job.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JobShape {
    pub chunks: u32,
    pub granules: u32,
    pub ops: u32,
    pub pool: u32,
}
impl JobShape {
    pub const fn of(job: &Job<'_>) -> Self {
        Self {
            chunks: job.chunks.len() as u32,
            granules: job.granules.len() as u32,
            ops: job.ops.len() as u32,
            pool: job.pool.len() as u32,
        }
    }
}

fn put(to: &mut Vec<u8>, words: &[u32]) {
    to.extend(words.iter().flat_map(|word| word.to_ne_bytes()));
}
fn put_key(to: &mut Vec<u8>, key: &SiftVkKey) {
    put(to, &[key.spc, key.db]);
    to.extend(key.rel.to_ne_bytes());
    put(to, &[key.part_id, key.col_id]);
    to.extend(key.part_gen.to_ne_bytes());
    put(to, &[key.granule_id, key.flags]);
}
/// All but the bytes of the chunks: the chunks, the granules, the program and the dead rows.
fn head_of(job: &Job<'_>) -> Vec<u8> {
    let dead = job.granules.iter().filter_map(|granule| granule.dead);
    let program = (job.ops.len() + job.pool.len() + 2) * 4;
    let mut to = Vec::with_capacity(
        job.chunks.len() * CHUNK_BYTES
            + job.granules.len() * GRANULE_BYTES
            + program
            + dead.clone().count() * DEAD_BYTES,
    );
    for chunk in job.chunks {
        let len = chunk.bytes.map_or(NO_BYTES, |bytes| bytes.len() as u32);
        put_key(&mut to, &chunk.key);
        put(&mut to, &[len, chunk.enc, chunk.flags, chunk.nrows, chunk.nnonnull, chunk.vlen, chunk.rawlen, chunk.w]);
        to.extend(chunk.base.to_ne_bytes());
    }
    for granule in job.granules {
        put(&mut to, &[granule.id, granule.nrows, u32::from(granule.dead.is_some()), 0]);
        put(&mut to, &granule.cols);
    }
    for words in [job.ops, job.pool] {
        put(&mut to, words);
        to.resize(to.len().next_multiple_of(8), 0);
    }
    dead.for_each(|dead| put(&mut to, dead));
    to
}

/// The bytes that are not read yet. It yields `None` after the last one.
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.bytes(N)?.try_into().ok()
    }
    fn words<const N: usize>(&mut self) -> Option<[u32; N]> {
        let bytes = self.bytes(4 * N)?.as_chunks().0;
        Some(core::array::from_fn(|at| u32::from_ne_bytes(bytes[at])))
    }
    fn list(&mut self, words: u32) -> Option<Vec<u32>> {
        let bytes = self.bytes((words as usize * 4).next_multiple_of(8))?;
        Some(bytes.as_chunks().0.iter().take(words as usize).map(|&word| u32::from_ne_bytes(word)).collect())
    }
    fn key(&mut self) -> Option<SiftVkKey> {
        let ([spc, db], rel) = (self.words()?, u64::from_ne_bytes(self.array()?));
        let ([part_id, col_id], part_gen) = (self.words()?, u64::from_ne_bytes(self.array()?));
        let [granule_id, flags] = self.words()?;
        Some(SiftVkKey { spc, db, rel, part_id, col_id, part_gen, granule_id, flags })
    }
    /// A chunk without its bytes, and their number.
    fn chunk(&mut self) -> Option<(Chunk<'a>, u32)> {
        let key = self.key()?;
        let [len, enc, flags, nrows, nnonnull, vlen, rawlen, w] = self.words()?;
        let base = i64::from_ne_bytes(self.array()?);
        Some((Chunk { key, bytes: None, enc, flags, nrows, nnonnull, vlen, rawlen, w, base }, len))
    }
}
/// As many keys as `bytes` has.
pub fn read_keys(bytes: &[u8]) -> Vec<SiftVkKey> {
    let mut from = Reader(bytes);
    core::iter::from_fn(|| from.key()).collect()
}

/// A job that arrived as bytes.
#[derive(Debug)]
pub struct Arrived<'a> {
    chunks: Vec<Chunk<'a>>,
    granules: Vec<Granule<'static>>,
    /// Which of the dead rows are those of a granule.
    dead_of: Vec<Option<usize>>,
    dead: Vec<DeadRows>,
    ops: Vec<u32>,
    pool: Vec<u32>,
}
impl<'a> Arrived<'a> {
    /// `None` when `bytes` end before the job of this shape does.
    pub fn read(shape: &JobShape, bytes: &'a [u8]) -> Option<Self> {
        let mut from = Reader(bytes);
        let chunks: Vec<_> = (0..shape.chunks).map(|_| from.chunk()).collect::<Option<_>>()?;
        let (mut granules, mut dead_of, mut masks) = (Vec::new(), Vec::new(), 0);
        for _ in 0..shape.granules {
            let [id, nrows, has_dead, _] = from.words()?;
            granules.push(Granule { id, nrows, dead: None, cols: from.words()? });
            dead_of.push((has_dead != 0).then_some(masks));
            masks += has_dead as usize;
        }
        let (ops, pool) = (from.list(shape.ops)?, from.list(shape.pool)?);
        let dead = (0..masks).map(|_| from.words()).collect::<Option<_>>()?;
        let with_bytes = |(chunk, len): (Chunk<'a>, u32)| {
            if len == NO_BYTES {
                return Some(chunk);
            }
            let bytes = from.bytes((len as usize).next_multiple_of(8))?;
            Some(Chunk { bytes: Some(&bytes[..len as usize]), ..chunk })
        };
        let chunks = chunks.into_iter().map(with_bytes).collect::<Option<_>>()?;
        Some(Self { chunks, granules, dead_of, dead, ops, pool })
    }
    pub fn granules(&self) -> Vec<Granule<'_>> {
        let dead = self.dead_of.iter().map(|dead| dead.map(|at| &self.dead[at]));
        self.granules.iter().zip(dead).map(|(granule, dead)| Granule { dead, ..*granule }).collect()
    }
    pub fn job<'b>(&'b self, spec: JobSpec, granules: &'b [Granule<'b>]) -> Job<'b> {
        Job { spec, ops: &self.ops, pool: &self.pool, granules, chunks: &self.chunks }
    }
}
