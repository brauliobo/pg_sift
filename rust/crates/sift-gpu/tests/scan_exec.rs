//! Unit tests for safe-Rust `sift_gpu::scan_exec::GpuScanDriver` & EXPLAIN formatting.

use sift_gpu::scan_exec::{
    EmitUnitInfo, GPU_MODE_AUTO, GPU_MODE_OFF, GPU_MODE_ON, GpuAccSlot, GpuChunkData, GpuConnCaps,
    GpuDriveOutcome, GpuJobMeta, GpuPlanView, GpuRangeRes, GpuRunStats, GpuScanCfg, GpuScanDriver,
    GpuScanHost, SIFT_VK_TOPN, VK_NEED_BYTES, VK_OK, VK_PROG_ERROR, format_gpu_explain,
    program_error_desc,
};

struct MockHost {
    plan: GpuPlanView,
    caps: GpuConnCaps,
    cpu_ms: f64,
    gpu_ms: f64,
    range_calls: u32,
    range_status: u32,
    err_code: u32,
    folded: Vec<(Option<Vec<i64>>, u64, Vec<GpuAccSlot>)>,
    freed_plan: bool,
    closed_conn: bool,
}

impl MockHost {
    fn new(cpu_ms: f64, gpu_ms: f64) -> Self {
        Self {
            plan: GpuPlanView {
                nparts: 2,
                ndevice: 2,
                ncols: 2,
                ngran: 2,
                rows: 1000,
                scan_rows: 1000,
                dead_rows: 3,
                enc_bytes: 4096,
                cpu_rest: false,
                est_chunk: vec![1024, 1024],
                zmin: vec![0, 0],
                zmax: vec![10, 100],
                zrange: vec![true, true],
                why: String::new(),
            },
            caps: GpuConnCaps {
                software: false,
                shared: true,
                rebar: true,
                pcie_gbps: 16.0,
                cache_bytes: 64 << 20,
                table_bytes: 32 << 20,
                batch_bytes: 4 << 20,
                shared_bytes: 32768,
                device_name: "TestGPU".into(),
            },
            cpu_ms,
            gpu_ms,
            range_calls: 0,
            range_status: VK_OK,
            err_code: 0,
            folded: Vec::new(),
            freed_plan: false,
            closed_conn: false,
        }
    }
}

