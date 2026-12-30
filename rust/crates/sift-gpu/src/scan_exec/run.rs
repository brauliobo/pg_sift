//! Execution loops, chunk folding, and EXPLAIN formatting for [`GpuScanDriver`].

use super::*;

impl GpuScanDriver {
    fn count_run(&mut self, res: &GpuRangeRes) {
        self.run.resident += res.chunks_resident;
        self.run.uploaded += res.chunks_uploaded;
        self.run.batches += res.batches;
        self.run.bytes_up += res.bytes_uploaded;
        self.run.bytes_lz4 += res.bytes_lz4;
        for (dst, &src) in self.run.times.iter_mut().zip(&res.times) {
            *dst += src;
        }
    }

    fn fold_one_group<E, H: GpuScanHost<E>>(
        cfg: &GpuScanCfg,
        host: &mut H,
        key: Option<&[i64]>,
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
                let dec = decode_gpu_acc(
                    cfg.agg_kinds[mu],
                    [ws[3 * mu], ws[3 * mu + 1], ws[3 * mu + 2]],
                );
                *slot = GpuAccSlot {
                    n: dec.n,
                    v0: dec.v0,
                    v1: dec.v1,
                };
            } else {
                *slot = GpuAccSlot {
                    n: 0,
                    v0: distinct as u64,
                    v1: 0,
                };
            }
        }
        host.fold_group(key, nulls, &accs[..na], check_intr)
    }

    fn handle_chunk<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        mode: TakeMode,
        g0: u32,
        chunk: GpuChunkData<'_>,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<(), E> {
        match chunk {
            GpuChunkData::Retry {
                words,
                ngran,
                first_rec,
            } => {
                for i in 0..ngran {
                    let base = (i as usize) * SIFT_VK_RETRY_WORDS;
                    let mask = &words[base..base + SIFT_VK_RETRY_WORDS];
                    if retry_mask_nonzero(mask) {
                        host.record_retry(g0 + first_rec as u32 + i, mask)?;
                    }
                }
            }
            GpuChunkData::Cand { words, ncand } => {
                if mode == TakeMode::Cands
                    && let Some(buf) = cbuf.as_deref_mut()
                {
                    for i in 0..(ncand as usize) {
                        let (key, isnull, gran_idx, row) =
                            unpack_vk_cand_meta(words[2 * i], words[2 * i + 1]);
                        let (part_id, part_gen, granule) = host.locate_gran(gran_idx);
                        buf.push(GpuTopnCand {
                            key,
                            isnull,
                            part_id,
                            part_gen,
                            granule,
                            row,
                        });
                    }
                }
            }
            GpuChunkData::Acc {
                words,
                ngroups,
                rec_words,
                first_rec,
            } => match mode {
                TakeMode::Distinct => {
                    if self.job.nkeys > 0 {
                        let dst0 = first_rec as usize;
                        self.dcount[dst0..dst0 + words.len()].copy_from_slice(words);
                    }
                }
                TakeMode::Groups => {
                    if self.job.mode == SIFT_VK_UNGROUPED {
                        let d = if self.dist {
                            take_distinct_count(&mut self.dcount[0])
                        } else {
                            0
                        };
                        Self::fold_one_group(
                            &self.cfg,
                            host,
                            None,
                            0,
                            Some(&words[1..]),
                            d,
                            false,
                        )?;
                    } else if self.job.mode == 1 {
                        let stride = (1 + 3 * self.job.naggs) as usize;
                        let ngid = if self.main_job {
                            (words.len() / stride) as u32
                        } else {
                            self.dgroups
                        };
                        let dc = self.dist.then_some(self.dcount.as_mut_slice());
                        let cfg = &self.cfg;
                        fold_dense_groups(
                            self.job.nkeys,
                            self.job.naggs,
                            self.job.dense_kmin,
                            self.job.dense_span,
                            self.main_job,
                            first_rec as u32,
                            ngid,
                            Some(words),
                            dc,
                            |gid, key, nulls, w_off, distinct| {
                                let w = w_off.map(|o| &words[o..]);
                                Self::fold_one_group(
                                    cfg,
                                    host,
                                    Some(&key[..self.job.nkeys as usize]),
                                    nulls,
                                    w,
                                    distinct,
                                    (gid & 0xFFF) == 0,
                                )
                            },
                        )?;
                    } else {
                        let nk = self.job.nkeys as usize;
                        let rw = rec_words as usize;
                        for i in 0..ngroups {
                            let rec = &words[(i as usize) * rw..];
                            Self::fold_one_group(
                                &self.cfg,
                                host,
                                Some(&rec[..nk]),
                                rec[nk] as u64,
                                Some(&rec[nk + 2..]),
                                0,
                                (i & 0xFFF) == 0,
                            )?;
                        }
                    }
                }
                TakeMode::None | TakeMode::Cands => {}
            },
        }
        Ok(())
    }

    fn job_meta_mut(&mut self, which: u32) -> &mut GpuJobMeta {
        match which {
            JOB_DIST => &mut self.djob,
            JOB_PRIME => &mut self.prime,
            _ => &mut self.job,
        }
    }

    fn run_range<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: u32,
        g0: u32,
        gmax: u32,
        whole: bool,
        mode: TakeMode,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<(GpuRangeRes, Option<String>), E> {
        let ncols = self.plan.ncols;
        let first = g0 * ncols;
        let tables = self.job_meta_mut(which).tables;
        let _ = host.check_resident(tables, first, (gmax - g0) * ncols)?;
        let cap = if whole {
            GPU_LOCAL_BATCH_BYTES
        } else {
            self.caps.batch_bytes
        };
        let (_, _, wire_oh) = host.job_metrics(which, SIFT_VK_SHARED_ANY);
        let fixed = if !whole && self.caps.shared {
            wire_oh
        } else {
            0
        };
        let limit = cap.saturating_sub(fixed);
        let mut elide = true;
        let mut grown = false;
        loop {
            let mut deferred_chunks: Vec<OwnedChunk> = Vec::new();
            let (res, load_why) = host.run_job_range(
                which,
                g0,
                gmax,
                limit,
                elide,
                mode != TakeMode::None,
                &mut |chunk| {
                    deferred_chunks.push(OwnedChunk::from_borrowed(chunk));
                    Ok(())
                },
            )?;
            if res.status == VK_NEED_BYTES && elide {
                elide = false;
                continue;
            }
            let cur_mode = self.job_meta_mut(which).mode;
            let cur_fin = self.job_meta_mut(which).finish;
            if res.status == VK_OVERFLOW && cur_mode == SIFT_VK_HASH && !grown {
                let prev_est = self.job_meta_mut(which).est_groups;
                let larger_est = (prev_est.saturating_mul(8)).min(self.plan.rows.max(1024));
                self.job_meta_mut(which).est_groups = larger_est;
                let meta_copy = *self.job_meta_mut(which);
                host.sync_job(which, &meta_copy, 0, 0);
                let fits = cur_fin == SIFT_VK_FIN_GROUPS || self.in_envelope(host, which);
                if fits {
                    let (new_tables, _, _) = host.job_metrics(which, SIFT_VK_SHARED_ANY);
                    self.job_meta_mut(which).tables = new_tables;
                    let meta_copy2 = *self.job_meta_mut(which);
                    host.sync_job(which, &meta_copy2, 0, 0);
                    grown = true;
                    continue;
                }
                self.job_meta_mut(which).est_groups = prev_est;
                let meta_restore = *self.job_meta_mut(which);
                host.sync_job(which, &meta_restore, 0, 0);
            }
            for ch in deferred_chunks {
                self.handle_chunk(host, mode, g0, ch.as_borrowed(), cbuf)?;
            }
            return Ok((res, load_why));
        }
    }

    fn run_finish<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        res: &GpuRangeRes,
        load_why: Option<String>,
    ) -> Result<Option<String>, ProgErrDesc> {
        if res.status == VK_PROG_ERROR
            && res.has_err
            && let Some(pe) = program_error_desc(res.err_code)
        {
            return Err(pe);
        }
        if res.status == VK_PARTIAL {
            self.run.partial_jobs += 1;
        } else if res.status != VK_OK {
            let why = load_why
                .or_else(|| status_reason(res.status).map(String::from))
                .unwrap_or_else(|| host.conn_error());
            return Ok(Some(why));
        }
        self.count_run(res);
        Ok(None)
    }

    fn handle_empty_take<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        mode: TakeMode,
        res: &GpuRangeRes,
    ) -> Result<(), E> {
        if res.acc_words == 0 && res.ncand == 0 && mode == TakeMode::Distinct && self.job.nkeys == 0
        {
            self.dcount[0] = res.distinct as i64;
        }
        let _ = host;
        Ok(())
    }

    fn run_all<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: u32,
        g0_start: u32,
        mode: TakeMode,
        cbuf: &mut Option<&mut GpuCandBuffer>,
    ) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        let mut g0 = g0_start;
        loop {
            if g0 >= self.ghi {
                break;
            }
            let gmax = job_end(
                &self.plan.est_chunk,
                g0,
                self.ghi,
                self.granules_per_job,
                self.cache_limit,
            );
            let (res, load_why) = self.run_range(host, which, g0, gmax, false, mode, cbuf)?;
            match self.run_finish(host, &res, load_why) {
                Err(pe) => return Ok(Err(pe)),
                Ok(Some(why)) => return Ok(Ok(Some(why))),
                Ok(None) => {}
            }
            self.handle_empty_take(host, mode, &res)?;
            g0 = res.g1;
        }
        Ok(Ok(None))
    }

    fn run_whole<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        which: u32,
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
        let (res, load_why) = self.run_range(host, which, self.glo, self.ghi, true, mode, cbuf)?;
        match self.run_finish(host, &res, load_why) {
            Err(pe) => return Ok(Err(pe)),
            Ok(Some(why)) => return Ok(Ok(Some(why))),
            Ok(None) => {}
        }
        if res.g1 < self.ghi && res.status != VK_PARTIAL {
            return Ok(Ok(Some(
                "the chunks of the scan did not all stay on the device".into(),
            )));
        }
        self.handle_empty_take(host, mode, &res)?;
        if res.g1 < self.ghi {
            let saved_fin = self.job_meta_mut(which).finish;
            self.job_meta_mut(which).finish = SIFT_VK_FIN_GROUPS;
            let meta_copy = *self.job_meta_mut(which);
            host.sync_job(which, &meta_copy, 0, 0);
            let out = self.run_all(host, which, res.g1, mode, cbuf)?;
            self.job_meta_mut(which).finish = saved_fin;
            let meta_restore = *self.job_meta_mut(which);
            host.sync_job(which, &meta_restore, 0, 0);
            return Ok(out);
        }
        Ok(Ok(None))
    }

    fn run_aggs<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
    ) -> Result<Result<Option<String>, ProgErrDesc>, E> {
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
                let d = if self.dist {
                    take_distinct_count(&mut self.dcount[0])
                } else {
                    0
                };
                Self::fold_one_group(&self.cfg, host, None, 0, None, d, false)?;
            } else {
                let dc = self.dist.then_some(self.dcount.as_mut_slice());
                let cfg = &self.cfg;
                fold_dense_groups(
                    self.job.nkeys,
                    self.job.naggs,
                    self.job.dense_kmin,
                    self.job.dense_span,
                    false,
                    0,
                    self.dgroups,
                    None,
                    dc,
                    |gid, key, nulls, _, distinct| {
                        Self::fold_one_group(
                            cfg,
                            host,
                            Some(&key[..self.job.nkeys as usize]),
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

    fn run_units<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
    ) -> Result<Result<Option<String>, ProgErrDesc>, E> {
        if self.n_units == 0 {
            return self.run_aggs(host);
        }
        let finish = self.job.finish;
        for i in 0..self.n_units {
            let Some((skip, g0, g1, nops, npool, emit_err)) = host.emit_unit(i)? else {
                continue;
            };
            if skip {
                continue;
            }
            if !emit_err.is_empty() {
                return Ok(Ok(Some(emit_err)));
            }
            self.glo = g0;
            self.ghi = g1;
            self.job.nops = nops;
            self.job.npool = npool;
            self.job.finish = finish;
            host.sync_job(JOB_MAIN, &self.job, 0, 0);
            if !self.confirm_finish(host) {
                return Ok(Ok(Some(self.run.why.clone())));
            }
            if self.job.finish == SIFT_VK_FIN_TOPK {
                self.make_prime(host);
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
        let mut ok = self.setup(
            host,
            if self.cfg.gpu_built {
                translated_why
            } else {
                None
            },
        )?;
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
            self.decline(
                host,
                "the top-N candidates exceed the host memory budget".into(),
            );
            return Ok((GpuDriveOutcome::Finished, Vec::new()));
        }
        let mut ok = self.setup(
            host,
            if self.cfg.gpu_built {
                translated_why
            } else {
                None
            },
        )?;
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
        if ok
            && (cbuf.cands.len() as u32) < k
            && !nulls_first
            && self.plan.rows > cbuf.cands.len() as u64
        {
            ok = self.decline(
                host,
                "fewer rows than the LIMIT have a sort key, and the rows without one sort last"
                    .into(),
            );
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

enum OwnedChunk {
    Acc {
        words: Vec<i64>,
        ngroups: u32,
        rec_words: u32,
        first_rec: u64,
    },
    Cand {
        words: Vec<i64>,
        ncand: u32,
    },
    Retry {
        words: Vec<u64>,
        ngran: u32,
        first_rec: u64,
    },
}

impl OwnedChunk {
    fn from_borrowed(c: GpuChunkData<'_>) -> Self {
        match c {
            GpuChunkData::Acc {
                words,
                ngroups,
                rec_words,
                first_rec,
            } => Self::Acc {
                words: words.to_vec(),
                ngroups,
                rec_words,
                first_rec,
            },
            GpuChunkData::Cand { words, ncand } => Self::Cand {
                words: words.to_vec(),
                ncand,
            },
            GpuChunkData::Retry {
                words,
                ngran,
                first_rec,
            } => Self::Retry {
                words: words.to_vec(),
                ngran,
                first_rec,
            },
        }
    }

    fn as_borrowed(&self) -> GpuChunkData<'_> {
        match self {
            Self::Acc {
                words,
                ngroups,
                rec_words,
                first_rec,
            } => GpuChunkData::Acc {
                words,
                ngroups: *ngroups,
                rec_words: *rec_words,
                first_rec: *first_rec,
            },
            Self::Cand { words, ncand } => GpuChunkData::Cand {
                words,
                ncand: *ncand,
            },
            Self::Retry {
                words,
                ngran,
                first_rec,
            } => GpuChunkData::Retry {
                words,
                ngran: *ngran,
                first_rec: *first_rec,
            },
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
    let where_str = if run.shared {
        "shared worker"
    } else {
        "backend's own device"
    };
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
