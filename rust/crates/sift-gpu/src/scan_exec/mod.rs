//! Safe Rust GPU scan orchestration & routing driver (`src/agg/gpu/scan.c`).
//!
//! Owns the full GPU execution state machine: pre-checks, kernel selection,
//! `COUNT(DISTINCT)` / `FIN_TOPK` / `TOPN` finish planning, CPU-vs-GPU cost
//! arbitration, range batching with `NEED_BYTES`/`OVERFLOW` retries, `PARTIAL`
//! continuation, multi-unit dictionary iteration, dense/hash/distinct/candidate
//! result folding, and EXPLAIN text formatting.

mod run;

use crate::cost::{SIFT_GPU_MARGIN, SIFT_GPU_PCIE_DEFAULT_GBPS};
use crate::scan_plan::{
    ChooseAggKernelArgs, GpuCandBuffer, GpuTopnCand, all_chunks_resident, check_keys_out_of_range,
    choose_agg_kernel, decode_gpu_acc, estimate_distinct_pairs, fold_dense_groups, gpu_host_budget,
    hash_table_bytes, job_cache_bytes, job_end, kernel_label, plan_dense_groups, resident_share,
    retry_mask_nonzero, status_reason, take_distinct_count, unpack_vk_cand_meta,
};
use crate::vk_types::{SIFT_VK_RETRY_WORDS, SIFT_VK_SHARED_ANY, vk_dense_groups};

pub(crate) const SIFT_VK_UNGROUPED: u32 = 0;
pub(crate) const SIFT_VK_HASH: u32 = 2;
pub const SIFT_VK_TOPN: u32 = 3;

pub(crate) const SIFT_VK_FIN_GROUPS: u32 = 0;
pub(crate) const SIFT_VK_FIN_COUNT: u32 = 1;
pub(crate) const SIFT_VK_FIN_DENSE_COUNT: u32 = 2;
pub(crate) const SIFT_VK_FIN_TOPK: u32 = 3;

pub const GPU_MODE_OFF: i32 = 0;
pub const GPU_MODE_AUTO: i32 = 1;
pub const GPU_MODE_ON: i32 = 2;

pub(crate) const CACHE_USE: f64 = 0.75;
pub(crate) const GRANULES_PER_JOB_SHARED: u32 = 16_384;
pub(crate) const GRANULES_PER_JOB_LOCAL: u32 = 16_384;
pub(crate) const TOPK_MAX: u32 = 1_024;
pub(crate) const GPU_LOCAL_BATCH_BYTES: u64 = 16 << 20;

pub const VK_OK: u32 = 0;
pub(crate) const VK_OVERFLOW: u32 = 5;
pub const VK_PROG_ERROR: u32 = 6;
pub const VK_NEED_BYTES: u32 = 7;
pub(crate) const VK_PARTIAL: u32 = 10;

pub const RES_PART_ACC: u32 = 0;
pub const RES_PART_CAND: u32 = 1;
pub const RES_PART_RETRY: u32 = 2;

pub(crate) const JOB_MAIN: u32 = 0;
pub(crate) const JOB_DIST: u32 = 1;
pub(crate) const JOB_PRIME: u32 = 2;

/// Static program error descriptor (`raise_program_error` in `scan.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProgErrDesc {
    pub sqlstate: u32,
    pub msg: &'static str,
}

