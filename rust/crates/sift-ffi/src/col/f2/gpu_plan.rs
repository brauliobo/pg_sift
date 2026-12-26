//! Live C-ABI cutover for `src/col/f2/gpu/plan.c` (`sift_gpu_f2_*`).
//!
//! All part admission orchestration, zone/IN-list granule pruning, dead-row
//! mask combination, zone range folding, width estimation, descriptor-table
//! signature folding (`SiftVkTabKey`), granule chunk loading/unloading, and
//! plan lifecycle live in Rust; PG pin/part/VM/col-delta/lazy-granule calls
//! go through `SIFT_HOST_TRY`-guarded hooks in `src/col/f2/gpu/r3_gpu_pg.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::SCMP_EQ;
use sift_abi::agg::SCMP_GE;
use sift_abi::agg::SCMP_GT;
use sift_abi::agg::SCMP_LE;
use sift_abi::agg::SCMP_LT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::format::SIFT_ZONE_NONE;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::SIFT_VK_MAXCOLS;
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::gpu::sift_gpu_dead_count;
use crate::c_host::sift_host_alloc;
use crate::col::f2::gpu_chunk::{
    CSiftVkChunk, SIFT_CELL_F8, SIFT_CELL_STR, SIFT_CHINT_AUTO, sift_gpu_chunk_key,
    sift_gpu_granule_eligible, sift_gpu_leaf_ok, sift_gpu_part_eligible,
};
use crate::col::f2::prefetch::CGranuleDesc;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::granule_abi::CZone;
use crate::ffi_guard;

const ZONE_IN_SORT_MIN: u32 = 8;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_VIS_PER_ROW;

/// C-ABI mirror of `SiftVkGranule` in `src/agg/vk/vk.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkGranule {
    pub id: u32,
    pub nrows: u32,
    pub dead: *const u32,
    pub col: [*const CSiftVkChunk; SIFT_VK_MAXCOLS],
}

/// C-ABI mirror of `SiftGpuDictView` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictView {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}

/// C-ABI mirror of `SiftGpuIn` in `src/agg/gpu/scan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuIn {
    pub col: c_int,
    pub negate: bool,
    pub n: u32,
    pub vals: *const i64,
}

/// C-ABI mirror of `SiftGpuZoneCmp` in `src/agg/gpu/scan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuZoneCmp {
    pub col: c_int,
    pub op: c_int,
    pub val: i64,
}

/// C-ABI mirror of `SiftGpuPlan` in `src/agg/gpu/scan.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuPlan {
    pub nparts: u32,
    pub ndevice: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub gran: *mut CSiftVkGranule,
    pub chunk: *mut CSiftVkChunk,
    pub est_chunk: *mut u32,
    pub enc_bytes: u64,
    pub rows: u64,
    pub scan_rows: u64,
    pub dead_rows: u64,
    pub zmin: [i64; SIFT_VK_MAXCOLS],
    pub zmax: [i64; SIFT_VK_MAXCOLS],
    pub zrange: [bool; SIFT_VK_MAXCOLS],
    pub znulls: [bool; SIFT_VK_MAXCOLS],
    pub cpu_rest: bool,
    pub why: [u8; 96],
    pub ops: *const c_void,
    pub priv_: *mut c_void,
}

/// Extracted `SiftGpuQuery` fields handed from `r3_gpu_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3GpuQueryView {
    pub rel: *mut c_void,
    pub heap: *mut c_void,
    pub store: *mut c_void,
    pub snap: *mut c_void,
    pub loc: CRelFileLocator,
    pub ncols: c_int,
    pub leaf: [c_int; SIFT_VK_MAXCOLS],
    pub kinds: [c_int; SIFT_VK_MAXCOLS],
    pub hints: [u8; SIFT_VK_MAXCOLS],
    pub nin: c_int,
    pub in_arr: *const CSiftGpuIn,
    pub nzone: c_int,
    pub zone: [CSiftGpuZoneCmp; 8],
    pub ops: *const c_void,
}

