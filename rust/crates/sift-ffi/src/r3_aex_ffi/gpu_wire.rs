//! Wire job layout and slice packer for GPU worker protocol (`src/agg/gpu/slot.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};
use sift_abi::align::align8_u64;

use sift_gpu::{
    SIFT_GPU_NOT_THERE, SIFT_GPU_SLOTS, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS,
    SIFT_VK_OP_WORDS,
};

use crate::agg1_exec_ffi::gpu_dict::CSiftVkTopk;

/// C-ABI mirror of `SiftVkKey` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub part_id: u32,
    pub col_id: u32,
    pub part_gen: u64,
    pub granule_id: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftVkTabKey` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTabKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub manifest_gen: u64,
    pub col_mask: [u64; 4],
    pub granules: u64,
    pub strided: u64,
}

/// C-ABI mirror of `SiftVkChunk` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkChunk {
    pub key: CSiftVkKey,
    pub bytes: *const c_void,
    pub len: u32,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    pub vlen: u32,
    pub rawlen: u32,
    pub w: u32,
    pub base: i64,
}

/// C-ABI mirror of `SiftVkGranule` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkGranule {
    pub id: u32,
    pub nrows: u32,
    pub dead: *const u32,
    pub col: [*const CSiftVkChunk; SIFT_VK_MAXCOLS],
}

/// C-ABI mirror of `SiftVkAgg` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkAgg {
    pub kind: u8,
    pub vreg: u8,
    pub freg: u8,
}

/// C-ABI mirror of `SiftVkJob` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkJob {
    pub mode: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub gran: *const CSiftVkGranule,
    pub nops: u32,
    pub ops: *const u32,
    pub npool: u32,
    pub pool: *const u32,
    pub where_slot: u32,
    pub nkeys: u32,
    pub key_reg: [u8; SIFT_VK_MAXKEYS],
    pub naggs: u32,
    pub agg: [CSiftVkAgg; SIFT_VK_MAXAGGS],
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
    pub est_groups: u64,
    pub tables: u64,
    pub finish: u32,
    pub partial: bool,
    pub topk: CSiftVkTopk,
    pub topn_k: u32,
    pub topn_desc: bool,
    pub topn_nulls: bool,
    pub sort_float: bool,
    pub sort_reg: u32,
    pub max_cand: u32,
    pub host_budget: u64,
    pub tab: CSiftVkTabKey,
}

/// C-ABI mirror of `SiftVkTimes` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTimes {
    pub stage_ms: f64,
    pub decode_ms: f64,
    pub kernel_ms: f64,
    pub readback_ms: f64,
    pub wall_ms: f64,
    pub compile_ms: f64,
}

/// C-ABI mirror of `SiftVkResult` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkResult {
    pub acc: *const i64,
    pub acc_words: u32,
    pub ngroups: u32,
    pub rec_words: u32,
    pub cand: *const i64,
    pub ncand: u32,
    pub retry: *const u64,
    pub retry_words: u32,
    pub distinct: u64,
    pub fast: bool,
    pub tab_hit: bool,
    pub has_err: bool,
    pub err_gran: u32,
    pub err_row: u32,
    pub err_op: u32,
    pub err_code: u32,
    pub chunks_resident: u32,
    pub chunks_uploaded: u32,
    pub batches: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub times: CSiftVkTimes,
}

/// C-ABI mirror of `SiftVkCaps` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkCaps {
    pub name: [c_char; 128],
    pub software: bool,
    pub rebar: bool,
    pub uma: bool,
    pub dedicated_transfer: bool,
    pub ext_budget: bool,
    pub ext_pci: bool,
    pub subgroup_size: u32,
    pub shared_bytes: u32,
    pub pcie_gbps: f64,
    pub vram_gbps: f64,
    pub vram_bytes: u64,
    pub vram_budget_free: u64,
    pub table_bytes: u64,
    pub cache_bytes: u64,
    pub pci_bus: u32,
    pub pci_dev: u32,
}

/// C-ABI mirror of `SiftGpuWireChunk` (`src/agg/gpu/shm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuWireChunk {
    pub key: CSiftVkKey,
    pub len: u32,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    pub vlen: u32,
    pub rawlen: u32,
    pub w: u32,
    pub base: i64,
    pub data_off: u64,
}

/// C-ABI mirror of `SiftGpuWireGran` (`src/agg/gpu/shm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuWireGran {
    pub id: u32,
    pub nrows: u32,
    pub dead_off: u64,
    pub col: [u32; SIFT_VK_MAXCOLS],
}

