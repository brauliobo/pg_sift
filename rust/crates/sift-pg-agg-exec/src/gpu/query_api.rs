//! The device scans of the aggregate and the top-N nodes.
use crate::abi::agg::CSiftAggGroup;
use crate::abi::spec::CSiftAggSpec;
use crate::abi::win_topn::CSiftAggTopNSpec;
use crate::gpu::query::{Output, of_groups, of_top};
use crate::gpu::scan::{DeviceGroups, Scanned, scan_groups, scan_top};
use crate::gpu::settings;
use crate::shared::plan::expr_lower::CSiftAggInput;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, PgExplainState, PgTupleDesc};
use sift_agg_vexpr::gpu::{CpuGranule, dedup_covered_gens, lookup_cpu_granule, partition_covered_rows, topn_forced};
pub use sift_gpu::gpu_scan_abi_types::CSiftGpuCand;
use sift_gpu::job::RowMask;
use sift_gpu::scan_exec::format_gpu_explain;
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::CSiftScanRowMask;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::f2::gpu_plan_ops::GpuPlanBox;
use sift_pg_sys::pg::Node;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_DEVICE_READ: c_int = 147;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_DEVICE_PLAN: c_int = 148;
/// C-ABI mirror of `SiftAggGpu` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggGpu {
    run: Option<ptr::NonNull<GpuRun>>,
    pub skip: *const u64,
    pub nskip: c_int,
    pub cpu_rows: *const c_void,
}
impl CSiftAggGpu {
    pub(crate) fn has_run(&self) -> bool {
        self.run.is_some()
    }
    pub const NONE: Self = Self { run: None, skip: ptr::null(), nskip: 0, cpu_rows: ptr::null() };
    /// Gives back the parts that the scan held.
    ///
    /// # Safety
    /// The node context must still own the run and all consumers of its parts must have finished.
    pub unsafe fn end(&mut self) {
        // SAFETY: a node keeps its run until its context goes.
        let plan = self.run.and_then(|mut run| unsafe { run.as_mut() }.scanned.plan.take());
        plan.into_iter().for_each(GpuPlanBox::close);
    }
    fn keep<'cx>(&mut self, cx: McxtRef<'cx>, run: GpuRun) -> Result<&'cx GpuRun, SiftError> {
        let run = cx.own(run)?.into_mut().ok_or_else(|| SiftError::invariant("missing device run"))?;
        self.skip = run.skip.as_ptr();
        self.nskip = run.skip.len() as c_int;
        self.run = Some(ptr::NonNull::from(&mut *run));
        Ok(run)
    }
}
/// C-ABI mirror of `SiftAggTopNDevice` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopNDevice {
    pub cand: *const CSiftGpuCand,
    pub ncand: u32,
    pub skip: *const u64,
    pub nskip: c_int,
    pub plan: *const sift_abi::handles::SiftPlanSnapshot,
}
/// A device scan of a node, in the memory context of the node.
#[derive(Debug, Default)]
struct GpuRun {
    scanned: Scanned,
    /// Generations of the parts of which the CPU reads nothing.
    skip: Vec<u64>,
    /// Granules of the other parts that the device read.
    partial: Vec<CpuGranule>,
    rows: Vec<CSiftGpuCand>,
}
static NO_ROWS: RowMask = [0; SIFT_VK_RETRY_WORDS];
/// The rows of a granule that the CPU must read; NULL for all of them.
unsafe extern "C" fn cpu_rows_of(run: *const c_void, part_gen: u64, granule: u32) -> *const u64 {
    // SAFETY: the filter names the run that holds it.
    let run = unsafe { &*run.cast::<GpuRun>() };
    match lookup_cpu_granule(&run.partial, part_gen, granule) {
        None => ptr::null(),
        Some(read) => read.mask.and_then(|at| run.scanned.retry[at].as_deref()).unwrap_or(&NO_ROWS).as_ptr(),
    }
}
/// What the device read, for each granule of its plan.
fn granules_read(scanned: &Scanned) -> Vec<CpuGranule> {
    let Some(plan) = &scanned.plan else {
        return Vec::new();
    };
    let read = |at: u32| {
        let (_, gen_id, granule) = plan.locate(at);
        let has_mask = scanned.retry.get(at as usize).is_some_and(Option::is_some);
        CpuGranule { gen_id, granule, mask: has_mask.then_some(at as usize) }
    };
    (0..plan.ngran()).map(read).collect()
}
#[cfg(feature = "testing")]
fn test_gate(gate: c_int) -> Result<(), SiftError> {
    // SAFETY: the gate waits for the test that opens it.
    unsafe { crate::abi::pg_leaves::c_try(|| sift_pg_base::pg::externs::sift_test_phase_wait(gate)) }
}
pub(crate) fn sift_agg_gpu_agg<'cx>(
    spec: &'cx CSiftAggSpec,
    heap: &HostRel,
    index: Option<&HostRel>,
    snap: &HostSnap,
    est_groups: f64,
    having: bool,
    gcx: McxtRef<'cx>,
    desc: Option<&'cx PgTupleDesc>,
    gpu: &mut CSiftAggGpu,
) -> Result<Option<&'cx mut CSiftAggGroup>, SiftError> {
    *gpu = CSiftAggGpu::NONE;
    let Some(query) = of_groups(spec, heap, index, snap, est_groups, having)? else {
        return Ok(None);
    };
    let (groups, scanned) = scan_groups(&query, DeviceGroups::new_in(spec, gcx, desc))?;
    let (skip, partial) = partition_covered_rows(granules_read(&scanned));
    let run = gpu.keep(gcx, GpuRun { scanned, skip, partial, ..GpuRun::default() })?;
    if groups.is_some() {
        let plan = run.scanned.plan.as_ref().map_or(ptr::null(), |plan| plan.part_list());
        let filter = CSiftScanRowMask { rows: cpu_rows_of, arg: ptr::from_ref(run).cast(), plan };
        gpu.cpu_rows = ptr::from_ref(gcx.alloc(filter)?).cast();
        #[cfg(feature = "testing")]
        test_gate(SIFT_F2_GATE_DEVICE_READ)?;
    }
    Ok(groups)
}
/// Whether `sift.gpu = on` sends the top-N to the device whatever it costs.
pub fn sift_agg_gpu_topn_forced(spec: &CSiftAggTopNSpec) -> bool {
    topn_forced(settings::mode(), spec.nkeys, spec.with_ties, spec.key[0].typid)
}
pub(crate) struct DeviceTopRows<'cx> {
    candidates: &'cx [CSiftGpuCand],
    skipped: &'cx [u64],
    plan: Option<&'cx GpuPlanBox>,
}