/// Output of admitting one part in C (`sift_r3_gpu_admit_part_pg`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3AdmittedPart {
    pub pin: *mut c_void,
    pub pin_slot: *mut c_void,
    pub part: *const c_void,
    pub gdir: *const CGranuleDesc,
    pub part_id: u32,
    pub part_gen: u64,
    pub ng: u32,
    pub part_ncols: u16,
    pub has_col_map: bool,
    pub phys: [u32; SIFT_VK_MAXCOLS],
    pub zone: [*mut CZone; SIFT_VK_MAXCOLS],
    pub dict: [CSiftGpuDictView; SIFT_VK_MAXCOLS],
    pub pend: *mut *mut u64,
}

const _: () = assert!(core::mem::size_of::<CSiftVkGranule>() == 144);
const _: () = assert!(core::mem::size_of::<CSiftGpuDictView>() == 24);
const _: () = assert!(core::mem::size_of::<CSiftGpuPlan>() == 480);

pub(crate) struct PlanPart {
    pub(crate) pin: *mut c_void,
    pub(crate) pin_slot: *mut c_void,
    pub(crate) part: *const c_void,
    pub(crate) gdir: *const CGranuleDesc,
    pub(crate) part_id: u32,
    pub(crate) part_gen: u64,
    pub(crate) g0: u32,
    pub(crate) ng: u32,
    pub(crate) nsel: u32,
    pub(crate) part_ncols: u16,
    pub(crate) has_col_map: bool,
    pub(crate) phys: [u32; SIFT_VK_MAXCOLS],
    pub(crate) zone: [*mut CZone; SIFT_VK_MAXCOLS],
    pub(crate) dict: [CSiftGpuDictView; SIFT_VK_MAXCOLS],
    pub(crate) pend: *mut *mut u64,
    pub(crate) spans: Vec<[u32; 2]>,
}

pub(crate) struct GpuPlanPriv {
    pub(crate) rel: *mut c_void,
    pub(crate) loc: CRelFileLocator,
    pub(crate) ncols: usize,
    pub(crate) leaf: [c_int; SIFT_VK_MAXCOLS],
    pub(crate) kinds: [c_int; SIFT_VK_MAXCOLS],
    pub(crate) parts: Vec<PlanPart>,
    pub(crate) part_of: Vec<u32>,
    pub(crate) local: Vec<u32>,
    pub(crate) gens: Vec<u64>,
    pub(crate) manifest: u64,
    pub(crate) col_mask: [u64; 4],
    pub(crate) sig: u64,
    pub(crate) plan_cx: *mut HostMemCtx,
    pub(crate) load_cx: *mut HostMemCtx,
    pub(crate) loaded_lo: u32,
    pub(crate) loaded_hi: u32,
    pub(crate) released: bool,
}

#[inline]
pub(crate) fn pg_hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b
        .wrapping_add(0x49a0_f4dd_15e5_a8e3)
        .wrapping_add(a << 54)
        .wrapping_add(a >> 7)
}

#[inline]
fn dict_leaf_ok(kind: c_int, hint: u8) -> bool {
    kind as u32 == SIFT_CELL_STR && hint == SIFT_CHINT_AUTO
}

#[inline]
fn copy_why(dst: &mut [u8; 96], msg: *const c_char) {
    dst.fill(0);
    if msg.is_null() {
        return;
    }
    // SAFETY: `msg` is a NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(msg) }.to_bytes();
    let n = bytes.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&bytes[..n]);
}

#[inline]
fn copy_why_str(dst: &mut [u8; 96], s: &str) {
    dst.fill(0);
    let bytes = s.as_bytes();
    let n = bytes.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&bytes[..n]);
}