/// C-ABI mirror of `SiftGpuWireJob` (`src/agg/gpu/shm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuWireJob {
    pub mode: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub nchunks: u32,
    pub nops: u32,
    pub npool: u32,
    pub where_slot: u32,
    pub nkeys: u32,
    pub key_reg: [u8; SIFT_VK_MAXKEYS],
    pub naggs: u32,
    pub agg: [CSiftVkAgg; SIFT_VK_MAXAGGS],
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
    pub est_groups: u64,
    pub tables: u64,
    pub finish: u32,
    pub partial: bool,
    pub topk: CSiftVkTopk,
    pub topn_k: u32,
    pub topn_desc: bool,
    pub topn_nulls: bool,
    pub sort_float: bool,
    pub sort_reg: u32,
    pub max_cand: u32,
    pub host_budget: u64,
    pub tab: CSiftVkTabKey,
    pub chunk_off: u64,
    pub gran_off: u64,
    pub ops_off: u64,
    pub pool_off: u64,
    pub wire_bytes: u64,
}

/// C-ABI mirror of `SiftGpuSlot` (`src/agg/gpu/shm.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuSlot {
    pub word: AtomicU64,
    pub cancelled: AtomicU32,
    pub owner_gen: u32,
    pub owner_pid: i32,
    pub owner_procno: c_int,
    pub kind: u32,
    pub cache_mb: u32,
    pub software: bool,
    pub device: [c_char; 64],
    pub nkeys: u32,
    pub tables: u64,
    pub job: CSiftGpuWireJob,
    pub status: u32,
    pub res: CSiftVkResult,
    pub acc_bytes: u64,
    pub cand_bytes: u64,
    pub error: [c_char; 160],
}

/// C-ABI mirror of `SiftGpuShm` (`src/agg/gpu/shm.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftGpuShm {
    pub magic: u32,
    pub version: u32,
    pub worker_state: AtomicU32,
    pub worker_procno: c_int,
    pub worker_pid: AtomicU32,
    pub heartbeat_us: AtomicU64,
    pub failed_at_us: AtomicU64,
    pub host_bytes: AtomicU64,
    pub caps_seq: AtomicU32,
    pub caps: CSiftVkCaps,
    pub last_error: [c_char; 160],
    pub slot: [CSiftGpuSlot; SIFT_GPU_SLOTS],
}

#[inline]
unsafe fn wire_emit(stage: *mut u8, p0: u64, p1: u64, pos: &mut u64, src: *const u8, len: u64) {
    let cur = *pos;
    let end = cur + len;
    *pos = end;
    if end <= p0 || cur >= p1 || len == 0 {
        return;
    }
    let lo = cur.max(p0);
    let hi = end.min(p1);
    let n = (hi - lo) as usize;
    // SAFETY: `stage` covers `p1 - p0`, and `src` (if non-null) covers `len`.
    unsafe {
        let dst = stage.add((lo - p0) as usize);
        if !src.is_null() {
            ptr::copy_nonoverlapping(src.add((lo - cur) as usize), dst, n);
        } else {
            ptr::write_bytes(dst, 0, n);
        }
    }
}

/// Computes wire layout offsets and header metadata for a GPU job.
///
/// # Safety
/// `wj` and `job` must point to valid `SiftGpuWireJob` / `SiftVkJob`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_wire_layout(wj: *mut CSiftGpuWireJob, job: *const CSiftVkJob) {
    // SAFETY: `wj` and `job` point to valid `SiftGpuWireJob` and `SiftVkJob`.
    unsafe {
        let job = &*job;
        let wj = &mut *wj;
        let ngran = job.ngran;
        let ncols = job.ncols;
        let mut nchunks = 0u64;
        let mut ndead = 0u64;
        let mut data = 0u64;
        for g in 0..(ngran as usize) {
            let sg = &*job.gran.add(g);
            if !sg.dead.is_null() {
                ndead += 1;
            }
            for c in 0..(ncols as usize) {
                let ch = sg.col[c];
                if !ch.is_null() {
                    nchunks += 1;
                    if !(*ch).bytes.is_null() {
                        data += align8_u64(u64::from((*ch).len));
                    }
                }
            }
        }
        let gran_off = nchunks * (size_of::<CSiftGpuWireChunk>() as u64);
        let ops_off = gran_off + u64::from(ngran) * (size_of::<CSiftGpuWireGran>() as u64);
        let pool_off = ops_off + align8_u64(u64::from(job.nops) * (SIFT_VK_OP_WORDS as u64) * 4);
        let off = pool_off + align8_u64(u64::from(job.npool) * 4);

        wj.chunk_off = 0;
        wj.gran_off = gran_off;
        wj.ops_off = ops_off;
        wj.pool_off = pool_off;
        wj.wire_bytes = off + ndead * 1024 + data;

        wj.mode = job.mode;
        wj.ncols = ncols;
        wj.ngran = ngran;
        wj.nchunks = nchunks as u32;
        wj.nops = job.nops;
        wj.npool = job.npool;
        wj.where_slot = job.where_slot;
        wj.nkeys = job.nkeys;
        wj.key_reg = job.key_reg;
        wj.naggs = job.naggs;
        wj.agg = job.agg;
        wj.dense_kmin = job.dense_kmin;
        wj.dense_span = job.dense_span;
        wj.est_groups = job.est_groups;
        wj.tables = job.tables;
        wj.finish = job.finish;
        wj.partial = job.partial;
        wj.topk = job.topk;
        wj.topn_k = job.topn_k;
        wj.topn_desc = job.topn_desc;
        wj.topn_nulls = job.topn_nulls;
        wj.sort_float = job.sort_float;
        wj.sort_reg = job.sort_reg;
        wj.max_cand = job.max_cand;
        wj.host_budget = job.host_budget;
        wj.tab = job.tab;
    }
}