impl DeviceTopRows<'_> {
    pub(crate) fn device(&self) -> CSiftAggTopNDevice {
        CSiftAggTopNDevice {
            cand: self.candidates.as_ptr(),
            ncand: self.candidates.len() as u32,
            skip: self.skipped.as_ptr(),
            nskip: self.skipped.len() as c_int,
            plan: self.plan.map_or(ptr::null(), |plan| plan.part_list()),
        }
    }
}

pub(crate) fn sift_agg_gpu_topn<'cx>(
    spec: &CSiftAggTopNSpec,
    input: &mut CSiftAggInput,
    quals: PgListRef<'_, Node>,
    heap: &HostRel,
    index: &HostRel,
    snap: &HostSnap,
    prunable: bool,
    cx: McxtRef<'cx>,
    gpu: &mut CSiftAggGpu,
) -> Result<Option<DeviceTopRows<'cx>>, SiftError> {
    *gpu = CSiftAggGpu::NONE;
    #[cfg(feature = "testing")]
    if !settings::is_off() {
        test_gate(SIFT_F2_GATE_DEVICE_PLAN)?;
    }
    let Some(query) = of_top(spec, input, quals, heap, index, snap)? else {
        return Ok(None);
    };
    let Output::Top { order, .. } = query.output else {
        return Ok(None);
    };
    let (rows, scanned) = scan_top(&query, order, prunable, cx)?;
    let used = rows.is_some();
    let mut skip = Vec::new();
    if used {
        skip.extend(granules_read(&scanned).iter().map(|read| read.gen_id));
        dedup_covered_gens(&mut skip);
    }
    let run = GpuRun { scanned, skip, rows: rows.unwrap_or_default(), ..GpuRun::default() };
    let run = gpu.keep(cx, run)?;
    Ok(used.then_some(DeviceTopRows { candidates: &run.rows, skipped: &run.skip, plan: run.scanned.plan.as_ref() }))
}
/// Adds what the device did, or why it did nothing.
///
/// # Safety
/// `gpu` is NULL or the state of a node that has not ended, and `es` is live.
pub unsafe extern "C" fn sift_agg_gpu_explain(gpu: *const CSiftAggGpu, es: *mut PgExplainState) {
    // SAFETY: the caller upholds the same contract.
    let (run, es) = unsafe { (gpu.as_ref().and_then(|gpu| gpu.run).map(|run| run.as_ref()), &*es) };
    crate::common::pg_run_void(|| {
        let Some(stats) = run.map(|run| &run.scanned.stats) else {
            return Ok(());
        };
        for (label, text) in format_gpu_explain(stats, es.analyze()) {
            es.words(&sift_pg_base::cstr::cstring_lossy(label), &text)?;
        }
        if es.analyze() && stats.used && stats.partial_jobs != 0 {
            es.integer(c"GPU Partial Hash Jobs", i64::from(stats.partial_jobs))?;
        }
        Ok(())
    });
}
