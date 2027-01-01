//! Execution loops, chunk folding, and EXPLAIN formatting for [`GpuScanDriver`].

use super::*;
use crate::job::Answer;
use crate::vk_consts::SiftVkTimes;

impl GpuScanDriver {
    fn count_run(&mut self, answer: &Answer) {
        self.run.resident += answer.chunks_resident;
        self.run.uploaded += answer.chunks_uploaded;
        self.run.batches += answer.batches;
        self.run.bytes_up += answer.bytes_uploaded;
        self.run.bytes_lz4 += answer.bytes_lz4;
        let SiftVkTimes { stage_ms, decode_ms, kernel_ms, readback_ms, wall_ms, compile_ms } = answer.times;
        let times = [stage_ms, decode_ms, kernel_ms, readback_ms, wall_ms, compile_ms];
        self.run.times.iter_mut().zip(times).for_each(|(sum, ms)| *sum += ms);
    }

    fn fold_one_group<E, H: GpuScanHost<E>>(
        cfg: &GpuScanCfg,
        host: &mut H,
        key: &[i64],
        nulls: u64,
        w: Option<&[i64]>,
        distinct: i64,
        check_intr: bool,
    ) -> Result<(), E> {
        let mut accs = [GpuAccSlot::default(); 32];
        let na = cfg.spec_naggs.min(32);
        for (a, slot) in accs.iter_mut().enumerate().take(na) {
            let m = cfg.amap[a];
            if m >= 0 {
                let mu = m as usize;
                let ws = w.unwrap_or(&[]);
                let dec = decode_gpu_acc(cfg.agg_kinds[mu], [ws[3 * mu], ws[3 * mu + 1], ws[3 * mu + 2]]);
                *slot = GpuAccSlot { n: dec.n, v0: dec.v0, v1: dec.v1 };
            } else {
                *slot = GpuAccSlot { n: 0, v0: distinct as u64, v1: 0 };
            }
        }
        host.fold_group(key, nulls, &accs[..na], check_intr)
    }

    /// Folds the answer of a job whose first granule is `g0`.
    fn take<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        mode: TakeMode,
        g0: u32,
        report: &Report,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<(), E> {
        if mode == TakeMode::None {
            return Ok(());
        }
        for (granule, mask) in (g0..).zip(report.retry()).filter(|(_, mask)| retry_mask_nonzero(mask)) {
            host.record_retry(granule, Box::new(mask));
        }
        let words = report.accs();
        match mode {
            TakeMode::Cands => {
                let Some(buf) = cbuf.as_deref_mut() else { return Ok(()) };
                for &[key, place] in report.candidates() {
                    let (key, isnull, gran_idx, row) = unpack_vk_cand_meta(key, place);
                    let (part_id, part_gen, granule) = host.locate_gran(gran_idx)?;
                    buf.push(GpuTopnCand { key, isnull, part_id, part_gen, granule, row });
                }
                Ok(())
            }
            TakeMode::Distinct if self.job.nkeys == 0 => {
                self.dcount[0] = report.answer.distinct as i64;
                Ok(())
            }
            TakeMode::Distinct => {
                self.dcount[..words.len()].copy_from_slice(words);
                Ok(())
            }
            TakeMode::Groups if !words.is_empty() => self.fold_groups(host, words, &report.answer),
            TakeMode::Groups | TakeMode::None => Ok(()),
        }
    }

    fn fold_groups<E, H: GpuScanHost<E>>(&mut self, host: &mut H, words: &[i64], answer: &Answer) -> Result<(), E> {
        if self.job.mode == SIFT_VK_UNGROUPED {
            let d = if self.dist { take_distinct_count(&mut self.dcount[0]) } else { 0 };
            return Self::fold_one_group(&self.cfg, host, &[], 0, Some(&words[1..]), d, false);
        }
        let cfg = &self.cfg;
        let nk = self.job.nkeys as usize;
        if self.job.mode == SIFT_VK_HASH {
            for (i, rec) in words.chunks_exact(answer.group_words as usize).enumerate() {
                let (key, nulls) = (&rec[..nk], rec[nk] as u64);
                Self::fold_one_group(cfg, host, key, nulls, Some(&rec[nk + 2..]), 0, i & 0xFFF == 0)?;
            }
            return Ok(());
        }
        let stride = (1 + 3 * self.job.naggs) as usize;
        let ngid = if self.main_job { (words.len() / stride) as u32 } else { self.dgroups };
        fold_dense_groups(
            self.job.nkeys,
            self.job.naggs,
            self.job.dense_kmin,
            self.job.dense_span,
            self.main_job,
            ngid,
            Some(words),
            self.dist.then_some(self.dcount.as_mut_slice()),
            |gid, key, nulls, w_off, distinct| {
                let w = w_off.map(|o| &words[o..]);
                Self::fold_one_group(cfg, host, &key[..nk], nulls, w, distinct, gid & 0xFFF == 0)
            },
        )
    }

