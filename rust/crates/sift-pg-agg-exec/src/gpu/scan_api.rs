//! GPU aggregate and top-N execution.
use crate::abi::pg_sys::{sift_gpu_cache_mb, sift_gpu_mode};
use crate::pg::externs::work_mem;
use crate::shared::externs as pg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_gpu::vk_types::{
    SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_RETRY_WORDS, SiftVkKey,
};

use crate::abi::spec::CSiftAggSpec;
use crate::c_host::sift_host_alloc;
use crate::gpu::conn::{
    SiftGpuConn, gpu_conn_batch_bytes, gpu_conn_caps, gpu_conn_close, gpu_conn_error,
    gpu_conn_open, gpu_conn_resident, gpu_conn_run_stream, gpu_conn_shared,
};
use crate::gpu::dict::{CSiftVkTopk, sift_gpu_units_rank, sift_gpu_units_to_run};
use crate::gpu::emit::{CSiftGpuEmit, sift_gpu_emit_agg, sift_gpu_emit_init, sift_gpu_emit_topn};
use crate::gpu::scan::{
    CGpuAccSlot, CGpuDriveDiag, CGpuJobMeta, CGpuPlanView, CGpuScanCfg, CGpuScanHostVtbl,
    CSiftGpuCand, CSiftGpuRun, sift_rs_gpu_drive_agg, sift_rs_gpu_drive_topn,
};
use crate::gpu::units::{CSiftGpuCostIn, sift_gpu_cost_cpu_ms, sift_gpu_cost_gpu_ms};
use crate::gpu::vk::abi::SiftVkJob;
use crate::gpu::vk::fast::sift_vk_job_is_fast;
use crate::gpu::vk::job::sift_vk_job_tables;
use crate::gpu::wire::{CSiftVkAgg, CSiftVkCaps, CSiftVkJob, CSiftVkResult};
use crate::shared::col_f2_gpu_plan::{CSiftGpuIn, CSiftGpuPlan, CSiftGpuZoneCmp};
use crate::shared::externs::sift_tgv_gpu_built;

use crate::try_status;
use crate::vexpr::types::{CSiftVexprNode, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS};
use sift_gpu::shm::wire_job_overhead;

pub use crate::consts::SIFT_GPU_OFF;
pub const SIFT_GPU_DICT_CMPS: usize = 4;
pub const SIFT_GPU_ZONE_TESTS: usize = 8;

use crate::consts::SIFT_GPU_PART_ACC;
use crate::consts::SIFT_VK_AK_COUNT_STAR;
use crate::consts::SIFT_VK_DECODE;
use crate::consts::SIFT_VK_FIN_DENSE_COUNT;
use crate::consts::SIFT_VK_HASH;
use crate::consts::SIFT_VK_NONE8;

unsafe extern "C" {
    static sift_gpu_min_rows: c_int;
}

/// C-ABI mirror of `SiftAggGpu` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggGpu {
    pub run: *mut CSiftGpuRun,
    pub skip: *mut u64,
    pub nskip: c_int,
    pub cpu_rows: *const c_void,
}

/// C-ABI mirror of `SiftAggTopNDevice` (`src/agg/topn/topn.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopNDevice {
    pub cand: *const CSiftGpuCand,
    pub ncand: u32,
    pub skip: *const u64,
    pub nskip: c_int,
}

/// C-ABI mirror of `SiftScanRowMask` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScanRowMask {
    pub rows: unsafe extern "C" fn(*const c_void, u64, u32) -> *const u64,
    pub arg: *const c_void,
}

/// C-ABI mirror of `SiftStoreSchema` (`src/core/store/ops.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStoreSchemaFull {
    pub _pad0: [u8; 24],
    pub att_first: *const i32,
    pub att_nleaves: *const i32,
    pub att_opfamily: *const u32,
    pub leaf_kinds: *const u32,
    pub leaf_hints: *const u8,
}

/// C-ABI mirror of `SiftGpuDictCmp` (`src/agg/gpu/dict.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictCmp {
    pub slot: c_int,
    pub ne: bool,
    pub str_ptr: *const c_char,
    pub len: u32,
    pub code: *mut CSiftVexprNode,
}