/// Maps `SiftVkProgErr` code to PostgreSQL SQLSTATE tag + exact message.
/// SQLSTATE tags: 1 = NUMERIC_VALUE_OUT_OF_RANGE, 2 = DIVISION_BY_ZERO, 3 = DATETIME_VALUE_OUT_OF_RANGE.
pub const fn program_error_desc(code: u32) -> Option<ProgErrDesc> {
    match code {
        1 => Some(ProgErrDesc {
            sqlstate: 1,
            msg: "integer out of range",
        }),
        2 => Some(ProgErrDesc {
            sqlstate: 1,
            msg: "bigint out of range",
        }),
        3 => Some(ProgErrDesc {
            sqlstate: 2,
            msg: "division by zero",
        }),
        4 => Some(ProgErrDesc {
            sqlstate: 1,
            msg: "value out of range: overflow",
        }),
        5 => Some(ProgErrDesc {
            sqlstate: 1,
            msg: "value out of range: underflow",
        }),
        8 => Some(ProgErrDesc {
            sqlstate: 3,
            msg: "timestamp out of range",
        }),
        9 => Some(ProgErrDesc {
            sqlstate: 3,
            msg: "date out of range for timestamp",
        }),
        _ => None,
    }
}

/// Query + GUC configuration snapshot for one GPU scan attempt.
#[derive(Clone, Debug)]
pub struct GpuScanCfg {
    pub gpu_built: bool,
    pub gpu_mode: i32,
    pub min_rows: i32,
    pub cache_mb: i32,
    pub work_mem_kb: i32,
    pub live_rows: f64,
    pub est_groups: f64,
    pub topk_k: u32,
    pub has_spec: bool,
    pub spec_naggs: usize,
    pub key_slots: Vec<i32>,
    pub amap: Vec<i32>,
    pub agg_kinds: Vec<u32>,
    pub dist_slot: i32,
    pub dist_reg: u8,
    pub bin_slots: Vec<i32>,
    pub affine: bool,
    pub aff_slot: i32,
    pub aff_lo: i64,
    pub aff_hi: i64,
    pub job_nkeys: u32,
    pub job_naggs: u32,
    pub job_nops: u32,
    pub job_npool: u32,
}

/// Plan summary returned by host `open_plan`.
#[derive(Clone, Debug, Default)]
pub struct GpuPlanView {
    pub nparts: u32,
    pub ndevice: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub rows: u64,
    pub scan_rows: u64,
    pub dead_rows: u64,
    pub enc_bytes: u64,
    pub cpu_rest: bool,
    pub est_chunk: Vec<u32>,
    pub zmin: Vec<i64>,
    pub zmax: Vec<i64>,
    pub zrange: Vec<bool>,
    pub why: String,
}

/// Device capabilities returned by host `open_conn`.
#[derive(Clone, Debug, Default)]
pub struct GpuConnCaps {
    pub software: bool,
    pub shared: bool,
    pub rebar: bool,
    pub pcie_gbps: f64,
    pub cache_bytes: u64,
    pub table_bytes: u64,
    pub batch_bytes: u64,
    pub shared_bytes: u32,
    pub device_name: String,
}

/// Mirror of mutable job metadata synced between Rust driver and C `SiftVkJob`.
#[derive(Copy, Clone, Debug, Default)]
pub struct GpuJobMeta {
    pub mode: u32,
    pub finish: u32,
    pub partial: bool,
    pub nkeys: u32,
    pub naggs: u32,
    pub nops: u32,
    pub npool: u32,
    pub est_groups: u64,
    pub tables: u64,
    pub host_budget: u64,
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
}

/// Result summary from one `run_job_range` call.
#[derive(Copy, Clone, Debug, Default)]
pub struct GpuRangeRes {
    pub status: u32,
    pub g1: u32,
    pub has_err: bool,
    pub err_code: u32,
    pub acc_words: u32,
    pub ngroups: u32,
    pub rec_words: u32,
    pub ncand: u32,
    pub distinct: u64,
    pub chunks_resident: u32,
    pub chunks_uploaded: u32,
    pub batches: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub times: [f64; 6],
}

/// Decoded aggregate input matching `SiftAggAccIn` (non-text fields).
#[derive(Copy, Clone, Debug, Default)]
pub struct GpuAccSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
}

