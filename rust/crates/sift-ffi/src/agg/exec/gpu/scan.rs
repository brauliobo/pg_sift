//! Thin FFI boundary for `src/agg/gpu/scan.c` backed by `#![forbid(unsafe_code)]`
//! `sift_gpu::scan_exec::GpuScanDriver`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_gpu::scan_exec::{
    GpuAccSlot, GpuChunkData, GpuConnCaps, GpuDriveOutcome, GpuJobMeta, GpuPlanView, GpuRangeRes,
    GpuRunStats, GpuScanCfg, GpuScanDriver, GpuScanHost, ProgErrDesc, RES_PART_ACC, RES_PART_CAND,
    RES_PART_RETRY, SIFT_VK_TOPN, format_gpu_explain,
};
use sift_gpu::scan_plan::GpuTopnCand;
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;

use crate::agg::exec::common::opt_slice;
use crate::agg::exec::gpu::wire::{CSiftVkCaps, CSiftVkResult, CSiftVkTimes};

/// C-ABI mirror of `SiftGpuCand` (`src/agg/gpu/scan.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGpuCand {
    pub key: i64,
    pub isnull: bool,
    pub part_id: u32,
    pub part_gen: u64,
    pub granule: u32,
    pub row: u32,
}

/// C-ABI mirror of `SiftGpuRun` (`src/agg/gpu/scan.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuRun {
    pub used: bool,
    pub why: [c_char; 160],
    pub cpu_ms: f64,
    pub gpu_ms: f64,
    pub kernel: u32,
    pub shared: bool,
    pub device: [c_char; 128],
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
    pub times: CSiftVkTimes,
    pub plan: *mut c_void,
    pub retry: *mut *const u64,
}

const _: () = {
    assert!(core::mem::size_of::<CSiftGpuCand>() == 32);
};

/// C-ABI mirror of `CGpuScanCfg` passed by `src/agg/gpu/scan.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CGpuScanCfg {
    pub gpu_built: bool,
    pub gpu_mode: c_int,
    pub min_rows: c_int,
    pub cache_mb: c_int,
    pub work_mem_kb: c_int,
    pub live_rows: f64,
    pub est_groups: f64,
    pub topk_k: u32,
    pub has_spec: bool,
    pub spec_naggs: c_int,
    pub key_slots: *const c_int,
    pub amap: *const c_int,
    pub agg_kinds: *const u32,
    pub dist_slot: c_int,
    pub dist_reg: u8,
    pub nbins: c_int,
    pub bin_slots: *const c_int,
    pub affine: bool,
    pub aff_slot: c_int,
    pub aff_lo: i64,
    pub aff_hi: i64,
    pub job_nkeys: u32,
    pub job_naggs: u32,
    pub job_nops: u32,
    pub job_npool: u32,
}

/// C-ABI plan summary filled by `open_plan`.
#[repr(C)]
#[derive(Debug, Default)]
pub struct CGpuPlanView {
    pub nparts: u32,
    pub ndevice: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub rows: u64,
    pub scan_rows: u64,
    pub dead_rows: u64,
    pub enc_bytes: u64,
    pub cpu_rest: bool,
    pub est_chunk: *const u32,
    pub zmin: *const i64,
    pub zmax: *const i64,
    pub zrange: *const bool,
    pub why: *const c_char,
}

/// C-ABI job metadata synced between Rust driver and C `SiftVkJob`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuJobMeta {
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

/// C-ABI decoded aggregate slot passed to `fold_group`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuAccSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
}

/// C-ABI diagnostic outcome (warning / program error) returned alongside `CSiftGpuRun`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGpuDriveDiag {
    pub warn_cpu_fallback: bool,
    pub prog_err_sqlstate: u32,
    pub prog_err_msg: *const c_char,
}

type StreamEmitFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, u32, u32, u64);

