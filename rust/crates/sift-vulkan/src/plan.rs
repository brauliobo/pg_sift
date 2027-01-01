//! What a job needs on the device: the sizes of its tables, its kernel, and its descriptors when they are there already.
use crate::cache::{DESCRIPTOR, table_bytes};
use crate::device::{Gpu, HostVec, Need};
use crate::kernels::{Fixed, Kernel, fast_shape};
use sift_gpu::job::{Fault, Job};
use sift_gpu::job_plan::{HashSizingInput, HashSizingOut, hash_bytes_total, size_hash_plan};
use sift_gpu::vk_consts::{
    FastShape, SIFT_VK_DENSE, SIFT_VK_FL_NULLS, SIFT_VK_FL_SORT_FLOAT, SIFT_VK_HASH, SIFT_VK_MAX_DENSE_WORDS,
    SIFT_VK_TOPN, SIFT_VK_UNGROUPED, TAB_BYTES_MAX, UP_CAP,
};
use sift_gpu::vk_types::{SIFT_VK_ACT_WORDS, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_RETRY_WORDS};
use std::time::Instant;

const OPS_MAX: usize = 64;
const TOPN_CANDIDATES_MAX: u64 = 1 << 20;
/// The bytes of a candidate.
const CANDIDATE: u64 = 16;