/// Accumulated run telemetry mirrored back to `SiftGpuRun`.
#[derive(Clone, Debug, Default)]
pub struct GpuRunStats {
    pub used: bool,
    pub why: String,
    pub warn_cpu_fallback: bool,
    pub cpu_ms: f64,
    pub gpu_ms: f64,
    pub kernel: u32,
    pub shared: bool,
    pub device: String,
    pub pcie_gbps: f64,
    pub rebar: bool,
    pub parts: u32,
    pub parts_all: u32,
    pub dead_rows: u64,
    pub granules: u32,
    pub resident: u32,
    pub uploaded: u32,
    pub batches: u32,
    pub partial_jobs: u32,
    pub bytes_up: u64,
    pub bytes_lz4: u64,
    pub times: [f64; 6],
}

/// Outcome of a GPU driver execution.
#[derive(Clone, Debug)]
pub enum GpuDriveOutcome {
    Finished,
    ProgramError(ProgErrDesc),
}

/// Outcome of `emit_unit`: `(skip, g0, g1, nops, npool, emit_err)`.
pub(crate) type EmitUnitInfo = (bool, u32, u32, u32, u32, String);

/// Streaming chunk payload handed to the driver during `run_job_range`.
#[derive(Debug)]
pub enum GpuChunkData<'a> {
    Acc {
        words: &'a [i64],
        ngroups: u32,
        rec_words: u32,
        first_rec: u64,
    },
    Cand {
        words: &'a [i64],
        ncand: u32,
    },
    Retry {
        words: &'a [u64],
        ngran: u32,
        first_rec: u64,
    },
}

/// Host callbacks required by [`GpuScanDriver`] (zero PG types in `sift-gpu`).
pub trait GpuScanHost<E> {
    fn open_plan(&mut self) -> Result<GpuPlanView, E>;
    fn free_plan(&mut self);
    fn open_units(&mut self) -> Result<(u32, u32, Option<String>), E>;
    fn units_rank(&mut self) -> bool;
    fn emit_unit(&mut self, unit_idx: u32) -> Result<Option<EmitUnitInfo>, E>;
    fn sync_job(&mut self, which: u32, meta: &GpuJobMeta, init_kind: u32, dist_reg: u8);
    fn job_metrics(&mut self, which: u32, shared_bytes: u32) -> (u64, bool, u64);
    fn cost_eval(
        &mut self,
        which: u32,
        fast: bool,
        pcie_gbps: f64,
        cold_share: f64,
        groups: f64,
        table_words: f64,
        dist_pairs: f64,
        njobs: u32,
    ) -> (f64, f64);
    fn open_conn(&mut self, allow_local: bool) -> Result<Result<GpuConnCaps, String>, E>;
    fn close_conn(&mut self);
    fn conn_error(&mut self) -> String;
    fn check_resident(&mut self, tables: u64, first: u32, n: u32) -> Result<Vec<u8>, E>;
    fn run_job_range(
        &mut self,
        which: u32,
        g0: u32,
        gmax: u32,
        limit: u64,
        elide: bool,
        has_take: bool,
        on_chunk: &mut dyn FnMut(GpuChunkData<'_>) -> Result<(), E>,
    ) -> Result<(GpuRangeRes, Option<String>), E>;
    fn fold_group(
        &mut self,
        key: Option<&[i64]>,
        nulls: u64,
        accs: &[GpuAccSlot],
        check_intr: bool,
    ) -> Result<(), E>;
    fn locate_gran(&mut self, gran_idx: u32) -> (u32, u64, u32);
    fn record_retry(&mut self, gran: u32, mask: &[u64]) -> Result<(), E>;
}

/// Complete safe-Rust GPU scan state machine (`Exec` in `src/agg/gpu/scan.c`).
#[derive(Debug)]
pub struct GpuScanDriver {
    pub cfg: GpuScanCfg,
    pub plan: GpuPlanView,
    pub run: GpuRunStats,
    pub job: GpuJobMeta,
    pub djob: GpuJobMeta,
    pub prime: GpuJobMeta,
    pub dist: bool,
    pub main_job: bool,
    pub dcount: Vec<i64>,
    pub dgroups: u32,
    pub cache_bytes: u64,
    pub tables: u64,
    pub n_units: u32,
    pub units_to_run: u32,
    pub glo: u32,
    pub ghi: u32,
    pub has_conn: bool,
    pub caps: GpuConnCaps,
    pub groups: f64,
    pub pairs: f64,
    pub granules_per_job: u32,
    pub cache_limit: u64,
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum TakeMode {
    None,
    Groups,
    Distinct,
    Cands,
}

impl GpuScanDriver {
    pub fn new(cfg: GpuScanCfg, initial_mode: u32) -> Self {
        let hb = gpu_host_budget(cfg.work_mem_kb);
        let job = GpuJobMeta {
            mode: initial_mode,
            nkeys: cfg.job_nkeys,
            naggs: cfg.job_naggs,
            nops: cfg.job_nops,
            npool: cfg.job_npool,
            host_budget: hb,
            ..GpuJobMeta::default()
        };
        let djob = GpuJobMeta {
            host_budget: hb,
            ..GpuJobMeta::default()
        };
        let prime = GpuJobMeta {
            host_budget: hb,
            ..GpuJobMeta::default()
        };
        Self {
            cfg,
            plan: GpuPlanView::default(),
            run: GpuRunStats::default(),
            job,
            djob,
            prime,
            dist: false,
            main_job: false,
            dcount: Vec::new(),
            dgroups: 0,
            cache_bytes: 0,
            tables: 0,
            n_units: 0,
            units_to_run: 0,
            glo: 0,
            ghi: 0,
            has_conn: false,
            caps: GpuConnCaps::default(),
            groups: 0.0,
            pairs: 0.0,
            granules_per_job: 0,
            cache_limit: 0,
        }
    }

