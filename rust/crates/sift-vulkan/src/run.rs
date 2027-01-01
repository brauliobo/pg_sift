//! A job on the device: its batches go through two lanes, one filled by the host while the other runs.
use crate::batch::{Batch, LaneReady, LaneState};
use crate::cache::table_bytes;
use crate::device::{Gpu, Need, Ready};
use crate::driver::{Buffer, COPY_FROM, COPY_TO, Commands, KERNEL, Place, piece};
use crate::kernels::{Fixed, Kernels};
use crate::plan::Plan;
use sift_gpu::job::{Answer, Fault, Job, Status};
use sift_gpu::vk_consts::*;

/// The bytes at which the parts of the state start: the counters, how each decode ended, and the accumulators.
pub(crate) const STATE_DECODED: u64 = SIFT_VK_RES_DEC_OFF as u64 * 8;
pub(crate) const STATE_ACCS: u64 = SIFT_VK_RES_ACC_OFF as u64 * 8;
/// The counters, which the host reads after each step.
pub(crate) const COUNTERS: usize = 8;
const COUNTER_BYTES: u64 = COUNTERS as u64 * 8;
const FINISH_COMPACT: u32 = 0;
const FINISH_COUNT: u32 = 1;
const FINISH_DENSE_COUNT: u32 = 2;
const TOPK_STATE: u64 = 8;
const TOPK_BINS: u64 = 256;
const TOPK_ROUNDS: u32 = 8;

