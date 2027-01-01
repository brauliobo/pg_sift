use crate::f2::prefetch::CGranuleDesc;
use crate::host::agg::sift_gpu_dead_count;
use crate::host::types::CZone;
use crate::{
    f2::gpu_chunk::CSiftVkChunk, f2::gpu_chunk::SIFT_CELL_F8, f2::gpu_chunk::SIFT_CELL_STR,
    f2::gpu_chunk::SIFT_CHINT_AUTO, f2::gpu_chunk::part_class, f2::gpu_chunk::sift_gpu_chunk_key,
    f2::gpu_chunk::sift_gpu_granule_eligible, f2::gpu_chunk::sift_gpu_leaf_ok,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::{SIFT_DV_MASK_WORDS, SIFT_ZONE_NONE};
use sift_abi::sorted::set_meets_i64;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_gpu::vk_types::{SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::{
    CSiftAggSpec, CSiftGpuDictQual, CSiftStoreSchemaFull, CSiftVexprProg, CSiftVkTopk, SIFT_GPU_ZONE_TESTS,
    SIFT_VEXPR_MAX_MASKS,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use std::borrow::Cow;
/// Full C-ABI mirror of `SiftGpuQuery` (`src/agg/ext.h`, size 736).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuQueryFull {
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
    pub ops: *const c_void,
    pub sch: CSiftStoreSchemaFull,
    pub live_rows: f64,
    pub snap: *mut sift_abi::HostSnap,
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
const _: () = assert!(core::mem::size_of::<CSiftGpuQueryFull>() == 736);
const ZONE_IN_SORT_MIN: u32 = 8;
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
/// C-ABI mirror of `SiftGpuIn` in `src/agg/ext.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuIn {
    pub col: c_int,
    pub negate: bool,
    pub n: u32,
    pub vals: *const i64,
}
/// C-ABI mirror of `SiftGpuZoneCmp` in `src/agg/ext.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuZoneCmp {
    pub col: c_int,
    pub op: c_int,
    pub val: i64,
}
/// C-ABI mirror of `SiftGpuPlan` in `src/agg/ext.h`.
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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3GpuQueryView {
    pub rel: *mut HostRel,
    pub heap: *mut HostRel,
    pub store: *mut c_void,
    pub snap: *mut sift_abi::HostSnap,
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
#[derive(Debug)]
pub(super) struct PlanPart {
    pub(super) admitted: CR3AdmittedPart,
    pub(super) g0: u32,
    pub(super) nsel: u32,
    spans: Vec<[u32; 2]>,
}
#[derive(Debug)]
pub struct GpuPlanPriv {
    pub(super) rel: *mut HostRel,
    pub(super) loc: CRelFileLocator,
    pub(super) ncols: usize,
    pub(super) leaf: [c_int; SIFT_VK_MAXCOLS],
    pub(super) kinds: [c_int; SIFT_VK_MAXCOLS],
    pub(super) parts: Vec<PlanPart>,
    pub(super) part_of: Vec<u32>,
    pub(super) local: Vec<u32>,
    pub view: *const sift_abi::handles::SiftPlanSnapshot,
    pub(super) manifest: u64,
    pub(super) col_mask: [u64; 4],
    pub(super) sig: u64,
    pub(super) plan_cx: *mut HostMemCtx,
    pub(super) load_cx: *mut HostMemCtx,
    pub(super) loaded_lo: u32,
    pub(super) loaded_hi: u32,
    pub(super) released: bool,
}
#[inline]
pub fn pg_hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b.wrapping_add(0x49a0_f4dd_15e5_a8e3).wrapping_add(a << 54).wrapping_add(a >> 7)
}
#[inline]
fn dict_leaf_ok(kind: c_int, hint: u8) -> bool {
    kind as u32 == SIFT_CELL_STR && hint == SIFT_CHINT_AUTO
}
#[inline]
fn copy_why(dst: &mut [u8; 96], bytes: &[u8]) {
    dst.fill(0);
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
fn fold_zone(p: &mut CSiftGpuPlan, c: usize, z: &CZone, nrows: u32, kind: c_int, seen: &mut [bool; SIFT_VK_MAXCOLS]) {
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
fn in_spans(spans: &[[u32; 2]], gl: u32) -> bool {
    let idx = spans.partition_point(|s| s[1] <= gl);
    idx < spans.len() && gl >= spans[idx][0]
}
fn zone_rules_out(
    comparisons: &[CSiftGpuZoneCmp],
    sets: &[(usize, Cow<'_, [i64]>)],
    zones: &[&[CZone]],
    gl: usize,
) -> bool {
    for t in comparisons {
        let z = &zones[t.col as usize][gl];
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
    sets.iter().any(|(col, values)| {
        let z = &zones[*col][gl];
        (z.flags & SIFT_ZONE_NONE) != 0
            || !match values {
                Cow::Owned(sorted) => set_meets_i64(sorted, z.min, z.max),
                Cow::Borrowed(vals) => vals.iter().any(|&v| v >= z.min && v <= z.max),
            }
    })
}
use crate::f2::gpu_plan_ops::sift_r3_gpu_dv_mask;
pub use crate::host::f2_part::sift_r3_gpu_load_granule_view;
use crate::{
    host::f2_store::sift_r3_gpu_admit_part_pg, host::f2_store::sift_r3_gpu_key_prune_begin,
    host::f2_store::sift_r3_gpu_needs_heap_vet, host::f2_store::sift_r3_gpu_part_spans,
    host::f2_store::sift_r3_gpu_plan_begin_walk, host::f2_store::sift_r3_gpu_plan_cx_create,
    host::f2_store::sift_r3_gpu_plan_desc_at, host::f2_store::sift_r3_gpu_plan_part_begin,
    host::f2_store::sift_r3_gpu_plan_part_end, host::f2_store::sift_r3_gpu_plan_walk_end,
    host::f2_store::sift_r3_gpu_query_view, host::f2_store::sift_r3_gpu_release_pin,
};
pub(super) fn release_pins(pv: &mut GpuPlanPriv) {
    if pv.released {
        return;
    }
    pv.released = true;
    for pp in &pv.parts {
        if !pp.admitted.pin_slot.is_null() {
            unsafe { sift_r3_gpu_release_pin(pp.admitted.pin_slot) };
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
            pg_hash_combine64(pg_hash_combine64(sig, u64::from(pp.admitted.part_id)), pp.admitted.part_gen),
            u64::from(pp.admitted.ng),
        );
        for c in 0..pv.ncols {
            sig = pg_hash_combine64(sig, u64::from(pp.admitted.phys[c]));
        }
        for k in 0..pp.nsel {
            sig = pg_hash_combine64(sig, u64::from(pv.local[(pp.g0 + k) as usize]));
        }
    }
    pv.sig = sig;
}
sift_pg_base::from_zeros!(CSiftGpuPlan);
sift_pg_base::from_zeros!(CSiftVkGranule);

/// The query and its relations must stay live until the plan is released.
pub(super) unsafe fn sift_rs_gpu_f2_plan<'cx>(
    query: &CSiftGpuQueryFull,
    mcxt: McxtRef<'cx>,
) -> Result<&'cx mut CSiftGpuPlan, SiftError> {
    unsafe {
        let q = ptr::from_ref(query).cast();
        let mut qv = CR3GpuQueryView {
            rel: ptr::null_mut(),
            heap: ptr::null_mut(),
            store: ptr::null_mut(),
            snap: ptr::null_mut(),
            loc: CRelFileLocator { spc_oid: 0, db_oid: 0, rel_number: 0 },
            ncols: 0,
            leaf: [0; SIFT_VK_MAXCOLS],
            kinds: [0; SIFT_VK_MAXCOLS],
            hints: [0; SIFT_VK_MAXCOLS],
            nin: 0,
            in_arr: ptr::null(),
            nzone: 0,
            zone: [CSiftGpuZoneCmp { col: 0, op: 0, val: 0 }; 8],
            ops: ptr::null(),
        };
        sift_r3_gpu_query_view(q, &mut qv);
        let ncols = qv.ncols.max(0) as usize;
        let p = mcxt.zeroed::<CSiftGpuPlan>()?.leak();
        let pv_box = Box::new(GpuPlanPriv {
            rel: qv.rel,
            loc: qv.loc,
            ncols,
            leaf: qv.leaf,
            kinds: qv.kinds,
            parts: Vec::new(),
            part_of: Vec::new(),
            local: Vec::new(),
            view: ptr::null(),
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
        let (mut plan_cx, mut load_cx) = (ptr::null_mut(), ptr::null_mut());
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_gpu_plan_cx_create(mcxt.as_ptr(), pv_raw.cast(), &mut plan_cx, &mut load_cx, &mut eb);
        if !st.is_ok() {
            sift_pg_base::guard::drop_raw_box(pv_raw);
            return Err(sift_pg_base::guard::err_from_buf(st, &eb));
        }
        let pv = &mut *pv_raw;
        pv.plan_cx = plan_cx;
        pv.load_cx = load_cx;
        p.priv_ = pv_raw.cast();
        p.ncols = ncols as u32;
        p.ops = qv.ops;
        for c in 0..ncols {
            p.zrange[c] = true;
        }
        let comparisons = &qv.zone[..qv.nzone.max(0) as usize];
        let mut sets = Vec::new();
        for inv in opt_slice(qv.in_arr, qv.nin.max(0) as usize).iter().filter(|inv| !inv.negate) {
            let mut values = Cow::Borrowed(opt_slice(inv.vals, inv.n as usize));
            if inv.n >= ZONE_IN_SORT_MIN {
                values.to_mut().sort_unstable();
            }
            sets.push((inv.col as usize, values));
        }
        let (mut kp, mut kp_possible, mut kp_has_in) = (ptr::null_mut(), false, false);
        let mut kp_nkey = 0;
        sift_r3_gpu_key_prune_begin(q, plan_cx, &mut kp, &mut kp_possible, &mut kp_has_in, &mut kp_nkey)?;
        if crate::host::f2_store::sift_stage_has_pending(qv.rel) {
            copy_why(&mut p.why, b"this transaction has rows or deletes of its own staged");
        } else {
            let mut vet = false;
            sift_r3_gpu_needs_heap_vet(q, &mut vet)?;
            if vet && qv.heap.is_null() {
                copy_why(&mut p.why, b"the heap of the index is not at hand");
            } else {
                let (mut walk, mut manifest_ver, mut npartitions) = (ptr::null_mut(), 0u64, 0);
                let mut xmin = 0u64;
                sift_r3_gpu_plan_begin_walk(
                    q,
                    mcxt.as_ptr(),
                    plan_cx,
                    vet,
                    &mut walk,
                    &mut pv.view,
                    &mut manifest_ver,
                    &mut npartitions,
                    &mut xmin,
                )?;
                pv.manifest = manifest_ver;
                let walk_res = (|| -> Result<(), SiftError> {
                    for pi in 0..npartitions {
                        let (mut np, mut has_l0, mut has_cd) = (0, false, false);
                        sift_r3_gpu_plan_part_begin(walk, pi, &mut np, &mut has_l0, &mut has_cd)?;
                        p.cpu_rest |= has_l0;
                        let part_res = (|| -> Result<(), SiftError> {
                            for j in 0..np {
                                let (mut desc, mut skip) = (ptr::null(), false);
                                sift_r3_gpu_plan_desc_at(walk, pi, j, kp, kp_has_in, has_cd, &mut desc, &mut skip)?;
                                p.nparts += 1;
                                if skip {
                                    continue;
                                }
                                let cls = match part_class(&*desc, xmin) {
                                    Ok(class) => class,
                                    Err(reason) => {
                                        copy_why(&mut p.why, reason.to_bytes());
                                        p.cpu_rest = true;
                                        continue;
                                    }
                                };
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
                                    dict: [CSiftGpuDictView { n: 0, off: ptr::null(), bytes: ptr::null() };
                                        SIFT_VK_MAXCOLS],
                                    pend: ptr::null_mut(),
                                };
                                let mut ok = false;
                                let mut why = ptr::null();
                                sift_r3_gpu_admit_part_pg(
                                    walk, pi, desc, cls, xmin, plan_cx, &mut adm, &mut why, &mut ok,
                                )?;
                                if !ok {
                                    copy_why(&mut p.why, sift_pg_base::cstr::cstr_bytes(why));
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if !leaf_ok {
                                    sift_r3_gpu_release_pin(adm.pin_slot);
                                    copy_why(
                                        &mut p.why,
                                        b"a column is not an integer, a decimal, a float or a text the device decodes",
                                    );
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if cls == SIFT_VIS_PER_ROW {
                                    let directory = sift_pg_base::guard::opt_slice(adm.gdir, adm.ng as usize);
                                    if !directory.iter().all(|gd| sift_gpu_granule_eligible(&*desc, gd, xmin)) {
                                        sift_r3_gpu_release_pin(adm.pin_slot);
                                        copy_why(
                                            &mut p.why,
                                            b"the inserters of some rows of the part are not settled for the snapshot",
                                        );
                                        p.cpu_rest = true;
                                        continue;
                                    }
                                }
                                pv.parts.push(PlanPart { admitted: adm, g0: 0, nsel: 0, spans: Vec::new() });
                            }
                            Ok(())
                        })();
                        sift_r3_gpu_plan_part_end(walk);
                        part_res?;
                    }
                    Ok(())
                })();
                sift_r3_gpu_plan_walk_end(walk);
                walk_res?;
                p.ndevice = pv.parts.len() as u32;
            }
        }
        let total_ng: usize = pv.parts.iter().map(|pp| pp.admitted.ng as usize).sum();
        let alloc_ng = total_ng.max(1);
        let storage = McxtRef::from_raw(plan_cx);
        let granules = storage.alloc_zeroed_slice::<CSiftVkGranule>(alloc_ng)?;
        let chunks = storage.alloc_zeroed_slice::<CSiftVkChunk>(alloc_ng * ncols.max(1))?;
        let estimates = storage.alloc_zeroed_slice::<u32>(alloc_ng)?;
        pv.part_of = vec![0u32; alloc_ng];
        pv.local = vec![0u32; alloc_ng];
        let mut seen = [false; SIFT_VK_MAXCOLS];
        for pi in 0..pv.parts.len() {
            pv.parts[pi].g0 = p.ngran;
            let part = &mut pv.parts[pi];
            let admitted = &part.admitted;
            let ng = admitted.ng;
            let directory = opt_slice(admitted.gdir, ng as usize);
            let zones = admitted.zone.map(|z| opt_slice(z, ng as usize));
            let pending = opt_slice(admitted.pend, ng as usize);
            if !kp_possible {
                part.spans.clear();
            } else if kp_nkey == 0 || admitted.has_col_map {
                if ng > 0 {
                    part.spans.push([0, ng]);
                }
            } else {
                let mut sp_ptr: *mut [u32; 2] = ptr::null_mut();
                let nsp = sift_pg_base::guard::host_out(0, |output, eb| {
                    sift_r3_gpu_part_spans(q, admitted.part.cast(), kp, plan_cx, &mut sp_ptr, output, eb)
                })?;
                if nsp > 0 && !sp_ptr.is_null() {
                    part.spans = sift_pg_base::guard::opt_slice(sp_ptr, nsp.max(0) as usize).to_vec();
                }
            }
            for gl in 0..ng {
                if !in_spans(&part.spans, gl) || zone_rules_out(comparisons, &sets, &zones, gl as usize) {
                    continue;
                }
                let gi = p.ngran as usize;
                let gd = &directory[gl as usize];
                let pend_ptr = pending.get(gl as usize).copied().unwrap_or(ptr::null_mut());
                let mask = sift_r3_gpu_dv_mask(&*qv.rel, &*admitted.pin.cast(), gl, qv.snap.as_ref())?;
                let mut ndead = 0u32;
                let mut dead_ptr: *const u32 = ptr::null();
                if mask.is_some() || !pend_ptr.is_null() {
                    let mut mask_buf = mask.unwrap_or([0; SIFT_DV_MASK_WORDS]);
                    if !pend_ptr.is_null() {
                        let pend = sift_pg_base::guard::opt_slice(pend_ptr, SIFT_DV_MASK_WORDS);
                        for w in 0..SIFT_DV_MASK_WORDS {
                            mask_buf[w] |= pend[w];
                        }
                    }
                    ndead = sift_gpu_dead_count(mask_buf.as_ptr());
                    if ndead > 0 {
                        dead_ptr = storage.alloc_slice(&mask_buf)?.as_ptr().cast();
                    }
                }
                p.ngran += 1;
                let g = &mut granules[gi];
                g.id = gi as u32;
                g.nrows = u32::from(gd.nrows);
                g.dead = dead_ptr;
                p.dead_rows += u64::from(ndead);
                pv.part_of[gi] = pi as u32;
                pv.local[gi] = gl;
                let live = u64::from(gd.nrows) - u64::from(ndead);
                p.rows += live;
                p.scan_rows += live;
                p.enc_bytes += u64::from(gd.data_len) * (ncols as u64) / u64::from(admitted.part_ncols.max(1));
                let mut est = 0u32;
                for c in 0..ncols {
                    let z = &zones[c][gl as usize];
                    let chunk = &mut chunks[gi * ncols + c];
                    chunk.key = sift_gpu_chunk_key(&qv.loc, admitted.part_id, admitted.part_gen, admitted.phys[c], gl);
                    est = est.wrapping_add(width_of(z, qv.kinds[c]) * u32::from(gd.nrows) + u32::from(gd.nrows) / 8);
                    fold_zone(p, c, z, u32::from(gd.nrows), qv.kinds[c], &mut seen);
                }
                estimates[gi] = est;
            }
            part.nsel = p.ngran - part.g0;
        }
        for c in 0..ncols {
            if !dict_leaf_ok(qv.kinds[c], qv.hints[c]) {
                continue;
            }
            let n = pv.parts.iter().map(|pp| pp.admitted.dict[c].n).max().unwrap_or(0);
            p.zmin[c] = 0;
            p.zmax[c] = i64::from(n) - 1;
            p.zrange[c] = n > 0;
        }
        p.chunk = chunks.as_mut_ptr();
        for (gi, g) in granules[..p.ngran as usize].iter_mut().enumerate() {
            for c in 0..ncols {
                g.col[c] = p.chunk.add(gi * ncols + c);
            }
        }
        p.gran = granules.as_mut_ptr();
        p.est_chunk = estimates.as_mut_ptr();
        fold_signature(pv);
        pv.loaded_lo = p.ngran;
        Ok(p)
    }
}

#[test]
fn gpu_refusal_is_terminated_and_replaces_the_previous_reason() {
    let mut dst = [0; 96];
    copy_why(&mut dst, &[b'x'; 100]);
    assert_eq!(dst[94], b'x');
    assert_eq!(dst[95], 0);
    copy_why(&mut dst, b"cpu");
    assert_eq!(&dst[..3], b"cpu");
    assert!(dst[3..].iter().all(|&b| b == 0));
}

#[test]
fn zone_filters_include_endpoints_and_reject_empty_granules() {
    let zones =
        [CZone { min: 3, max: 7, nnull: 0, flags: 0 }, CZone { min: 3, max: 7, nnull: 2, flags: SIFT_ZONE_NONE }];
    let columns = [&zones[..]];
    for values in [Cow::Borrowed(&[9, 3][..]), Cow::Owned(vec![1, 7])] {
        let sets = [(0, values)];
        assert!(!zone_rules_out(&[], &sets, &columns, 0));
        assert!(zone_rules_out(&[], &sets, &columns, 1));
    }
    assert!(zone_rules_out(&[], &[(0, Cow::Borrowed(&[2, 8]))], &columns, 0));
    let cmp = CSiftGpuZoneCmp { col: 0, op: SCMP_GT, val: 7 };
    assert!(zone_rules_out(&[cmp], &[], &columns, 0));
    assert!(!zone_rules_out(&[CSiftGpuZoneCmp { op: SCMP_GE, ..cmp }], &[], &columns, 0));
}
