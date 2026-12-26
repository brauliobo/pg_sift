//! Streamed parallel scan unit spooling, zone ordering, rebalancing, and binary-search reader
//! (replaces Part 1 of `src/host_pg/agg_exec_par_pin.c`).

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::par::exec_bridges::{
    sift_rs_par_reduce_unit_zones, sift_rs_par_sort_stream_units, sift_rs_par_stream_arena_cap,
};
use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::core_runtime::shm_morsel::{
    sift_morsel_lane_plan_add, sift_morsel_lane_plan_finish, sift_morsel_lane_plan_init,
    sift_morsel_set_lanes,
};
use crate::r3_apv_ffi::par_coord::{sift_rs_par_unit_excluded, sift_rs_par_zone_bound_type};

use crate::agg::exec::abi::{
    par::{
        CMemoryContextCallback, CSiftAggParDsmHdr, CSiftAggParNode, CSiftMorsel,
        CSiftMorselLanePlan, CSiftMorselQueue, CSiftParPartHdr, CSiftParPlan, SAGG_P_ROWS,
        SIFT_CMP_GT,
    },
    win_topn::{CSiftF2Bound, CSiftSpoolArena, CSiftSpoolRef, CSiftStoreParOps},
};
use crate::agg::exec::par::node::{par_src_begin, sift_agg_par_leader_bytes, sift_agg_src_par};
use crate::{
    agg::exec::abi::pg_leaves::{
        BLCKSZ, FileSetDeleteAll, FileSetInit, c_try, ereport_err, get_ordering_op_properties,
        invariant_check, mcxt_alloc, palloc, palloc0, phase_visit, pwt_pg_entry, repalloc,
        sift_mem_fits, sift_spool_arena_init, sift_spool_arena_size, sift_spool_close,
        sift_spool_delete, sift_spool_export, sift_spool_len, sift_spool_open, sift_spool_read,
        sift_spool_seek, sift_spool_shared, sift_spool_write,
    },
    pg::externs::{MemoryContextRegisterResetCallback, pfree},
};

const UNITS_ARENA_MAX_BYTES: usize = 1024 * 1024;
const UNIT_ZONE_SIZE: usize = 56;

#[repr(C)]
#[derive(Copy, Clone, Default)]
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
    refs: *mut c_void,
    dead: *mut c_void,
    cdview: *mut c_void,
    ops: *const CSiftStoreParOps,
    scan: *mut c_void,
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
    dead: *mut c_void,
    start: u64,
    end: u64,
}

#[repr(C)]
pub struct CSiftAggParReader {
    refs: *mut c_void,
    dead: *mut c_void,
    cdview: *mut c_void,
    rref: *mut CSiftParPartHdr,
    rec: UnitRecHdr,
}

#[inline]
unsafe fn units_arena(u: *mut UnitsHdr) -> *mut CSiftSpoolArena {
    // SAFETY: `SiftSpoolArena` immediately follows `UnitsHdr` (8-byte aligned).
    unsafe { u.add(1).cast() }
}

unsafe fn spec_zord(
    sp: *const CSiftAggSpec,
    desc: &mut bool,
    nf: &mut bool,
    att: &mut i16,
) -> Result<bool, SiftError> {
    // SAFETY: inspects `sp` leading Top-K key for zone ordering eligibility.
    unsafe {
        if !(*sp).rows
            || ((*sp).par_strategy as u32) != SAGG_P_ROWS
            || (*sp).rows_unbounded
            || (*sp).ntopk <= 0
        {
            return Ok(false);
        }
        let k0 = &*(*sp).key.add((*sp).topk_item[0].pos as usize);
        if k0.derive != 0
            || k0.src != SAGG_SRC_ATTR
            || k0.jmember > 0
            || k0.attno <= 0
            || !sift_rs_par_zone_bound_type(k0.typid)
        {
            return Ok(false);
        }
        let mut of = 0u32;
        let mut oi = 0u32;
        let mut cs = 0i16;
        let sop = (*sp).topk_item[0].sortop;
        let _ = c_try(|| get_ordering_op_properties(sop, &raw mut of, &raw mut oi, &raw mut cs))?;
        *desc = i32::from(cs) == SIFT_CMP_GT;
        *nf = (*sp).topk_item[0].nulls_first;
        *att = k0.attno as i16;
        Ok(true)
    }
}