/// C-ABI mirror of `SiftGpuDictQual` (`src/agg/gpu/dict.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictQual {
    pub n: c_int,
    pub cmp: [CSiftGpuDictCmp; SIFT_GPU_DICT_CMPS],
    pub r#where: *const CSiftVexprNode,
}

/// C-ABI mirror of `SiftGpuUnit` (`src/agg/gpu/dict.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuUnit {
    pub g0: u32,
    pub g1: u32,
    pub part: u32,
    pub skip: bool,
    pub r#where: CSiftVexprProg,
}

/// C-ABI mirror of `SiftGpuUnits` (`src/agg/gpu/dict.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuUnits {
    pub n: u32,
    pub unit: *mut CSiftGpuUnit,
    pub text_key: bool,
}

/// Full C-ABI mirror of `SiftGpuQuery` (`src/agg/gpu/scan.h`, size 736).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuQueryFull {
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
    pub ops: *const c_void,
    pub sch: CSiftStoreSchemaFull,
    pub live_rows: f64,
    pub snap: *mut c_void,
    pub spec: *const CSiftAggSpec,
    pub ncols: c_int,
    pub leaf: [c_int; SIFT_VK_MAXCOLS],
    pub mask_col: [i8; SIFT_VEXPR_MAX_MASKS],
    pub r#where: *const CSiftVexprProg,
    pub nin: c_int,
    pub r#in: *const CSiftGpuIn,
    pub nzone: c_int,
    pub zone: [CSiftGpuZoneCmp; SIFT_GPU_ZONE_TESTS],
    pub key: [*const CSiftVexprProg; SIFT_VK_MAXKEYS],
    pub arg: [*const CSiftVexprProg; SIFT_VK_MAXAGGS],
    pub filter: [*const CSiftVexprProg; SIFT_VK_MAXAGGS],
    pub sort: *const CSiftVexprProg,
    pub topk: CSiftVkTopk,
    pub est_groups: f64,
    pub parallel_workers: c_int,
    pub dict: *const CSiftGpuDictQual,
}

const _: () = assert!(size_of::<CSiftGpuQueryFull>() == 736);

struct ScanHostCtx {
    q: *const CSiftGpuQueryFull,
    run: *mut CSiftGpuRun,
    em: *mut CSiftGpuEmit,
    jobs: [CSiftVkJob; 3],
    plan: *mut CSiftGpuPlan,
    units: *mut CSiftGpuUnits,
    unit: *const CSiftGpuUnit,
    conn: *mut SiftGpuConn,
    keys: *mut SiftVkKey,
    resident: *mut u8,
    g: *mut c_void,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
}

#[inline]
pub unsafe fn pg_alloc_cx(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 0, zero, eb) };
    if p.is_null() {
        Err(SiftStatus::ErrOom)
    } else {
        Ok(p)
    }
}

#[inline]
unsafe fn query_slot(q: &CSiftGpuQueryFull, attno: c_int) -> c_int {
    // SAFETY: `attno` is a valid attribute index into `q.sch.att_first`.
    let leaf = unsafe { *q.sch.att_first.add(attno as usize) };
    for c in 0..q.ncols {
        if q.leaf[c as usize] == leaf {
            return c;
        }
    }
    -1
}

// ---- ScanHostCtx callbacks for `GpuScanDriver` ----