    fn decline<E, H: GpuScanHost<E>>(&mut self, host: &mut H, msg: String) -> bool {
        self.run.why = msg;
        self.run.used = false;
        host.free_plan();
        false
    }

    fn make_prime<E, H: GpuScanHost<E>>(&mut self, host: &mut H) {
        self.prime = self.job;
        self.prime.mode = SIFT_VK_UNGROUPED;
        self.prime.nkeys = 0;
        self.prime.naggs = 1;
        self.prime.finish = SIFT_VK_FIN_GROUPS;
        host.sync_job(JOB_PRIME, &self.prime, 2, 0);
    }

    fn choose_kernel<E, H: GpuScanHost<E>>(&mut self, host: &mut H) {
        if self.job.mode == SIFT_VK_TOPN {
            return;
        }
        let ch = choose_agg_kernel(ChooseAggKernelArgs {
            nkeys: self.job.nkeys,
            key_slots: &self.cfg.key_slots,
            zrange: &self.plan.zrange,
            zmin: &self.plan.zmin,
            zmax: &self.plan.zmax,
            plan_rows: self.plan.rows,
            q_est_groups: self.cfg.est_groups,
            max_dense_groups: vk_dense_groups(self.job.naggs),
        });
        self.job.mode = ch.mode;
        self.groups = ch.groups;
        if ch.est_groups > 0 {
            self.job.est_groups = ch.est_groups;
        }
        if ch.mode == 1 {
            self.job.dense_kmin = ch.dense_kmin;
            self.job.dense_span = ch.dense_span;
        }
        host.sync_job(JOB_MAIN, &self.job, 0, 0);
    }

