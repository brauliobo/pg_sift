//! Backend GPU connection client (`SiftGpuConn`, `gpu_conn_*`), split from `gpu_worker_api.rs`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::shm::SIFT_GPU_STAGE_BYTES;
use sift_gpu::vk_types::SiftVkKey;
use sift_gpu::worker_proto::status_has_data;

use crate::agg::exec::gpu::local::sift_gpu_local_open;
use crate::agg::exec::gpu::slot::{
    SIFT_GPU_S_FREE, sift_gpu_slot_abandon, sift_gpu_slot_set, sift_rs_gpu_result_feed,
    sift_rs_gpu_slot_claim, sift_rs_gpu_slot_result, sift_rs_gpu_slot_stream,
};
use crate::agg::exec::gpu::vk::abi::{SiftVk, SiftVkDevInfo, SiftVkJob, SiftVkResult};
use crate::agg::exec::gpu::vk::cache::{sift_vk_fit_cache, sift_vk_resident_batch};
use crate::agg::exec::gpu::vk::dev_probe::sift_vk_list_devices;
use crate::agg::exec::gpu::vk::mem::{sift_vk_caps, sift_vk_error};
use crate::agg::exec::gpu::vk::run_finish::sift_vk_run;
use crate::agg::exec::gpu::wire::{
    CSiftGpuShm, CSiftGpuSlot, CSiftVkCaps, CSiftVkJob, CSiftVkResult, sift_gpu_wire_layout,
};
use crate::agg::exec::gpu::worker::{
    sift_rs_gpu_caps_read, sift_rs_gpu_ensure_worker_step, sift_rs_gpu_fill_request,
    sift_rs_gpu_resident_batch_cap, sift_rs_gpu_resident_out_off, sift_rs_gpu_result_fits_budget,
    sift_rs_gpu_submit, sift_rs_gpu_submit_paged, sift_rs_gpu_worker_abandon_start,
};
use crate::agg::exec::{
    abi::pg_sys::{sift_gpu_cache_mb, sift_gpu_device, sift_gpu_mode},
    gpu::worker_api::{
        GpuResSink, MAX_ALLOC_SIZE, SIFT_GPU_AUTO, SIFT_GPU_LOCAL_BATCH_BYTES, SIFT_GPU_ON,
        SIFT_GPU_REQ_RESIDENT, SIFT_GPU_REQ_RUN, SIFT_VK_CANCELLED, SIFT_VK_FAIL, SIFT_VK_LOST,
        SIFT_VK_OK, WAIT_SLICE_MS, WorkerExtra, attach_shm, copy_cstr, now_us, query_cancelled,
        stage_ptr, write_cstr,
    },
};
use crate::c_host::sift_host_check_interrupts;
use crate::tgv_host::{
    CTgvIo, GPU_OP_DSM_FIND, GPU_OP_MCXT_RELEASE_DEL, GPU_OP_REG_WORKER, GPU_OP_WAIT_LATCH,
    ORD_RANK_CXT_NEW, mcxt_reset, sift_tgv_gpu_built, sift_tgv_gpu_op, sift_tgv_order_op,
};

struct HostProbeCache {
    probed: bool,
    found: bool,
    device: [u8; 64],
    why: [c_char; 160],
}

impl HostProbeCache {
    const fn new() -> Self {
        Self {
            probed: false,
            found: false,
            device: [0; 64],
            why: [0; 160],
        }
    }
}

thread_local! {
    static HOST_PROBE: RefCell<HostProbeCache> = const { RefCell::new(HostProbeCache::new()) };
}

// ---- Backend connection (`SiftGpuConn`) ----

pub(crate) struct SiftGpuConn {
    shm: *mut CSiftGpuShm,
    vk: *mut SiftVk,
    caps: CSiftVkCaps,
    error: [c_char; 200],
    rcx: *mut HostMemCtx,
}

unsafe fn register_worker(shm: *mut CSiftGpuShm, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut extra = WorkerExtra {
        cache_mb: unsafe { sift_gpu_cache_mb as u32 },
        software: unsafe { sift_gpu_mode == SIFT_GPU_ON },
        device: [0; 64],
    };
    // SAFETY: copies `sift_gpu_device` GUC into `extra.device`.
    unsafe {
        copy_cstr(
            extra.device.as_mut_ptr(),
            extra.device.len(),
            sift_gpu_device,
        )
    };
    let mut io = CTgvIo::default();
    io.p[0] = (&raw const extra).cast_mut().cast();
    io.u[0] = size_of::<WorkerExtra>() as u64;
    // SAFETY: registers dynamic background worker under `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_gpu_op(GPU_OP_REG_WORKER, &mut io, err) };
    if st != SiftStatus::Ok {
        // SAFETY: abandons worker startup on PG error.
        unsafe {
            let _ = sift_rs_gpu_worker_abandon_start(shm);
        }
        return Err(st);
    }
    let started = io.b[0];
    if !started && unsafe { sift_rs_gpu_worker_abandon_start(shm) } {
        // SAFETY: records startup failure message in DSM.
        unsafe {
            write_cstr(
                (*shm).last_error.as_mut_ptr(),
                (*shm).last_error.len(),
                b"no background worker could be started (max_worker_processes)",
            );
        }
    }
    Ok(started)
}