/// Host callback vtable supplied by `src/agg/gpu/scan.c`.
#[repr(C)]
#[derive(Debug)]
pub struct CGpuScanHostVtbl {
    pub open_plan:
        unsafe extern "C" fn(*mut c_void, *mut CGpuPlanView, *mut SiftErrBuf) -> SiftStatus,
    pub free_plan: unsafe extern "C" fn(*mut c_void),
    pub open_units: unsafe extern "C" fn(
        *mut c_void,
        *mut u32,
        *mut u32,
        *mut *const c_char,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub units_rank: unsafe extern "C" fn(*mut c_void) -> bool,
    pub emit_unit: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut bool,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut *const c_char,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub sync_job: unsafe extern "C" fn(*mut c_void, u32, *const CGpuJobMeta, u32, u8),
    pub job_metrics: unsafe extern "C" fn(*mut c_void, u32, u32, *mut u64, *mut bool, *mut u64),
    pub cost_eval: unsafe extern "C" fn(
        *mut c_void,
        u32,
        bool,
        f64,
        f64,
        f64,
        f64,
        f64,
        u32,
        *mut f64,
        *mut f64,
    ),
    pub open_conn: unsafe extern "C" fn(
        *mut c_void,
        bool,
        *mut *const CSiftVkCaps,
        *mut bool,
        *mut u64,
        *mut *const c_char,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub close_conn: unsafe extern "C" fn(*mut c_void),
    pub conn_error: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    pub check_resident: unsafe extern "C" fn(
        *mut c_void,
        u64,
        u32,
        u32,
        *mut *const u8,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub run_job_range: unsafe extern "C" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        u64,
        bool,
        bool,
        *mut u32,
        *mut u32,
        *mut CSiftVkResult,
        *mut *const c_char,
        *mut c_void,
        StreamEmitFn,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub fold_group: unsafe extern "C" fn(
        *mut c_void,
        *const i64,
        u64,
        *const CGpuAccSlot,
        u32,
        bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    pub locate_gran: unsafe extern "C" fn(*mut c_void, u32, *mut u32, *mut u64, *mut u32),
    pub record_retry:
        unsafe extern "C" fn(*mut c_void, u32, *const u64, *mut SiftErrBuf) -> SiftStatus,
    pub alloc_cands: unsafe extern "C" fn(
        *mut c_void,
        u32,
        *mut *mut CSiftGpuCand,
        *mut SiftErrBuf,
    ) -> SiftStatus,
}

unsafe fn cstr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees `p` is a NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn copy_cstr_buf(dst: &mut [c_char], src: &str) {
    dst.fill(0);
    let max = dst.len().saturating_sub(1);
    for (d, &b) in dst.iter_mut().take(max).zip(src.as_bytes()) {
        *d = b as c_char;
    }
}

fn prog_err_cstr(pe: ProgErrDesc) -> *const c_char {
    match pe.msg {
        "integer out of range" => c"integer out of range".as_ptr(),
        "bigint out of range" => c"bigint out of range".as_ptr(),
        "division by zero" => c"division by zero".as_ptr(),
        "value out of range: overflow" => c"value out of range: overflow".as_ptr(),
        "value out of range: underflow" => c"value out of range: underflow".as_ptr(),
        "timestamp out of range" => c"timestamp out of range".as_ptr(),
        "date out of range for timestamp" => c"date out of range for timestamp".as_ptr(),
        _ => c"gpu program error".as_ptr(),
    }
}

fn write_run_and_diag(
    run_out: &mut CSiftGpuRun,
    diag: &mut CGpuDriveDiag,
    run: &GpuRunStats,
    outcome: &GpuDriveOutcome,
) {
    let mut why: [c_char; 160] = [0; 160];
    let mut device: [c_char; 128] = [0; 128];
    copy_cstr_buf(&mut why, &run.why);
    copy_cstr_buf(&mut device, &run.device);
    *run_out = CSiftGpuRun {
        used: run.used,
        why,
        cpu_ms: run.cpu_ms,
        gpu_ms: run.gpu_ms,
        kernel: run.kernel,
        shared: run.shared,
        device,
        pcie_gbps: run.pcie_gbps,
        rebar: run.rebar,
        parts: run.parts,
        parts_all: run.parts_all,
        dead_rows: run.dead_rows,
        granules: run.granules,
        resident: run.resident,
        uploaded: run.uploaded,
        batches: run.batches,
        partial_jobs: run.partial_jobs,
        bytes_up: run.bytes_up,
        bytes_lz4: run.bytes_lz4,
        times: CSiftVkTimes {
            stage_ms: run.times[0],
            decode_ms: run.times[1],
            kernel_ms: run.times[2],
            readback_ms: run.times[3],
            wall_ms: run.times[4],
            compile_ms: run.times[5],
        },
        plan: run_out.plan,
        retry: run_out.retry,
    };
    diag.warn_cpu_fallback = run.warn_cpu_fallback;
    match outcome {
        GpuDriveOutcome::Finished => {
            diag.prog_err_sqlstate = 0;
            diag.prog_err_msg = core::ptr::null();
        }
        GpuDriveOutcome::ProgramError(pe) => {
            diag.prog_err_sqlstate = pe.sqlstate;
            diag.prog_err_msg = prog_err_cstr(*pe);
        }
    }
}

struct ChunkCbBridge<'a, 'b> {
    cb: &'a mut dyn FnMut(GpuChunkData<'_>) -> Result<(), SiftStatus>,
    _marker: core::marker::PhantomData<&'b ()>,
}

unsafe extern "C" fn stream_emit_trampoline(
    arg: *mut c_void,
    part: u32,
    data: *const c_void,
    nrec: u32,
    rec_words: u32,
    first_rec: u64,
) {
    if arg.is_null() || data.is_null() || nrec == 0 {
        return;
    }
    // SAFETY: `arg` points to live `ChunkCbBridge` on the stack of `run_job_range`.
    let bridge = unsafe { &mut *arg.cast::<ChunkCbBridge<'_, '_>>() };
    let chunk = if part == RES_PART_RETRY {
        // SAFETY: `data` covers `nrec * SIFT_VK_RETRY_WORDS` `u64` words.
        let words = unsafe {
            slice::from_raw_parts(data.cast::<u64>(), (nrec as usize) * SIFT_VK_RETRY_WORDS)
        };
        GpuChunkData::Retry {
            words,
            ngran: nrec,
            first_rec,
        }
    } else if part == RES_PART_CAND {
        // SAFETY: `data` covers `nrec * 2` `i64` words.
        let words = unsafe { slice::from_raw_parts(data.cast::<i64>(), (nrec as usize) * 2) };
        GpuChunkData::Cand { words, ncand: nrec }
    } else if part == RES_PART_ACC {
        let nw = (nrec as usize) * (rec_words as usize);
        // SAFETY: `data` covers `nrec * rec_words` `i64` words.
        let words = unsafe { slice::from_raw_parts(data.cast::<i64>(), nw) };
        GpuChunkData::Acc {
            words,
            ngroups: nrec,
            rec_words,
            first_rec,
        }
    } else {
        return;
    };
    let _ = (bridge.cb)(chunk);
}

struct CHostAdapter<'a> {
    ctx: *mut c_void,
    vtbl: &'a CGpuScanHostVtbl,
    err: *mut SiftErrBuf,
}

impl GpuScanHost<SiftStatus> for CHostAdapter<'_> {
    fn open_plan(&mut self) -> Result<GpuPlanView, SiftStatus> {
        let mut pv = CGpuPlanView::default();
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `open_plan` trampoline.
        let st = unsafe { (self.vtbl.open_plan)(self.ctx, &mut pv, self.err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: C `open_plan` sets valid pointers matching `ngran` and `ncols`.
        let (est, zlo, zhi, zr, why) = unsafe {
            (
                opt_slice(pv.est_chunk, pv.ngran as usize).to_vec(),
                opt_slice(pv.zmin, pv.ncols as usize).to_vec(),
                opt_slice(pv.zmax, pv.ncols as usize).to_vec(),
                opt_slice(pv.zrange, pv.ncols as usize).to_vec(),
                cstr_to_string(pv.why),
            )
        };
        Ok(GpuPlanView {
            nparts: pv.nparts,
            ndevice: pv.ndevice,
            ncols: pv.ncols,
            ngran: pv.ngran,
            rows: pv.rows,
            scan_rows: pv.scan_rows,
            dead_rows: pv.dead_rows,
            enc_bytes: pv.enc_bytes,
            cpu_rest: pv.cpu_rest,
            est_chunk: est,
            zmin: zlo,
            zmax: zhi,
            zrange: zr,
            why,
        })
    }

    fn free_plan(&mut self) {
        // SAFETY: invokes C `free_plan` cleanup hook.
        unsafe { (self.vtbl.free_plan)(self.ctx) };
    }

    fn open_units(&mut self) -> Result<(u32, u32, Option<String>), SiftStatus> {
        let (mut nu, mut to_run, mut why) = (0u32, 0u32, core::ptr::null());
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `open_units` trampoline.
        let st =
            unsafe { (self.vtbl.open_units)(self.ctx, &mut nu, &mut to_run, &mut why, self.err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: non-null `why` is a C string.
        let err_str = (!why.is_null()).then(|| unsafe { cstr_to_string(why) });
        Ok((nu, to_run, err_str))
    }

    fn units_rank(&mut self) -> bool {
        // SAFETY: invokes read-only C `sift_gpu_units_rank` wrapper.
        unsafe { (self.vtbl.units_rank)(self.ctx) }
    }

    fn emit_unit(
        &mut self,
        unit_idx: u32,
    ) -> Result<Option<(bool, u32, u32, u32, u32, String)>, SiftStatus> {
        let (mut skip, mut g0, mut g1, mut nops, mut npool, mut why) =
            (false, 0u32, 0u32, 0u32, 0u32, core::ptr::null());
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `emit_unit` trampoline.
        let st = unsafe {
            (self.vtbl.emit_unit)(
                self.ctx, unit_idx, &mut skip, &mut g0, &mut g1, &mut nops, &mut npool, &mut why,
                self.err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: `why` is null or valid C string.
        Ok(Some((skip, g0, g1, nops, npool, unsafe {
            cstr_to_string(why)
        })))
    }

    fn sync_job(&mut self, which: u32, meta: &GpuJobMeta, init_kind: u32, dist_reg: u8) {
        let cm = CGpuJobMeta {
            mode: meta.mode,
            finish: meta.finish,
            partial: meta.partial,
            nkeys: meta.nkeys,
            naggs: meta.naggs,
            nops: meta.nops,
            npool: meta.npool,
            est_groups: meta.est_groups,
            tables: meta.tables,
            host_budget: meta.host_budget,
            dense_kmin: meta.dense_kmin,
            dense_span: meta.dense_span,
        };
        // SAFETY: invokes non-throwing C `sync_job` helper.
        unsafe { (self.vtbl.sync_job)(self.ctx, which, &cm, init_kind, dist_reg) };
    }

    fn job_metrics(&mut self, which: u32, shared_bytes: u32) -> (u64, bool, u64) {
        let (mut tables, mut fast, mut wire_oh) = (0u64, false, 0u64);
        // SAFETY: invokes non-throwing C `job_metrics` helper.
        unsafe {
            (self.vtbl.job_metrics)(
                self.ctx,
                which,
                shared_bytes,
                &mut tables,
                &mut fast,
                &mut wire_oh,
            )
        };
        (tables, fast, wire_oh)
    }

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
    ) -> (f64, f64) {
        let (mut cpu, mut gpu) = (0.0f64, 0.0f64);
        // SAFETY: invokes non-throwing C `cost_eval` helper.
        unsafe {
            (self.vtbl.cost_eval)(
                self.ctx,
                which,
                fast,
                pcie_gbps,
                cold_share,
                groups,
                table_words,
                dist_pairs,
                njobs,
                &mut cpu,
                &mut gpu,
            )
        };
        (cpu, gpu)
    }

    fn open_conn(&mut self, allow_local: bool) -> Result<Result<GpuConnCaps, String>, SiftStatus> {
        let (mut caps_p, mut shared, mut batch_bytes, mut why) =
            (core::ptr::null(), false, 0u64, core::ptr::null());
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `open_conn` trampoline.
        let st = unsafe {
            (self.vtbl.open_conn)(
                self.ctx,
                allow_local,
                &mut caps_p,
                &mut shared,
                &mut batch_bytes,
                &mut why,
                self.err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if caps_p.is_null() {
            // SAFETY: `why` is null or valid C string.
            return Ok(Err(unsafe { cstr_to_string(why) }));
        }
        // SAFETY: `caps_p` points to valid `CSiftVkCaps`.
        let c = unsafe { &*caps_p };
        Ok(Ok(GpuConnCaps {
            software: c.software,
            shared,
            rebar: c.rebar,
            pcie_gbps: c.pcie_gbps,
            cache_bytes: c.cache_bytes,
            table_bytes: c.table_bytes,
            batch_bytes,
            shared_bytes: c.shared_bytes,
            // SAFETY: `c.name` is NUL-terminated.
            device_name: unsafe { cstr_to_string(c.name.as_ptr()) },
        }))
    }

    fn close_conn(&mut self) {
        // SAFETY: invokes C `sift_gpu_conn_close` wrapper.
        unsafe { (self.vtbl.close_conn)(self.ctx) };
    }

    fn conn_error(&mut self) -> String {
        // SAFETY: `conn_error` returns a valid C string.
        unsafe { cstr_to_string((self.vtbl.conn_error)(self.ctx)) }
    }

    fn check_resident(&mut self, tables: u64, first: u32, n: u32) -> Result<Vec<u8>, SiftStatus> {
        let mut ptr = core::ptr::null();
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `check_resident` trampoline.
        let st =
            unsafe { (self.vtbl.check_resident)(self.ctx, tables, first, n, &mut ptr, self.err) };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: `ptr` covers `n` bytes when non-null.
        Ok(unsafe { opt_slice(ptr, n as usize) }.to_vec())
    }

    fn run_job_range(
        &mut self,
        which: u32,
        g0: u32,
        gmax: u32,
        limit: u64,
        elide: bool,
        has_take: bool,
        on_chunk: &mut dyn FnMut(GpuChunkData<'_>) -> Result<(), SiftStatus>,
    ) -> Result<(GpuRangeRes, Option<String>), SiftStatus> {
        let (mut status, mut g1, mut why) = (0u32, g0, core::ptr::null());
        // SAFETY: zero-initialized POD `CSiftVkResult`.
        let mut r: CSiftVkResult = unsafe { core::mem::zeroed() };
        let mut bridge = ChunkCbBridge {
            cb: on_chunk,
            _marker: core::marker::PhantomData,
        };
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `run_job_range` trampoline.
        let st = unsafe {
            (self.vtbl.run_job_range)(
                self.ctx,
                which,
                g0,
                gmax,
                limit,
                elide,
                has_take,
                &mut status,
                &mut g1,
                &mut r,
                &mut why,
                core::ptr::from_mut(&mut bridge).cast(),
                stream_emit_trampoline,
                self.err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        // SAFETY: non-null `why` is a C string.
        let load_why = (!why.is_null()).then(|| unsafe { cstr_to_string(why) });
        Ok((
            GpuRangeRes {
                status,
                g1,
                has_err: r.has_err,
                err_code: r.err_code,
                acc_words: r.acc_words,
                ngroups: r.ngroups,
                rec_words: r.rec_words,
                ncand: r.ncand,
                distinct: r.distinct,
                chunks_resident: r.chunks_resident,
                chunks_uploaded: r.chunks_uploaded,
                batches: r.batches,
                bytes_uploaded: r.bytes_uploaded,
                bytes_lz4: r.bytes_lz4,
                times: [
                    r.times.stage_ms,
                    r.times.decode_ms,
                    r.times.kernel_ms,
                    r.times.readback_ms,
                    r.times.wall_ms,
                    r.times.compile_ms,
                ],
            },
            load_why,
        ))
    }

    fn fold_group(
        &mut self,
        key: Option<&[i64]>,
        nulls: u64,
        accs: &[GpuAccSlot],
        check_intr: bool,
    ) -> Result<(), SiftStatus> {
        let mut c_accs = [CGpuAccSlot::default(); 32];
        let n = accs.len().min(32);
        for (dst, &src) in c_accs.iter_mut().take(n).zip(accs) {
            *dst = CGpuAccSlot {
                n: src.n,
                v0: src.v0,
                v1: src.v1,
            };
        }
        let kptr = key.map_or(core::ptr::null(), <[i64]>::as_ptr);
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `fold_group` trampoline.
        let st = unsafe {
            (self.vtbl.fold_group)(
                self.ctx,
                kptr,
                nulls,
                c_accs.as_ptr(),
                n as u32,
                check_intr,
                self.err,
            )
        };
        if st.is_ok() { Ok(()) } else { Err(st) }
    }

    fn locate_gran(&mut self, gran_idx: u32) -> (u32, u64, u32) {
        let (mut pid, mut pgen, mut g) = (0u32, 0u64, 0u32);
        // SAFETY: invokes read-only C `locate_gran` helper.
        unsafe { (self.vtbl.locate_gran)(self.ctx, gran_idx, &mut pid, &mut pgen, &mut g) };
        (pid, pgen, g)
    }

    fn record_retry(&mut self, gran: u32, mask: &[u64]) -> Result<(), SiftStatus> {
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `record_retry` trampoline.
        let st = unsafe { (self.vtbl.record_retry)(self.ctx, gran, mask.as_ptr(), self.err) };
        if st.is_ok() { Ok(()) } else { Err(st) }
    }
}

unsafe fn cfg_from_c(c: &CGpuScanCfg) -> GpuScanCfg {
    // SAFETY: caller guarantees arrays cover `job_nkeys`, `spec_naggs`, `job_naggs`, `nbins`.
    unsafe {
        GpuScanCfg {
            gpu_built: c.gpu_built,
            gpu_mode: c.gpu_mode,
            min_rows: c.min_rows,
            cache_mb: c.cache_mb,
            work_mem_kb: c.work_mem_kb,
            live_rows: c.live_rows,
            est_groups: c.est_groups,
            topk_k: c.topk_k,
            has_spec: c.has_spec,
            spec_naggs: c.spec_naggs.max(0) as usize,
            key_slots: opt_slice(c.key_slots, c.job_nkeys as usize).to_vec(),
            amap: opt_slice(c.amap, c.spec_naggs.max(0) as usize).to_vec(),
            agg_kinds: opt_slice(c.agg_kinds, c.job_naggs as usize).to_vec(),
            dist_slot: c.dist_slot,
            dist_reg: c.dist_reg,
            bin_slots: opt_slice(c.bin_slots, c.nbins.max(0) as usize).to_vec(),
            affine: c.affine,
            aff_slot: c.aff_slot,
            aff_lo: c.aff_lo,
            aff_hi: c.aff_hi,
            job_nkeys: c.job_nkeys,
            job_naggs: c.job_naggs,
            job_nops: c.job_nops,
            job_npool: c.job_npool,
        }
    }
}

/// Drives a full GPU aggregate scan from `src/agg/gpu/scan.c` (`sift_gpu_agg`).
///
/// # Safety
/// All pointers must be valid per `CGpuScanCfg`, `CGpuScanHostVtbl`, `CSiftGpuRun`, and `CGpuDriveDiag`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_gpu_drive_agg(
    cfg: *const CGpuScanCfg,
    translated_why: *const c_char,
    host_ctx: *mut c_void,
    vtbl: *const CGpuScanHostVtbl,
    run_out: *mut CSiftGpuRun,
    diag_out: *mut CGpuDriveDiag,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let (scfg, why_opt, vtbl_ref, run_ref, diag_ref) = unsafe {
        let sc = cfg_from_c(&*cfg);
        let w = (!translated_why.is_null()).then(|| cstr_to_string(translated_why));
        (sc, w, &*vtbl, &mut *run_out, &mut *diag_out)
    };
    let mut driver = GpuScanDriver::new(scfg, 0);
    let mut host = CHostAdapter {
        ctx: host_ctx,
        vtbl: vtbl_ref,
        err,
    };
    match driver.drive_agg(&mut host, why_opt.as_deref()) {
        Ok(outcome) => {
            write_run_and_diag(run_ref, diag_ref, &driver.run, &outcome);
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Drives a full GPU Top-N scan from `src/agg/gpu/scan.c` (`sift_gpu_agg_topn`).
///
/// # Safety
/// All pointers must be valid per `CGpuScanCfg`, `CGpuScanHostVtbl`, `CSiftGpuRun`, and `CGpuDriveDiag`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_gpu_drive_topn(
    cfg: *const CGpuScanCfg,
    k: u32,
    desc: bool,
    nulls_first: bool,
    prunable: bool,
    translated_why: *const c_char,
    host_ctx: *mut c_void,
    vtbl: *const CGpuScanHostVtbl,
    run_out: *mut CSiftGpuRun,
    diag_out: *mut CGpuDriveDiag,
    cand_out: *mut *mut CSiftGpuCand,
    ncand_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid pointers.
    let (scfg, why_opt, vtbl_ref, run_ref, diag_ref) = unsafe {
        let sc = cfg_from_c(&*cfg);
        let w = (!translated_why.is_null()).then(|| cstr_to_string(translated_why));
        (sc, w, &*vtbl, &mut *run_out, &mut *diag_out)
    };
    let mut driver = GpuScanDriver::new(scfg, SIFT_VK_TOPN);
    let mut host = CHostAdapter {
        ctx: host_ctx,
        vtbl: vtbl_ref,
        err,
    };
    match driver.drive_topn(
        &mut host,
        k,
        desc,
        nulls_first,
        prunable,
        why_opt.as_deref(),
    ) {
        Ok((outcome, cands)) => {
            write_run_and_diag(run_ref, diag_ref, &driver.run, &outcome);
            let n = cands.len() as u32;
            let mut dst_ptr: *mut CSiftGpuCand = core::ptr::null_mut();
            if driver.run.used && n > 0 {
                // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `palloc` trampoline.
                let st = unsafe { (vtbl_ref.alloc_cands)(host_ctx, n, &mut dst_ptr, err) };
                if !st.is_ok() {
                    return st;
                }
                // SAFETY: `dst_ptr` holds `n` writable `CSiftGpuCand`s.
                let dst = unsafe { slice::from_raw_parts_mut(dst_ptr, n as usize) };
                for (d, src) in dst.iter_mut().zip(cands) {
                    *d = cand_from_safe(src);
                }
            }
            // SAFETY: output pointers are writable.
            unsafe {
                *cand_out = dst_ptr;
                *ncand_out = if driver.run.used { n } else { 0 };
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
fn cand_from_safe(c: GpuTopnCand) -> CSiftGpuCand {
    CSiftGpuCand {
        key: c.key,
        isnull: c.isnull,
        part_id: c.part_id,
        part_gen: c.part_gen,
        granule: c.granule,
        row: c.row,
    }
}

type ExplainEmitFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, *mut SiftErrBuf) -> SiftStatus;

/// Formats and emits EXPLAIN text lines for `SiftGpuRun` (`sift_gpu_agg_explain`).
///
/// # Safety
/// `run` and `emit_cb` must be valid.
pub(crate) unsafe fn sift_rs_gpu_explain(
    run: *const CSiftGpuRun,
    analyze: bool,
    cb_ctx: *mut c_void,
    emit_cb: ExplainEmitFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if run.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `run` is valid.
    let r = unsafe { &*run };
    let mut stats = GpuRunStats {
        used: r.used,
        // SAFETY: `r.why` and `r.device` are NUL-terminated fixed buffers.
        why: unsafe { cstr_to_string(r.why.as_ptr()) },
        cpu_ms: r.cpu_ms,
        gpu_ms: r.gpu_ms,
        kernel: r.kernel,
        shared: r.shared,
        // SAFETY: `r.device` is NUL-terminated.
        device: unsafe { cstr_to_string(r.device.as_ptr()) },
        ..GpuRunStats::default()
    };
    (
        stats.parts,
        stats.parts_all,
        stats.dead_rows,
        stats.granules,
    ) = (r.parts, r.parts_all, r.dead_rows, r.granules);
    (
        stats.resident,
        stats.uploaded,
        stats.batches,
        stats.bytes_up,
        stats.bytes_lz4,
    ) = (r.resident, r.uploaded, r.batches, r.bytes_up, r.bytes_lz4);
    stats.times = [
        r.times.stage_ms,
        r.times.decode_ms,
        r.times.kernel_ms,
        r.times.readback_ms,
        r.times.wall_ms,
        r.times.compile_ms,
    ];
    for (label, text) in format_gpu_explain(&stats, analyze) {
        let mut lbuf = [0u8; 32];
        let lb = label.as_bytes();
        let ll = lb.len().min(lbuf.len() - 1);
        lbuf[..ll].copy_from_slice(&lb[..ll]);
        let mut tbuf = text.into_bytes();
        tbuf.push(0);
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `ExplainPropertyText` trampoline.
        let st = unsafe {
            emit_cb(
                cb_ctx,
                lbuf.as_ptr().cast::<c_char>(),
                tbuf.as_ptr().cast::<c_char>(),
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
    }
    SiftStatus::Ok
}
