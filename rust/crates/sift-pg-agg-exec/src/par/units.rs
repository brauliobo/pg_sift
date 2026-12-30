use crate::abi::par::{
    CMemoryContextCallback, CSiftAggParDsmHdr, CSiftAggParNode, CSiftMorsel, CSiftMorselLanePlan,
    CSiftMorselQueue, CSiftParPartHdr, CSiftParPlan, SAGG_P_ROWS, SIFT_CMP_GT,
};
use crate::abi::pg_leaves::{
    BLCKSZ, FileSetDeleteAll, FileSetInit, c_try, ereport_err, invariant_check, mcxt_alloc,
    ordering_op_properties, palloc, palloc0, pg_realloc, phase_visit, pwt_pg_entry, sift_mem_fits,
    sift_spool_arena_init, sift_spool_delete, sift_spool_export, sift_spool_open,
    sift_spool_shared,
};
use crate::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::abi::win_topn::{CSiftF2Bound, CSiftSpoolArena, CSiftSpoolRef, CSiftStoreParOps};
use crate::host::{sift_rs_par_unit_excluded, sift_rs_par_zone_bound_type};
use crate::par::exec_bridges::{sift_rs_par_reduce_unit_zones, sift_rs_par_sort_stream_units};
use crate::par::node::{par_src_begin, sift_agg_par_leader_bytes, sift_agg_src_par};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::pg::externs::{MemoryContextRegisterResetCallback, pfree};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::runtime::shm_morsel::{
    sift_morsel_lane_plan_add, sift_morsel_lane_plan_finish, sift_morsel_lane_plan_init,
    sift_morsel_set_lanes,
};
use sift_pg_core::sys::runtime::spool::{
    sift_spool_arena_size, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_seek,
    sift_spool_write,
};
const UNITS_ARENA_MAX_BYTES: usize = 1024 * 1024;
const UNIT_ZONE_SIZE: usize = 56;
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
struct UnitRecHdr {
    start: u32,
    known: u32,
    best_val: i64,
}
#[repr(C, align(8))]
struct UnitsHdr {
    all: CSiftParPartHdr,
    files: [u8; 44],
    _pad0: u32,
    refs: CSiftSpoolRef,
    dead: CSiftSpoolRef,
    cdview: CSiftSpoolRef,
    width: usize,
    nrefs: u64,
    total_work: u64,
    zone_ordered: bool,
    _pad1: [u8; 7],
}
#[repr(C)]
struct UWriter {
    units: *mut UnitsHdr,
    refs: *mut sift_abi::handles::SiftSpool,
    dead: *mut sift_abi::handles::SiftSpool,
    cdview: *mut sift_abi::handles::SiftSpool,
    ops: *const CSiftStoreParOps,
    scan: *mut sift_abi::handles::SiftAggScan,
    zbuf: *mut u8,
    zcap: u32,
    attno: i16,
    zone_order: bool,
    desc: bool,
    nulls_first: bool,
    cdview_started: bool,
    child: u16,
}
#[repr(C)]
struct UMember {
    dead: *mut sift_abi::handles::SiftSpool,
    start: u64,
    end: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParReader {
    refs: *mut sift_abi::handles::SiftSpool,
    dead: *mut sift_abi::handles::SiftSpool,
    cdview: *mut sift_abi::handles::SiftSpool,
    rref: *mut CSiftParPartHdr,
    rec: UnitRecHdr,
}
#[inline]
unsafe fn units_arena(u: *mut UnitsHdr) -> *mut CSiftSpoolArena {
    unsafe { u.add(1).cast() }
}
fn spec_zord(sp: &CSiftAggSpec) -> Result<Option<(bool, bool, i16)>, SiftError> {
    unsafe {
        if !sp.rows || (sp.par_strategy as u32) != SAGG_P_ROWS || sp.rows_unbounded || sp.ntopk <= 0
        {
            return Ok(None);
        }
        let k0 = &*sp.key.add(sp.topk_item[0].pos as usize);
        if k0.derive != 0
            || k0.src != SAGG_SRC_ATTR
            || k0.jmember > 0
            || k0.attno <= 0
            || !sift_rs_par_zone_bound_type(k0.typid)
        {
            return Ok(None);
        }
        let ordering = ordering_op_properties(sp.topk_item[0].sortop)?;
        let desc = ordering.is_some_and(|(_, _, strategy)| strategy == SIFT_CMP_GT);
        Ok(Some((desc, sp.topk_item[0].nulls_first, k0.attno as i16)))
    }
}
unsafe extern "C" fn write_page_cb(arg: *mut c_void, pg: *const CSiftParPlan) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(6);
            let (w, pg) = (&mut *arg.cast::<UWriter>(), &*pg);
            let u = &mut *w.units;
            if pg.cdview_bytes > 0 {
                if !w.cdview_started {
                    let z = 0u64;
                    c_try(|| sift_spool_write(w.cdview, (&raw const z).cast(), 8))?;
                    w.cdview_started = true;
                }
                c_try(|| sift_spool_write(w.cdview, pg.cdview.cast(), pg.cdview_bytes as usize))?;
            }
            if pg.nstaged != 0 {
                let bytes = (pg.nstaged as usize) * size_of::<u64>();
                c_try(|| sift_spool_write(w.dead, pg.staged_dead.cast(), bytes))?;
            }
            for i in 0..pg.nrefs {
                let rf = pg
                    .refs
                    .byte_add((i as usize) * pg.ref_bytes)
                    .cast::<CSiftParPartHdr>();
                let mut h = *rf;
                let mut rec = UnitRecHdr {
                    start: u.all.ngranules,
                    known: 0,
                    best_val: 0,
                };
                if h.ngranules == 0 {
                    continue;
                }
                if h.ngranules > u32::MAX - rec.start {
                    return Err(ereport_err(
                        0,
                        "too many granules for a parallel scan",
                        None,
                        Some("Set max_parallel_workers_per_gather to zero."),
                    ));
                }
                invariant_check(
                    u.nrefs == 0 || u.width == pg.ref_bytes,
                    "parallel sources share a descriptor width",
                )?;
                if w.zone_order
                    && let Some(zones_fn) = (*w.ops).zones
                {
                    let one = CSiftParPlan {
                        refs: (rf as *mut u8).cast(),
                        ref_bytes: pg.ref_bytes,
                        nrefs: 1,
                        _pad0: 0,
                        staged_dead: ptr::null_mut(),
                        nstaged: 0,
                        _pad1: 0,
                        cdview: ptr::null_mut(),
                        cdview_bytes: 0,
                    };
                    if h.ngranules > w.zcap {
                        let nc = h.ngranules.max(w.zcap.saturating_mul(2));
                        let sz = (nc as usize) * UNIT_ZONE_SIZE;
                        w.zbuf = if !w.zbuf.is_null() {
                            pg_realloc(w.zbuf, sz)?.cast()
                        } else {
                            palloc(sz)?.cast()
                        };
                        w.zcap = nc;
                    }
                    if c_try(|| zones_fn(w.scan, &raw const one, w.attno, w.zbuf.cast()))? {
                        let mut best = 0i64;
                        if sift_rs_par_reduce_unit_zones(
                            opt_slice(w.zbuf.cast(), h.ngranules as usize),
                            w.desc,
                            w.nulls_first,
                            &raw mut best,
                        ) {
                            rec.known = 1;
                            rec.best_val = best;
                        }
                    }
                }
                h.child_idx = w.child;
                let tail_len = pg.ref_bytes - size_of::<CSiftParPartHdr>();
                c_try(|| {
                    sift_spool_write(w.refs, (&raw const rec).cast(), size_of::<UnitRecHdr>());
                    sift_spool_write(w.refs, (&raw const h).cast(), size_of::<CSiftParPartHdr>());
                    if tail_len != 0 {
                        sift_spool_write(w.refs, rf.add(1).cast(), tail_len);
                    }
                })?;
                u.width = pg.ref_bytes;
                u.all.ngranules += h.ngranules;
                u.total_work += if h.est_work != 0 {
                    h.est_work
                } else {
                    u64::from(h.ngranules)
                };
                u.nrefs += 1;
            }
            Ok(())
        });
    }
}
unsafe extern "C" fn delete_units_cb(arg: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(7);
            let u = (*arg.cast::<CSiftAggParNode>())
                .plan
                .refs
                .cast::<UnitsHdr>();
            if !u.is_null() {
                let fs = (*u).files.as_mut_ptr().cast::<sift_abi::handles::FileSet>();
                c_try(|| FileSetDeleteAll(fs))?;
            }
            Ok(())
        });
    }
}
pub fn sift_agg_par_stream_size() -> usize {
    size_of::<UnitsHdr>() + sift_spool_arena_size(BLCKSZ)
}
pub unsafe fn sift_agg_par_stream_units(pn: *mut CSiftAggParNode, budget: usize) -> u64 {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(8);
            let hov = size_of::<UnitsHdr>() + size_of::<CSiftSpoolArena>();
            let zspec = spec_zord(&*(*pn).spec)?;
            let (zord, zd, znf) = match zspec {
                Some((d, nf, _)) => (true, d, nf),
                None => (false, false, false),
            };
            let has_hdr = !(*pn).hdr.is_null();
            let fixed_base = if has_hdr {
                0
            } else {
                sift_agg_par_leader_bytes(pn) + (((*pn).nsources as usize) + 1) * 8
            };
            let acap = sift_agg_exec::par::exec::stream_units_arena_cap(
                zord,
                has_hdr,
                if has_hdr { (*(*pn).hdr).part_ref_bytes } else { 0 },
                hov,
                budget,
                fixed_base,
                (*pn).plan_window,
                BLCKSZ,
                UNITS_ARENA_MAX_BYTES,
            );
            let bytes = size_of::<UnitsHdr>() + sift_spool_arena_size(acap);
            let mut u = palloc0(bytes)?.cast::<UnitsHdr>();
            let ar = units_arena(u);
            let mut w = UWriter {
                units: u,
                refs: ptr::null_mut(),
                dead: ptr::null_mut(),
                cdview: ptr::null_mut(),
                ops: ptr::null(),
                scan: ptr::null_mut(),
                zbuf: ptr::null_mut(),
                zcap: 0,
                attno: 0,
                zone_order: zord,
                desc: zd,
                nulls_first: znf,
                cdview_started: false,
                child: 0,
            };
            (*pn).plan = CSiftParPlan {
                refs: u.cast(),
                ref_bytes: bytes,
                nrefs: 1,
                _pad0: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                _pad1: 0,
                cdview: ptr::null_mut(),
                cdview_bytes: 0,
            };
            let ns = (*pn).nsources as usize;
            (*pn).staged_start = palloc0((ns + 1) * 8)?.cast();
            let fixed = if has_hdr {
                (*(*pn).hdr).mem_budget.reserved_bytes.load(Ordering::Relaxed) as usize
            } else {
                sift_agg_par_leader_bytes(pn)
            };
            if !sift_mem_fits(budget, fixed, (*pn).plan_window) {
                return Err(ereport_err(
                    0,
                    &format!(
                        "parallel aggregate cannot reserve {} bytes for scan planning",
                        (*pn).plan_window
                    ),
                    None,
                    Some("Increase work_mem or disable parallel aggregation."),
                ));
            }
            let fs = (*u).files.as_mut_ptr().cast::<sift_abi::handles::FileSet>();
            c_try(|| FileSetInit(fs))?;
            if (*pn).cleanup.func.is_none() {
                (*pn).cleanup = CMemoryContextCallback {
                    func: Some(delete_units_cb),
                    arg: pn.cast(),
                    next: ptr::null_mut(),
                };
                c_try(|| {
                    MemoryContextRegisterResetCallback((*pn).mcx, (&raw mut (*pn).cleanup).cast())
                })?;
            }
            c_try(|| sift_spool_arena_init(ar, acap))?;
            w.refs = c_try(|| sift_spool_shared(ar, fs.cast(), c"refs".as_ptr()))?;
            w.dead = c_try(|| sift_spool_shared(ar, fs.cast(), c"dead".as_ptr()))?;
            w.cdview = c_try(|| sift_spool_shared(ar, fs.cast(), c"cdview".as_ptr()))?;
            let mut st: CSiftAggScanStats = sift_pg_base::zero::FromZeros::new_zeroed();
            let sources = opt_slice((*pn).sources, ns);
            let staged = opt_slice_mut((*pn).staged_start, ns + 1);
            for (k, src) in sources.iter().enumerate() {
                let ops = sift_agg_src_par(src);
                let ops = &*ops;
                let stream_fn = sift_pg_base::guard::require_cb(ops.plan_stream, "plan_stream")?;
                let end_fn = sift_pg_base::guard::require_cb(ops.end, "end")?;
                let sc = par_src_begin(ops, src, (*pn).snap, &raw mut st, (*pn).star, ptr::null_mut())?;
                let sz = if zord { spec_zord(&*src.spec)? } else { None };
                w.child = k as u16;
                w.ops = ops;
                w.scan = sc;
                w.zone_order = sz.is_some();
                w.attno = sz.map_or(0, |(_, _, a)| a);
                c_try(|| {
                    stream_fn(
                        sc,
                        src.router,
                        budget - fixed,
                        Some(write_page_cb),
                        (&raw mut w).cast(),
                    )
                })?;
                staged[k + 1] = sift_spool_len(w.dead) / 8;
                c_try(|| end_fn(sc))?;
            }
            let total_grans = {
                let u_r = &mut *u;
                u_r.refs = c_try(|| sift_spool_export(w.refs.cast()))?;
                u_r.dead = c_try(|| sift_spool_export(w.dead.cast()))?;
                u_r.cdview = c_try(|| sift_spool_export(w.cdview.cast()))?;
                if zord && u_r.nrefs > 1 && u_r.refs.mem >= u_r.refs.len {
                    let stride = size_of::<UnitRecHdr>() + u_r.width;
                    let tot = u_r.refs.len as usize;
                    let mut raw = vec![0u8; tot];
                    let mut sorted = vec![0u8; tot];
                    let rref = u_r.refs;
                    c_try(|| {
                        let inp = sift_spool_open(ar, fs.cast(), c"refs".as_ptr(), rref);
                        sift_spool_read(inp, raw.as_mut_ptr().cast(), tot);
                        sift_spool_close(inp);
                    })?;
                    sift_rs_par_sort_stream_units(
                        raw.as_ptr(),
                        sorted.as_mut_ptr(),
                        stride,
                        u_r.nrefs,
                        zd,
                    );
                    c_try(|| {
                        sift_spool_delete(ar, fs.cast(), c"refs".as_ptr(), rref);
                        let out = sift_spool_shared(ar, fs.cast(), c"refs".as_ptr());
                        sift_spool_write(out, sorted.as_ptr().cast(), tot);
                        u_r.refs = sift_spool_export(out.cast());
                    })?;
                    u_r.zone_ordered = true;
                }
                u_r.all.ngranules
            };
            let ub = (*ar).next.max(1);
            let ab = size_of::<UnitsHdr>() + sift_spool_arena_size(ub * BLCKSZ);
            (*ar).nblocks = ub;
            if ab < bytes {
                u = pg_realloc(u.cast(), ab)?.cast();
                (*pn).plan.refs = u.cast();
                (*pn).plan.ref_bytes = ab;
            }
            if !w.zbuf.is_null() {
                c_try(|| pfree(w.zbuf.cast()))?;
            }
            Ok(u64::from(total_grans))
        })
    }
}
pub unsafe fn sift_agg_par_stream_rebalance(h: *mut CSiftAggParDsmHdr, q: *mut CSiftMorselQueue) {
    unsafe {
        pwt_pg_entry(|| {
            let (streamed, parts_off) = ((*h).streamed, (*h).parts_off);
            let u = h.byte_add(parts_off).cast::<UnitsHdr>();
            let ar = units_arena(u);
            let u_r = &mut *u;
            if !streamed || u_r.nrefs <= 1 || u_r.total_work == 0 || (*q).n_lanes <= 1 {
                return Ok(());
            }
            if u_r.zone_ordered {
                (*q).n_lanes = 1;
                let total = (*q).total;
                sift_morsel_set_lanes(q.cast(), &raw const total);
                return Ok(());
            }
            let fs = u_r.files.as_mut_ptr().cast::<sift_abi::handles::FileSet>();
            let refs = c_try(|| sift_spool_open(ar, fs.cast(), c"refs".as_ptr(), u_r.refs))?;
            let stride = (size_of::<UnitRecHdr>() + u_r.width) as u64;
            let mut pl = CSiftMorselLanePlan::default();
            sift_morsel_lane_plan_init(
                (&raw mut pl).cast(),
                (*q).n_lanes,
                (*q).total,
                u_r.total_work,
            );
            for i in 0..u_r.nrefs {
                let mut ph = CSiftParPartHdr::default();
                let pos = i * stride + (size_of::<UnitRecHdr>() as u64);
                c_try(|| {
                    sift_spool_seek(refs.cast(), pos);
                    sift_spool_read(refs, (&raw mut ph).cast(), size_of::<CSiftParPartHdr>());
                })?;
                sift_morsel_lane_plan_add((&raw mut pl).cast(), ph.ngranules, ph.est_work);
            }
            c_try(|| sift_spool_close(refs))?;
            sift_morsel_lane_plan_finish((&raw mut pl).cast(), q.cast());
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_par_reader(h: *mut CSiftAggParDsmHdr) -> *mut CSiftAggParReader {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(9);
            let (streamed, parts_off) = ((*h).streamed, (*h).parts_off);
            if !streamed {
                return Ok(ptr::null_mut());
            }
            let u = h.byte_add(parts_off).cast::<UnitsHdr>();
            let ar = units_arena(u);
            let u_r = &mut *u;
            let fs = u_r.files.as_mut_ptr().cast::<sift_abi::handles::FileSet>();
            let r = &mut *palloc0(size_of::<CSiftAggParReader>())?.cast::<CSiftAggParReader>();
            r.refs = c_try(|| sift_spool_open(ar, fs.cast(), c"refs".as_ptr(), u_r.refs))?;
            r.dead = c_try(|| sift_spool_open(ar, fs.cast(), c"dead".as_ptr(), u_r.dead))?;
            r.cdview = c_try(|| sift_spool_open(ar, fs.cast(), c"cdview".as_ptr(), u_r.cdview))?;
            r.rref = palloc0(u_r.width)?.cast();
            Ok(ptr::from_mut(r))
        })
    }
}
pub unsafe fn sift_agg_par_reader_close(r: *mut CSiftAggParReader) {
    if r.is_null() {
        return;
    }
    unsafe {
        pwt_pg_entry(|| {
            let (refs, dead, cdview, rref) = {
                let r = &*r;
                (r.refs, r.dead, r.cdview, r.rref)
            };
            c_try(|| {
                sift_spool_close(refs);
                sift_spool_close(dead);
                sift_spool_close(cdview);
                pfree(rref.cast());
                pfree(r.cast());
            })
        });
    }
}
unsafe extern "C" fn read_cdview_cb(
    arg: *mut c_void,
    off: u32,
    mcxt: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(10);
            let r = arg.cast::<CSiftAggParReader>();
            if r.is_null() || (*r).cdview.is_null() || off == 0 {
                return Ok(ptr::null_mut());
            }
            let cdv = (*r).cdview;
            let mut hdr = [0u32; 4];
            c_try(|| {
                sift_spool_seek(cdv.cast(), u64::from(off));
                sift_spool_read(cdv, hdr.as_mut_ptr().cast(), size_of::<[u32; 4]>());
            })?;
            let body = (hdr[1] as usize) * 32 + (hdr[2] as usize) * 24;
            let buf = mcxt_alloc(mcxt, size_of::<[u32; 4]>() + body)?.cast::<u8>();
            sift_pg_base::guard::copy_opt(hdr.as_ptr().cast::<u8>(), buf, size_of::<[u32; 4]>());
            if body != 0 {
                let dst = buf.add(size_of::<[u32; 4]>());
                c_try(|| sift_spool_read(cdv, dst.cast(), body))?;
            }
            Ok(buf.cast())
        })
    }
}
unsafe extern "C" fn contains_dead_cb(arg: *mut c_void, id: u64) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(11);
            let m = &*arg.cast::<UMember>();
            Ok(
                sift_host::sort::try_binary_search_u64(m.start, m.end, |mid| {
                    let mut v = 0u64;
                    c_try(|| {
                        sift_spool_seek(m.dead.cast(), mid * 8);
                        sift_spool_read(m.dead, (&raw mut v).cast(), 8);
                    })?;
                    Ok(v.cmp(&id))
                })?
                .is_ok(),
            )
        })
    }
}
pub unsafe fn sift_agg_par_begin_unit(
    h: *mut CSiftAggParDsmHdr,
    r: *mut CSiftAggParReader,
    ops: *const CSiftStoreParOps,
    sc: *mut sift_abi::handles::SiftAggScan,
    ch: u32,
) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(12);
            let (h_r, ops_r) = (&mut *h, &*ops);
            let st = h_r.staged_starts();
            let (s0, s1) = (*st.add(ch as usize), *st.add((ch as usize) + 1));
            if r.is_null() {
                let n = (s1 - s0) as u32;
                let d = st.add((h_r.n_children as usize) + 1 + (s0 as usize));
                let mb = sift_pg_base::guard::require_cb(ops_r.morsel_begin, "morsel_begin")?;
                return c_try(|| mb(sc, d, n));
            }
            let m = &mut *palloc(size_of::<UMember>())?.cast::<UMember>();
            *m = UMember {
                dead: (*r).dead,
                start: s0,
                end: s1,
            };
            let mbs =
                sift_pg_base::guard::require_cb(ops_r.morsel_begin_stream, "morsel_begin_stream")?;
            let cb = (m.start != m.end)
                .then_some(contains_dead_cb as unsafe extern "C" fn(*mut c_void, u64) -> bool);
            c_try(|| mbs(sc, cb, ptr::from_mut(m).cast()))?;
            if let Some(set_cdv) = ops_r.morsel_set_cdview {
                c_try(|| set_cdv(sc, Some(read_cdview_cb), r.cast()))?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_par_read_unit(
    h: *mut CSiftAggParDsmHdr,
    r: *mut CSiftAggParReader,
    rng: *mut CSiftMorsel,
    unit: *mut CSiftMorsel,
) -> *const CSiftParPartHdr {
    unsafe {
        pwt_pg_entry(|| {
            let (rng, unit) = (&mut *rng, &mut *unit);
            let base = h.cast::<u8>().add((*h).parts_off);
            *unit = *rng;
            if r.is_null() {
                rng.n = 0;
                return Ok(base
                    .add((rng.part as usize) * (*h).part_ref_bytes)
                    .cast::<CSiftParPartHdr>()
                    .cast_const());
            }
            let r = &mut *r;
            let u = &*base.cast::<UnitsHdr>();
            let stride = (size_of::<UnitRecHdr>() + u.width) as u64;
            phase_visit(13);
            let cur_end = r.rec.start.wrapping_add((*r.rref).ngranules);
            if !(rng.first >= r.rec.start && rng.first < cur_end) {
                if rng.first != cur_end {
                    let lo = sift_host::sort::try_partition_point_u64(0, u.nrefs, |mid| {
                        let mut st = 0u32;
                        c_try(|| {
                            sift_spool_seek(r.refs.cast(), mid * stride);
                            sift_spool_read(r.refs, (&raw mut st).cast(), 4);
                        })?;
                        Ok(st <= rng.first)
                    })?;
                    c_try(|| sift_spool_seek(r.refs.cast(), (lo - 1) * stride))?;
                }
                c_try(|| {
                    sift_spool_read(r.refs, (&raw mut r.rec).cast(), size_of::<UnitRecHdr>());
                    sift_spool_read(r.refs, r.rref.cast(), u.width);
                })?;
            }
            unit.first -= r.rec.start;
            unit.n = unit.n.min((*r.rref).ngranules - unit.first);
            rng.first += unit.n;
            rng.n -= unit.n;
            Ok(r.rref.cast_const())
        })
    }
}
pub unsafe fn sift_agg_par_unit_excluded(
    h: *const CSiftAggParDsmHdr,
    r: *const CSiftAggParReader,
    b: *const CSiftF2Bound,
    stop: *mut bool,
) -> bool {
    unsafe {
        if r.is_null() || !(*h).streamed || b.is_null() {
            *stop = false;
            return false;
        }
        let (r, b) = (&*r, &*b);
        let u = &*h.byte_add((*h).parts_off).cast::<UnitsHdr>();
        sift_rs_par_unit_excluded(
            b.active,
            r.rec.known != 0,
            b.worst_null,
            b.nulls_first,
            b.ties,
            b.desc,
            r.rec.best_val,
            b.value,
            u.zone_ordered,
            stop,
        )
    }
}