unsafe extern "C" fn write_page_cb(arg: *mut c_void, pg: *const CSiftParPlan) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(6);
            let w = &mut *arg.cast::<UWriter>();
            let u = &mut *w.units;
            if (*pg).cdview_bytes > 0 {
                if !w.cdview_started {
                    let z = 0u64;
                    let cdv = w.cdview;
                    c_try(|| sift_spool_write(cdv, (&raw const z).cast(), 8))?;
                    w.cdview_started = true;
                }
                let cdv = w.cdview;
                let data = (*pg).cdview;
                let len = (*pg).cdview_bytes as usize;
                c_try(|| sift_spool_write(cdv, data, len))?;
            }
            if (*pg).nstaged != 0 {
                let dead = w.dead;
                let sd = (*pg).staged_dead;
                let bytes = ((*pg).nstaged as usize) * size_of::<u64>();
                c_try(|| sift_spool_write(dead, sd.cast(), bytes))?;
            }
            for i in 0..(*pg).nrefs {
                let rf = (*pg)
                    .refs
                    .cast::<u8>()
                    .add((i as usize) * (*pg).ref_bytes)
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
                    u.nrefs == 0 || u.width == (*pg).ref_bytes,
                    "parallel sources share a descriptor width",
                )?;
                if w.zone_order
                    && let Some(zones_fn) = (*w.ops).zones
                {
                    let one = CSiftParPlan {
                        refs: rf as *mut c_void,
                        ref_bytes: (*pg).ref_bytes,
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
                            let old = w.zbuf.cast::<c_void>();
                            c_try(|| repalloc(old, sz))?.cast()
                        } else {
                            palloc(sz)?.cast()
                        };
                        w.zcap = nc;
                    }
                    let sc = w.scan;
                    let att = w.attno;
                    let zb = w.zbuf;
                    if c_try(|| zones_fn(sc, &raw const one, att, zb.cast()))? {
                        let mut best = 0i64;
                        if sift_rs_par_reduce_unit_zones(
                            zb.cast(),
                            h.ngranules,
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
                let refs = w.refs;
                let tail_len = (*pg).ref_bytes - size_of::<CSiftParPartHdr>();
                c_try(|| {
                    sift_spool_write(refs, (&raw const rec).cast(), size_of::<UnitRecHdr>());
                    sift_spool_write(refs, (&raw const h).cast(), size_of::<CSiftParPartHdr>());
                    if tail_len != 0 {
                        sift_spool_write(refs, rf.add(1).cast(), tail_len);
                    }
                })?;
                u.width = (*pg).ref_bytes;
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
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(7);
            let u = (*arg.cast::<CSiftAggParNode>())
                .plan
                .refs
                .cast::<UnitsHdr>();
            if !u.is_null() {
                let fs = (*u).files.as_mut_ptr().cast::<c_void>();
                c_try(|| FileSetDeleteAll(fs))?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_par_stream_size() -> usize {
    // SAFETY: `sift_spool_arena_size` is pure math.
    size_of::<UnitsHdr>() + unsafe { sift_spool_arena_size(BLCKSZ) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_stream_units(pn: *mut CSiftAggParNode, budget: usize) -> u64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(8);
            let hov = size_of::<UnitsHdr>() + size_of::<CSiftSpoolArena>();
            let mut zd = false;
            let mut znf = false;
            let mut ta = 0i16;
            let zord = spec_zord((*pn).spec, &mut zd, &mut znf, &mut ta)?;
            let has_hdr = !(*pn).hdr.is_null();
            let fixed_base = if has_hdr {
                0
            } else {
                sift_agg_par_leader_bytes(pn) + (((*pn).nsources as usize) + 1) * 8
            };
            let acap = sift_rs_par_stream_arena_cap(
                zord,
                has_hdr,
                if has_hdr {
                    (*(*pn).hdr).part_ref_bytes
                } else {
                    0
                },
                hov,
                budget,
                fixed_base,
                (*pn).plan_window,
                BLCKSZ,
                UNITS_ARENA_MAX_BYTES,
            );
            let bytes = size_of::<UnitsHdr>() + sift_spool_arena_size(acap);
            let mut u = palloc0(bytes)?.cast::<UnitsHdr>();
            let mut ar = units_arena(u);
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
            (*pn).staged_start = palloc0((((*pn).nsources as usize) + 1) * 8)?.cast();
            let fixed = if has_hdr {
                (*(*pn).hdr)
                    .mem_budget
                    .reserved_bytes
                    .load(Ordering::Relaxed) as usize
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
            let fs = (*u).files.as_mut_ptr().cast::<c_void>();
            c_try(|| FileSetInit(fs))?;
            if (*pn).cleanup.func.is_none() {
                (*pn).cleanup = CMemoryContextCallback {
                    func: Some(delete_units_cb),
                    arg: pn.cast(),
                    next: ptr::null_mut(),
                };
                let mcx = (*pn).mcx;
                let cb = (&raw mut (*pn).cleanup).cast::<c_void>();
                c_try(|| MemoryContextRegisterResetCallback(mcx.cast(), cb))?;
            }
            c_try(|| sift_spool_arena_init(ar, acap))?;
            w.refs = c_try(|| sift_spool_shared(ar, fs, c"refs".as_ptr()))?;
            w.dead = c_try(|| sift_spool_shared(ar, fs, c"dead".as_ptr()))?;
            w.cdview = c_try(|| sift_spool_shared(ar, fs, c"cdview".as_ptr()))?;
            let mut st: CSiftAggScanStats = core::mem::zeroed();
            for k in 0..((*pn).nsources as usize) {
                let src = (*pn).sources.add(k);
                let ops = sift_agg_src_par(src);
                let stream_fn = (*ops).plan_stream.unwrap_or_else(|| unreachable!());
                let end_fn = (*ops).end.unwrap_or_else(|| unreachable!());
                let sc = par_src_begin(
                    ops,
                    src,
                    (*pn).snap,
                    &raw mut st,
                    (*pn).star,
                    ptr::null_mut(),
                )?;
                let mut sd = false;
                let mut sn = false;
                let mut sa = 0i16;
                w.child = k as u16;
                w.ops = ops;
                w.scan = sc;
                w.zone_order = zord && spec_zord((*src).spec, &mut sd, &mut sn, &mut sa)?;
                w.attno = sa;
                let rtr = (*src).router;
                let win_b = budget - fixed;
                c_try(|| stream_fn(sc, rtr, win_b, Some(write_page_cb), (&raw mut w).cast()))?;
                *(*pn).staged_start.add(k + 1) = sift_spool_len(w.dead) / 8;
                c_try(|| end_fn(sc))?;
            }
            (*u).refs = c_try(|| sift_spool_export(w.refs))?;
            (*u).dead = c_try(|| sift_spool_export(w.dead))?;
            (*u).cdview = c_try(|| sift_spool_export(w.cdview))?;
            if zord && (*u).nrefs > 1 && (*u).refs.mem >= (*u).refs.len {
                let stride = size_of::<UnitRecHdr>() + (*u).width;
                let tot = (*u).refs.len as usize;
                let mut raw = vec![0u8; tot];
                let mut sorted = vec![0u8; tot];
                let rref = (*u).refs;
                c_try(|| {
                    let inp = sift_spool_open(ar, fs, c"refs".as_ptr(), rref);
                    sift_spool_read(inp, raw.as_mut_ptr().cast(), tot);
                    sift_spool_close(inp);
                })?;
                sift_rs_par_sort_stream_units(
                    raw.as_ptr(),
                    sorted.as_mut_ptr(),
                    stride,
                    (*u).nrefs,
                    zd,
                );
                c_try(|| {
                    sift_spool_delete(ar, fs, c"refs".as_ptr(), rref);
                    let out = sift_spool_shared(ar, fs, c"refs".as_ptr());
                    sift_spool_write(out, sorted.as_ptr().cast(), tot);
                    (*u).refs = sift_spool_export(out);
                })?;
                (*u).zone_ordered = true;
            }
            let ub = (*ar).next.max(1);
            let ab = size_of::<UnitsHdr>() + sift_spool_arena_size(ub * BLCKSZ);
            (*ar).nblocks = ub;
            if ab < bytes {
                u = c_try(|| repalloc(u.cast(), ab))?.cast();
                ar = units_arena(u);
                let _ = ar;
                (*pn).plan.refs = u.cast();
                (*pn).plan.ref_bytes = ab;
            }
            if !w.zbuf.is_null() {
                let zb = w.zbuf.cast::<c_void>();
                c_try(|| pfree(zb))?;
            }
            Ok(u64::from((*u).all.ngranules))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_stream_rebalance(
    h: *mut CSiftAggParDsmHdr,
    q: *mut CSiftMorselQueue,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let u = h.cast::<u8>().add((*h).parts_off).cast::<UnitsHdr>();
            if !(*h).streamed || (*u).nrefs <= 1 || (*u).total_work == 0 || (*q).n_lanes <= 1 {
                return Ok(());
            }
            if (*u).zone_ordered {
                (*q).n_lanes = 1;
                sift_morsel_set_lanes(q.cast(), &raw const (*q).total);
                return Ok(());
            }
            let ar = units_arena(u);
            let fs = (*u).files.as_mut_ptr().cast::<c_void>();
            let rref = (*u).refs;
            let refs = c_try(|| sift_spool_open(ar, fs, c"refs".as_ptr(), rref))?;
            let stride = (size_of::<UnitRecHdr>() + (*u).width) as u64;
            let mut pl: CSiftMorselLanePlan = core::mem::zeroed();
            sift_morsel_lane_plan_init(
                (&raw mut pl).cast(),
                (*q).n_lanes,
                (*q).total,
                (*u).total_work,
            );
            for i in 0..(*u).nrefs {
                let mut ph = CSiftParPartHdr::default();
                let pos = i * stride + (size_of::<UnitRecHdr>() as u64);
                c_try(|| {
                    sift_spool_seek(refs, pos);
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_reader(h: *mut CSiftAggParDsmHdr) -> *mut CSiftAggParReader {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(9);
            if !(*h).streamed {
                return Ok(ptr::null_mut());
            }
            let u = h.cast::<u8>().add((*h).parts_off).cast::<UnitsHdr>();
            let ar = units_arena(u);
            let fs = (*u).files.as_mut_ptr().cast::<c_void>();
            let r = palloc0(size_of::<CSiftAggParReader>())?.cast::<CSiftAggParReader>();
            let rref = (*u).refs;
            let dref = (*u).dead;
            let cref = (*u).cdview;
            (*r).refs = c_try(|| sift_spool_open(ar, fs, c"refs".as_ptr(), rref))?;
            (*r).dead = c_try(|| sift_spool_open(ar, fs, c"dead".as_ptr(), dref))?;
            (*r).cdview = c_try(|| sift_spool_open(ar, fs, c"cdview".as_ptr(), cref))?;
            (*r).rref = palloc0((*u).width)?.cast();
            Ok(r)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_reader_close(r: *mut CSiftAggParReader) {
    if r.is_null() {
        return;
    }
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            c_try(|| {
                sift_spool_close((*r).refs);
                sift_spool_close((*r).dead);
                sift_spool_close((*r).cdview);
                pfree((*r).rref.cast());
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
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(10);
            let r = arg.cast::<CSiftAggParReader>();
            if r.is_null() || (*r).cdview.is_null() || off == 0 {
                return Ok(ptr::null_mut());
            }
            let mut hdr = [0u32; 4];
            let cdv = (*r).cdview;
            c_try(|| {
                sift_spool_seek(cdv, u64::from(off));
                sift_spool_read(cdv, hdr.as_mut_ptr().cast(), size_of::<[u32; 4]>());
            })?;
            let body = (hdr[1] as usize) * 32 + (hdr[2] as usize) * 24;
            let buf = mcxt_alloc(mcxt, size_of::<[u32; 4]>() + body)?.cast::<u8>();
            ptr::copy_nonoverlapping(hdr.as_ptr().cast::<u8>(), buf, size_of::<[u32; 4]>());
            if body != 0 {
                let dst = buf.add(size_of::<[u32; 4]>());
                c_try(|| sift_spool_read(cdv, dst.cast(), body))?;
            }
            Ok(buf.cast())
        })
    }
}

unsafe extern "C" fn contains_dead_cb(arg: *mut c_void, id: u64) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(11);
            let m = &*arg.cast::<UMember>();
            let mut lo = m.start;
            let mut hi = m.end;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let mut v = 0u64;
                let dead = m.dead;
                c_try(|| {
                    sift_spool_seek(dead, mid * 8);
                    sift_spool_read(dead, (&raw mut v).cast(), 8);
                })?;
                if id == v {
                    return Ok(true);
                }
                if id < v {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            Ok(false)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_begin_unit(
    h: *mut CSiftAggParDsmHdr,
    r: *mut CSiftAggParReader,
    ops: *const CSiftStoreParOps,
    sc: *mut c_void,
    ch: u32,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(12);
            if r.is_null() {
                let st = (*h).staged_starts();
                let s0 = *st.add(ch as usize);
                let s1 = *st.add((ch as usize) + 1);
                let n = (s1 - s0) as u32;
                let d = st.add(((*h).n_children as usize) + 1 + (s0 as usize));
                let mb = (*ops).morsel_begin.unwrap_or_else(|| unreachable!());
                return c_try(|| mb(sc, d, n));
            }
            let st = (*h).staged_starts();
            let m = palloc(size_of::<UMember>())?.cast::<UMember>();
            *m = UMember {
                dead: (*r).dead,
                start: *st.add(ch as usize),
                end: *st.add((ch as usize) + 1),
            };
            let mbs = (*ops).morsel_begin_stream.unwrap_or_else(|| unreachable!());
            let cb = if (*m).start == (*m).end {
                None
            } else {
                Some(contains_dead_cb as unsafe extern "C" fn(*mut c_void, u64) -> bool)
            };
            c_try(|| mbs(sc, cb, m.cast()))?;
            if let Some(set_cdv) = (*ops).morsel_set_cdview {
                c_try(|| set_cdv(sc, Some(read_cdview_cb), r.cast()))?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_read_unit(
    h: *mut CSiftAggParDsmHdr,
    r: *mut CSiftAggParReader,
    rng: *mut CSiftMorsel,
    unit: *mut CSiftMorsel,
) -> *const CSiftParPartHdr {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let base = h.cast::<u8>().add((*h).parts_off);
            *unit = *rng;
            if r.is_null() {
                (*rng).n = 0;
                return Ok(base
                    .add(((*rng).part as usize) * (*h).part_ref_bytes)
                    .cast::<CSiftParPartHdr>()
                    .cast_const());
            }
            let u = &*base.cast::<UnitsHdr>();
            let stride = (size_of::<UnitRecHdr>() + u.width) as u64;
            phase_visit(13);
            let cur_end = (*r).rec.start.wrapping_add((*(*r).rref).ngranules);
            if !((*rng).first >= (*r).rec.start && (*rng).first < cur_end) {
                let refs = (*r).refs;
                if (*rng).first != cur_end {
                    let mut lo = 0u64;
                    let mut hi = u.nrefs;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let mut st = 0u32;
                        c_try(|| {
                            sift_spool_seek(refs, mid * stride);
                            sift_spool_read(refs, (&raw mut st).cast(), 4);
                        })?;
                        if st <= (*rng).first {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    c_try(|| sift_spool_seek(refs, (lo - 1) * stride))?;
                }
                let recp = &raw mut (*r).rec;
                let refp = (*r).rref;
                let w = u.width;
                c_try(|| {
                    sift_spool_read(refs, recp.cast(), size_of::<UnitRecHdr>());
                    sift_spool_read(refs, refp.cast(), w);
                })?;
            }
            (*unit).first -= (*r).rec.start;
            (*unit).n = (*unit).n.min((*(*r).rref).ngranules - (*unit).first);
            (*rng).first += (*unit).n;
            (*rng).n -= (*unit).n;
            Ok((*r).rref.cast_const())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_unit_excluded(
    h: *const CSiftAggParDsmHdr,
    r: *const CSiftAggParReader,
    b: *const CSiftF2Bound,
    stop: *mut bool,
) -> bool {
    // SAFETY: `h`, `r`, `b`, and `stop` are checked for null before deref.
    unsafe {
        if r.is_null() || !(*h).streamed || b.is_null() {
            *stop = false;
            return false;
        }
        let u = &*h.cast::<u8>().add((*h).parts_off).cast::<UnitsHdr>();
        sift_rs_par_unit_excluded(
            (*b).active,
            (*r).rec.known != 0,
            (*b).worst_null,
            (*b).nulls_first,
            (*b).ties,
            (*b).desc,
            (*r).rec.best_val,
            (*b).value,
            u.zone_ordered,
            stop,
        )
    }
}

#[allow(dead_code)]
fn _keep_offset_check() -> usize {
    offset_of!(UnitsHdr, files)
}
