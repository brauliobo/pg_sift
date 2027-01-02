use crate::abi::consts::{SIFT_VIS_GRANULE_SETTLED, SIFT_VIS_PER_ROW};
use crate::f2::gpu_chunk::{SIFT_CELL_F8, SIFT_CELL_STR, SIFT_CHINT_AUTO, is_number_decoded, refusal, width_and_base};
use crate::f2::prefetch::CGranuleDesc;
use crate::host::f2_part::{sift_vis_granule_class, sift_vis_part_class};
use crate::host::types::CZone;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};
use sift_abi::format::{SIFT_DV_MASK_WORDS, SIFT_ZONE_NONE};
use sift_abi::sorted::set_meets_i64;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_gpu::job::DeadRows;
use sift_gpu::scan_exec::GpuPlanView;
use sift_gpu::sift_gpu_chunk_key;
use sift_gpu::vk_types::{SIFT_VK_MAXCOLS, SiftVkKey, SiftVkTabKey};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
/// A column that a scan reads. Programs, tests and results name it by its position in [`GpuColumns::columns`].
#[derive(Copy, Clone, Debug)]
pub struct GpuColumn {
    pub leaf: c_int,
    pub kind: u32,
    pub hint: u8,
}
impl GpuColumn {
    /// Strings that the dictionary of the part numbers.
    pub fn is_text(&self) -> bool {
        self.kind == SIFT_CELL_STR && self.hint == SIFT_CHINT_AUTO
    }
    pub fn is_float(&self) -> bool {
        self.kind == SIFT_CELL_F8
    }
}
/// `column IN (values)`.
#[derive(Clone, Debug)]
pub struct GpuInList {
    pub slot: usize,
    pub values: Vec<i64>,
}
/// `column op value`, for the operators that a range of values can rule out.
#[derive(Copy, Clone, Debug)]
pub struct GpuZoneTest {
    pub slot: usize,
    pub op: c_int,
    pub value: i64,
}
/// What a scan reads of a relation, and the tests that rule out whole granules.
#[derive(Debug)]
pub struct GpuColumns<'a> {
    pub rel: &'a HostRel,
    /// The table of an index.
    pub heap: Option<&'a HostRel>,
    pub snap: &'a HostSnap,
    pub columns: Vec<GpuColumn>,
    pub lists: Vec<GpuInList>,
    pub zones: Vec<GpuZoneTest>,
}
const ZONE_IN_SORT_MIN: usize = 8;
#[derive(Debug)]
pub(crate) struct PlanGranule {
    pub nrows: u32,
    pub dead: Option<Box<DeadRows>>,
}
/// The strings of a text column in one part, sorted: a chunk holds their positions.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuDictView {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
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
#[derive(Debug)]
pub(crate) struct PlanPart {
    pub pin: *mut c_void,
    pub pin_slot: *mut c_void,
    pub part: *const c_void,
    pub gdir: *const CGranuleDesc,
    pub part_id: u32,
    pub part_gen: u64,
    pub g0: u32,
    pub ng: u32,
    pub nsel: u32,
    pub part_ncols: u16,
    pub has_col_map: bool,
    pub phys: [u32; SIFT_VK_MAXCOLS],
    pub zone: [*mut CZone; SIFT_VK_MAXCOLS],
    pub dict: [CSiftGpuDictView; SIFT_VK_MAXCOLS],
    pub pend: *mut *mut u64,
    pub spans: Vec<[u32; 2]>,
}
/// The granules of a relation that the device reads for one scan. It holds their parts until it is dropped.
#[derive(Debug)]
pub struct GpuPlan {
    pub(crate) rel: *mut HostRel,
    pub(crate) ncols: usize,
    pub(crate) kinds: Vec<u32>,
    pub(crate) parts: Vec<PlanPart>,
    pub(crate) part_of: Vec<u32>,
    pub(crate) local: Vec<u32>,
    pub(crate) gran: Vec<PlanGranule>,
    /// The names of the chunks, granule by granule.
    pub(crate) keys: Vec<SiftVkKey>,
    pub(crate) view: *const sift_abi::handles::SiftPlanSnapshot,
    /// Names the whole plan; a range of it adds its bounds to `granules`.
    pub(crate) key: SiftVkTabKey,
    /// Has the chunks of a [`Loaded`](crate::f2::gpu_plan_ops::Loaded) while one lives.
    pub(crate) load_cx: *mut HostMemCtx,
}
#[inline]
pub fn pg_hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b.wrapping_add(0x49a0_f4dd_15e5_a8e3).wrapping_add(a << 54).wrapping_add(a >> 7)
}
/// The text of a reason that C or the storage gave, if any.
pub(crate) fn reason(msg: Option<&c_char>) -> Option<String> {
    msg.map(|p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}
fn fold_zone(p: &mut GpuPlanView, c: usize, z: &CZone, nrows: u32, kind: u32, seen: &mut [bool; SIFT_VK_MAXCOLS]) {
    if kind == SIFT_CELL_F8 {
        p.zrange[c] = false;
        return;
    }
    if kind == SIFT_CELL_STR || z.nnull >= nrows {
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
fn zone_rules_out(q: &GpuColumns<'_>, in_sorted: &[Option<Vec<i64>>], zones: &[&[CZone]], gl: usize) -> bool {
    let zone = |slot: usize| &zones[slot][gl];
    let test = |t: &GpuZoneTest| {
        let z = zone(t.slot);
        (z.flags & SIFT_ZONE_NONE) != 0
            || match t.op {
                SCMP_EQ => t.value < z.min || t.value > z.max,
                SCMP_LT => z.min >= t.value,
                SCMP_LE => z.min > t.value,
                SCMP_GT => z.max <= t.value,
                SCMP_GE => z.max < t.value,
                _ => false,
            }
    };
    let list = |(list, sorted): (&GpuInList, &Option<Vec<i64>>)| {
        let z = zone(list.slot);
        (z.flags & SIFT_ZONE_NONE) != 0
            || !sorted.as_ref().map_or_else(
                || list.values.iter().any(|&v| v >= z.min && v <= z.max),
                |sorted| set_meets_i64(sorted, z.min, z.max),
            )
    };
    q.zones.iter().any(test) || q.lists.iter().zip(in_sorted).any(list)
}
pub use crate::host::f2_part::sift_r3_gpu_load_granule_view;
pub use crate::{f2::gpu_plan_ops::sift_r3_gpu_dv_mask, f2::gpu_plan_ops::sift_r3_gpu_stage_has_pending};
use crate::{
    host::f2_store::sift_r3_gpu_admit_part_pg, host::f2_store::sift_r3_gpu_key_prune_begin,
    host::f2_store::sift_r3_gpu_needs_heap_vet, host::f2_store::sift_r3_gpu_part_spans,
    host::f2_store::sift_r3_gpu_plan_begin_walk, host::f2_store::sift_r3_gpu_plan_desc_at,
    host::f2_store::sift_r3_gpu_plan_part_begin, host::f2_store::sift_r3_gpu_plan_part_end,
    host::f2_store::sift_r3_gpu_plan_walk_end, host::f2_store::sift_r3_gpu_release_pin,
};
impl Drop for GpuPlan {
    fn drop(&mut self) {
        for part in &self.parts {
            // SAFETY: the plan took the pin of the part, and its memory context frees the slot after this.
            unsafe { sift_r3_gpu_release_pin(part.pin_slot) };
        }
    }
}
fn plan_key(plan: &GpuPlan, q: &GpuColumns<'_>, manifest_gen: u64) -> SiftVkTabKey {
    let loc = q.rel.locator();
    let mut key = SiftVkTabKey {
        spc: loc.spc_oid,
        db: loc.db_oid,
        rel: u64::from(loc.rel_number),
        manifest_gen,
        ..SiftVkTabKey::default()
    };
    let mut sig = 0u64;
    for &GpuColumn { leaf, .. } in &q.columns {
        key.col_mask[(leaf as usize >> 6) & 3] |= 1u64 << (leaf & 63);
        sig = pg_hash_combine64(sig, leaf as u64);
    }
    for pp in &plan.parts {
        sig = [u64::from(pp.part_id), pp.part_gen, u64::from(pp.ng)].into_iter().fold(sig, pg_hash_combine64);
        sig = pp.phys[..plan.ncols].iter().fold(sig, |sig, &col| pg_hash_combine64(sig, u64::from(col)));
        let granules = pp.g0 as usize..(pp.g0 + pp.nsel) as usize;
        sig = plan.local[granules].iter().fold(sig, |sig, &g| pg_hash_combine64(sig, u64::from(g)));
    }
    key.granules = sig;
    key
}
/// Fills `plan`, which lives in `plan_cx` below `mcxt`, with what the device reads for `q`.
pub(crate) fn plan_granules(
    pv: &mut GpuPlan,
    q: &GpuColumns<'_>,
    mcxt: sift_pg_base::pg::McxtRef<'_>,
    plan_cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<GpuPlanView, SiftError> {
    let mcxt = mcxt.as_ptr();
    unsafe {
        let (ncols, loc) = (q.columns.len(), q.rel.locator());
        (pv.rel, pv.ncols, pv.kinds) = (q.rel.as_ptr(), ncols, q.columns.iter().map(|column| column.kind).collect());
        let mut p = GpuPlanView {
            ncols: ncols as u32,
            zmin: vec![0; ncols],
            zmax: vec![0; ncols],
            zrange: vec![true; ncols],
            ..GpuPlanView::default()
        };
        let mut manifest = 0;
        let sorted = |list: &GpuInList| {
            let mut values = list.values.clone();
            values.sort_unstable();
            values
        };
        let in_sorted: Vec<_> =
            q.lists.iter().map(|list| (list.values.len() >= ZONE_IN_SORT_MIN).then(|| sorted(list))).collect();
        let (mut kp, mut kp_possible, mut kp_has_in) = (ptr::null_mut(), false, false);
        let mut kp_nkey = 0;
        sift_r3_gpu_key_prune_begin(q, plan_cx, &mut kp, &mut kp_possible, &mut kp_has_in, &mut kp_nkey)?;
        let mut has_staged = false;
        sift_r3_gpu_stage_has_pending(q.rel, &mut has_staged);
        if has_staged {
            p.why = "this transaction has rows or deletes of its own staged".into();
        } else {
            let mut vet = false;
            sift_r3_gpu_needs_heap_vet(q, &mut vet)?;
            if vet && q.heap.is_none() {
                p.why = "the heap of the index is not at hand".into();
            } else {
                let (mut walk, mut npartitions) = (ptr::null_mut(), 0);
                let mut xmin = 0u64;
                sift_r3_gpu_plan_begin_walk(
                    q,
                    mcxt.as_ref(),
                    plan_cx,
                    vet,
                    &mut walk,
                    &mut pv.view,
                    &mut manifest,
                    &mut npartitions,
                    &mut xmin,
                )?;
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
                                if let Some(why) = refusal(&*desc) {
                                    p.why = why.into();
                                    p.cpu_rest = true;
                                    continue;
                                }
                                let (cls, mut why) = (sift_vis_part_class(&*desc, false, xmin), ptr::null());
                                let leaf_ok = q
                                    .columns
                                    .iter()
                                    .all(|column| column.is_text() || is_number_decoded(column.kind, column.hint));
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
                                sift_r3_gpu_admit_part_pg(
                                    walk, pi, desc, cls, xmin, plan_cx, &mut adm, &mut why, &mut ok,
                                )?;
                                if !ok {
                                    p.why = reason(why.as_ref()).unwrap_or_default();
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if !leaf_ok {
                                    sift_r3_gpu_release_pin(adm.pin_slot);
                                    p.why =
                                        "a column is not an integer, a decimal, a float or a text the device decodes"
                                            .into();
                                    p.cpu_rest = true;
                                    continue;
                                }
                                if cls == SIFT_VIS_PER_ROW {
                                    let settled =
                                        sift_pg_base::view::slice_i32(adm.gdir, adm.ng as i32).iter().all(|gd| {
                                            sift_vis_granule_class(&*desc, gd, 0, false, xmin)
                                                == SIFT_VIS_GRANULE_SETTLED
                                        });
                                    if !settled {
                                        sift_r3_gpu_release_pin(adm.pin_slot);
                                        p.why =
                                            "the inserters of some rows of the part are not settled for the snapshot"
                                                .into();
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
        let mut seen = [false; SIFT_VK_MAXCOLS];
        for pi in 0..pv.parts.len() {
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
                let nsp = sift_pg_base::guard::host_out(0, |output, eb| {
                    sift_r3_gpu_part_spans(q, pv.parts[pi].part.cast(), kp, plan_cx, &mut sp_ptr, output, eb)
                })?;
                pv.parts[pi].spans = sift_pg_base::view::slice_i32(sp_ptr, nsp).to_vec();
            }
            let part = &pv.parts[pi];
            let directory = sift_pg_base::guard::opt_slice(part.gdir, ng as usize);
            let pends = sift_pg_base::view::slice_i32(part.pend, ng as i32);
            let mut zones: [&[CZone]; SIFT_VK_MAXCOLS] = [&[]; SIFT_VK_MAXCOLS];
            for (column, &data) in zones[..ncols].iter_mut().zip(&part.zone) {
                *column = sift_pg_base::guard::opt_slice(data, directory.len());
            }
            for (index, gd) in directory.iter().enumerate() {
                let gl = index as u32;
                if !in_spans(&part.spans, gl) || zone_rules_out(q, &in_sorted, &zones[..ncols], index) {
                    continue;
                }
                let pend_ptr = pends.get(index).copied().unwrap_or(ptr::null_mut());
                let mut mask_buf = [0u64; SIFT_DV_MASK_WORDS];
                let has_dg = sift_r3_gpu_dv_mask(q.rel, &*pv.parts[pi].pin.cast(), gl, Some(q.snap), &mut mask_buf)?;
                let mut ndead = 0u32;
                let mut dead = None;
                if has_dg || !pend_ptr.is_null() {
                    if !pend_ptr.is_null() {
                        let pend = sift_pg_base::guard::opt_slice(pend_ptr, SIFT_DV_MASK_WORDS);
                        for w in 0..SIFT_DV_MASK_WORDS {
                            mask_buf[w] |= pend[w];
                        }
                    }
                    ndead = mask_buf.iter().map(|word| word.count_ones()).sum();
                    if ndead > 0 {
                        let half = |at: usize| (mask_buf[at / 2] >> (32 * (at % 2))) as u32;
                        dead = Some(Box::new(core::array::from_fn(half)));
                    }
                }
                p.ngran += 1;
                pv.gran.push(PlanGranule { nrows: u32::from(gd.nrows), dead });
                p.dead_rows += u64::from(ndead);
                pv.part_of.push(pi as u32);
                pv.local.push(gl);
                let live = u64::from(gd.nrows) - u64::from(ndead);
                p.rows += live;
                p.scan_rows += live;
                p.enc_bytes += u64::from(gd.data_len) * (ncols as u64) / u64::from(pv.parts[pi].part_ncols.max(1));
                let mut est = 0u32;
                for c in 0..ncols {
                    let z = &zones[c][index];
                    let (rel, phys) = (u64::from(loc.rel_number), part.phys[c]);
                    let key = sift_gpu_chunk_key(loc.spc_oid, loc.db_oid, rel, part.part_id, part.part_gen, phys, gl);
                    pv.keys.push(key);
                    let width = width_and_base(z, pv.kinds[c]).map_or(0, |(width, _)| width);
                    est = est.wrapping_add(width * u32::from(gd.nrows) + u32::from(gd.nrows) / 8);
                    fold_zone(&mut p, c, z, u32::from(gd.nrows), pv.kinds[c], &mut seen);
                }
                p.est_chunk.push(est);
            }
            pv.parts[pi].nsel = p.ngran - pv.parts[pi].g0;
        }
        for (c, _) in q.columns.iter().enumerate().filter(|(_, column)| column.is_text()) {
            let n = pv.parts.iter().map(|pp| pp.dict[c].n).max().unwrap_or(0);
            p.zmin[c] = 0;
            p.zmax[c] = i64::from(n) - 1;
            p.zrange[c] = n > 0;
        }
        pv.key = plan_key(pv, q, manifest);
        Ok(p)
    }
}
