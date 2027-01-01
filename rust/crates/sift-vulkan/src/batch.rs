//! A batch: the granules that one submission reads, with the chunks among them that the device does not hold yet.
use crate::cache::{Arena, DESCRIPTOR};
use crate::device::{Gpu, grow};
use crate::driver::{Buffer, Device, Lane, Layout, Place, piece};
use crate::ledger::Ledger;
use crate::plan::Plan;
use crate::sys::VkBufferCopy;
use sift_gpu::chunk_cache::Descriptor;
use sift_gpu::job::{Chunk, Fault, Granule, Job, Status};
use sift_gpu::job_plan::{dcol_words_for, set_chunk_desc};
use sift_gpu::vk_consts::*;
use sift_gpu::vk_types::{SIFT_VK_ACT_WORDS, SIFT_VK_CF_LZ4, SIFT_VK_MAXAGGS, SIFT_VK_MAXKEYS, SiftVkKey};
use std::rc::Rc;
use std::time::Instant;

const DEAD_WORDS: usize = 256;
const TABLE_GRANULES_MAX: usize = 16384;
const NULL_COLUMN: Descriptor = [0, SIFT_VK_DC_ALL_NULL, 0, 0, 0, 0, 0, 0];
const HEADER: usize = SIFT_VK_J_HDR_WORDS as usize;
const CONTROL: usize = (CTL_CAP / 4) as usize;
const GPU_WORK_BYTES: u64 = UP_CAP + UNW_CAP + DEC_WGS as u64 * SIFT_VK_DEC_SCR_BYTES + SLACK;
/// Where the header holds the order of a top K.
const J_TOPK_COLUMNS: usize = 90;