impl GpuScanHost<()> for MockHost {
    fn open_plan(&mut self) -> Result<GpuPlanView, ()> {
        Ok(self.plan.clone())
    }
    fn free_plan(&mut self) {
        self.freed_plan = true;
    }
    fn open_units(&mut self) -> Result<(u32, u32, Option<String>), ()> {
        Ok((0, 0, None))
    }
    fn units_rank(&mut self) -> bool {
        true
    }
    fn emit_unit(&mut self, _unit_idx: u32) -> Result<Option<EmitUnitInfo>, ()> {
        Ok(None)
    }
    fn sync_job(&mut self, _which: u32, _meta: &GpuJobMeta, _init_kind: u32, _dist_reg: u8) {}
    fn job_metrics(&mut self, _which: u32, _shared_bytes: u32) -> (u64, bool, u64) {
        (4096, true, 128)
    }
    fn cost_eval(
        &mut self,
        _which: u32,
        _fast: bool,
        _pcie_gbps: f64,
        _cold_share: f64,
        _groups: f64,
        _table_words: f64,
        _dist_pairs: f64,
        _njobs: u32,
    ) -> (f64, f64) {
        (self.cpu_ms, self.gpu_ms)
    }
    fn open_conn(&mut self, _allow_local: bool) -> Result<Result<GpuConnCaps, String>, ()> {
        Ok(Ok(self.caps.clone()))
    }
    fn close_conn(&mut self) {
        self.closed_conn = true;
    }
    fn conn_error(&mut self) -> String {
        "conn fail".into()
    }
    fn check_resident(&mut self, _tables: u64, _first: u32, n: u32) -> Result<Vec<u8>, ()> {
        Ok(vec![1u8; n as usize])
    }
    fn run_job_range(
        &mut self,
        _which: u32,
        _g0: u32,
        gmax: u32,
        _limit: u64,
        elide: bool,
        has_take: bool,
        on_chunk: &mut dyn FnMut(GpuChunkData<'_>) -> Result<(), ()>,
    ) -> Result<(GpuRangeRes, Option<String>), ()> {
        self.range_calls += 1;
        if self.range_calls == 1 && self.range_status == VK_NEED_BYTES && elide {
            return Ok((
                GpuRangeRes {
                    status: VK_NEED_BYTES,
                    g1: gmax,
                    ..GpuRangeRes::default()
                },
                None,
            ));
        }
        if self.range_status == VK_PROG_ERROR {
            return Ok((
                GpuRangeRes {
                    status: VK_PROG_ERROR,
                    g1: gmax,
                    has_err: true,
                    err_code: self.err_code,
                    ..GpuRangeRes::default()
                },
                None,
            ));
        }
        if has_take {
            // Ungrouped 1 agg (count*): [rows=1000, n=1000, v0=0, v1=0]
            let words = [1000i64, 1000, 0, 0];
            on_chunk(GpuChunkData::Acc {
                words: &words,
                ngroups: 1,
                rec_words: 4,
                first_rec: 0,
            })?;
        }
        Ok((
            GpuRangeRes {
                status: VK_OK,
                g1: gmax,
                acc_words: 4,
                ngroups: 1,
                rec_words: 4,
                batches: 1,
                chunks_resident: 4,
                ..GpuRangeRes::default()
            },
            None,
        ))
    }
    fn fold_group(
        &mut self,
        key: Option<&[i64]>,
        nulls: u64,
        accs: &[GpuAccSlot],
        _check_intr: bool,
    ) -> Result<(), ()> {
        self.folded
            .push((key.map(|k| k.to_vec()), nulls, accs.to_vec()));
        Ok(())
    }
    fn locate_gran(&mut self, gran_idx: u32) -> (u32, u64, u32) {
        (1, 7, gran_idx)
    }
    fn record_retry(&mut self, _gran: u32, _mask: &[u64]) -> Result<(), ()> {
        Ok(())
    }
}

fn base_cfg(mode: i32) -> GpuScanCfg {
    GpuScanCfg {
        gpu_built: true,
        gpu_mode: mode,
        min_rows: 100,
        cache_mb: 64,
        work_mem_kb: 65536,
        live_rows: 1000.0,
        est_groups: 1.0,
        topk_k: 0,
        has_spec: true,
        spec_naggs: 1,
        key_slots: vec![],
        amap: vec![0],
        agg_kinds: vec![0],
        dist_slot: -1,
        dist_reg: 0,
        bin_slots: vec![],
        affine: false,
        aff_slot: -1,
        aff_lo: 0,
        aff_hi: 0,
        job_nkeys: 0,
        job_naggs: 1,
        job_nops: 1,
        job_npool: 0,
    }
}

#[test]
fn gpu_driver_cost_decline_and_happy_path_retry() {
    let mut host = MockHost::new(10.0, 9.0);
    let mut drv = GpuScanDriver::new(base_cfg(GPU_MODE_AUTO), 0);
    let out = drv.drive_agg(&mut host, None).unwrap();
    assert!(matches!(out, GpuDriveOutcome::Finished));
    assert!(!drv.run.used);
    assert!(host.freed_plan);
    assert!(drv.run.why.contains("the CPU is cheaper"));

    // Happy path with NEED_BYTES elide retry
    let mut host2 = MockHost::new(100.0, 10.0);
    host2.range_status = VK_NEED_BYTES;
    let mut drv2 = GpuScanDriver::new(base_cfg(GPU_MODE_AUTO), 0);
    let out2 = drv2.drive_agg(&mut host2, None).unwrap();
    assert!(matches!(out2, GpuDriveOutcome::Finished));
    assert!(drv2.run.used);
    assert_eq!(host2.range_calls, 2);
    assert_eq!(host2.folded.len(), 1);
    assert_eq!(host2.folded[0].2[0].n, 1000);
    assert!(host2.closed_conn);

    // Program error propagation
    let mut host3 = MockHost::new(100.0, 10.0);
    host3.range_status = VK_PROG_ERROR;
    host3.err_code = 3; // div0
    let mut drv3 = GpuScanDriver::new(base_cfg(GPU_MODE_ON), 0);
    let out3 = drv3.drive_agg(&mut host3, None).unwrap();
    assert!(matches!(out3, GpuDriveOutcome::ProgramError(pe) if pe.sqlstate == 2));
    assert_eq!(program_error_desc(3).unwrap().msg, "division by zero");

    // Top-N mode OFF short-circuits
    let mut host4 = MockHost::new(100.0, 10.0);
    let mut drv4 = GpuScanDriver::new(base_cfg(GPU_MODE_OFF), SIFT_VK_TOPN);
    let (_, cands) = drv4
        .drive_topn(&mut host4, 10, false, false, false, None)
        .unwrap();
    assert!(cands.is_empty());

    // EXPLAIN formatting
    let lines = format_gpu_explain(&drv2.run, true);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0].0, "GPU");
    assert!(lines[0].1.contains("TestGPU"));
    let empty_lines = format_gpu_explain(&GpuRunStats::default(), false);
    assert!(empty_lines.is_empty());
}