#[inline]
fn width_of(z: &CZone, kind: c_int) -> u32 {
    if kind as u32 == SIFT_CELL_F8 {
        return 8;
    }
    if kind as u32 == SIFT_CELL_STR {
        return 4;
    }
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        return 0;
    }
    let range = (z.max as u64).wrapping_sub(z.min as u64);
    if range == 0 {
        0
    } else if range <= 0xFF {
        1
    } else if range <= 0xFFFF {
        2
    } else if range <= 0xFFFF_FFFF {
        4
    } else {
        8
    }
}

fn fold_zone(
    p: &mut CSiftGpuPlan,
    c: usize,
    z: &CZone,
    nrows: u32,
    kind: c_int,
    seen: &mut [bool; SIFT_VK_MAXCOLS],
) {
    if kind as u32 == SIFT_CELL_F8 {
        p.zrange[c] = false;
        p.znulls[c] = true;
        return;
    }
    p.znulls[c] |= z.nnull > 0;
    if kind as u32 == SIFT_CELL_STR || z.nnull >= nrows {
        return;
    }
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        p.zrange[c] = false;
        return;
    }
    if seen[c] {
        p.zmin[c] = p.zmin[c].min(z.min);
        p.zmax[c] = p.zmax[c].max(z.max);
    } else {
        p.zmin[c] = z.min;
        p.zmax[c] = z.max;
        seen[c] = true;
    }
}

fn set_meets_i64(sorted: &[i64], lo: i64, hi: i64) -> bool {
    let pos = sorted.partition_point(|&v| v < lo);
    pos < sorted.len() && sorted[pos] <= hi
}

fn in_spans(spans: &[[u32; 2]], gl: u32) -> bool {
    let idx = spans.partition_point(|s| s[1] <= gl);
    idx < spans.len() && gl >= spans[idx][0]
}

unsafe fn zone_rules_out(
    qv: &CR3GpuQueryView,
    in_sorted: &[Option<Vec<i64>>],
    pp: &PlanPart,
    gl: usize,
) -> bool {
    for i in 0..qv.nzone.max(0) as usize {
        let t = &qv.zone[i];
        // SAFETY: `pp.zone[t.col]` holds `pp.ng` zones and `gl < pp.ng`.
        let z = unsafe { &*pp.zone[t.col as usize].add(gl) };
        if (z.flags & SIFT_ZONE_NONE) != 0 {
            return true;
        }
        let ruled_out = match t.op {
            SCMP_EQ => t.val < z.min || t.val > z.max,
            SCMP_LT => z.min >= t.val,
            SCMP_LE => z.min > t.val,
            SCMP_GT => z.max <= t.val,
            SCMP_GE => z.max < t.val,
            _ => false,
        };
        if ruled_out {
            return true;
        }
    }
    for (i, sorted_opt) in in_sorted.iter().enumerate().take(qv.nin.max(0) as usize) {
        // SAFETY: `i < qv.nin`.
        let inv = unsafe { &*qv.in_arr.add(i) };
        if inv.negate {
            continue;
        }
        // SAFETY: `gl < pp.ng`.
        let z = unsafe { &*pp.zone[inv.col as usize].add(gl) };
        if (z.flags & SIFT_ZONE_NONE) != 0 {
            return true;
        }
        let any = if let Some(sorted) = sorted_opt {
            set_meets_i64(sorted, z.min, z.max)
        } else {
            // SAFETY: `inv.vals` holds `inv.n` entries.
            let vals = unsafe { slice::from_raw_parts(inv.vals, inv.n as usize) };
            vals.iter().any(|&v| v >= z.min && v <= z.max)
        };
        if !any {
            return true;
        }
    }
    false
}

pub(crate) use crate::col::f2::gpu_plan_ops::{sift_r3_gpu_dv_mask, sift_r3_gpu_stage_has_pending};