unsafe extern "C" fn h_open_plan(
    a: *mut c_void,
    pv: *mut CGpuPlanView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    let mut plan = ptr::null_mut();
    // SAFETY: The query and allocation context outlive the plan.
    try_status!(unsafe {
        pg::sift_gpu_pg_plan(h.q.cast_mut().cast(), h.cx.cast(), &mut plan, err)
    });
    let p = plan.cast::<CSiftGpuPlan>();
    h.plan = p;
    // SAFETY: writes plan pointer to `h.run` and fills `pv`.
    unsafe {
        (*h.run).plan = p.cast();
        let pr = &*p;
        *pv = CGpuPlanView {
            nparts: pr.nparts,
            ndevice: pr.ndevice,
            ncols: pr.ncols,
            ngran: pr.ngran,
            rows: pr.rows,
            scan_rows: pr.scan_rows,
            dead_rows: pr.dead_rows,
            enc_bytes: pr.enc_bytes,
            cpu_rest: pr.cpu_rest,
            est_chunk: pr.est_chunk.cast_const(),
            zmin: pr.zmin.as_ptr(),
            zmax: pr.zmax.as_ptr(),
            zrange: pr.zrange.as_ptr(),
            why: pr.why.as_ptr().cast::<c_char>(),
        };
    }
    SiftStatus::Ok
}