    fn job_meta_mut(&mut self, which: GpuJobKind) -> &mut GpuJobMeta {
        match which {
            JOB_DIST => &mut self.djob,
            JOB_PRIME => &mut self.prime,
            JOB_MAIN => &mut self.job,
        }
    }

    fn run_range<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: GpuJobKind,
        g0: u32,
        gmax: u32,
        whole: bool,
        mode: TakeMode,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<(u32, Report), E> {
        let ncols = self.plan.ncols;
        let first = g0 * ncols;
        let tables = self.job_meta_mut(which).tables;
        let _ = host.check_resident(tables, first, (gmax - g0) * ncols)?;
        let cap = if whole { GPU_LOCAL_BATCH_BYTES } else { self.caps.batch_bytes };
        let job = *self.job_meta_mut(which);
        let fixed = if !whole && self.caps.shared { wire_job_overhead(job.nops, job.npool) } else { 0 };
        let limit = cap.saturating_sub(fixed);
        let mut elide = true;
        let mut grown = false;
        loop {
            let job = *self.job_meta_mut(which);
            let (g1, report) = host.run_job_range(which, &job, g0, gmax, limit, elide)?;
            if report.status == Status::NeedBytes && elide {
                elide = false;
                continue;
            }
            if report.status == Status::Overflow && job.mode == SIFT_VK_HASH && !grown {
                let est_groups = job.est_groups.saturating_mul(8).min(self.plan.rows.max(1024));
                let larger = GpuJobMeta { est_groups, ..job };
                if job.finish == SIFT_VK_FIN_GROUPS || self.in_envelope(&larger) {
                    *self.job_meta_mut(which) = GpuJobMeta { tables: larger.table_bytes(), ..larger };
                    grown = true;
                    continue;
                }
            }
            if report.status.has_data() {
                self.take(host, mode, g0, &report, cbuf)?;
            }
            return Ok((g1, report));
        }
    }

    /// Why the device did not run a job, if so.
    fn run_finish(&mut self, report: &Report) -> Result<Option<String>, ProgErrDesc> {
        if report.status == Status::ProgramError
            && let Some(error) = program_error_desc(report.answer.error.code)
        {
            return Err(error);
        }
        if !report.status.has_data() {
            return Ok(Some(status_reason(report.status).map_or_else(|| report.why.clone(), String::from)));
        }
        self.run.partial_jobs += u32::from(report.status == Status::Partial);
        self.count_run(&report.answer);
        Ok(None)
    }