/// The buffers of one lane.
#[derive(Debug, Default)]
pub(crate) struct LaneBuffers {
    stage: Option<Buffer>,
    work: Option<Buffer>,
    control: Option<Buffer>,
    decodes: Option<Buffer>,
    decoded: Option<Buffer>,
}
#[derive(Debug)]
pub(crate) struct LaneReady<'a> {
    /// The encoded chunks as the host writes them, and where the kernels read them and work.
    pub stage: &'a mut Buffer,
    pub work: &'a mut Buffer,
    /// The header, the granules, the descriptors, the program and the dead rows.
    pub control: &'a mut Buffer,
    /// A record for each chunk to decode, and how that ended.
    pub decodes: &'a mut Buffer,
    pub decoded: &'a mut Buffer,
}
impl LaneBuffers {
    pub fn ready(&mut self, device: &Device, ledger: &Ledger) -> Result<LaneReady<'_>, Fault> {
        let decodes = u64::from(DJ_MAX) * u64::from(SIFT_VK_DJ_WORDS) * 4;
        let decoded = u64::from(SIFT_VK_RES_DEC_CAP) * 8;
        Ok(LaneReady {
            stage: grow(&mut self.stage, device, ledger, UP_CAP + SLACK, Place::Upload)?,
            work: grow(&mut self.work, device, ledger, GPU_WORK_BYTES, Place::Device)?,
            control: grow(&mut self.control, device, ledger, CTL_CAP, Place::Shared)?,
            decodes: grow(&mut self.decodes, device, ledger, decodes, Place::Shared)?,
            decoded: grow(&mut self.decoded, device, ledger, decoded, Place::Readback)?,
        })
    }
}
#[derive(Debug)]
pub(crate) struct LaneState {
    pub lane: Lane,
    pub buffers: LaneBuffers,
    /// The chunks that the batch brings to the device: they are not there before it is done.
    pub pending: Vec<SiftVkKey>,
    pub batch: Batch,
}
impl LaneState {
    pub fn new(device: &Device, layout: &Rc<Layout>, timed: bool) -> Result<Self, Fault> {
        let lane = Lane::new(device, layout, timed)?;
        Ok(Self { lane, buffers: LaneBuffers::default(), pending: Vec::new(), batch: Batch::default() })
    }
    pub fn release(&mut self) {
        self.buffers = LaneBuffers::default();
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Batch {
    pub first: usize,
    pub granules: usize,
    pub id: u64,
    pub decodes: u32,
    /// The bytes of the stage in use, and those of the unpacked chunks.
    pub staged: u64,
    pub unpacked: u64,
    /// Where the descriptors of its granules are in the table that the device keeps.
    pub from_table: Option<VkBufferCopy>,
    pub resident: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub stage_ms: f64,
}
/// Where the parts of the control buffer start, in words.
#[derive(Clone, Copy, Debug)]
struct Places {
    descriptors: usize,
    ops: usize,
    pool: usize,
    dead: usize,
    granules: usize,
}
impl Places {
    /// The places for as many as `most` granules, or fewer when no more fit.
    fn new(job: &Job<'_>, most: usize, has_table: bool) -> Option<Self> {
        let fixed = HEADER + job.ops.len() + job.pool.len() + DEAD_WORDS;
        let row = job.spec.ncols as usize * DESCRIPTOR;
        let limit = if has_table { TABLE_GRANULES_MAX } else { BATCH_GRAN_MAX as usize };
        let granules = (CONTROL.checked_sub(fixed)? / (4 + row)).min(limit).min(most);
        let descriptors = HEADER + granules * 4;
        let ops = descriptors + granules * row;
        let pool = ops + job.ops.len();
        (granules > 0).then_some(Self { descriptors, ops, pool, dead: pool + job.pool.len(), granules })
    }
}
const fn halves(value: i64) -> [u32; 2] {
    [value as u32, (value as u64 >> 32) as u32]
}
fn header(job: &Job<'_>, plan: &Plan, places: &Places, granules: usize) -> [u32; HEADER] {
    let (spec, sizes) = (&job.spec, &plan.sizes);
    let mut h = [0; HEADER];
    h[SIFT_VK_J_NGRAN] = granules as u32;
    h[SIFT_VK_J_NCOLS] = spec.ncols;
    h[SIFT_VK_J_NOPS] = (job.ops.len() / SIFT_VK_ACT_WORDS) as u32;
    h[SIFT_VK_J_NAGGS] = spec.naggs;
    h[SIFT_VK_J_NKEYS] = spec.nkeys;
    h[SIFT_VK_J_WHERE] = spec.where_slot;
    h[SIFT_VK_J_FLAGS] = plan.flags | if plan.threshold.is_some() { SIFT_VK_FL_THETA } else { 0 };
    h[SIFT_VK_J_GT] = SIFT_VK_J_HDR_WORDS;
    h[SIFT_VK_J_DT] = places.descriptors as u32;
    h[SIFT_VK_J_OPS] = places.ops as u32;
    h[SIFT_VK_J_POOL] = places.pool as u32;
    h[SIFT_VK_J_DEAD] = places.dead as u32;
    let none = u32::from(SIFT_VK_NONE8);
    h[SIFT_VK_J_KEYREG..][..SIFT_VK_MAXKEYS].fill(none);
    h[SIFT_VK_J_AGGVREG..][..SIFT_VK_MAXAGGS].fill(none);
    h[SIFT_VK_J_AGGFREG..][..SIFT_VK_MAXAGGS].fill(none);
    for (i, &register) in spec.key_reg[..spec.nkeys as usize].iter().enumerate() {
        h[SIFT_VK_J_KEYREG + i] = u32::from(register);
    }
    for (i, agg) in spec.agg[..spec.naggs as usize].iter().enumerate() {
        h[SIFT_VK_J_AGGKIND + i] = u32::from(agg.kind);
        h[SIFT_VK_J_AGGVREG + i] = u32::from(agg.vreg);
        h[SIFT_VK_J_AGGFREG + i] = u32::from(agg.freg);
    }
    h[SIFT_VK_J_DENSE_KMIN..][..4].copy_from_slice(spec.dense_kmin.map(halves).as_flattened());
    h[SIFT_VK_J_DENSE_SPAN..][..2].copy_from_slice(&spec.dense_span);
    h[SIFT_VK_J_DENSE_G] = sizes.groups;
    h[SIFT_VK_J_HT_MASK] = sizes.ht_mask;
    h[SIFT_VK_J_HT_STRIDE] = sizes.stride;
    h[SIFT_VK_J_HT_MAXLOAD] = sizes.ht_maxload;
    h[SIFT_VK_J_THETA..][..2].copy_from_slice(&halves(plan.threshold.unwrap_or(0)));
    h[SIFT_VK_J_TOPN_DESC] = u32::from(spec.topn_desc);
    h[SIFT_VK_J_TOPN_NULLS] = u32::from(spec.topn_nulls);
    h[SIFT_VK_J_CAND_CAP] = sizes.cand_cap;
    h[SIFT_VK_J_SORTREG] = spec.sort_reg;
    let topk = &spec.topk;
    h[J_TOPK_COLUMNS..][..5].copy_from_slice(&[topk.ncomp, topk.comp[0], topk.comp[1], topk.k, topk.cover]);
    if let Some(shape) = &plan.shape {
        h[SIFT_VK_J_CNT_ROWS] = shape.cnt_rows;
        h[SIFT_VK_J_FAST_IMM..][..16].copy_from_slice(shape.imm.map(|word| halves(word as i64)).as_flattened());
    }
    h
}
/// A chunk that finds no room in this batch, or that the caller has to bring.
enum Short {
    Room,
    Bytes,
}
/// The part of a lane that the host fills for a batch.
struct Filling<'a> {
    stage: &'a mut [u8],
    decodes: &'a mut [u32],
    pending: &'a mut Vec<SiftVkKey>,
    batch: Batch,
}
impl Filling<'_> {
    /// Puts an encoded chunk on the stage, and says where the device will find it decoded.
    fn stage(&mut self, arena: &mut Arena, chunk: &Chunk<'_>, bytes: &[u8]) -> Option<Descriptor> {
        let is_packed = chunk.flags & SIFT_VK_CF_LZ4 != 0;
        let (staged, unpacked) = (bytes.len().next_multiple_of(8) as u64, u64::from(chunk.rawlen).next_multiple_of(8));
        let batch = &mut self.batch;
        if batch.decodes >= DJ_MAX
            || batch.staged + staged > UP_CAP
            || (is_packed && batch.unpacked + unpacked > UNW_CAP)
        {
            return None;
        }
        let (words, valid_words) = dcol_words_for(chunk.nrows, chunk.w, chunk.flags);
        let descriptor = arena.chunks.insert(&chunk.key, if words != 0 { words } else { 2 }, |at| {
            set_chunk_desc(chunk.nrows, chunk.w, chunk.flags, chunk.base, at, valid_words)
        })?;
        self.pending.push(chunk.key);
        self.stage[batch.staged as usize..][..bytes.len()].copy_from_slice(bytes);
        let [base_low, base_high] = halves(chunk.base);
        let record = &mut self.decodes[(batch.decodes * SIFT_VK_DJ_WORDS) as usize..][..SIFT_VK_DJ_WORDS as usize];
        record.copy_from_slice(&[
            batch.staged as u32,
            bytes.len() as u32,
            if is_packed { (UP_CAP + batch.unpacked) as u32 } else { 0 },
            chunk.rawlen,
            chunk.enc,
            chunk.flags,
            chunk.nrows,
            chunk.nnonnull,
            chunk.vlen,
            descriptor[0],
            descriptor[1],
            chunk.w,
            base_low,
            base_high,
            0,
            0,
        ]);
        batch.staged += staged;
        batch.bytes_uploaded += bytes.len() as u64;
        if is_packed {
            batch.unpacked += unpacked;
            batch.bytes_lz4 += bytes.len() as u64;
        }
        batch.decodes += 1;
        Some(descriptor)
    }
    /// The descriptors of a granule in `row`. When it fails, nothing of the granule stays.
    fn granule(
        &mut self,
        arena: &mut Arena,
        job: &Job<'_>,
        granule: &Granule<'_>,
        row: &mut [u32],
    ) -> Result<(), Short> {
        let (before, pending) = (self.batch, self.pending.len());
        for (column, to) in row.chunks_exact_mut(DESCRIPTOR).enumerate() {
            let found = match job.chunk(granule, column) {
                None => Ok(NULL_COLUMN),
                Some(chunk) => match (arena.chunks.read(&chunk.key), chunk.bytes) {
                    (Some(descriptor), _) => {
                        self.batch.resident += 1;
                        Ok(descriptor)
                    }
                    (None, None) => Err(Short::Bytes),
                    (None, Some(bytes)) => self.stage(arena, chunk, bytes).ok_or(Short::Room),
                },
            };
            match found {
                Ok(descriptor) => to.copy_from_slice(&descriptor),
                Err(short) => {
                    self.pending.drain(pending..).for_each(|key| arena.chunks.remove(&key));
                    self.batch = before;
                    return Err(short);
                }
            }
        }
        Ok(())
    }
}
impl Gpu {
    /// Fills a lane with the granules from `first` on, as many as fit; `None` when the first of them does not while the
    /// other lane still holds chunks.
    pub(crate) fn fill(
        &mut self,
        lane: usize,
        job: &Job<'_>,
        plan: &mut Plan,
        first: usize,
        end: usize,
    ) -> Result<Option<Batch>, Fault> {
        let start = Instant::now();
        let places = Places::new(job, end - first, plan.table.is_some())
            .ok_or_else(|| Fault::failed("the control words of the batch do not fit"))?;
        let arena = self.arena.as_mut().ok_or_else(|| Fault::failed("the device has no cache"))?;
        let state = &mut self.lanes[lane];
        let buffers = state.buffers.ready(&self.device, &self.ledger)?;
        let control = buffers.control.write::<u32>()?;
        let mut filling = Filling {
            stage: buffers.stage.write()?,
            decodes: buffers.decodes.write()?,
            pending: &mut state.pending,
            batch: Batch { first, id: arena.chunks.next_batch(), ..Batch::default() },
        };
        filling.pending.clear();
        control[places.ops..places.pool].copy_from_slice(job.ops);
        control[places.pool..places.dead].copy_from_slice(job.pool);
        if let Some(table) = plan.table {
            arena.touch_table(table);
        }
        let (width, mut dead) = (job.spec.ncols as usize * DESCRIPTOR, 0);
        for (i, granule) in job.granules[first..first + places.granules].iter().enumerate() {
            if granule.dead.is_some() && places.dead + dead + DEAD_WORDS > CONTROL {
                break;
            }
            if plan.table.is_none() {
                let row = &mut control[places.descriptors + i * width..][..width];
                match filling.granule(arena, job, granule, row) {
                    Ok(()) => {}
                    Err(Short::Room) => break,
                    Err(Short::Bytes) => return Err(Fault::of(Status::NeedBytes)),
                }
                if let Some(rows) = &mut plan.rows {
                    rows.items.extend_from_slice(row);
                }
            }
            let dead_at = granule.dead.map_or(SIFT_VK_DC_ALL_VALID, |rows| {
                control[places.dead + dead..][..DEAD_WORDS].copy_from_slice(rows);
                dead += DEAD_WORDS;
                (dead - DEAD_WORDS) as u32
            });
            control[HEADER + i * 4..][..4].copy_from_slice(&[granule.nrows, dead_at, granule.id, 0]);
            filling.batch.granules += 1;
        }
        let batch = &mut filling.batch;
        if batch.granules == 0 {
            return Ok(None);
        }
        if plan.table.is_some() {
            let bytes = |granules: usize| (granules * width * 4) as u64;
            batch.from_table = Some(piece(bytes(first), places.descriptors as u64 * 4, bytes(batch.granules)));
            batch.resident = (batch.granules * job.spec.ncols as usize) as u32;
        }
        control[..HEADER].copy_from_slice(&header(job, plan, &places, batch.granules));
        batch.stage_ms = start.elapsed().as_secs_f64() * 1000.0;
        state.batch = *batch;
        Ok(Some(state.batch))
    }
    /// Forgets the chunks of a batch that did not come through.
    pub(crate) fn abandon(&mut self, lane: usize) {
        if let Some(arena) = &mut self.arena
            && !self.lanes[lane].pending.is_empty()
        {
            self.lanes[lane].pending.drain(..).for_each(|key| arena.chunks.remove(&key));
            arena.chunks.count_eviction();
        }
    }
}