/// A job while it runs.
pub(crate) struct Run<'a> {
    pub job: &'a Job<'a>,
    pub plan: Plan,
    pub cancelled: &'a dyn Fn() -> bool,
    pub answer: &'a mut Answer,
    pub workgroups: u32,
    /// The lane of the last batch, whose header the steps after it read.
    last: usize,
}
impl<'a> Run<'a> {
    pub fn new(job: &'a Job<'a>, plan: Plan, cancelled: &'a dyn Fn() -> bool, answer: &'a mut Answer) -> Self {
        Self { job, plan, cancelled, answer, workgroups: AGG_WGS_MAX, last: 0 }
    }
}
/// What the commands of a submission name.
pub(crate) struct Parts<'a> {
    cache: &'a Buffer,
    own: LaneReady<'a>,
    pub shared: Ready<'a>,
    pub kernels: &'a Kernels,
}
impl Parts<'_> {
    fn bind(&self, commands: &mut Commands<'_>) {
        let (cache, own, shared) = (self.cache, &self.own, &self.shared);
        commands.bind([
            cache,
            cache,
            cache,
            cache,
            own.work,
            own.work,
            own.work,
            own.decodes,
            own.control,
            shared.state,
            shared.table,
            shared.out,
        ]);
    }
}
/// The workgroups that visit a whole hash table.
fn table_groups(plan: &Plan) -> u32 {
    ((plan.sizes.ht_mask + 256) / 256).min(1024)
}
/// The accumulators before the first row.
fn write_start(job: &Job<'_>, plan: &Plan, words: &mut [i64]) {
    let words = &mut words[..SIFT_VK_RES_ACC_OFF as usize + plan.acc_words as usize];
    words.fill(0);
    words[SIFT_VK_RES_ERR] = i64::MAX;
    let groups = words[SIFT_VK_RES_ACC_OFF as usize..].chunks_exact_mut(1 + 3 * job.spec.naggs as usize);
    for group in groups {
        for (i, agg) in job.spec.agg[..job.spec.naggs as usize].iter().enumerate() {
            group[1 + 3 * i] = match agg.kind {
                SIFT_VK_AK_MIN | SIFT_VK_AK_MIN_F => i64::MAX,
                SIFT_VK_AK_MAX | SIFT_VK_AK_MAX_F => i64::MIN,
                _ => 0,
            };
        }
    }
}
impl Gpu {
    /// Hands a filled batch to the device.
    fn send(&mut self, run: &mut Run<'_>, at: usize, batch: Batch, first: bool, last: bool) -> Result<(), Fault> {
        let (job, plan) = (run.job, &run.plan);
        let arena = self.arena.as_ref().ok_or_else(|| Fault::failed("the device has no cache"))?;
        let LaneState { lane, buffers, .. } = &mut self.lanes[at];
        let mut parts = Parts {
            cache: &arena.buffer,
            own: buffers.ready(&self.device, &self.ledger)?,
            shared: self.buffers.ready(&self.device, &self.ledger, plan.need())?,
            kernels: &self.kernels,
        };
        let (kernels, is_hash) = (parts.kernels, job.spec.mode == SIFT_VK_HASH);
        let decodes = u64::from(batch.decodes) * 8;
        let table = plan.table.zip(batch.from_table);
        lane.submit(|c| {
            let Parts { own, shared, .. } = &mut parts;
            if batch.staged > 0 {
                c.upload(own.stage, own.work, batch.staged);
            }
            if first {
                c.copy(shared.start, shared.state, &[piece(0, 0, STATE_ACCS + u64::from(plan.acc_words) * 8)]);
                if is_hash {
                    c.fill(shared.table, 0, plan.sizes.ht_bytes, 0);
                }
                if plan.retry_words != 0 {
                    c.fill(shared.state, STATE_ACCS, u64::from(plan.retry_words) * 8, 0);
                }
                c.barrier(COPY_TO, COPY_TO);
            } else {
                c.barrier(KERNEL | COPY_FROM, COPY_TO);
            }
            if decodes > 0 {
                c.fill(shared.state, STATE_DECODED, decodes, 0);
            }
            if let Some((table, descriptors)) = table {
                c.copy(&arena.tables[table].buffer, own.control, &[descriptors]);
            }
            c.barrier(COPY_TO, KERNEL);
            c.stamp(0);
            parts.bind(c);
            let Parts { own, shared, .. } = &mut parts;
            if decodes > 0 {
                let words = [batch.decodes, ((UP_CAP + UNW_CAP) / 8) as u32, (SIFT_VK_DEC_SCR_BYTES / 8) as u32, 0];
                c.dispatch(kernels.fixed(Fixed::Unpack), batch.decodes, words);
                c.barrier(KERNEL, KERNEL);
                c.dispatch(kernels.fixed(Fixed::Decode), batch.decodes.min(DEC_WGS), words);
                c.barrier(KERNEL, KERNEL);
            }
            c.stamp(1);
            let words = [u32::from(plan.retry_words != 0), batch.first as u32, 0, 0];
            c.dispatch(kernels.get(plan.kernel), (batch.granules as u32).min(run.workgroups), words);
            c.stamp(2);
            c.barrier(KERNEL, KERNEL | COPY_FROM);
            if decodes > 0 {
                c.copy(shared.state, own.decoded, &[piece(STATE_DECODED, 0, decodes)]);
            }
            if last {
                if is_hash && job.spec.finish != SIFT_VK_FIN_TOPK {
                    let mode = match job.spec.finish {
                        SIFT_VK_FIN_GROUPS => FINISH_COMPACT,
                        SIFT_VK_FIN_COUNT => FINISH_COUNT,
                        _ => FINISH_DENSE_COUNT,
                    };
                    if mode == FINISH_DENSE_COUNT {
                        c.fill(shared.out, 0, u64::from(plan.sizes.groups) * 8, 0);
                        c.barrier(COPY_TO, KERNEL);
                    }
                    let words = [mode, job.spec.nkeys - 1, 0, 0];
                    c.dispatch(kernels.fixed(Fixed::Compact), table_groups(plan), words);
                    c.barrier(KERNEL, COPY_FROM);
                }
                c.copy(shared.state, shared.state_host, &[piece(0, 0, COUNTER_BYTES)]);
                if plan.acc_words != 0 {
                    let accs = piece(STATE_ACCS, COUNTER_BYTES, u64::from(plan.acc_words) * 8);
                    c.copy(shared.state, shared.state_host, &[accs]);
                }
            }
            c.stamp(3);
        })?;
        if last {
            run.last = at;
        }
        Ok(())
    }
    /// Waits for the batch of a lane, if one runs, and takes note of what it did.
    fn finish(&mut self, run: &mut Run<'_>, at: usize) -> Result<(), Fault> {
        if !self.lanes[at].lane.is_running() {
            return Ok(());
        }
        let period = f64::from(self.device.adapter().properties.limits.timestampPeriod) / 1e6;
        let state = &mut self.lanes[at];
        state.lane.wait(run.cancelled)?;
        let (batch, answer) = (state.batch, &mut *run.answer);
        if let Some(arena) = &mut self.arena {
            arena.chunks.batch_done(batch.id);
        }
        answer.batches += 1;
        answer.chunks_resident += batch.resident;
        answer.chunks_uploaded += batch.decodes;
        answer.bytes_uploaded += batch.bytes_uploaded;
        answer.bytes_lz4 += batch.bytes_lz4;
        answer.times.stage_ms += batch.stage_ms;
        if let Some([start, decoded, computed, _]) = state.lane.stamps() {
            answer.times.decode_ms += decoded.wrapping_sub(start) as f64 * period;
            answer.times.kernel_ms += computed.wrapping_sub(decoded) as f64 * period;
        }
        let decoded = state.buffers.ready(&self.device, &self.ledger)?.decoded.read::<i64>()?;
        if let Some(code) = decoded[..batch.decodes as usize].iter().find(|&&code| code != 0) {
            let why = format!("a chunk could not be decoded on the device (code {code})");
            return Err(Fault { status: Status::Decode, why });
        }
        state.pending.clear();
        Ok(())
    }
    /// Runs the granules from `first` to `end`.
    pub(crate) fn scan(&mut self, run: &mut Run<'_>, first: usize, end: usize) -> Result<(), Fault> {
        let shared = self.buffers.ready(&self.device, &self.ledger, run.plan.need())?;
        write_start(run.job, &run.plan, shared.start.write()?);
        let (mut at, mut left) = (0, first..end);
        while !left.is_empty() {
            self.finish(run, at)?;
            let batch = match self.fill(at, run.job, &mut run.plan, left.start, end)? {
                Some(batch) => Some(batch),
                None => {
                    self.finish(run, at ^ 1)?;
                    self.fill(at, run.job, &mut run.plan, left.start, end)?
                }
            };
            let batch = batch.ok_or_else(|| {
                Fault::failed("a granule of the job does not fit the cache or the staging area of the device")
            })?;
            let is_first = left.start == first;
            left.start += batch.granules;
            self.send(run, at, batch, is_first, left.is_empty())?;
            at ^= 1;
        }
        self.finish(run, at)?;
        self.finish(run, at ^ 1)
    }
    /// Runs `record` over the state that the last batch left, and brings the counters back.
    pub(crate) fn step(
        &mut self,
        run: &Run<'_>,
        need: Need,
        record: impl FnOnce(&mut Commands<'_>, &mut Parts<'_>),
    ) -> Result<(), Fault> {
        let arena = self.arena.as_ref().ok_or_else(|| Fault::failed("the device has no cache"))?;
        let LaneState { lane, buffers, .. } = &mut self.lanes[run.last];
        let mut parts = Parts {
            cache: &arena.buffer,
            own: buffers.ready(&self.device, &self.ledger)?,
            shared: self.buffers.ready(&self.device, &self.ledger, need)?,
            kernels: &self.kernels,
        };
        lane.submit(|c| {
            record(c, &mut parts);
            c.barrier(KERNEL, COPY_FROM);
            c.copy(parts.shared.state, parts.shared.state_host, &[piece(0, 0, COUNTER_BYTES)]);
        })?;
        lane.wait(run.cancelled)
    }
    /// Reads the best groups of the hash table by its order, with those that tie with the last of them.
    pub(crate) fn step_topk(&mut self, run: &Run<'_>) -> Result<(), Fault> {
        let (groups, columns) = (table_groups(&run.plan), run.job.spec.topk.ncomp);
        self.step(run, run.plan.need(), |c, parts| {
            c.fill(parts.shared.state, SIFT_VK_RES_NCAND as u64 * 8, 8, 0);
            c.fill(parts.shared.state, TOPK_STATE * 8, 10 * 8, 0);
            c.fill(parts.shared.out, 0, TOPK_BINS * 8, 0);
            c.barrier(COPY_TO, KERNEL);
            parts.bind(c);
            let kernel = parts.kernels.fixed(Fixed::TopK);
            c.dispatch(kernel, 1, [3, 0, 0, 0]);
            c.barrier(KERNEL, KERNEL);
            for (column, round) in (0..columns).flat_map(|column| (0..=TOPK_ROUNDS).map(move |round| (column, round))) {
                c.dispatch(kernel, groups, [0, column, round, 0]);
                c.barrier(KERNEL, KERNEL);
                c.dispatch(kernel, 1, [1, column, round, 0]);
                c.barrier(KERNEL, KERNEL);
            }
            c.dispatch(kernel, groups, [2, 0, 0, 0]);
        })
    }
    /// Moves every group of the hash table to the results.
    pub(crate) fn step_compact(&mut self, run: &Run<'_>) -> Result<(), Fault> {
        let all = u64::from(run.plan.sizes.ht_maxload) * u64::from(run.plan.group_words()) * 8;
        self.step(run, Need { out: all, ..run.plan.need() }, |c, parts| {
            c.fill(parts.shared.state, SIFT_VK_RES_NCOMP as u64 * 8, 8, 0);
            c.barrier(KERNEL | COPY_TO, KERNEL);
            parts.bind(c);
            c.dispatch(parts.kernels.fixed(Fixed::Compact), AGG_WGS_MAX, [FINISH_COMPACT, 0, 0, 0]);
        })
    }
    /// Keeps the descriptors of the job on the device for the next one like it.
    pub(crate) fn keep_table(&mut self, run: &Run<'_>) -> Result<(), Fault> {
        let Some(rows) = &run.plan.rows else {
            return Ok(());
        };
        let bytes = table_bytes(run.job.granules.len(), run.job.spec.ncols);
        let arena = self.arena.as_mut().ok_or_else(|| Fault::failed("the device has no cache"))?;
        if arena.chunks.evictions() != run.plan.evictions || rows.items.len() as u64 * 4 != bytes {
            return Ok(());
        }
        arena.make_table_room(&run.job.spec.tab, bytes);
        let kept = self.upload_table(&rows.items, bytes);
        match kept {
            Err(fault) if !self.is_usable() => Err(fault),
            Err(_) => Ok(()),
            Ok(table) => {
                if let Some(arena) = &mut self.arena {
                    arena.add_table(run.job, &rows.items, table);
                }
                Ok(())
            }
        }
    }
    fn upload_table(&mut self, rows: &[u32], bytes: u64) -> Result<Buffer, Fault> {
        let mut table = self.device.buffer(bytes, Place::Device, &self.ledger)?;
        let LaneState { lane, buffers, .. } = &mut self.lanes[0];
        let stage = buffers.ready(&self.device, &self.ledger)?.stage;
        stage.write::<u32>()?[..rows.len()].copy_from_slice(rows);
        lane.submit(|c| c.copy(stage, &mut table, &[piece(0, 0, bytes)]))?;
        lane.wait(&|| false)?;
        Ok(table)
    }
}