    fn choose_finish<E, H: GpuScanHost<E>>(&mut self, host: &mut H) -> Option<String> {
        let c = self.cfg.dist_slot;
        self.dist = c >= 0;
        self.main_job = self.job.naggs > 0;
        if !self.dist {
            if self.job.mode == SIFT_VK_HASH && self.cfg.topk_k > 0 && self.cfg.topk_k <= TOPK_MAX {
                self.job.finish = SIFT_VK_FIN_TOPK;
                host.sync_job(JOB_MAIN, &self.job, 3, 0);
                self.make_prime(host);
            }
            return None;
        }
        self.make_prime(host);
        self.djob = self.job;
        self.dgroups = if self.job.nkeys == 0 {
            1
        } else {
            let Some(dp) = plan_dense_groups(
                self.job.nkeys,
                &self.cfg.key_slots,
                &self.plan.zrange,
                &self.plan.zmin,
                &self.plan.zmax,
                vk_dense_groups(self.job.naggs),
            ) else {
                return Some(
                    "COUNT(DISTINCT) of the groups of keys that are not dense numbers".into(),
                );
            };
            self.djob.dense_kmin = dp.kmin;
            self.djob.dense_span = dp.span;
            dp.total
        };
        self.djob.mode = SIFT_VK_HASH;
        self.djob.naggs = 0;
        self.djob.nkeys += 1;
        self.djob.finish = if self.job.nkeys == 0 {
            SIFT_VK_FIN_COUNT
        } else {
            SIFT_VK_FIN_DENSE_COUNT
        };
        let cu = c as usize;
        let (pairs, est) = estimate_distinct_pairs(
            self.plan.rows,
            self.dgroups,
            self.plan.zrange[cu],
            self.plan.zmin[cu],
            self.plan.zmax[cu],
        );
        self.djob.est_groups = est;
        self.pairs = pairs as f64;
        if u64::from(self.dgroups) * 8 > self.job.host_budget {
            return Some("the COUNT(DISTINCT) counts exceed the host memory budget".into());
        }
        self.dcount = vec![0i64; self.dgroups as usize];
        host.sync_job(JOB_DIST, &self.djob, 1, self.cfg.dist_reg);
        None
    }

    fn set_tables<E, H: GpuScanHost<E>>(&mut self, host: &mut H) {
        let (mut t, _, _) = host.job_metrics(JOB_MAIN, SIFT_VK_SHARED_ANY);
        if self.dist {
            let (dt, _, _) = host.job_metrics(JOB_DIST, SIFT_VK_SHARED_ANY);
            t = t.max(dt);
        }
        self.tables = t;
        self.job.tables = t;
        self.djob.tables = t;
        self.prime.tables = t;
        host.sync_job(JOB_MAIN, &self.job, 0, 0);
        if self.dist {
            host.sync_job(JOB_DIST, &self.djob, 0, 0);
        }
        host.sync_job(JOB_PRIME, &self.prime, 0, 0);
    }

    fn device_ms<E, H: GpuScanHost<E>>(
        &self,
        host: &mut H,
        pcie_gbps: f64,
        cold_share: f64,
    ) -> (f64, f64) {
        let sb = if self.has_conn {
            self.caps.shared_bytes
        } else {
            SIFT_VK_SHARED_ANY
        };
        let (_, main_fast, _) = host.job_metrics(JOB_MAIN, sb);
        let main_tw = if self.job.mode == SIFT_VK_HASH {
            hash_table_bytes(self.job.est_groups, self.job.nkeys, self.job.naggs) as f64 / 8.0
        } else {
            0.0
        };
        let (cpu_ms, main_gpu_ms) = host.cost_eval(
            JOB_MAIN,
            main_fast,
            pcie_gbps,
            cold_share,
            self.groups,
            main_tw,
            if self.dist { self.pairs } else { 0.0 },
            self.units_to_run,
        );
        let mut gpu_ms = if self.main_job || !self.dist {
            main_gpu_ms
        } else {
            0.0
        };
        if self.dist {
            let (_, d_fast, _) = host.job_metrics(JOB_DIST, sb);
            let d_tw = if self.djob.mode == SIFT_VK_HASH {
                hash_table_bytes(self.djob.est_groups, self.djob.nkeys, self.djob.naggs) as f64
                    / 8.0
            } else {
                0.0
            };
            let (_, d_gpu) = host.cost_eval(
                JOB_DIST,
                d_fast,
                pcie_gbps,
                if self.main_job { 0.0 } else { cold_share },
                self.pairs,
                d_tw,
                0.0,
                self.units_to_run,
            );
            gpu_ms += d_gpu;
        }
        (cpu_ms, gpu_ms)
    }