unsafe extern "C" fn h_free_plan(a: *mut c_void) {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: checks and frees `h.run->plan`.
    unsafe {
        if !(*h.run).plan.is_null() {
            let _ = pg::sift_gpu_pg_free((*h.run).plan, ptr::null_mut());
            (*h.run).plan = ptr::null_mut();
            h.plan = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn h_open_units(
    a: *mut c_void,
    nu: *mut u32,
    to_run: *mut u32,
    why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: The query, plan, and output storage belong to this scan.
    try_status!(unsafe {
        pg::sift_gpu_pg_units(
            h.q.cast_mut().cast(),
            h.plan.cast(),
            h.cx.cast(),
            (&raw mut h.units).cast(),
            why.cast(),
            err,
        )
    });
    // SAFETY: writes outputs.
    unsafe {
        *nu = if h.units.is_null() { 0 } else { (*h.units).n };
        *to_run = sift_gpu_units_to_run(h.units.cast()) as u32;
    }
    SiftStatus::Ok
}

unsafe extern "C" fn h_units_rank(a: *mut c_void) -> bool {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: calls Rust `sift_gpu_units_rank`.
    unsafe { sift_gpu_units_rank(h.units.cast(), (&raw mut h.jobs[0].topk).cast()) }
}

unsafe extern "C" fn h_emit_unit(
    a: *mut c_void,
    idx: u32,
    skip: *mut bool,
    g0: *mut u32,
    g1: *mut u32,
    nops: *mut u32,
    npool: *mut u32,
    why: *mut *const c_char,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx` and `idx < units.n`.
    unsafe {
        let h = &mut *a.cast::<ScanHostCtx>();
        let u = (*h.units).unit.add(idx as usize);
        h.unit = u;
        *skip = (*u).skip;
        if !(*u).skip {
            *g0 = (*u).g0;
            *g1 = (*u).g1;
            let mut qu = *h.q;
            if !qu.dict.is_null() && !(*qu.dict).r#where.is_null() {
                qu.r#where = &(*u).r#where;
            }
            sift_gpu_emit_init(h.em);
            *why = sift_gpu_emit_agg(h.em, (&raw const qu).cast(), (&raw mut h.jobs[0]).cast());
            *nops = h.jobs[0].nops;
            *npool = h.jobs[0].npool;
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn h_sync_job(
    a: *mut c_void,
    w: u32,
    m: *const CGpuJobMeta,
    init_kind: u32,
    dist_reg: u8,
) {
    // SAFETY: `a` points to live `ScanHostCtx` and `w < 3`.
    unsafe {
        let h = &mut *a.cast::<ScanHostCtx>();
        let mr = &*m;
        if init_kind == 1 {
            h.jobs[w as usize] = h.jobs[0];
            let nk = h.jobs[w as usize].nkeys as usize;
            h.jobs[w as usize].key_reg[nk] = dist_reg;
        } else if init_kind == 2 {
            h.jobs[w as usize] = h.jobs[0];
            h.jobs[w as usize].agg[0] = CSiftVkAgg {
                kind: SIFT_VK_AK_COUNT_STAR,
                vreg: SIFT_VK_NONE8,
                freg: SIFT_VK_NONE8,
            };
        } else if init_kind == 3 {
            h.jobs[w as usize].topk = (*h.q).topk;
        }
        let j = &mut h.jobs[w as usize];
        j.mode = mr.mode;
        j.finish = mr.finish;
        j.partial = mr.partial;
        j.nkeys = mr.nkeys;
        j.naggs = mr.naggs;
        j.nops = mr.nops;
        j.npool = mr.npool;
        j.est_groups = mr.est_groups;
        j.tables = mr.tables;
        j.host_budget = mr.host_budget;
        j.dense_kmin = mr.dense_kmin;
        j.dense_span = mr.dense_span;
    }
}

unsafe extern "C" fn h_job_metrics(
    a: *mut c_void,
    w: u32,
    sb: u32,
    tables: *mut u64,
    fast: *mut bool,
    wire_oh: *mut u64,
) {
    // SAFETY: `a` points to live `ScanHostCtx` and `w < 3`.
    unsafe {
        let j = &(*a.cast::<ScanHostCtx>()).jobs[w as usize];
        *tables = sift_vk_job_tables((j as *const CSiftVkJob).cast::<SiftVkJob>());
        *fast = sift_vk_job_is_fast((j as *const CSiftVkJob).cast::<SiftVkJob>(), sb);
        *wire_oh = wire_job_overhead(j.nops, j.npool);
    }
}

unsafe extern "C" fn h_cost_eval(
    a: *mut c_void,
    w: u32,
    fast: bool,
    pcie: f64,
    cold: f64,
    groups: f64,
    tw: f64,
    dp: f64,
    njobs: u32,
    cpu: *mut f64,
    gpu: *mut f64,
) {
    // SAFETY: `a` points to live `ScanHostCtx` and `w < 3`.
    unsafe {
        let h = &*a.cast::<ScanHostCtx>();
        let j = &h.jobs[w as usize];
        let p = &*h.plan;
        let q = &*h.q;
        let inp = CSiftGpuCostIn {
            mode: j.mode,
            finish: j.finish,
            fast,
            rows: p.rows as f64,
            scan_rows: p.scan_rows as f64,
            enc_bytes: p.enc_bytes as f64,
            cold_share: cold,
            pcie_gbps: pcie,
            groups,
            table_words: tw,
            dist_pairs: dp,
            ncols: q.ncols,
            nops: j.nops as c_int,
            nkeys: j.nkeys as c_int,
            naggs: j.naggs as c_int,
            njobs: njobs as c_int,
            parallel_workers: q.parallel_workers,
        };
        *cpu = sift_gpu_cost_cpu_ms(&inp);
        *gpu = sift_gpu_cost_gpu_ms(&inp);
    }
}

unsafe extern "C" fn h_open_conn(
    a: *mut c_void,
    allow_local: bool,
    caps_out: *mut *const CSiftVkCaps,
    shared_out: *mut bool,
    batch_out: *mut u64,
    why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    let mut wptr: *const c_char = ptr::null();
    // SAFETY: opens GPU connection directly in Rust.
    let conn = match unsafe { gpu_conn_open(allow_local, &mut wptr, err) } {
        Ok(c) => c,
        Err(st) => return st,
    };
    // SAFETY: writes `why`.
    unsafe { *why = wptr };
    h.conn = conn;
    if !conn.is_null() {
        // SAFETY: reads plan counts and allocates keys/resident arrays in `h.cx`.
        unsafe {
            let n = (u64::from((*h.plan).ngran) * u64::from((*h.plan).ncols)).max(1) as usize;
            let keys = match pg_alloc_cx(h.cx, n * size_of::<SiftVkKey>(), false, err) {
                Ok(p) => p.cast::<SiftVkKey>(),
                Err(st) => return st,
            };
            let res = match pg_alloc_cx(h.cx, n, true, err) {
                Ok(p) => p.cast::<u8>(),
                Err(st) => return st,
            };
            h.keys = keys;
            h.resident = res;
            try_status!(pg::sift_gpu_pg_keys(h.plan.cast(), keys.cast(), err));
            *caps_out = gpu_conn_caps(conn);
            *shared_out = gpu_conn_shared(conn);
            *batch_out = gpu_conn_batch_bytes(conn);
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn h_close_conn(a: *mut c_void) {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: closes GPU connection.
    unsafe { gpu_conn_close(h.conn) };
    h.conn = ptr::null_mut();
}

unsafe extern "C" fn h_conn_error(a: *mut c_void) -> *const c_char {
    // SAFETY: `a` points to live `ScanHostCtx`.
    unsafe { gpu_conn_error((*a.cast::<ScanHostCtx>()).conn) }
}

unsafe extern "C" fn h_check_resident(
    a: *mut c_void,
    tables: u64,
    first: u32,
    n: u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: queries residency directly in Rust.
    if let Err(st) = unsafe {
        gpu_conn_resident(
            h.conn,
            tables,
            h.keys.add(first as usize),
            n,
            h.resident.add(first as usize),
            err,
        )
    } {
        return st;
    }
    // SAFETY: writes output pointer.
    unsafe { *out = h.resident.add(first as usize).cast_const() };
    SiftStatus::Ok
}

type GpuStreamEmitFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, u32, u32, u64);

struct StreamWrap {
    job: *const CSiftVkJob,
    rctx: *mut c_void,
    emit: GpuStreamEmitFn,
}

unsafe extern "C" fn h_stream_sink(
    part: u32,
    data: *const c_void,
    nrec: u32,
    first_rec: u64,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to stack-live `StreamWrap`.
    unsafe {
        let w = &*arg.cast::<StreamWrap>();
        let j = &*w.job;
        let rw = if part == SIFT_GPU_PART_ACC {
            if j.mode == SIFT_VK_HASH {
                if j.finish == SIFT_VK_FIN_DENSE_COUNT {
                    1
                } else {
                    j.nkeys + 2 + 3 * j.naggs
                }
            } else {
                1 + 3 * j.naggs
            }
        } else {
            0
        };
        (w.emit)(w.rctx, part, data, nrec, rw, first_rec);
    }
}

unsafe extern "C" fn h_run_job_range(
    a: *mut c_void,
    w: u32,
    g0: u32,
    gmax: u32,
    limit: u64,
    elide: bool,
    has_take: bool,
    st_out: *mut u32,
    g1_out: *mut u32,
    r_out: *mut CSiftVkResult,
    why: *mut *const c_char,
    rctx: *mut c_void,
    emit: GpuStreamEmitFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    let resident = if elide {
        h.resident.cast()
    } else {
        ptr::null_mut()
    };
    let mut loaded = false;
    let mut end = 0;
    // SAFETY: The plan owns the granule range and resident bitmap.
    try_status!(unsafe {
        pg::sift_gpu_pg_load(
            h.plan.cast(),
            g0.into(),
            gmax.into(),
            limit,
            resident,
            &mut loaded,
            &mut end,
            why.cast(),
            err,
        )
    });
    let g1 = end as u32;
    // SAFETY: g1_out is the caller's output.
    unsafe {
        *g1_out = g1;
    }
    if !loaded {
        // SAFETY: sets decode status.
        unsafe { *st_out = SIFT_VK_DECODE };
        return SiftStatus::Ok;
    }
    let j = &mut h.jobs[w as usize];
    // SAFETY: binds granule slice and computes tab key.
    unsafe {
        j.gran = (*h.plan).gran.add(g0 as usize).cast();
        j.ngran = g1 - g0;
        try_status!(pg::sift_gpu_pg_tab_key(
            h.plan.cast(),
            g0.into(),
            g1.into(),
            (&raw mut j.tab).cast(),
            err
        ));
    }
    let mut sw = StreamWrap {
        job: j as *const CSiftVkJob,
        rctx,
        emit,
    };
    let sink: Option<crate::gpu::worker_api::GpuResSink> =
        if has_take { Some(h_stream_sink) } else { None };
    // SAFETY: runs stream job on GPU connection.
    let run_res = unsafe { gpu_conn_run_stream(h.conn, j, r_out, sink, (&raw mut sw).cast(), err) };
    // SAFETY: unloads granule chunks regardless of run status.
    let _ = unsafe { pg::sift_gpu_pg_unload(h.plan.cast(), ptr::null_mut()) };
    match run_res {
        Ok(vk_st) => {
            // SAFETY: writes `st_out`.
            unsafe { *st_out = vk_st };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe extern "C" fn h_fold_group(
    a: *mut c_void,
    key: *const i64,
    nulls: u64,
    accs: *const CGpuAccSlot,
    naggs: u32,
    chk: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: The scan owns the group and the current batch.
    unsafe {
        pg::sift_gpu_pg_fold(
            h.q.cast_mut().cast(),
            h.plan.cast(),
            h.units.cast(),
            h.unit.cast_mut().cast(),
            key.cast_mut().cast(),
            accs.cast_mut().cast(),
            nulls,
            naggs,
            h.jobs[0].nkeys,
            h.em.cast(),
            h.cx.cast(),
            h.desc,
            &mut h.g,
            chk,
            err,
        )
    }
}

unsafe extern "C" fn h_locate_gran(
    a: *mut c_void,
    gi: u32,
    pid: *mut u32,
    pgen: *mut u64,
    g: *mut u32,
) {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &*a.cast::<ScanHostCtx>() };
    let mut id = 0;
    let mut group = 0;
    // SAFETY: The plan is live and the caller supplies all three outputs.
    unsafe {
        let _ = pg::sift_gpu_pg_locate(
            h.plan.cast(),
            gi.into(),
            &mut id,
            pgen,
            &mut group,
            ptr::null_mut(),
        );
        *pid = id as u32;
        *g = group as u32;
    }
}

unsafe extern "C" fn h_record_retry(
    a: *mut c_void,
    g0: u32,
    mask: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &mut *a.cast::<ScanHostCtx>() };
    // SAFETY: allocates retry table and bitmap copy in `h.cx`.
    unsafe {
        if (*h.run).retry.is_null() {
            let ng = (*h.plan).ngran.max(1) as usize;
            let tab = match pg_alloc_cx(h.cx, ng * size_of::<*const u64>(), true, err) {
                Ok(p) => p.cast::<*const u64>(),
                Err(st) => return st,
            };
            (*h.run).retry = tab;
        }
        let cp = match pg_alloc_cx(h.cx, SIFT_VK_RETRY_WORDS * size_of::<u64>(), false, err) {
            Ok(p) => p.cast::<u64>(),
            Err(st) => return st,
        };
        ptr::copy_nonoverlapping(mask, cp, SIFT_VK_RETRY_WORDS);
        *(*h.run).retry.add(g0 as usize) = cp.cast_const();
    }
    SiftStatus::Ok
}

unsafe extern "C" fn h_alloc_cands(
    a: *mut c_void,
    n: u32,
    out: *mut *mut CSiftGpuCand,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` points to live `ScanHostCtx`.
    let h = unsafe { &*a.cast::<ScanHostCtx>() };
    let ptr_p =
        match unsafe { pg_alloc_cx(h.cx, (n as usize) * size_of::<CSiftGpuCand>(), false, err) } {
            Ok(p) => p.cast::<CSiftGpuCand>(),
            Err(st) => return st,
        };
    // SAFETY: `out` is writable.
    unsafe { *out = ptr_p };
    SiftStatus::Ok
}

static HOST_VTBL: CGpuScanHostVtbl = CGpuScanHostVtbl {
    open_plan: h_open_plan,
    free_plan: h_free_plan,
    open_units: h_open_units,
    units_rank: h_units_rank,
    emit_unit: h_emit_unit,
    sync_job: h_sync_job,
    job_metrics: h_job_metrics,
    cost_eval: h_cost_eval,
    open_conn: h_open_conn,
    close_conn: h_close_conn,
    conn_error: h_conn_error,
    check_resident: h_check_resident,
    run_job_range: h_run_job_range,
    fold_group: h_fold_group,
    locate_gran: h_locate_gran,
    record_retry: h_record_retry,
    alloc_cands: h_alloc_cands,
};

unsafe fn fill_cfg(
    h: &ScanHostCtx,
    bin_slots: &mut [c_int; SIFT_VK_MAXKEYS],
    agg_kinds: &mut [u32; SIFT_VK_MAXAGGS],
) -> CGpuScanCfg {
    // SAFETY: `h.q`, `h.em` are valid pointers.
    unsafe {
        let q = &*h.q;
        let em = &*h.em;
        let s = q.spec.as_ref();
        if let Some(sp) = s {
            for (b, slot) in bin_slots
                .iter_mut()
                .enumerate()
                .take(sp.nbins.max(0) as usize)
            {
                let k = (*sp.key.add(sp.bin[b].key as usize)).attno;
                *slot = query_slot(q, c_int::from(k));
            }
        }
        for (i, ak) in agg_kinds
            .iter_mut()
            .enumerate()
            .take(h.jobs[0].naggs as usize)
        {
            *ak = u32::from(h.jobs[0].agg[i].kind);
        }
        CGpuScanCfg {
            gpu_built: sift_tgv_gpu_built(),
            gpu_mode: sift_gpu_mode,
            min_rows: sift_gpu_min_rows,
            cache_mb: sift_gpu_cache_mb,
            work_mem_kb: work_mem,
            live_rows: q.live_rows,
            est_groups: q.est_groups,
            topk_k: q.topk.k,
            has_spec: s.is_some(),
            spec_naggs: s.map_or(0, |sp| sp.naggs),
            key_slots: em.key_slot.as_ptr(),
            amap: em.amap.as_ptr(),
            agg_kinds: agg_kinds.as_ptr(),
            dist_slot: em.dist_slot,
            dist_reg: em.dist_reg as u8,
            nbins: s.map_or(0, |sp| sp.nbins),
            bin_slots: bin_slots.as_ptr(),
            affine: s.is_some_and(|sp| sp.affine),
            aff_slot: s
                .filter(|sp| sp.affine)
                .map_or(-1, |sp| query_slot(q, c_int::from((*sp.key).attno))),
            aff_lo: s.map_or(0, |sp| sp.aff_lo),
            aff_hi: s.map_or(0, |sp| sp.aff_hi),
            job_nkeys: h.jobs[0].nkeys,
            job_naggs: h.jobs[0].naggs,
            job_nops: h.jobs[0].nops,
            job_npool: h.jobs[0].npool,
        }
    }
}

unsafe fn report_diag(
    run: *const CSiftGpuRun,
    d: &CGpuDriveDiag,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if d.prog_err_sqlstate != 0 {
        // SAFETY: The diagnostic carries a live message.
        return unsafe {
            pg::sift_gpu_pg_error(
                d.prog_err_msg.cast_mut().cast(),
                d.prog_err_sqlstate.into(),
                eb,
            )
        };
    }
    if d.warn_cpu_fallback {
        // SAFETY: The scan owns the warning string.
        return unsafe { pg::sift_gpu_pg_warn((*run).why.as_ptr().cast_mut().cast(), eb) };
    }
    SiftStatus::Ok
}

unsafe fn init_scan_host(
    q: *const CSiftGpuQueryFull,
    cx: *mut HostMemCtx,
    desc: *mut c_void,
    runp: *mut *mut CSiftGpuRun,
    eb: *mut SiftErrBuf,
) -> Result<ScanHostCtx, SiftStatus> {
    let run = unsafe { pg_alloc_cx(cx, size_of::<CSiftGpuRun>(), true, eb) }?.cast::<CSiftGpuRun>();
    let em =
        unsafe { pg_alloc_cx(cx, size_of::<CSiftGpuEmit>(), true, eb) }?.cast::<CSiftGpuEmit>();
    unsafe {
        sift_gpu_emit_init(em);
        *runp = run;
    }
    Ok(ScanHostCtx {
        q,
        run,
        em,
        jobs: unsafe { core::mem::zeroed() },
        plan: ptr::null_mut(),
        units: ptr::null_mut(),
        unit: ptr::null(),
        conn: ptr::null_mut(),
        keys: ptr::null_mut(),
        resident: ptr::null_mut(),
        g: ptr::null_mut(),
        cx,
        desc,
    })
}

unsafe fn run_drive_with_diag<F>(
    h: &mut ScanHostCtx,
    eb: *mut SiftErrBuf,
    drive: F,
) -> Result<(), SiftStatus>
where
    F: FnOnce(&CGpuScanCfg, &mut ScanHostCtx, &mut CGpuDriveDiag) -> SiftStatus,
{
    let mut bin_slots = [0; SIFT_VK_MAXKEYS];
    let mut agg_kinds = [0u32; SIFT_VK_MAXAGGS];
    let cfg = unsafe { fill_cfg(h, &mut bin_slots, &mut agg_kinds) };
    let mut diag: CGpuDriveDiag = unsafe { core::mem::zeroed() };
    let st = drive(&cfg, h, &mut diag);
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let dst = unsafe { report_diag(h.run, &diag, eb) };
    if dst != SiftStatus::Ok {
        Err(dst)
    } else {
        Ok(())
    }
}

pub unsafe fn gpu_agg_run(
    q: *const CSiftGpuQueryFull,
    gcx: *mut HostMemCtx,
    desc: *mut c_void,
    runp: *mut *mut CSiftGpuRun,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut h = unsafe { init_scan_host(q, gcx, desc, runp, eb) }?;
    if unsafe { sift_gpu_mode } != SIFT_GPU_OFF {
        let why = unsafe { sift_gpu_emit_agg(h.em, q.cast(), (&raw mut h.jobs[0]).cast()) };
        unsafe {
            run_drive_with_diag(&mut h, eb, |cfg, host, diag| {
                let run = host.run;
                sift_rs_gpu_drive_agg(
                    cfg,
                    why,
                    (host as *mut ScanHostCtx).cast(),
                    &HOST_VTBL,
                    run,
                    diag,
                    eb,
                )
            })?;
            if !(*h.run).used {
                if !h.g.is_null() {
                    let _ = pg::sift_gpu_pg_group_free(h.g, ptr::null_mut());
                }
                h.g = ptr::null_mut();
            } else if h.g.is_null() {
                let gs = pg::sift_gpu_pg_group_new(
                    (*q).spec.cast_mut().cast(),
                    gcx.cast(),
                    desc,
                    &mut h.g,
                    eb,
                );
                if gs != SiftStatus::Ok {
                    return Err(gs);
                }
            }
        }
    }
    Ok(h.g)
}

pub unsafe fn gpu_topn_run(
    q: *const CSiftGpuQueryFull,
    k: u32,
    desc: bool,
    nulls_first: bool,
    prunable: bool,
    cx: *mut HostMemCtx,
    runp: *mut *mut CSiftGpuRun,
    cand_out: *mut *mut CSiftGpuCand,
    ncand_out: &mut u32,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut h = unsafe { init_scan_host(q, cx, ptr::null_mut(), runp, eb) }?;
    let (mut cands, mut nc): (*mut CSiftGpuCand, u32) = (ptr::null_mut(), 0);
    if unsafe { sift_gpu_mode } != SIFT_GPU_OFF {
        let why = unsafe {
            sift_gpu_emit_topn(
                h.em,
                q.cast(),
                (&raw mut h.jobs[0]).cast(),
                k,
                desc,
                nulls_first,
            )
        };
        unsafe {
            run_drive_with_diag(&mut h, eb, |cfg, host, diag| {
                let run = host.run;
                sift_rs_gpu_drive_topn(
                    cfg,
                    k,
                    desc,
                    nulls_first,
                    prunable,
                    why,
                    (host as *mut ScanHostCtx).cast(),
                    &HOST_VTBL,
                    run,
                    diag,
                    &mut cands,
                    &mut nc,
                    eb,
                )
            })?;
        }
    }
    let used = unsafe { (*h.run).used };
    unsafe {
        (*cand_out, *ncand_out) = if used {
            (cands, nc)
        } else {
            (ptr::null_mut(), 0)
        };
    }
    Ok(used)
}
