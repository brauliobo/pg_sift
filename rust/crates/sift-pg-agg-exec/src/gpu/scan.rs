//! The scan of a node on the device: what the driver asks of PostgreSQL, the storage and the device.
use crate::abi::agg::CSiftAggGroup;
use crate::abi::entry::sift_agg_group_fold_rec;
use crate::abi::spec::CSiftAggSpec;
use crate::consts::{SIFT_VK_AK_COUNT_STAR, SIFT_VK_NONE8};
use crate::gpu::conn::GpuConn;
use crate::gpu::emit::Program;
use crate::gpu::query::{DeviceQuery, Output, TopOrder};
use crate::gpu::settings;
use crate::gpu::shared::refused;
use crate::gpu::units::{Units, units};
use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
use core::ptr;
use sift_abi::PgTupleDesc;
use sift_gpu::gpu_scan_abi_types::CSiftGpuCand;
use sift_gpu::job::{Job, JobSpec, Report, RowMask, Status};
use sift_gpu::scan_exec::{
    GpuAccSlot, GpuConnCaps, GpuDriveOutcome, GpuJobKind, GpuJobMeta, GpuPlanView, GpuRunStats, GpuScanCfg,
    GpuScanDriver, GpuScanHost, GpuUnit, SIFT_VK_TOPN,
};
use sift_gpu::vk_consts::{SiftVkAgg, SiftVkTopk};
use sift_gpu::vk_types::{SIFT_VK_MAXAGGS, SIFT_VK_MAXKEYS, SiftVkKey};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtRef, PgError, SqlState, pg_try_call};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::gpu_plan_ops::GpuPlanBox;
use sift_pg_sys::pg::WARNING;
use sift_vulkan::{IS_BUILT, is_fast};
/// The groups that a scan folds its results into.
#[derive(Debug)]
pub struct DeviceGroups<'a> {
    spec: &'a CSiftAggSpec,
    cx: McxtRef<'a>,
    desc: Option<&'a PgTupleDesc>,
    group: Option<&'a mut CSiftAggGroup>,
}
impl<'a> DeviceGroups<'a> {
    pub fn new_in(spec: &'a CSiftAggSpec, cx: McxtRef<'a>, desc: Option<&'a PgTupleDesc>) -> Self {
        Self { spec, cx, desc, group: None }
    }
    fn open(&mut self) -> Result<&mut CSiftAggGroup, SiftError> {
        if self.group.is_none() {
            let desc = self.desc.map_or(ptr::null_mut(), |desc| desc.as_ptr());
            // SAFETY: the new group belongs to this scan until finish hands it to the executor.
            self.group =
                unsafe { pg_try_call(|| crate::host::sift_agg_group_new(self.spec, self.cx.as_ptr(), desc))?.as_mut() };
        }
        self.group.as_deref_mut().ok_or_else(|| SiftError::invariant("missing device group"))
    }
    fn fold(
        &mut self,
        key: &[i64],
        strings: Option<&[CSiftAggStrIn; SIFT_VK_MAXKEYS]>,
        nulls: u64,
        accs: &[CSiftAggAccIn; SIFT_VK_MAXAGGS],
    ) -> Result<(), SiftError> {
        let group = self.open()?;
        let strings = strings.map_or(ptr::null(), |strings| strings.as_ptr());
        // SAFETY: the driver gives one value for each key and call of the spec, and the strings live in their parts.
        unsafe { pg_try_call(|| sift_agg_group_fold_rec(group, key.as_ptr(), strings, nulls, accs.as_ptr())) }
    }
    /// The groups when the device ran the scan, also those of no row.
    fn finish(mut self, used: bool) -> Result<Option<&'a mut CSiftAggGroup>, SiftError> {
        if used {
            self.open()?;
            return Ok(self.group);
        }
        if let Some(group) = self.group {
            let group = ptr::from_mut(group);
            // SAFETY: the scan relinquishes its only borrow before releasing the group.
            unsafe { pg_try_call(|| crate::host::sift_agg_group_free(group)) }?;
        }
        Ok(None)
    }
}
/// What a scan of the device leaves for the CPU and for `EXPLAIN`.
#[derive(Debug, Default)]
pub struct Scanned {
    pub stats: GpuRunStats,
    /// Holds the parts that the device read, so that the rest of the scan sees the same ones.
    pub plan: Option<GpuPlanBox>,
    /// For each granule of the plan the rows left to the CPU; shorter when there are none for the last ones.
    pub retry: Vec<Option<Box<RowMask>>>,
}
struct ScanHost<'a, 'g> {
    query: &'a DeviceQuery<'a>,
    cx: McxtRef<'g>,
    program: Program,
    units: Option<Units>,
    unit_part: u32,
    plan: Option<GpuPlanBox>,
    conn: Option<GpuConn>,
    keys: Vec<SiftVkKey>,
    resident: Vec<u8>,
    retry: Vec<Option<Box<RowMask>>>,
    groups: Option<DeviceGroups<'g>>,
}
impl ScanHost<'_, '_> {
    fn plan(&mut self) -> Result<&mut GpuPlanBox, SiftError> {
        self.plan.as_mut().ok_or_else(|| SiftError::invariant("the device scan has no plan"))
    }
    fn spec(&self, kind: GpuJobKind, meta: &GpuJobMeta) -> JobSpec {
        let program = &self.program;
        let mut spec = JobSpec {
            mode: meta.mode,
            finish: meta.finish,
            partial: meta.partial,
            nkeys: meta.nkeys,
            naggs: meta.naggs,
            est_groups: meta.est_groups,
            tables: meta.tables,
            host_budget: meta.host_budget,
            topk: meta.topk,
            dense_kmin: meta.dense_kmin,
            dense_span: meta.dense_span,
            ncols: self.query.reads.columns.len() as u32,
            where_slot: program.where_slot,
            ..JobSpec::default()
        };
        spec.key_reg[..program.key_reg.len()].copy_from_slice(&program.key_reg);
        spec.agg[..program.aggs.len()].copy_from_slice(&program.aggs);
        match (kind, program.distinct) {
            (GpuJobKind::Distinct, Some((_, reg))) => spec.key_reg[meta.nkeys as usize - 1] = reg,
            (GpuJobKind::Prime, _) => {
                spec.agg[0] = SiftVkAgg { kind: SIFT_VK_AK_COUNT_STAR, vreg: SIFT_VK_NONE8, freg: SIFT_VK_NONE8 };
            }
            _ => {}
        }
        if let Some(sort) = &program.sort {
            (spec.sort_reg, spec.sort_float) = (sort.reg, sort.is_float);
            (spec.topn_k, spec.topn_desc, spec.topn_nulls) = (sort.order.rows, sort.order.desc, sort.order.nulls_first);
        }
        spec
    }
    /// The strings of the text keys of a group; `None` when no key is a text.
    fn key_strings(&self, key: &[i64], nulls: u64) -> Result<Option<[CSiftAggStrIn; SIFT_VK_MAXKEYS]>, SiftError> {
        let (Some(plan), Output::Groups { keys, .. }) = (&self.plan, &self.query.output) else {
            return Ok(None);
        };
        if !self.units.as_ref().is_some_and(|units| units.text_key) {
            return Ok(None);
        }
        let mut strings = [CSiftAggStrIn { p: ptr::null(), len: 0 }; SIFT_VK_MAXKEYS];
        for (i, (column, &code)) in keys.iter().zip(key).enumerate() {
            if nulls >> i & 1 != 0 || !self.query.reads.columns[column.slot].is_text() {
                continue;
            }
            let dictionary = plan.dictionary(self.unit_part, column.slot);
            let text = usize::try_from(code).ok().and_then(|code| dictionary.string(code)).ok_or_else(|| {
                SiftError::invariant("sift gpu: the code of a text key is in no dictionary of its part")
            })?;
            strings[i] = CSiftAggStrIn { p: text.as_ptr(), len: text.len() as u32 };
        }
        Ok(Some(strings))
    }
}
impl GpuScanHost<SiftError> for ScanHost<'_, '_> {
    fn open_plan(&mut self) -> Result<GpuPlanView, SiftError> {
        // SAFETY: the plan is dropped with this context or closed before.
        let (plan, view) = unsafe { GpuPlanBox::open(&self.query.reads, self.cx.as_ptr()) }?;
        self.plan = Some(plan);
        Ok(view)
    }
    fn free_plan(&mut self) {
        self.plan.take().into_iter().for_each(GpuPlanBox::close);
    }
    fn open_units(&mut self) -> Result<Result<(u32, u32), &'static str>, SiftError> {
        let query = self.query;
        Ok(units(query, self.plan()?).map(|units| {
            let counts = units.as_ref().map_or((0, 1), |units| (units.units.len() as u32, units.to_run() as u32));
            self.units = units;
            counts
        }))
    }
    fn emit_unit(&mut self, unit: u32) -> Result<GpuUnit, SiftError> {
        let Some(unit) = self.units.as_ref().and_then(|units| units.units.get(unit as usize)) else {
            return Err(SiftError::invariant("the device scan has no such piece"));
        };
        if unit.empty {
            return Ok(GpuUnit::Empty);
        }
        self.unit_part = unit.part;
        match self.query.emit(unit.filter.as_deref()) {
            Err(why) => Ok(GpuUnit::Refused(why)),
            Ok(program) => {
                let (nops, npool) = (program.nops, program.pool.len() as u32);
                self.program = program;
                Ok(GpuUnit::Granules { g0: unit.granules.start, g1: unit.granules.end, nops, npool })
            }
        }
    }
    fn is_fast(&self, which: GpuJobKind, job: &GpuJobMeta, shared_bytes: u32) -> bool {
        is_fast(&self.spec(which, job), &self.program.ops, shared_bytes)
    }
    fn open_conn(&mut self, allow_local: bool) -> Result<Result<GpuConnCaps, String>, SiftError> {
        Ok(match GpuConn::open(allow_local)? {
            Err(why) => Err(why),
            Ok(conn) => {
                self.keys = self.plan()?.chunk_keys();
                self.resident = vec![0; self.keys.len()];
                let caps = conn.caps();
                self.conn = Some(conn);
                Ok(caps)
            }
        })
    }
    fn close_conn(&mut self) {
        self.conn = None;
    }
    fn check_resident(&mut self, tables: u64, first: u32, n: u32) -> Result<Vec<u8>, SiftError> {
        let chunks = first as usize..(first + n) as usize;
        if let Some(conn) = &self.conn {
            let found = conn.resident(tables, &self.keys[chunks.clone()])?;
            self.resident[chunks.clone()].copy_from_slice(&found);
        }
        Ok(self.resident[chunks].to_vec())
    }
    fn run_job_range(
        &mut self,
        which: GpuJobKind,
        meta: &GpuJobMeta,
        g0: u32,
        gmax: u32,
        limit: u64,
        elide: bool,
    ) -> Result<(u32, Report), SiftError> {
        let mut spec = self.spec(which, meta);
        let (Some(plan), Some(conn)) = (&mut self.plan, &self.conn) else {
            return Err(SiftError::invariant("a device job needs a plan and a device"));
        };
        let loaded = match plan.load(g0..gmax, limit, elide.then_some(&self.resident))? {
            Err(why) => return Ok((g0, refused(Status::Failed, why))),
            Ok(loaded) => loaded,
        };
        spec.tab = loaded.table_key();
        let (granules, chunks) = (loaded.granules(), loaded.chunks());
        let (ops, pool) = (&self.program.ops, &self.program.pool);
        let report = conn.run(&Job { spec, ops, pool, granules: &granules, chunks: &chunks })?;
        Ok((loaded.end(), report))
    }
    fn fold_group(&mut self, key: &[i64], nulls: u64, accs: &[GpuAccSlot], check: bool) -> Result<(), SiftError> {
        let strings = self.key_strings(key, nulls)?;
        let mut values = [CSiftAggAccIn::new_zeroed(); SIFT_VK_MAXAGGS];
        for (value, acc) in values.iter_mut().zip(accs) {
            (value.n, value.v0, value.v1) = (acc.n, acc.v0, acc.v1);
        }
        if let Some(groups) = &mut self.groups {
            groups.fold(key, strings.as_ref(), nulls, &values)?;
        }
        if check { Ok(sift_pg_base::pg::check_interrupts()?) } else { Ok(()) }
    }
    fn locate_gran(&mut self, granule: u32) -> Result<(u32, u64, u32), SiftError> {
        Ok(self.plan()?.locate(granule))
    }
    fn record_retry(&mut self, granule: u32, mask: Box<RowMask>) {
        let at = granule as usize;
        self.retry.resize_with(self.retry.len().max(at + 1), || None);
        self.retry[at] = Some(mask);
    }
}
fn config(query: &DeviceQuery<'_>, program: &Program) -> GpuScanCfg {
    let slot = |slot: usize| slot as i32;
    let (keys, calls, topk, buckets, affine) = match &query.output {
        Output::Groups { keys, calls, topk, buckets, affine, .. } => {
            (&keys[..], calls.len(), *topk, &buckets[..], *affine)
        }
        Output::Top { .. } => (&[][..], 0, SiftVkTopk::default(), &[][..], None),
    };
    GpuScanCfg {
        gpu_built: IS_BUILT,
        gpu_mode: settings::mode(),
        min_rows: settings::min_rows(),
        cache_mb: settings::cache_mb(),
        work_mem_kb: settings::work_mem_kb(),
        live_rows: query.live_rows,
        est_groups: query.est_groups,
        topk,
        has_spec: matches!(query.output, Output::Groups { .. }),
        spec_naggs: calls,
        key_slots: keys.iter().map(|key| if key.program.is_some() { -1 } else { slot(key.slot) }).collect(),
        amap: program.agg_of_call.iter().map(|agg| agg.map_or(-1, slot)).collect(),
        agg_kinds: program.aggs.iter().map(|agg| u32::from(agg.kind)).collect(),
        dist_slot: program.distinct.map_or(-1, |(column, _)| slot(column)),
        bin_slots: buckets.iter().copied().map(slot).collect(),
        affine: affine.is_some(),
        aff_slot: affine.map_or(-1, |key| slot(key.slot)),
        aff_lo: affine.map_or(0, |key| key.lo),
        aff_hi: affine.map_or(0, |key| key.hi),
        job_nkeys: program.key_reg.len() as u32,
        job_naggs: program.aggs.len() as u32,
        job_nops: program.nops,
        job_npool: program.pool.len() as u32,
    }
}
/// Raises what a program of the device ran into, and warns when `sift.gpu = on` could not run the scan.
fn report(stats: &GpuRunStats, outcome: &GpuDriveOutcome) -> Result<(), SiftError> {
    if let GpuDriveOutcome::ProgramError(error) = outcome {
        return Err(PgError::new(SqlState::new(error.sqlstate), error.msg).into());
    }
    if stats.warn_cpu_fallback {
        crate::abi::pg_leaves::elog_str(WARNING, &format!("sift.gpu: {}; the scan runs on the CPU", stats.why))?;
    }
    Ok(())
}
/// The plan lives in `cx` until it is closed.
fn start<'a, 'g>(
    query: &'a DeviceQuery<'a>,
    groups: Option<DeviceGroups<'g>>,
    cx: McxtRef<'g>,
) -> (ScanHost<'a, 'g>, Result<(), &'static str>) {
    let (program, why) = match query.emit(query.filter.as_ref().map(|filter| &*filter.program)) {
        Ok(program) => (program, Ok(())),
        Err(why) => (Program::default(), Err(why)),
    };
    let host = ScanHost {
        query,
        cx,
        program,
        units: None,
        unit_part: 0,
        plan: None,
        conn: None,
        keys: Vec::new(),
        resident: Vec::new(),
        retry: Vec::new(),
        groups,
    };
    (host, why)
}
/// Runs the aggregates of `query`; the groups are absent when the CPU must run them all.
pub fn scan_groups<'g>(
    query: &DeviceQuery<'_>,
    groups: DeviceGroups<'g>,
) -> Result<(Option<&'g mut CSiftAggGroup>, Scanned), SiftError> {
    let cx = groups.cx;
    let (mut host, why) = start(query, Some(groups), cx);
    let mut driver = GpuScanDriver::new(config(query, &host.program), 0);
    let outcome = driver.drive_agg(&mut host, why.err())?;
    report(&driver.run, &outcome)?;
    let groups = host.groups.take().map_or(Ok(None), |groups| groups.finish(driver.run.used))?;
    Ok((groups, Scanned { stats: driver.run, plan: host.plan, retry: host.retry }))
}
/// Finds the first rows of `query`; `None` when the CPU must find them.
pub fn scan_top(
    query: &DeviceQuery<'_>,
    order: TopOrder,
    prunable: bool,
    cx: McxtRef<'_>,
) -> Result<(Option<Vec<CSiftGpuCand>>, Scanned), SiftError> {
    let (mut host, why) = start(query, None, cx);
    let mut driver = GpuScanDriver::new(config(query, &host.program), SIFT_VK_TOPN);
    let (outcome, rows) =
        driver.drive_topn(&mut host, order.rows, order.desc, order.nulls_first, prunable, why.err())?;
    report(&driver.run, &outcome)?;
    let rows = driver.run.used.then(|| rows.into_iter().map(CSiftGpuCand::from).collect());
    Ok((rows, Scanned { stats: driver.run, plan: host.plan, retry: host.retry }))
}