    fn route<E, H: GpuScanHost<E>>(&mut self, host: &mut H) -> Result<bool, E> {
        let (cpu, best) = self.device_ms(host, SIFT_GPU_PCIE_DEFAULT_GBPS, 0.0);
        self.run.cpu_ms = cpu;
        self.run.gpu_ms = best;
        if self.cfg.gpu_mode == GPU_MODE_AUTO && best * SIFT_GPU_MARGIN >= cpu {
            return Ok(self.decline(
                host,
                format!(
                    "the CPU is cheaper: {cpu:.2} ms against at best {best:.2} ms on the device (it must win by {SIFT_GPU_MARGIN:.2}x)"
                ),
            ));
        }
        let caps = match host.open_conn(self.cfg.gpu_mode == GPU_MODE_ON)? {
            Ok(c) => c,
            Err(why) => return Ok(self.decline(host, format!("no usable Vulkan device ({why})"))),
        };
        self.has_conn = true;
        self.caps = caps;
        if self.caps.software && self.cfg.gpu_mode != GPU_MODE_ON {
            return Ok(self.decline(
                host,
                "the only device is a software renderer, which only sift.gpu = on uses".into(),
            ));
        }
        let n = u64::from(self.plan.ngran) * u64::from(self.plan.ncols);
        let res = host.check_resident(self.tables, 0, n as u32)?;
        let share = resident_share(&res);
        let pcie = if self.caps.pcie_gbps > 0.0 {
            self.caps.pcie_gbps
        } else {
            SIFT_GPU_PCIE_DEFAULT_GBPS
        };
        let (_, actual_gpu) = self.device_ms(host, pcie, 1.0 - share);
        self.run.gpu_ms = actual_gpu;
        if self.cfg.gpu_mode == GPU_MODE_AUTO && self.run.gpu_ms * SIFT_GPU_MARGIN >= cpu {
            return Ok(self.decline(
                host,
                format!(
                    "the CPU is cheaper: {cpu:.2} ms against {:.2} ms on the device with {:.0}% of the chunks on it (it must win by {SIFT_GPU_MARGIN:.2}x)",
                    self.run.gpu_ms,
                    share * 100.0
                ),
            ));
        }
        self.cache_bytes = if self.caps.cache_bytes > 0 {
            self.caps.cache_bytes
        } else {
            (self.cfg.cache_mb as u64) << 20
        };
        let jcb = job_cache_bytes(self.cache_bytes, self.tables, self.caps.table_bytes);
        self.cache_limit = (jcb as f64 * CACHE_USE) as u64;
        self.granules_per_job = if self.caps.shared {
            GRANULES_PER_JOB_SHARED
        } else {
            GRANULES_PER_JOB_LOCAL
        };
        self.run.shared = self.caps.shared;
        self.run.pcie_gbps = self.caps.pcie_gbps;
        self.run.rebar = self.caps.rebar;
        self.run.kernel = self.job.mode;
        self.run.device = self.caps.device_name.clone();
        Ok(true)
    }

    fn in_envelope<E, H: GpuScanHost<E>>(&self, host: &mut H, which: u32) -> bool {
        let (t, _, _) = host.job_metrics(which, SIFT_VK_SHARED_ANY);
        t <= self.caps.table_bytes
    }