/// Packs bytes `[p0, p1)` of wire representation of `job` into `stage`.
///
/// # Safety
/// `stage`, `wj`, `job` must be valid pointers.
pub unsafe extern "C" fn sift_gpu_wire_pack_slice(
    stage: *mut u8,
    p0: u64,
    p1: u64,
    wj: *const CSiftGpuWireJob,
    job: *const CSiftVkJob,
) {
    // SAFETY: reads `SiftVkJob` / `SiftGpuWireJob` and emits into `stage`.
    unsafe {
        let wj = &*wj;
        let job = &*job;
        let ngran = job.ngran;
        let ncols = job.ncols;
        let ops_bytes = u64::from(job.nops) * (SIFT_VK_OP_WORDS as u64) * 4;
        let pool_bytes = u64::from(job.npool) * 4;
        let dead_base = wj.pool_off + align8_u64(pool_bytes);
        let mut ndead = 0u64;
        for g in 0..(ngran as usize) {
            if !(*job.gran.add(g)).dead.is_null() {
                ndead += 1;
            }
        }
        let mut data_off = dead_base + ndead * 1024;
        let mut pos = 0u64;
        let mut k = 0u32;

        for g in 0..(ngran as usize) {
            let sg = &*job.gran.add(g);
            for c in 0..(ncols as usize) {
                let ch_ptr = sg.col[c];
                if ch_ptr.is_null() {
                    continue;
                }
                let ch = &*ch_ptr;
                let doff = if !ch.bytes.is_null() {
                    let cur = data_off;
                    data_off += align8_u64(u64::from(ch.len));
                    cur
                } else {
                    SIFT_GPU_NOT_THERE
                };
                let wc = CSiftGpuWireChunk {
                    key: ch.key,
                    len: ch.len,
                    enc: ch.enc,
                    flags: ch.flags,
                    nrows: ch.nrows,
                    nnonnull: ch.nnonnull,
                    vlen: ch.vlen,
                    rawlen: ch.rawlen,
                    w: ch.w,
                    base: ch.base,
                    data_off: doff,
                };
                wire_emit(
                    stage,
                    p0,
                    p1,
                    &mut pos,
                    (&raw const wc).cast::<u8>(),
                    size_of::<CSiftGpuWireChunk>() as u64,
                );
            }
        }

        let mut dead_off = dead_base;
        for g in 0..(ngran as usize) {
            let sg = &*job.gran.add(g);
            let d_off = if !sg.dead.is_null() {
                let cur = dead_off;
                dead_off += 1024;
                cur
            } else {
                SIFT_GPU_NOT_THERE
            };
            let mut cols = [u32::MAX; SIFT_VK_MAXCOLS];
            for (c, slot) in cols.iter_mut().enumerate() {
                let ch = if c < ncols as usize {
                    sg.col[c]
                } else {
                    ptr::null()
                };
                if !ch.is_null() {
                    *slot = k;
                    k += 1;
                }
            }
            let wg = CSiftGpuWireGran {
                id: sg.id,
                nrows: sg.nrows,
                dead_off: d_off,
                col: cols,
            };
            wire_emit(
                stage,
                p0,
                p1,
                &mut pos,
                (&raw const wg).cast::<u8>(),
                size_of::<CSiftGpuWireGran>() as u64,
            );
        }

        wire_emit(stage, p0, p1, &mut pos, job.ops.cast(), ops_bytes);
        wire_emit(
            stage,
            p0,
            p1,
            &mut pos,
            ptr::null(),
            align8_u64(ops_bytes) - ops_bytes,
        );
        wire_emit(stage, p0, p1, &mut pos, job.pool.cast(), pool_bytes);
        wire_emit(
            stage,
            p0,
            p1,
            &mut pos,
            ptr::null(),
            align8_u64(pool_bytes) - pool_bytes,
        );

        for g in 0..(ngran as usize) {
            let dead_ptr = (*job.gran.add(g)).dead;
            if !dead_ptr.is_null() {
                wire_emit(stage, p0, p1, &mut pos, dead_ptr.cast(), 1024);
            }
        }
        for g in 0..(ngran as usize) {
            let sg = &*job.gran.add(g);
            for c in 0..(ncols as usize) {
                let ch_ptr = sg.col[c];
                if !ch_ptr.is_null() {
                    let ch = &*ch_ptr;
                    if !ch.bytes.is_null() {
                        let len = u64::from(ch.len);
                        wire_emit(stage, p0, p1, &mut pos, ch.bytes.cast(), len);
                        wire_emit(stage, p0, p1, &mut pos, ptr::null(), align8_u64(len) - len);
                    }
                }
            }
        }
    }
}