pub(crate) use crate::f2d_storage_ffi::stor_pg::sift_r3_gpu_load_granule_view;
use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_gpu_admit_part_pg, sift_r3_gpu_key_prune_begin, sift_r3_gpu_needs_heap_vet,
    sift_r3_gpu_part_spans, sift_r3_gpu_plan_begin_walk, sift_r3_gpu_plan_cx_create,
    sift_r3_gpu_plan_desc_at, sift_r3_gpu_plan_part_begin, sift_r3_gpu_plan_part_end,
    sift_r3_gpu_plan_walk_end, sift_r3_gpu_query_view, sift_r3_gpu_release_pin,
};

pub(crate) fn release_pins(pv: &mut GpuPlanPriv) {
    if pv.released {
        return;
    }
    pv.released = true;
    for pp in &pv.parts {
        if !pp.pin_slot.is_null() {
            // SAFETY: detaches pin slot and decrements external hold once.
            unsafe { sift_r3_gpu_release_pin(pp.pin_slot) };
        }
    }
}

fn fold_signature(pv: &mut GpuPlanPriv) {
    let mut sig = 0u64;
    for c in 0..pv.ncols {
        let leaf = pv.leaf[c] as usize;
        pv.col_mask[(leaf >> 6) & 3] |= 1u64 << (leaf & 63);
        sig = pg_hash_combine64(sig, pv.leaf[c] as u64);
    }
    for pp in &pv.parts {
        sig = pg_hash_combine64(
            pg_hash_combine64(pg_hash_combine64(sig, u64::from(pp.part_id)), pp.part_gen),
            u64::from(pp.ng),
        );
        for c in 0..pv.ncols {
            sig = pg_hash_combine64(sig, u64::from(pp.phys[c]));
        }
        for k in 0..pp.nsel {
            sig = pg_hash_combine64(sig, u64::from(pv.local[(pp.g0 + k) as usize]));
        }
    }
    pv.sig = sig;
}