    fn run_all<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: GpuJobKind,
        g0_start: u32,
        mode: TakeMode,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        let mut g0 = g0_start;
        loop {
            if g0 >= self.ghi {
                break;
            }
            let gmax = job_end(&self.plan.est_chunk, g0, self.ghi, self.granules_per_job, self.cache_limit);
            let (g1, report) = self.run_range(host, which, g0, gmax, false, mode, cbuf)?;
            match self.run_finish(&report) {
                Ok(None) => g0 = g1,
                ended => return Ok(ended),
            }
        }
        Ok(Ok(None))
    }

    fn run_whole<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: GpuJobKind,
        mode: TakeMode,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        if self.ghi == self.glo {
            return Ok(Ok(None));
        }
        let first = self.glo * self.plan.ncols;
        let n = (self.ghi - self.glo) * self.plan.ncols;
        let resident = host.check_resident(self.tables, first, n)?;
        if !all_chunks_resident(&resident) {
            match self.run_all(host, JOB_PRIME, self.glo, TakeMode::None, cbuf)? {
                Err(pe) => return Ok(Err(pe)),
                Ok(Some(why)) => return Ok(Ok(Some(why))),
                Ok(None) => {}
            }
        }
        let (g1, report) = self.run_range(host, which, self.glo, self.ghi, true, mode, cbuf)?;
        let ended = self.run_finish(&report);
        if !matches!(ended, Ok(None)) {
            return Ok(ended);
        }
        if g1 < self.ghi && report.status != Status::Partial {
            return Ok(Ok(Some("the chunks of the scan did not all stay on the device".into())));
        }
        if g1 < self.ghi {
            let finish = core::mem::replace(&mut self.job_meta_mut(which).finish, SIFT_VK_FIN_GROUPS);
            let out = self.run_all(host, which, g1, mode, cbuf)?;
            self.job_meta_mut(which).finish = finish;
            return Ok(out);
        }
        Ok(Ok(None))
    }

    fn run_aggs<E, H: GpuScanHost<E>>(&mut self, host: &mut H) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        let mut none_cbuf: Option<&mut GpuCandBuffer> = None;
        if self.dist {
            match self.run_whole(host, JOB_DIST, TakeMode::Distinct, &mut none_cbuf)? {
                Err(pe) => return Ok(Err(pe)),
                Ok(Some(why)) => return Ok(Ok(Some(why))),
                Ok(None) => {}
            }
        }
        if self.main_job {
            return if self.job.finish == SIFT_VK_FIN_TOPK {
                self.run_whole(host, JOB_MAIN, TakeMode::Groups, &mut none_cbuf)
            } else {
                self.run_all(host, JOB_MAIN, self.glo, TakeMode::Groups, &mut none_cbuf)
            };
        }
        if self.ghi > self.glo {
            if self.job.nkeys == 0 {
                let d = if self.dist { take_distinct_count(&mut self.dcount[0]) } else { 0 };
                Self::fold_one_group(&self.cfg, host, &[], 0, None, d, false)?;
            } else {
                let dc = self.dist.then_some(self.dcount.as_mut_slice());
                let cfg = &self.cfg;
                fold_dense_groups(
                    self.job.nkeys,
                    self.job.naggs,
                    self.job.dense_kmin,
                    self.job.dense_span,
                    false,
                    self.dgroups,
                    None,
                    dc,
                    |gid, key, nulls, _, distinct| {
                        Self::fold_one_group(
                            cfg,
                            host,
                            &key[..self.job.nkeys as usize],
                            nulls,
                            None,
                            distinct,
                            (gid & 0xFFF) == 0,
                        )
                    },
                )?;
            }
        }
        Ok(Ok(None))
    }

    fn run_units<E, H: GpuScanHost<E>>(&mut self, host: &mut H) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        if self.n_units == 0 {
            return self.run_aggs(host);
        }
        let finish = self.job.finish;
        for i in 0..self.n_units {
            let (g0, g1, nops, npool) = match host.emit_unit(i)? {
                GpuUnit::Empty => continue,
                GpuUnit::Refused(why) => return Ok(Ok(Some(why.into()))),
                GpuUnit::Granules { g0, g1, nops, npool } => (g0, g1, nops, npool),
            };
            (self.glo, self.ghi) = (g0, g1);
            self.job = GpuJobMeta { nops, npool, finish, ..self.job };
            if !self.confirm_finish(host) {
                return Ok(Ok(Some(self.run.why.clone())));
            }
            if self.job.finish == SIFT_VK_FIN_TOPK {
                self.make_prime();
            }
            match self.run_aggs(host)? {
                Err(pe) => return Ok(Err(pe)),
                Ok(Some(why)) => return Ok(Ok(Some(why))),
                Ok(None) => {}
            }
        }
        Ok(Ok(None))
    }

    /// Drives a full GPU aggregate scan (`sift_gpu_agg` in `src/agg/gpu/scan.c`).
    pub fn drive_agg<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        translated_why: Option<&str>,
    ) -> Result<GpuDriveOutcome, E> {
        let mut ok = self.setup(host, if self.cfg.gpu_built { translated_why } else { None })?;
        if ok {
            match self.run_units(host)? {
                Err(pe) => {
                    host.close_conn();
                    self.run.used = false;
                    return Ok(GpuDriveOutcome::ProgramError(pe));
                }
                Ok(Some(why)) => {
                    ok = false;
                    if why != self.run.why {
                        self.decline(host, why);
                    }
                    if self.cfg.gpu_mode == GPU_MODE_ON {
                        self.run.warn_cpu_fallback = true;
                    }
                }
                Ok(None) => {}
            }
        }
        host.close_conn();
        self.run.used = ok;
        Ok(GpuDriveOutcome::Finished)
    }

    /// Drives a full GPU Top-N scan (`sift_gpu_agg_topn` in `src/agg/gpu/scan.c`).
    pub fn drive_topn<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        k: u32,
        desc: bool,
        nulls_first: bool,
        prunable: bool,
        translated_why: Option<&str>,
    ) -> Result<(GpuDriveOutcome, Vec<GpuTopnCand>), E> {
        let mut cbuf = GpuCandBuffer::new(k, desc, nulls_first);
        if self.cfg.gpu_mode == GPU_MODE_OFF {
            return Ok((GpuDriveOutcome::Finished, Vec::new()));
        }
        if prunable {
            self.decline(host, "the zones prune this top-N on the CPU".into());
            return Ok((GpuDriveOutcome::Finished, Vec::new()));
        }
        if u64::from(k) * 32 > self.job.host_budget {
            self.decline(host, "the top-N candidates exceed the host memory budget".into());
            return Ok((GpuDriveOutcome::Finished, Vec::new()));
        }
        let mut ok = self.setup(host, if self.cfg.gpu_built { translated_why } else { None })?;
        if ok {
            let mut opt_buf = Some(&mut cbuf);
            match self.run_all(host, JOB_MAIN, self.glo, TakeMode::Cands, &mut opt_buf)? {
                Err(pe) => {
                    host.close_conn();
                    self.run.used = false;
                    return Ok((GpuDriveOutcome::ProgramError(pe), Vec::new()));
                }
                Ok(Some(why)) => {
                    ok = false;
                    if why != self.run.why {
                        self.decline(host, why);
                    }
                    if self.cfg.gpu_mode == GPU_MODE_ON {
                        self.run.warn_cpu_fallback = true;
                    }
                }
                Ok(None) => {}
            }
        }
        host.close_conn();
        if ok && (cbuf.cands.len() as u32) < k && !nulls_first && self.plan.rows > cbuf.cands.len() as u64 {
            ok = self
                .decline(host, "fewer rows than the LIMIT have a sort key, and the rows without one sort last".into());
        }
        self.run.used = ok;
        if ok {
            cbuf.finish();
            Ok((GpuDriveOutcome::Finished, cbuf.cands))
        } else {
            Ok((GpuDriveOutcome::Finished, Vec::new()))
        }
    }
}