#[derive(Debug)]
pub(crate) struct Plan {
    pub retry_words: u32,
    pub acc_words: u32,
    pub sizes: HashSizingOut,
    pub flags: u32,
    /// The key that a candidate of a top N must reach.
    pub threshold: Option<i64>,
    pub shape: Option<FastShape>,
    pub kernel: Kernel,
    pub compile_ms: f64,
    /// The table of the descriptors on the device, or the rows to make one of.
    pub table: Option<usize>,
    pub rows: Option<HostVec<u32>>,
    /// The evictions of the cache before the job: with others since, the rows are of chunks that left.
    pub evictions: u64,
}
impl Plan {
    pub fn need(&self) -> Need {
        let state_words = self.acc_words + self.retry_words;
        Need { table: self.sizes.ht_bytes, out: self.sizes.out_bytes, state_words }
    }
    /// The words of a group in the results of a hash job.
    pub fn group_words(&self) -> u32 {
        self.sizes.stride - 1
    }
}
fn check_limits(job: &Job<'_>) -> Result<(), Fault> {
    let spec = &job.spec;
    let granule_fits = |granule: &sift_gpu::job::Granule<'_>| granule.nrows as usize <= SIFT_VK_RETRY_WORDS * 64;
    let fits = spec.ncols as usize <= SIFT_VK_MAXCOLS
        && spec.naggs as usize <= SIFT_VK_MAXAGGS
        && spec.nkeys as usize <= SIFT_VK_MAXKEYS
        && spec.mode <= SIFT_VK_TOPN
        && job.ops.len() <= OPS_MAX * SIFT_VK_ACT_WORDS
        && !job.granules.is_empty()
        && job.granules.iter().all(granule_fits);
    if fits { Ok(()) } else { Err(Fault::failed("the job is out of the limits of the kernels")) }
}
impl Gpu {
    /// The sizes of a job's tables, and the bytes that they take together.
    fn sizes(&self, job: &Job<'_>, retry_words: u32) -> Result<(HashSizingOut, u64), Fault> {
        let spec = &job.spec;
        let mut sizes = HashSizingOut::default();
        match spec.mode {
            SIFT_VK_DENSE => {
                if !(1..=2).contains(&spec.nkeys) {
                    return Err(Fault::failed("a dense job has one or two keys"));
                }
                sizes.stride = 1 + 3 * spec.naggs;
                let groups = spec.dense_span[..spec.nkeys as usize].iter().map(|&span| u64::from(span));
                let groups = groups.fold(1, u64::saturating_mul);
                if groups == 0 || groups > u64::from(SIFT_VK_MAX_DENSE_WORDS / sizes.stride) {
                    return Err(Fault::failed("the dense groups do not fit the result"));
                }
                sizes.groups = groups as u32;
            }
            SIFT_VK_HASH => {
                if spec.nkeys < 1 {
                    return Err(Fault::failed("a hash job has a key"));
                }
                let room = (self.free_bytes / 4)
                    .min(self.caps.table_bytes)
                    .min(u64::from(self.device.adapter().properties.limits.maxStorageBufferRange));
                let input = HashSizingInput {
                    finish: spec.finish,
                    nkeys: spec.nkeys,
                    naggs: spec.naggs,
                    est_groups: spec.est_groups,
                    dense_span: spec.dense_span,
                    topk: spec.topk,
                };
                if !size_hash_plan(&input, retry_words, room, &mut sizes) {
                    return Err(Fault::failed("the hash job does not fit the device memory or the finish limits"));
                }
                return Ok((sizes, hash_bytes_total(spec.finish, retry_words, &sizes)));
            }
            SIFT_VK_TOPN => {
                let room = (self.budget(spec) / CANDIDATE).min(TOPN_CANDIDATES_MAX) as u32;
                sizes.cand_cap = if spec.max_cand != 0 { spec.max_cand.min(room) } else { room };
                sizes.out_bytes = u64::from(sizes.cand_cap) * CANDIDATE;
            }
            _ => {}
        }
        Ok((sizes, sizes.out_bytes))
    }
    fn kernel(&mut self, job: &Job<'_>) -> Result<(Kernel, Option<FastShape>), Fault> {
        const FIXED: [Fixed; 4] = [Fixed::Ungrouped, Fixed::Dense, Fixed::Hash, Fixed::TopN];
        let shape = if self.only_machine { None } else { fast_shape(job, self.caps.shared_bytes) };
        let kernel = match &shape {
            None => Kernel::Fixed(FIXED[job.spec.mode as usize]),
            Some(shape) => self.kernels.fast(&self.layout, job.spec.mode, shape)?,
        };
        Ok((kernel, shape))
    }
    pub(crate) fn plan(&mut self, job: &Job<'_>) -> Result<Plan, Fault> {
        check_limits(job)?;
        let spec = &job.spec;
        let retry_words = match spec.mode {
            SIFT_VK_HASH if spec.partial => job.granules.len() as u32 * SIFT_VK_RETRY_WORDS as u32,
            _ => 0,
        };
        let (sizes, tables) = self.sizes(job, retry_words)?;
        if !self.fit_cache(spec.tables.max(tables)) {
            return Err(Fault::failed("no room for the cache the job leaves it"));
        }
        let (mut table, mut evictions) = (None, 0);
        if let Some(arena) = &mut self.arena {
            (table, evictions) = (arena.find_table(job), arena.chunks.evictions());
        }
        let bytes = table_bytes(job.granules.len(), spec.ncols);
        let keeps_rows = spec.tab.rel != 0 && table.is_none() && bytes > 0 && bytes <= UP_CAP.min(TAB_BYTES_MAX);
        let words = job.granules.len() * spec.ncols as usize * DESCRIPTOR;
        let rows = keeps_rows.then(|| self.host_vec(spec, words, "the descriptor table").ok()).flatten();
        let start = Instant::now();
        let (kernel, shape) = self.kernel(job)?;
        Ok(Plan {
            retry_words,
            acc_words: match spec.mode {
                SIFT_VK_UNGROUPED => 1 + 3 * spec.naggs,
                SIFT_VK_DENSE => sizes.groups * sizes.stride,
                _ => 0,
            },
            sizes,
            flags: match spec.mode {
                SIFT_VK_TOPN => {
                    (if spec.sort_float { SIFT_VK_FL_SORT_FLOAT } else { 0 })
                        | (if spec.topn_nulls { SIFT_VK_FL_NULLS } else { 0 })
                }
                _ => 0,
            },
            threshold: None,
            compile_ms: if shape.is_some() { start.elapsed().as_secs_f64() * 1000.0 } else { 0.0 },
            shape,
            kernel,
            table,
            rows,
            evictions,
        })
    }
}