unsafe fn ensure_worker(
    shm: *mut CSiftGpuShm,
    why: &mut *const c_char,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut waited = 0;
    loop {
        // SAFETY: advances worker state machine.
        let act = unsafe { sift_rs_gpu_ensure_worker_step(shm, now_us() as u64, waited) };
        if act == 0 {
            return Ok(true);
        }
        if act == 1 {
            // SAFETY: returns last error from DSM.
            *why = unsafe { (*shm).last_error.as_ptr() };
            return Ok(false);
        }
        if act == 2 {
            // SAFETY: attempts to spawn background worker.
            if !unsafe { register_worker(shm, err) }? {
                // SAFETY: returns last error from DSM.
                *why = unsafe { (*shm).last_error.as_ptr() };
                return Ok(false);
            }
            continue;
        }
        if act == 4 {
            break;
        }
        let mut wio = CTgvIo::default();
        wio.i[0] = 2; // WaitLatch + ResetLatch
        wio.i[1] = i64::from(WAIT_SLICE_MS);
        // SAFETY: waits for worker latch.
        let st = unsafe { sift_tgv_gpu_op(GPU_OP_WAIT_LATCH, &mut wio, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        // SAFETY: checks interrupts.
        let ic = unsafe { sift_host_check_interrupts(err) };
        if ic != SiftStatus::Ok {
            return Err(ic);
        }
        waited += WAIT_SLICE_MS;
    }
    // SAFETY: abandons timed-out startup.
    unsafe {
        let _ = sift_rs_gpu_worker_abandon_start(shm);
        *why = if (*shm).last_error[0] != 0 {
            (*shm).last_error.as_ptr()
        } else {
            c"the GPU worker did not start in time".as_ptr()
        };
    }
    Ok(false)
}

unsafe fn host_has_device(why: &mut *const c_char) -> bool {
    HOST_PROBE.with(|cell| {
        let mut h = cell.borrow_mut();
        // SAFETY: reads `sift_gpu_device` GUC string.
        let dev_bytes = if unsafe { sift_gpu_device }.is_null() {
            &b""[..]
        } else {
            unsafe { CStr::from_ptr(sift_gpu_device) }.to_bytes()
        };
        let cur_len = h
            .device
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(h.device.len());
        if !h.probed || &h.device[..cur_len] != dev_bytes {
            let mut devs: [SiftVkDevInfo; 16] = unsafe { core::mem::zeroed() };
            let mut chosen: c_int = -1;
            // SAFETY: enumerates Vulkan devices.
            let n = unsafe {
                sift_vk_list_devices(
                    devs.as_mut_ptr(),
                    devs.len() as c_int,
                    &mut chosen,
                    sift_gpu_device,
                    false,
                    h.why.as_mut_ptr(),
                    h.why.len(),
                )
            };
            if n >= 0 && chosen < 0 {
                // SAFETY: writes reason into `h.why`.
                unsafe {
                    write_cstr(
                        h.why.as_mut_ptr(),
                        h.why.len(),
                        b"no Vulkan device that sift.gpu = auto may use",
                    );
                }
            }
            h.found = chosen >= 0;
            h.probed = true;
            h.device.fill(0);
            let cn = dev_bytes.len().min(h.device.len() - 1);
            h.device[..cn].copy_from_slice(&dev_bytes[..cn]);
        }
        *why = h.why.as_ptr();
        h.found
    })
}

pub(crate) unsafe fn gpu_conn_open(
    allow_local: bool,
    why: &mut *const c_char,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftGpuConn, SiftStatus> {
    // SAFETY: checks compile-time Vulkan flag.
    if !unsafe { sift_tgv_gpu_built() } {
        *why = c"this build has no Vulkan support (build with VULKAN=1)".as_ptr();
        return Ok(ptr::null_mut());
    }
    // SAFETY: checks auto mode pre-probe.
    if unsafe { sift_gpu_mode == SIFT_GPU_AUTO } {
        let mut fio = CTgvIo::default();
        // SAFETY: checks whether GPU DSM already exists.
        let st = unsafe { sift_tgv_gpu_op(GPU_OP_DSM_FIND, &mut fio, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if fio.p[0].is_null() && !unsafe { host_has_device(why) } {
            return Ok(ptr::null_mut());
        }
    }
    // SAFETY: attaches or creates DSM.
    let shm = unsafe { attach_shm(err) }?;
    let mut conn = Box::new(SiftGpuConn {
        shm: ptr::null_mut(),
        vk: ptr::null_mut(),
        caps: unsafe { core::mem::zeroed() },
        error: [0; 200],
        rcx: ptr::null_mut(),
    });
    if !shm.is_null() && unsafe { ensure_worker(shm, why, err) }? {
        conn.shm = shm;
        // SAFETY: reads published device caps from DSM.
        unsafe { sift_rs_gpu_caps_read(shm, &mut conn.caps) };
    } else if allow_local {
        // SAFETY: opens per-backend local Vulkan device.
        let vk = unsafe { sift_gpu_local_open(why) };
        if vk.is_null() {
            return Ok(ptr::null_mut());
        }
        conn.vk = vk;
        // SAFETY: copies device caps.
        conn.caps = unsafe { *sift_vk_caps(vk).cast::<CSiftVkCaps>() };
    } else {
        return Ok(ptr::null_mut());
    }
    let mut cx_io = CTgvIo::default();
    cx_io.p[0] = ptr::null_mut(); // CurrentMemoryContext
    cx_io.p[1] = c"sift gpu result".as_ptr().cast_mut().cast();
    // SAFETY: creates result memory context.
    let st = unsafe { sift_tgv_order_op(ORD_RANK_CXT_NEW, &mut cx_io, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    conn.rcx = cx_io.p[1].cast::<HostMemCtx>();
    Ok(Box::into_raw(conn))
}

pub(crate) unsafe fn gpu_conn_close(c: *mut SiftGpuConn) {
    if c.is_null() {
        return;
    }
    // SAFETY: reclaims `Box<SiftGpuConn>` and releases `rcx`.
    unsafe {
        let conn = Box::from_raw(c);
        if !conn.rcx.is_null() {
            let mut del = CTgvIo::default();
            del.p[0] = ptr::null_mut();
            del.p[1] = conn.rcx.cast();
            del.b[0] = true;
            let _ = sift_tgv_gpu_op(GPU_OP_MCXT_RELEASE_DEL, &mut del, ptr::null_mut());
        }
    }
}

#[inline]
pub(crate) unsafe fn gpu_conn_caps(c: *const SiftGpuConn) -> *const CSiftVkCaps {
    if c.is_null() {
        ptr::null()
    } else {
        // SAFETY: `c` is valid.
        unsafe { &(*c).caps }
    }
}

#[inline]
pub(crate) unsafe fn gpu_conn_shared(c: *const SiftGpuConn) -> bool {
    // SAFETY: `c` is valid when non-null.
    !c.is_null() && unsafe { !(*c).shm.is_null() }
}

#[inline]
pub(crate) unsafe fn gpu_conn_batch_bytes(c: *const SiftGpuConn) -> u64 {
    if unsafe { gpu_conn_shared(c) } {
        SIFT_GPU_STAGE_BYTES as u64
    } else {
        SIFT_GPU_LOCAL_BATCH_BYTES
    }
}

#[inline]
pub(crate) unsafe fn gpu_conn_error(c: *const SiftGpuConn) -> *const c_char {
    if c.is_null() {
        return c"this build has no Vulkan support".as_ptr();
    }
    // SAFETY: `c` is valid.
    let cr = unsafe { &*c };
    if !cr.shm.is_null() {
        cr.error.as_ptr()
    } else {
        // SAFETY: returns local device error string.
        unsafe { sift_vk_error(cr.vk) }
    }
}

unsafe fn claim_and_fill_slot(
    shm: *mut CSiftGpuShm,
    kind: u32,
    gen_out: &mut u32,
    slot_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> Result<Option<(*mut CSiftGpuSlot, *mut c_char)>, SiftStatus> {
    let st = unsafe { sift_rs_gpu_slot_claim(shm, gen_out, slot_out, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if *slot_out < 0 {
        return Ok(None);
    }
    // SAFETY: `*slot_out` is a valid claimed slot index.
    let s = unsafe { &mut (*shm).slot[*slot_out as usize] as *mut CSiftGpuSlot };
    let stage = unsafe { stage_ptr(shm, *slot_out) };
    unsafe {
        sift_rs_gpu_fill_request(
            s,
            kind,
            sift_gpu_cache_mb as u32,
            sift_gpu_mode == SIFT_GPU_ON,
            sift_gpu_device,
        );
    }
    Ok(Some((s, stage)))
}

unsafe fn submit_or_abandon(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    slot_idx: c_int,
    gen_id: u32,
    job: *const CSiftVkJob,
    c: &mut SiftGpuConn,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut ok = false;
    // SAFETY: submits job/request to worker; abandons slot on any error.
    let st = if job.is_null() {
        unsafe {
            sift_rs_gpu_submit(
                shm,
                slot_idx,
                gen_id,
                c.error.as_mut_ptr(),
                c.error.len(),
                &mut ok,
                err,
            )
        }
    } else {
        unsafe {
            sift_rs_gpu_submit_paged(
                shm,
                slot_idx,
                gen_id,
                job,
                c.error.as_mut_ptr(),
                c.error.len(),
                &mut ok,
                err,
            )
        }
    };
    if st != SiftStatus::Ok {
        // SAFETY: abandons claimed slot on failure.
        unsafe { sift_gpu_slot_abandon(shm, s, gen_id) };
        return Err(st);
    }
    Ok(ok)
}

unsafe fn remote_run_impl(
    c: &mut SiftGpuConn,
    job: *const CSiftVkJob,
    res: *mut CSiftVkResult,
    sink: Option<GpuResSink>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let shm = c.shm;
    let mut gen_id = 0u32;
    let mut slot_idx = -1;
    // SAFETY: zeroes result before claiming slot.
    unsafe { ptr::write_bytes(res, 0, 1) };
    let Some((s, stage)) =
        (unsafe { claim_and_fill_slot(shm, SIFT_GPU_REQ_RUN, &mut gen_id, &mut slot_idx, err) })?
    else {
        unsafe {
            write_cstr(
                c.error.as_mut_ptr(),
                c.error.len(),
                b"every slot of the GPU worker is busy",
            )
        };
        return Ok(SIFT_VK_FAIL);
    };
    unsafe {
        sift_gpu_wire_layout(&mut (*s).job, job);
        if (*s).job.wire_bytes > MAX_ALLOC_SIZE {
            write_cstr(
                c.error.as_mut_ptr(),
                c.error.len(),
                b"the job exceeds the wire transfer limit",
            );
            sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_FREE);
            return Ok(SIFT_VK_FAIL);
        }
    }
    let mut answered = unsafe { submit_or_abandon(shm, s, slot_idx, gen_id, job, c, err) }?;
    let mut vk_st = SIFT_VK_LOST;
    if answered {
        // SAFETY: resets per-result memory context.
        unsafe { mcxt_reset(c.rcx.cast()) };
        // SAFETY: inspects worker result status.
        let s_st = unsafe { (*s).status };
        if status_has_data(s_st) {
            // SAFETY: checks host memory budget.
            let fits = unsafe {
                sift_rs_gpu_result_fits_budget(
                    sink.is_some(),
                    (*job).host_budget,
                    (*s).acc_bytes,
                    (*s).cand_bytes,
                    (*s).res.retry_words,
                )
            };
            if !fits {
                vk_st = SIFT_VK_FAIL;
                // SAFETY: writes budget error.
                unsafe {
                    write_cstr(
                        c.error.as_mut_ptr(),
                        c.error.len(),
                        b"the device result exceeds the host memory budget",
                    );
                }
                answered = false;
            } else if let Some(sink_fn) = sink {
                let mut ok = false;
                // SAFETY: streams result from worker slot.
                let st_str = unsafe {
                    sift_rs_gpu_slot_stream(
                        shm,
                        s,
                        gen_id,
                        stage.cast::<u8>().cast_const(),
                        res,
                        Some(sink_fn),
                        arg,
                        &mut ok,
                        err,
                    )
                };
                if st_str != SiftStatus::Ok {
                    // SAFETY: abandons slot on stream error.
                    unsafe { sift_gpu_slot_abandon(shm, s, gen_id) };
                    return Err(st_str);
                }
                answered = ok;
            } else {
                let mut ok = false;
                // SAFETY: reads result into `c.rcx`.
                let st_res = unsafe {
                    sift_rs_gpu_slot_result(
                        shm,
                        s,
                        gen_id,
                        stage.cast::<u8>().cast_const(),
                        c.rcx,
                        res,
                        &mut ok,
                        err,
                    )
                };
                if st_res != SiftStatus::Ok {
                    // SAFETY: abandons slot on result read error.
                    unsafe { sift_gpu_slot_abandon(shm, s, gen_id) };
                    return Err(st_res);
                }
                answered = ok;
            }
        } else {
            // SAFETY: copies header-only result.
            unsafe {
                *res = (*s).res;
                (*res).acc = ptr::null_mut();
                (*res).cand = ptr::null_mut();
                (*res).retry = ptr::null_mut();
            }
        }
    }
    if answered {
        // SAFETY: finishes slot and copies error message when status has no data.
        unsafe {
            vk_st = (*s).status;
            if !status_has_data(vk_st) {
                copy_cstr(c.error.as_mut_ptr(), c.error.len(), (*s).error.as_ptr());
            }
            sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_FREE);
        }
    } else {
        // SAFETY: abandons slot.
        unsafe { sift_gpu_slot_abandon(shm, s, gen_id) };
    }
    Ok(vk_st)
}

pub(crate) unsafe fn gpu_conn_run_stream(
    c: *mut SiftGpuConn,
    job: *const CSiftVkJob,
    res: *mut CSiftVkResult,
    sink: Option<GpuResSink>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `c` is valid.
    let cr = unsafe { &mut *c };
    if !cr.shm.is_null() {
        // SAFETY: dispatches remote job via DSM worker.
        return unsafe { remote_run_impl(cr, job, res, sink, arg, err) };
    }
    // SAFETY: runs local Vulkan job directly.
    let st = unsafe {
        sift_vk_run(
            cr.vk,
            job.cast::<SiftVkJob>(),
            Some(query_cancelled),
            res.cast::<SiftVkResult>(),
        )
    };
    if st == SIFT_VK_CANCELLED {
        // SAFETY: propagates PG query cancel.
        let ic = unsafe { sift_host_check_interrupts(err) };
        if ic != SiftStatus::Ok {
            return Err(ic);
        }
    }
    if let Some(sink_fn) = sink
        && status_has_data(st)
    {
        // SAFETY: feeds local Vulkan result into stream sink.
        let fs = unsafe { sift_rs_gpu_result_feed(job, res, sink_fn, arg, err) };
        if fs != SiftStatus::Ok {
            return Err(fs);
        }
    }
    Ok(st)
}

unsafe fn resident_remote(
    c: &mut SiftGpuConn,
    tables: u64,
    keys: *const SiftVkKey,
    m: u32,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let shm = c.shm;
    // SAFETY: zeroes output residency flags.
    unsafe { ptr::write_bytes(out, 0, m as usize) };
    let mut gen_id = 0u32;
    let mut slot_idx = -1;
    let Some((s, stage)) = (unsafe {
        claim_and_fill_slot(shm, SIFT_GPU_REQ_RESIDENT, &mut gen_id, &mut slot_idx, err)
    })?
    else {
        return Ok(());
    };
    unsafe {
        (*s).nkeys = m;
        (*s).tables = tables;
        ptr::copy_nonoverlapping(
            keys.cast::<u8>(),
            stage.cast::<u8>(),
            (m as usize) * size_of::<SiftVkKey>(),
        );
    }
    let ok = unsafe { submit_or_abandon(shm, s, slot_idx, gen_id, ptr::null(), c, err) }?;
    if ok {
        // SAFETY: copies residency response and frees slot.
        unsafe {
            if (*s).status == SIFT_VK_OK {
                let off = sift_rs_gpu_resident_out_off(m, size_of::<SiftVkKey>());
                ptr::copy_nonoverlapping(stage.cast::<u8>().add(off), out, m as usize);
            }
            sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_FREE);
        }
    }
    Ok(())
}

pub(crate) unsafe fn gpu_conn_resident(
    c: *mut SiftGpuConn,
    tables: u64,
    keys: *const SiftVkKey,
    n: u32,
    resident: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let per = sift_rs_gpu_resident_batch_cap(size_of::<SiftVkKey>());
    // SAFETY: `c` is valid.
    let cr = unsafe { &mut *c };
    if cr.shm.is_null() && !unsafe { sift_vk_fit_cache(cr.vk, tables) } {
        return Ok(());
    }
    let mut from = 0u32;
    while from < n {
        let take = per.min(n - from);
        if !cr.shm.is_null() {
            // SAFETY: queries residency batch via DSM worker.
            unsafe {
                resident_remote(
                    cr,
                    tables,
                    keys.add(from as usize),
                    take,
                    resident.add(from as usize),
                    err,
                )
            }?;
        } else {
            // SAFETY: queries residency batch directly on local Vulkan device.
            unsafe {
                sift_vk_resident_batch(
                    cr.vk,
                    keys.add(from as usize)
                        .cast::<crate::agg::exec::gpu::vk::abi::SiftVkKey>(),
                    take,
                    resident.add(from as usize),
                );
            };
        }
        from += per;
    }
    Ok(())
}