    fn confirm_finish<E, H: GpuScanHost<E>>(&mut self, host: &mut H) -> bool {
        let whole = !self.plan.cpu_rest
            && job_end(
                &self.plan.est_chunk,
                self.glo,
                self.ghi,
                self.granules_per_job,
                self.cache_limit,
            ) >= self.ghi;
        if self.dist {
            if !whole {
                return self.decline(
                    host,
                    "COUNT(DISTINCT) needs every granule in one job and none of the rows left to the CPU".into(),
                );
            }
            if !self.in_envelope(host, JOB_DIST) {
                let need_mb =
                    hash_table_bytes(self.djob.est_groups, self.djob.nkeys, self.djob.naggs) >> 20;
                let room_mb = self.caps.table_bytes >> 20;
                return self.decline(
                    host,
                    format!(
                        "the {need_mb} MiB of pairs of COUNT(DISTINCT) would not fit the {room_mb} MiB that the device memory leaves besides its least cache"
                    ),
                );
            }
        } else if self.job.finish == SIFT_VK_FIN_TOPK
            && !(whole && self.in_envelope(host, JOB_MAIN))
        {
            self.job.finish = SIFT_VK_FIN_GROUPS;
            host.sync_job(JOB_MAIN, &self.job, 0, 0);
        }
        self.run.kernel = if self.dist && !self.main_job {
            SIFT_VK_HASH
        } else {
            self.job.mode
        };
        true
    }

    fn setup<E, H: GpuScanHost<E>>(
        &mut self,
        host: &mut H,
        translated_why: Option<&str>,
    ) -> Result<bool, E> {
        if !self.cfg.gpu_built {
            return Ok(self.decline(
                host,
                "this build has no Vulkan support (make VULKAN=1)".into(),
            ));
        }
        if let Some(why) = translated_why {
            return Ok(self.decline(host, why.to_string()));
        }
        if self.cfg.gpu_mode == GPU_MODE_AUTO && self.cfg.live_rows < f64::from(self.cfg.min_rows) {
            return Ok(self.decline(
                host,
                format!("fewer rows than sift.gpu_min_rows ({})", self.cfg.min_rows),
            ));
        }
        self.plan = host.open_plan()?;
        self.run.parts = self.plan.ndevice;
        self.run.parts_all = self.plan.nparts;
        self.run.dead_rows = self.plan.dead_rows;
        self.run.granules = self.plan.ngran;
        if self.plan.ndevice == 0 {
            let w = if self.plan.why.is_empty() {
                "the relation has none"
            } else {
                &self.plan.why
            };
            let msg = format!("no part can be read by the device: {w}");
            return Ok(self.decline(host, msg));
        }
        self.glo = 0;
        self.ghi = self.plan.ngran;
        let (nu, to_run, unit_err) = host.open_units()?;
        if let Some(why) = unit_err {
            return Ok(self.decline(host, why));
        }
        self.n_units = nu;
        self.units_to_run = to_run;
        if self.cfg.has_spec
            && let Some(why) = check_keys_out_of_range(
                &self.cfg.bin_slots,
                self.cfg.affine,
                self.cfg.aff_slot,
                self.cfg.aff_lo,
                self.cfg.aff_hi,
                &self.plan.zrange,
                &self.plan.zmin,
                &self.plan.zmax,
            )
        {
            return Ok(self.decline(host, why.into()));
        }
        self.choose_kernel(host);
        if self.cfg.has_spec
            && let Some(why) = self.choose_finish(host)
        {
            return Ok(self.decline(host, why));
        }
        if self.n_units > 1 && self.dist {
            return Ok(self.decline(
                host,
                "COUNT(DISTINCT) over the pieces the dictionaries of the parts cut the scan in"
                    .into(),
            ));
        }
        if self.job.finish == SIFT_VK_FIN_TOPK && !host.units_rank() {
            self.job.finish = SIFT_VK_FIN_GROUPS;
            host.sync_job(JOB_MAIN, &self.job, 0, 0);
        }
        self.job.partial = self.job.mode == SIFT_VK_HASH && !self.dist;
        host.sync_job(JOB_MAIN, &self.job, 0, 0);
        self.set_tables(host);
        if !self.route(host)? {
            return Ok(false);
        }
        Ok(!self.cfg.has_spec || (self.n_units > 0 && !self.dist) || self.confirm_finish(host))
    }
}

pub use run::format_gpu_explain;