/// Formats the EXPLAIN property lines for a `SiftGpuRun` (`sift_gpu_agg_explain`).
pub fn format_gpu_explain(run: &GpuRunStats, analyze: bool) -> Vec<(&'static str, String)> {
    if !run.used && run.why.is_empty() {
        return Vec::new();
    }
    if !run.used {
        return vec![("GPU", format!("not used ({})", run.why))];
    }
    let mut lines = Vec::with_capacity(4);
    let where_str = if run.shared { "shared worker" } else { "backend's own device" };
    lines.push((
        "GPU",
        format!(
            "{} ({where_str}), {} kernel; the CPU would take {:.2} ms, the device {:.2} ms",
            run.device,
            kernel_label(run.kernel),
            run.cpu_ms,
            run.gpu_ms
        ),
    ));
    lines.push((
        "GPU Storage Parts",
        format!(
            "{} of {} parts, {} granules, {} deleted rows masked",
            run.parts, run.parts_all, run.granules, run.dead_rows
        ),
    ));
    lines.push((
        "GPU Transfers",
        format!(
            "{} on the device, {} sent ({:.1} MB, {:.1} MB of them LZ4), {} batches",
            run.resident,
            run.uploaded,
            run.bytes_up as f64 / 1_048_576.0,
            run.bytes_lz4 as f64 / 1_048_576.0,
            run.batches
        ),
    ));
    if analyze {
        lines.push((
            "GPU Timing",
            format!(
                "stage {:.3} ms, decode {:.3} ms, kernel {:.3} ms, readback {:.3} ms (wall {:.3} ms, of it {:.3} ms making kernels)",
                run.times[0],
                run.times[1],
                run.times[2],
                run.times[3],
                run.times[4],
                run.times[5]
            ),
        ));
    }
    lines
}