unsafe fn alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates in `cx` under `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(p)
}

/// # Safety
/// `q` valid `SiftGpuQuery *`; `mcxt` valid `MemoryContext`; `out` and `err` writable.
pub(crate) unsafe fn sift_rs_gpu_f2_plan(
    q: *const c_void,
    mcxt: *mut HostMemCtx,
    out: *mut *mut CSiftGpuPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut qv = CR3GpuQueryView {
            rel: ptr::null_mut(),
            heap: ptr::null_mut(),
            store: ptr::null_mut(),
            snap: ptr::null_mut(),
            loc: CRelFileLocator {
                spc_oid: 0,
                db_oid: 0,
                rel_number: 0,
            },
            ncols: 0,
            leaf: [0; SIFT_VK_MAXCOLS],
            kinds: [0; SIFT_VK_MAXCOLS],
            hints: [0; SIFT_VK_MAXCOLS],
            nin: 0,
            in_arr: ptr::null(),
            nzone: 0,
            zone: [CSiftGpuZoneCmp {
                col: 0,
                op: 0,
                val: 0,
            }; 8],
            ops: ptr::null(),
        };
        // SAFETY: extracts flat fields from `q`.
        unsafe { sift_r3_gpu_query_view(q, &mut qv) };
        let ncols = qv.ncols.max(0) as usize;

        // SAFETY: allocates `CSiftGpuPlan` in `mcxt`.
        let p_ptr = unsafe { alloc_in(mcxt, core::mem::size_of::<CSiftGpuPlan>(), true)? }
            .cast::<CSiftGpuPlan>();
        let pv_box = Box::new(GpuPlanPriv {
            rel: qv.rel,
            loc: qv.loc,
            ncols,
            leaf: qv.leaf,
            kinds: qv.kinds,
            parts: Vec::new(),
            part_of: Vec::new(),
            local: Vec::new(),
            gens: Vec::new(),
            manifest: 0,
            col_mask: [0; 4],
            sig: 0,
            plan_cx: ptr::null_mut(),
            load_cx: ptr::null_mut(),
            loaded_lo: 0,
            loaded_hi: 0,
            released: false,
        });
        let pv_raw = Box::into_raw(pv_box);
        let mut plan_cx: *mut HostMemCtx = ptr::null_mut();
        let mut load_cx: *mut HostMemCtx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates `plan_cx`, `load_cx` and registers `mcxt` reset callback to drop `pv_raw`.
        let st = unsafe {
            sift_r3_gpu_plan_cx_create(mcxt, pv_raw.cast(), &mut plan_cx, &mut load_cx, &mut eb)
        };
        if !st.is_ok() {
            // SAFETY: callback was not registered yet; drop `pv_raw`.
            unsafe { drop(Box::from_raw(pv_raw)) };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        // SAFETY: `pv_raw` and `p_ptr` are valid writable pointers.
        let (p, pv) = unsafe { (&mut *p_ptr, &mut *pv_raw) };
        pv.plan_cx = plan_cx;
        pv.load_cx = load_cx;
        p.priv_ = pv_raw.cast();
        p.ncols = ncols as u32;
        p.ops = qv.ops;
        for c in 0..ncols {
            p.zrange[c] = true;
        }

        let mut in_sorted: Vec<Option<Vec<i64>>> = Vec::with_capacity(qv.nin.max(0) as usize);
        for i in 0..qv.nin.max(0) as usize {
            // SAFETY: `i < qv.nin`.
            let inv = unsafe { &*qv.in_arr.add(i) };
            if inv.n >= ZONE_IN_SORT_MIN {
                // SAFETY: `inv.vals` holds `inv.n` entries.
                let mut v = unsafe { slice::from_raw_parts(inv.vals, inv.n as usize) }.to_vec();
                v.sort_unstable();
                in_sorted.push(Some(v));
            } else {
                in_sorted.push(None);
            }
        }

        let mut kp: *mut c_void = ptr::null_mut();
        let mut kp_possible = false;
        let mut kp_has_in = false;
        let mut kp_nkey = 0;
        // SAFETY: initializes key prune structures in `plan_cx`.
        host_try(|eb| unsafe {
            sift_r3_gpu_key_prune_begin(
                q,
                plan_cx,
                &mut kp,
                &mut kp_possible,
                &mut kp_has_in,
                &mut kp_nkey,
                eb,
            )
        })?;

        let mut has_staged = false;
        // SAFETY: checks staged pending rows/deletes.
        host_try(|eb| unsafe { sift_r3_gpu_stage_has_pending(qv.rel, &mut has_staged, eb) })?;
        if has_staged {
            copy_why_str(
                &mut p.why,
                "this transaction has rows or deletes of its own staged",
            );
        } else {
            let mut vet = false;
            // SAFETY: checks whether relation requires heap visibility-map vetting.
            host_try(|eb| unsafe { sift_r3_gpu_needs_heap_vet(q, &mut vet, eb) })?;
            if vet && qv.heap.is_null() {
                copy_why_str(&mut p.why, "the heap of the index is not at hand");
            } else {
                let mut walk: *mut c_void = ptr::null_mut();
                let mut manifest_ver = 0u64;
                let mut npartitions = 0;
                let mut xmin = 0u64;
                // SAFETY: opens hydrated plan snapshot & VM guard.
                host_try(|eb| unsafe {
                    sift_r3_gpu_plan_begin_walk(
                        q,
                        mcxt,
                        plan_cx,
                        vet,
                        &mut walk,
                        &mut manifest_ver,
                        &mut npartitions,
                        &mut xmin,
                        eb,
                    )
                })?;
                pv.manifest = manifest_ver;
                let walk_res = (|| -> Result<(), SiftError> {
                    for pi in 0..npartitions {
                        let mut np = 0;
                        let mut has_l0 = false;
                        let mut has_cd = false;
                        // SAFETY: opens partition pending-delete index.
                        host_try(|eb| unsafe {
                            sift_r3_gpu_plan_part_begin(
                                walk,
                                pi,
                                &mut np,
                                &mut has_l0,
                                &mut has_cd,
                                eb,
                            )
                        })?;
                        p.cpu_rest |= has_l0;
                        let part_res = (|| -> Result<(), SiftError> {
                            for j in 0..np {
                                let mut desc: *const CPartDesc = ptr::null();
                                let mut skip = false;
                                // SAFETY: fetches `j`-th part descriptor and key-overlap test.
                                host_try(|eb| unsafe {
                                    sift_r3_gpu_plan_desc_at(
                                        walk, pi, j, kp, kp_has_in, has_cd, &mut desc, &mut skip,
                                        eb,
                                    )
                                })?;
                                p.nparts += 1;
                                if skip {
                                    continue;
                                }
                                let mut cls = 0;
                                let mut why: *const c_char = ptr::null();
                                // SAFETY: `desc` is valid.
                                if !unsafe {
                                    sift_gpu_part_eligible(desc, xmin, &mut cls, &mut why)
                                } {
                                    copy_why(&mut p.why, why);
                                    p.cpu_rest = true;
                                    continue;
                                }
                                // Check leaf kinds before opening pin
                                let mut leaf_ok = true;
                                for c in 0..ncols {
                                    if !dict_leaf_ok(qv.kinds[c], qv.hints[c])
                                        && !sift_gpu_leaf_ok(qv.kinds[c], qv.hints[c])
                                    {
                                        leaf_ok = false;
                                        break;
                                    }
                                }
                                let mut adm = CR3AdmittedPart {
                                    pin: ptr::null_mut(),
                                    pin_slot: ptr::null_mut(),
                                    part: ptr::null(),
                                    gdir: ptr::null(),
                                    part_id: 0,
                                    part_gen: 0,
                                    ng: 0,
                                    part_ncols: 0,
                                    has_col_map: false,
                                    phys: [0; SIFT_VK_MAXCOLS],
                                    zone: [ptr::null_mut(); SIFT_VK_MAXCOLS],
                                    dict: [CSiftGpuDictView {
                                        n: 0,
                                        off: ptr::null(),
                                        bytes: ptr::null(),
                                    }; SIFT_VK_MAXCOLS],
                                    pend: ptr::null_mut(),
                                };
                                let mut ok = false;
                                // SAFETY: runs VM/pin/col-delta/col-map/zones/pending-mask admission.
                                host_try(|eb| unsafe {
                                    sift_r3_gpu_admit_part_pg(
                                        walk, pi, desc, cls, xmin, plan_cx, &mut adm, &mut why,
                                        &mut ok, eb,
                                    )
                                })?;
                                if !ok {
                                    copy_why(&mut p.why, why);
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if !leaf_ok {
                                    // SAFETY: releases pin if leaf check rejected.
                                    unsafe { sift_r3_gpu_release_pin(adm.pin_slot) };
                                    copy_why_str(
                                        &mut p.why,
                                        "a column is not an integer, a decimal, a float or a text the device decodes",
                                    );
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if cls == SIFT_VIS_PER_ROW {
                                    let mut settled = true;
                                    for g in 0..adm.ng as usize {
                                        // SAFETY: `g < adm.ng`.
                                        if !unsafe {
                                            sift_gpu_granule_eligible(desc, adm.gdir.add(g), xmin)
                                        } {
                                            settled = false;
                                            break;
                                        }
                                    }
                                    if !settled {
                                        // SAFETY: releases pin for unsettled part.
                                        unsafe { sift_r3_gpu_release_pin(adm.pin_slot) };
                                        copy_why_str(
                                            &mut p.why,
                                            "the inserters of some rows of the part are not settled for the snapshot",
                                        );
                                        p.cpu_rest = true;
                                        continue;
                                    }
                                }
                                pv.parts.push(PlanPart {
                                    pin: adm.pin,
                                    pin_slot: adm.pin_slot,
                                    part: adm.part,
                                    gdir: adm.gdir,
                                    part_id: adm.part_id,
                                    part_gen: adm.part_gen,
                                    g0: 0,
                                    ng: adm.ng,
                                    nsel: 0,
                                    part_ncols: adm.part_ncols,
                                    has_col_map: adm.has_col_map,
                                    phys: adm.phys,
                                    zone: adm.zone,
                                    dict: adm.dict,
                                    pend: adm.pend,
                                    spans: Vec::new(),
                                });
                            }
                            Ok(())
                        })();
                        // SAFETY: frees partition pending-delete index.
                        unsafe { sift_r3_gpu_plan_part_end(walk) };
                        part_res?;
                    }
                    Ok(())
                })();
                // SAFETY: always releases VM buffer held in `walk`.
                unsafe { sift_r3_gpu_plan_walk_end(walk) };
                walk_res?;
                p.ndevice = pv.parts.len() as u32;
            }
        }

        let total_ng: usize = pv.parts.iter().map(|pp| pp.ng as usize).sum();
        let alloc_ng = total_ng.max(1);
        // SAFETY: allocates plan granule/chunk/est_chunk arrays in `plan_cx`.
        p.gran = unsafe {
            alloc_in(
                plan_cx,
                alloc_ng * core::mem::size_of::<CSiftVkGranule>(),
                true,
            )?
        }
        .cast();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        p.chunk = unsafe {
            alloc_in(
                plan_cx,
                alloc_ng * ncols.max(1) * core::mem::size_of::<CSiftVkChunk>(),
                true,
            )?
        }
        .cast();
        p.est_chunk =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { alloc_in(plan_cx, alloc_ng * core::mem::size_of::<u32>(), true)? }.cast();
        pv.part_of = vec![0u32; alloc_ng];
        pv.local = vec![0u32; alloc_ng];
        pv.gens = Vec::with_capacity(pv.parts.len());

        let mut seen = [false; SIFT_VK_MAXCOLS];
        for pi in 0..pv.parts.len() {
            let part_gen = pv.parts[pi].part_gen;
            pv.gens.push(part_gen);
            pv.parts[pi].g0 = p.ngran;
            let ng = pv.parts[pi].ng;
            if !kp_possible {
                pv.parts[pi].spans.clear();
            } else if kp_nkey == 0 || pv.parts[pi].has_col_map {
                if ng > 0 {
                    pv.parts[pi].spans.push([0, ng]);
                }
            } else {
                let mut sp_ptr: *mut [u32; 2] = ptr::null_mut();
                let mut nsp = 0;
                // SAFETY: computes granule spans from part marks/zones.
                host_try(|eb| unsafe {
                    sift_r3_gpu_part_spans(
                        q,
                        pv.parts[pi].part,
                        kp,
                        plan_cx,
                        &mut sp_ptr,
                        &mut nsp,
                        eb,
                    )
                })?;
                if nsp > 0 && !sp_ptr.is_null() {
                    // SAFETY: `sp_ptr` holds `nsp` pairs.
                    pv.parts[pi].spans =
                        unsafe { slice::from_raw_parts(sp_ptr, nsp as usize) }.to_vec();
                }
            }

            for gl in 0..ng {
                if !in_spans(&pv.parts[pi].spans, gl)
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    || unsafe { zone_rules_out(&qv, &in_sorted, &pv.parts[pi], gl as usize) }
                {
                    continue;
                }
                let gi = p.ngran as usize;
                // SAFETY: `gl < ng`.
                let gd = unsafe { &*pv.parts[pi].gdir.add(gl as usize) };
                let pend_ptr = if pv.parts[pi].pend.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: `gl < ng`.
                    unsafe { *pv.parts[pi].pend.add(gl as usize) }
                };
                let mut mask_buf = [0u64; SIFT_DV_MASK_WORDS];
                let mut has_dg = false;
                // SAFETY: reads DV granule mask if present.
                host_try(|eb| unsafe {
                    sift_r3_gpu_dv_mask(
                        qv.rel,
                        pv.parts[pi].pin,
                        gl,
                        qv.snap,
                        mask_buf.as_mut_ptr(),
                        &mut has_dg,
                        eb,
                    )
                })?;
                let mut ndead = 0u32;
                let mut dead_ptr: *const u32 = ptr::null();
                if has_dg || !pend_ptr.is_null() {
                    if !pend_ptr.is_null() {
                        // SAFETY: `pend_ptr` holds `SIFT_DV_MASK_WORDS` u64s.
                        let pend = unsafe { slice::from_raw_parts(pend_ptr, SIFT_DV_MASK_WORDS) };
                        for w in 0..SIFT_DV_MASK_WORDS {
                            mask_buf[w] |= pend[w];
                        }
                    }
                    // SAFETY: counts dead bits in `mask_buf`.
                    ndead = unsafe { sift_gpu_dead_count(mask_buf.as_ptr()) };
                    if ndead > 0 {
                        // SAFETY: persists dead mask in `plan_cx`.
                        let dst = unsafe {
                            alloc_in(
                                plan_cx,
                                SIFT_DV_MASK_WORDS * core::mem::size_of::<u64>(),
                                false,
                            )?
                        }
                        .cast::<u64>();
                        // SAFETY: disjoint buffers of `SIFT_DV_MASK_WORDS` u64s.
                        unsafe {
                            ptr::copy_nonoverlapping(mask_buf.as_ptr(), dst, SIFT_DV_MASK_WORDS);
                        }
                        dead_ptr = dst.cast();
                    }
                }
                p.ngran += 1;
                // SAFETY: `gi < total_ng`.
                let g = unsafe { &mut *p.gran.add(gi) };
                g.id = gi as u32;
                g.nrows = u32::from(gd.nrows);
                g.dead = dead_ptr;
                p.dead_rows += u64::from(ndead);
                pv.part_of[gi] = pi as u32;
                pv.local[gi] = gl;
                let live = u64::from(gd.nrows) - u64::from(ndead);
                p.rows += live;
                p.scan_rows += live;
                p.enc_bytes += u64::from(gd.data_len) * (ncols as u64)
                    / u64::from(pv.parts[pi].part_ncols.max(1));
                let mut est = 0u32;
                for c in 0..ncols {
                    // SAFETY: `gl < ng` and `gi * ncols + c < total_ng * ncols`.
                    unsafe {
                        let z = &*pv.parts[pi].zone[c].add(gl as usize);
                        let ch_ptr = p.chunk.add(gi * ncols + c);
                        g.col[c] = ch_ptr;
                        (*ch_ptr).key = sift_gpu_chunk_key(
                            &qv.loc,
                            pv.parts[pi].part_id,
                            pv.parts[pi].part_gen,
                            pv.parts[pi].phys[c],
                            gl,
                        );
                        est = est.wrapping_add(
                            width_of(z, qv.kinds[c]) * u32::from(gd.nrows)
                                + u32::from(gd.nrows) / 8,
                        );
                        fold_zone(p, c, z, u32::from(gd.nrows), qv.kinds[c], &mut seen);
                    }
                }
                // SAFETY: `gi < total_ng`.
                unsafe { *p.est_chunk.add(gi) = est };
            }
            pv.parts[pi].nsel = p.ngran - pv.parts[pi].g0;
        }
        pv.gens.sort_unstable();
        // Text column ranges from max part dictionary size
        for c in 0..ncols {
            if !dict_leaf_ok(qv.kinds[c], qv.hints[c]) {
                continue;
            }
            let n = pv.parts.iter().map(|pp| pp.dict[c].n).max().unwrap_or(0);
            p.zmin[c] = 0;
            p.zmax[c] = i64::from(n) - 1;
            p.zrange[c] = n > 0;
        }
        fold_signature(pv);
        pv.loaded_lo = p.ngran;
        // SAFETY: `out` is writable.
        unsafe { *out = p_ptr };
        Ok(())
    })
}
