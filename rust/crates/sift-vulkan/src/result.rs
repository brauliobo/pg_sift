//! The answer of a job: what the kernels left, read back and checked.
use crate::cache::sums_are_finite;
use crate::device::Gpu;
use crate::driver::{Plain, piece};
use crate::run::{COUNTERS, Run, STATE_ACCS};
use core::cmp::Ordering;
use sift_gpu::job::{Answer, Candidate, Fault, Granule, Job, Outcome, ProgramError, Status};
use sift_gpu::vk_consts::*;
use std::time::Instant;

/// The granules that a top N reads first, for the key that the rest must reach.
const SAMPLE: usize = 8;
/// How far a table may be filled beyond its limit by the workgroups that had not seen it yet.
const LOAD_SLACK: u64 = 1024;

/// Where the host finds the words of an answer.
#[derive(Clone, Copy, Debug, Default)]
enum Found {
    #[default]
    Nowhere,
    /// Behind the counters.
    State(usize),
    /// In the buffer for results, or in memory of its own for one that is longer.
    Out(usize),
    Long,
    /// The best candidates.
    Best,
}
/// An answer with data: all of it, or all but the rows in the first words of the retry masks.
#[derive(Clone, Copy, Debug, Default)]
struct Data {
    found: Found,
    retry_words: u32,
}
impl From<Found> for Data {
    fn from(found: Found) -> Self {
        Self { found, retry_words: 0 }
    }
}
fn overflow() -> Fault {
    Fault::of(Status::Overflow)
}
/// The order of a top N: that of the keys with NULL on its side, and equal ones as they are stored.
fn compare(a: Candidate, b: Candidate, descending: bool, nulls_first: bool) -> Ordering {
    let is_null = |candidate: Candidate| candidate[1] >> 62 & 1 != 0;
    let keys = match (is_null(a), is_null(b)) {
        (true, true) => Ordering::Equal,
        (false, false) if descending => b[0].cmp(&a[0]),
        (false, false) => a[0].cmp(&b[0]),
        (a, _) => {
            if a == nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
    };
    keys.then((a[1] as u64).cmp(&(b[1] as u64)))
}
/// The granules with some of all parts of the relation first.
fn sample_first<'a>(granules: &[Granule<'a>]) -> Vec<Granule<'a>> {
    let is_sampled = |i: usize| (0..SAMPLE).any(|s| s * granules.len() / SAMPLE == i);
    let (first, rest): (Vec<_>, Vec<_>) = granules.iter().enumerate().partition(|&(i, _)| is_sampled(i));
    first.into_iter().chain(rest).map(|(_, &granule)| granule).collect()
}
impl Gpu {
    /// Runs a job. `cancelled` is asked while the device works.
    pub fn run(&mut self, job: &Job<'_>, cancelled: &dyn Fn() -> bool) -> Outcome<'_> {
        let start = Instant::now();
        let mut answer = Answer::default();
        let mut ended = self.answer(job, cancelled, &mut answer);
        if ended.is_err() {
            (0..self.lanes.len()).for_each(|lane| self.abandon(lane));
        }
        self.tidy();
        if let (Ok(_), Some(status)) = (&ended, self.fail_next.take()) {
            self.device.give_up(status);
            ended = Err(Fault { status, why: "the device failed (injected)".into() });
        }
        answer.times.wall_ms = start.elapsed().as_secs_f64() * 1000.0;
        self.outcome(ended, answer).unwrap_or_else(|fault| Outcome {
            status: fault.status,
            why: fault.why,
            answer,
            accs: &[],
            candidates: &[],
            retry: &[],
        })
    }
    fn outcome(&self, ended: Result<Data, Fault>, answer: Answer) -> Result<Outcome<'_>, Fault> {
        let data = ended?;
        let retry = match data.retry_words {
            0 => &[],
            words => &self.state_host()?[STATE_ACCS as usize / 8..][..words as usize],
        };
        let candidates = match (data.found, &self.best) {
            (Found::Best, Some(best)) => best.items.as_slice(),
            _ => &[],
        };
        let status = if retry.is_empty() { Status::Ok } else { Status::Partial };
        Ok(Outcome { status, why: String::new(), answer, accs: self.words(data.found)?, candidates, retry })
    }
    fn state_host<T: Plain>(&self) -> Result<&[T], Fault> {
        self.buffers.state_host.as_ref().ok_or_else(|| Fault::failed("the device has no state"))?.read()
    }
    fn words(&self, found: Found) -> Result<&[i64], Fault> {
        Ok(match (found, &self.buffers.out_host, &self.long) {
            (Found::State(words), ..) => &self.state_host()?[COUNTERS..][..words],
            (Found::Out(words), Some(out), _) => &out.read()?[..words],
            (Found::Long, _, Some(long)) => &long.items,
            _ => &[],
        })
    }
    fn answer(&mut self, job: &Job<'_>, cancelled: &dyn Fn() -> bool, answer: &mut Answer) -> Result<Data, Fault> {
        if !self.is_usable() {
            let status = if self.device.is_lost() { Status::Lost } else { Status::Failed };
            return Err(Fault { status, why: "the device does not answer any more".into() });
        }
        self.settle()?;
        (self.long, self.best) = (None, None);
        self.revive()?;
        if let Some(arena) = &mut self.arena {
            arena.chunks.all_done();
            arena.drop_stale_tables();
        }
        if job.spec.mode != SIFT_VK_TOPN || job.granules.len() <= SAMPLE {
            return self.plan_and_run(job, cancelled, answer);
        }
        let _charge = self.host_bytes(&job.spec, size_of_val(job.granules) as u64);
        let _charge = _charge.ok_or_else(|| Fault::failed("the granules exceed the host memory budget"))?;
        let mut sampled = Job { granules: &sample_first(job.granules), ..*job };
        sampled.spec.tab.strided = 1;
        self.plan_and_run(&sampled, cancelled, answer)
    }
    fn plan_and_run(
        &mut self,
        job: &Job<'_>,
        cancelled: &dyn Fn() -> bool,
        answer: &mut Answer,
    ) -> Result<Data, Fault> {
        let plan = self.plan(job)?;
        (answer.is_fast, answer.found_table) = (plan.shape.is_some(), plan.table.is_some());
        answer.times.compile_ms = plan.compile_ms;
        self.hold(job)?;
        let mut run = Run::new(job, plan, cancelled, answer);
        let data = if job.spec.mode == SIFT_VK_TOPN {
            self.top(&mut run)?
        } else {
            self.scan(&mut run, 0, job.granules.len())?;
            self.collect(&mut run)?
        };
        let is_whole = data.retry_words == 0;
        let words = if matches!(data.found, Found::Best) { &[] } else { self.words(data.found)? };
        if !sums_are_finite(&job.spec, run.answer.group_words, words) {
            return Err(Fault { status: Status::NotFinite, why: "a sum of floats is not finite".into() });
        }
        if is_whole {
            self.keep_table(&run)?;
        }
        Ok(data)
    }
    /// Keeps the chunks that the caller did not bring until the job is done.
    fn hold(&mut self, job: &Job<'_>) -> Result<(), Fault> {
        let arena = self.arena.as_mut().ok_or_else(|| Fault::failed("the device has no cache"))?;
        let columns = 0..job.spec.ncols as usize;
        let mut chunks = job.granules.iter().flat_map(|g| columns.clone().filter_map(|c| job.chunk(g, c)));
        let is_here = chunks.all(|chunk| chunk.bytes.is_some() || arena.chunks.hold(&chunk.key));
        if is_here { Ok(()) } else { Err(Fault::of(Status::NeedBytes)) }
    }
    fn counter(&self, which: usize) -> Result<u64, Fault> {
        Ok(self.state_host::<u64>()?[which])
    }
    /// Reads `words` words of the results.
    fn read_out(&mut self, run: &Run<'_>, words: usize) -> Result<Found, Fault> {
        let missing = || Fault::failed("the device has no results");
        let bytes = words as u64 * 8;
        let room = self.buffers.out_host.as_ref().ok_or_else(missing)?.bytes();
        let mut long = match bytes {
            0 => return Ok(Found::Nowhere),
            bytes if bytes <= room => None,
            _ => Some(self.host_vec(&run.job.spec, words, "the device result")?),
        };
        for start in (0..bytes).step_by(room as usize) {
            let part = piece(start, 0, room.min(bytes - start));
            self.run_once(run.cancelled, |commands, buffers, _| {
                if let Some((out, host)) = buffers.results() {
                    commands.copy(out, host, &[part]);
                }
            })?;
            if let Some(long) = &mut long {
                let host = self.buffers.out_host.as_ref().ok_or_else(missing)?;
                long.items.extend_from_slice(&host.read()?[..part.size as usize / 8]);
            }
        }
        let found = if long.is_some() { Found::Long } else { Found::Out(words) };
        self.long = long;
        Ok(found)
    }
    /// Fails with the first row on which the program of the job does.
    fn check_program(&self, run: &mut Run<'_>) -> Result<(), Fault> {
        let error = self.counter(SIFT_VK_RES_ERR)?;
        if error == i64::MAX as u64 {
            return Ok(());
        }
        run.answer.error = ProgramError {
            granule: (error >> 40) as u32,
            row: (error >> 24 & 0xFFFF) as u32,
            action: (error >> 16 & 0xFF) as u32,
            code: (error & 0xFFFF) as u32,
        };
        Err(Fault::of(Status::ProgramError))
    }
    /// Reads the groups that a scan left.
    fn collect(&mut self, run: &mut Run<'_>) -> Result<Data, Fault> {
        self.check_program(run)?;
        let mut is_full = self.counter(SIFT_VK_RES_OVF)? != 0;
        // A single workgroup removes inter-worker waits on a software device.
        if is_full
            && self.caps.software
            && run.job.spec.mode == SIFT_VK_HASH
            && run.plan.sizes.needs_serial_probe(self.counter(SIFT_VK_RES_HTUSED)?, run.plan.retry_words)
        {
            run.workgroups = 1;
            self.scan(run, 0, run.job.granules.len())?;
            self.check_program(run)?;
            is_full = self.counter(SIFT_VK_RES_OVF)? != 0;
        }
        let (spec, sizes) = (&run.job.spec, run.plan.sizes);
        match (spec.mode, spec.finish) {
            (SIFT_VK_UNGROUPED | SIFT_VK_DENSE, _) => {
                run.answer.groups = if spec.mode == SIFT_VK_DENSE { sizes.groups } else { 1 };
                Ok(Found::State(run.plan.acc_words as usize).into())
            }
            (SIFT_VK_HASH, SIFT_VK_FIN_GROUPS) => self.groups(run, is_full),
            (SIFT_VK_HASH, SIFT_VK_FIN_TOPK) => match self.best_groups(run, is_full) {
                Err(fault) if fault.status == Status::Overflow => self.groups(run, is_full),
                best => Ok(best?.into()),
            },
            (SIFT_VK_HASH, finish) => {
                self.check_load(run, is_full)?;
                if finish == SIFT_VK_FIN_COUNT {
                    run.answer.distinct = self.counter(SIFT_VK_RES_NCOMP)?;
                    return Ok(Data::default());
                }
                run.answer.groups = sizes.groups;
                Ok(self.read_out(run, sizes.groups as usize)?.into())
            }
            _ => Err(Fault::failed("a top N has no groups")),
        }
    }
    fn check_load(&self, run: &Run<'_>, is_full: bool) -> Result<(), Fault> {
        let most = u64::from(run.plan.sizes.ht_maxload) + LOAD_SLACK;
        if is_full || self.counter(SIFT_VK_RES_HTUSED)? > most { Err(overflow()) } else { Ok(()) }
    }
    fn read_groups(&mut self, run: &mut Run<'_>, groups: u64) -> Result<Found, Fault> {
        run.answer.group_words = run.plan.group_words();
        run.answer.groups = groups as u32;
        self.read_out(run, groups as usize * run.plan.group_words() as usize)
    }
    fn best_groups(&mut self, run: &mut Run<'_>, is_full: bool) -> Result<Found, Fault> {
        self.check_load(run, is_full)?;
        self.step_topk(run)?;
        let groups = self.counter(SIFT_VK_RES_NCAND)?;
        if groups > u64::from(run.plan.sizes.cand_cap) {
            return Err(overflow());
        }
        self.read_groups(run, groups)
    }
    /// Every group of the hash table, and with a full one the rows that found no place.
    fn groups(&mut self, run: &mut Run<'_>, is_full: bool) -> Result<Data, Fault> {
        let retry_words = run.plan.retry_words;
        if is_full && retry_words == 0 {
            return Err(overflow());
        }
        if run.job.spec.finish == SIFT_VK_FIN_TOPK {
            self.step_compact(run)?;
        }
        let groups = self.counter(SIFT_VK_RES_NCOMP)?;
        let found = self.read_groups(run, groups)?;
        if !is_full {
            return Ok(found.into());
        }
        self.run_once(run.cancelled, |commands, buffers, _| {
            if let Some((state, host)) = buffers.states() {
                commands.copy(state, host, &[piece(STATE_ACCS, STATE_ACCS, u64::from(retry_words) * 8)]);
            }
        })?;
        Ok(Data { found, retry_words })
    }
    /// The candidates of a scan of a top N, not in order.
    fn candidates(&mut self, run: &mut Run<'_>) -> Result<Vec<Candidate>, Fault> {
        self.check_program(run)?;
        let count = self.counter(SIFT_VK_RES_NCAND)?;
        if count > u64::from(run.plan.sizes.cand_cap) {
            return Err(overflow());
        }
        let found = self.read_out(run, count as usize * 2)?;
        let (candidates, _) = self.words(found)?.as_chunks::<2>();
        Ok(candidates.to_vec())
    }
    /// The first rows of the order: those of a sample give the key that the others must reach.
    fn top(&mut self, run: &mut Run<'_>) -> Result<Data, Fault> {
        let (spec, granules) = (run.job.spec, run.job.granules.len());
        let (rows, order) =
            (spec.topn_k as usize, |a: &Candidate, b: &Candidate| compare(*a, *b, spec.topn_desc, spec.topn_nulls));
        let mut best = Vec::new();
        let mut from = 0;
        if granules > SAMPLE {
            from = SAMPLE;
            self.scan(run, 0, from)?;
            best = self.candidates(run)?;
            best.sort_unstable_by(order);
            best.truncate(rows);
            let last = best.get(rows.wrapping_sub(1)).filter(|last| last[1] >> 62 & 1 == 0);
            run.plan.threshold = last.map(|last| last[0]);
        }
        self.scan(run, from, granules)?;
        let mut rest = self.candidates(run)?;
        let mut all = self.host_vec(&spec, best.len() + rest.len(), "the list of the top-N candidates")?;
        all.items.append(&mut best);
        all.items.append(&mut rest);
        if all.items.len() > rows && rows > 0 {
            all.items.select_nth_unstable_by(rows - 1, order);
        }
        all.items.truncate(rows);
        all.items.sort_unstable_by(order);
        self.best = Some(all);
        Ok(Found::Best.into())
    }
}
