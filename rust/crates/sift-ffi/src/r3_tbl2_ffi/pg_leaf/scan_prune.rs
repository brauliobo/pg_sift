//! Direct Rust replacement for `src/host_pg/table_f2_scan_prune_pg.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartitionEntry};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_source_begin;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    StructReadGuard, read_dir_buf, sift_manifest_walk_close, sift_manifest_walk_open,
    sift_manifest_walk_partitions,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_captured_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try;
use crate::f2_storage::store::scan::sift_f2_store_zones_exclude;
use crate::f2_storage::store::types_scan::{
    CSiftColDeltaGranMap, CSiftDictPredCache, CSiftF2GranuleBuf, CSiftGranuleDict,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_blocks_pred;
use crate::f2d_storage_ffi::prune_ffi::{
    CF2KeySet, CF2TimeWin, sift_f2_granule_spans, sift_f2_l0_bounds_wanted, sift_f2_part_overlaps,
};
use crate::f2d_storage_ffi::trampolines_api::{
    sift_f2_pin_exc, sift_f2_pin_zones, sift_skip_open, sift_skip_probe, sift_skip_query,
};
use crate::f2e_f2agg_ffi::pred::eval::{sift_f2_pred_refuse, sift_f2_undecided};
use crate::f2e_f2agg_ffi::pred::{CColView, CSiftPredSet};
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_gbuf_decode;
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_slab_flush;
use crate::r3_f2_pc_ffi::pg_mcxt_reset;
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaDirEntry;
use crate::r3_tbl2_ffi::pg_leaf::scan::{CScanPartRef, CScanWindow, CSiftScanWork, CUnitCursor};
use crate::r3_tbl2_ffi::pg_leaf::{
    CSiftF2PgIo, d_op, hold_pin_try, sift_f2_pg_gate, sift_f2_pg_gc_op_try, sift_f2_pg_pr_init_hook,
};
use crate::r3_tbl2_ffi::tbl_scan_prune::CScanRoot;
use crate::r3_tbl2_ffi::tbl_vac_dml_scan::{sift_rs_f2_sel_popcount, sift_rs_f2_tags_has_wide};

const SIFT_F2_GATE_SCAN_VIEW: c_int = 34;
const SIFT_KEY_PLAN_RANGES: c_int = 2;
const SIFT_SKIP_PRUNE: c_int = 0;
const SIFT_PAGE_HDR_SIZE: usize = 24;

unsafe extern "C" {
    fn sift_f2_pin_unhold(pin: *mut c_void);
}

#[repr(C)]
pub(crate) struct CSiftTblF2Parallel {
    pub _base_pad: [u8; 24],
    pub lock: [u8; 16],
    pub root: CScanRoot,
    pub work: CSiftScanWork,
    pub cursor: CUnitCursor,
    pub image: [u8; BLCKSZ],
    pub has_image: bool,
    pub window: CScanWindow,
    pub next: c_int,
    pub taken: u32,
    pub nfrozen: u64,
    pub frozen: [CScanPartRef; 0],
}

#[repr(C)]
struct CSiftF2Spans {
    items: *mut [u32; 2],
    local: [[u32; 2]; 16],
}

#[repr(C)]
struct CSiftColPredPrefix {
    col: c_int,
    op: c_int,
}

#[repr(C)]
struct CSiftF2ColMapPrefix {
    cur_ncols: u16,
    has_missing: bool,
    _pad: u8,
    phys_ncols: c_int,
    leaf_of_phys: *mut i16,
    phys_col: *mut i16,
    mode: *mut c_int,
    old_scale: *mut u8,
    phys_kind: *mut u8,
}

struct PruneStateRs {
    preds: *const c_void,
    psets: *mut c_void,
    npreds: c_int,
    f: CSiftF2Rel,
    keys: CF2KeySet,
    tw: CF2TimeWin,
    plan: CSiftKeyPlan,
    attnum_bloom: u64,
    part_cxt: *mut c_void,
    part_cached: *const c_void,
    part_dict: Vec<*mut CSiftDictPredCache>,
    part_skip: *mut c_void,
    part_sq: Vec<*mut c_void>,
    part_miss: Vec<bool>,
}

unsafe extern "C" fn prune_drop_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<PruneStateRs>())) };
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_prune_new(
    preds: *const c_void,
    psets: *mut c_void,
    npreds: c_int,
    att_bloom: u64,
    f: *const c_void,
    keys: *const c_void,
    tw: *const c_void,
    plan: *const CSiftKeyPlan,
) -> *mut c_void {
    let st = Box::new(PruneStateRs {
        preds,
        psets,
        npreds,
        f: unsafe { ptr::read(f.cast::<CSiftF2Rel>()) },
        keys: unsafe { ptr::read(keys.cast::<CF2KeySet>()) },
        tw: unsafe { ptr::read(tw.cast::<CF2TimeWin>()) },
        plan: unsafe { *plan },
        attnum_bloom: att_bloom,
        part_cxt: ptr::null_mut(),
        part_cached: ptr::null(),
        part_dict: Vec::new(),
        part_skip: ptr::null_mut(),
        part_sq: Vec::new(),
        part_miss: Vec::new(),
    });
    let raw = Box::into_raw(st);
    let cur = unsafe { sift_r3_mcxt_current() };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        sift_host_mcxt_register_cb(cur.cast::<HostMemCtx>(), prune_drop_cb, raw.cast(), &mut eb)
    };
    raw.cast()
}

#[inline]
fn pr_kp(p: &PruneStateRs, hc: bool, d: &CSiftPartDesc) -> bool {
    (p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0)
        && !hc
        && (d.ext_flags & SIFT_PART_EXT_SLAB) == 0
}

#[inline]
fn cmap_direct(map: *const CSiftF2ColMapPrefix, lf: usize) -> c_int {
    if map.is_null() {
        return lf as c_int;
    }
    let m = unsafe { &*map };
    if unsafe { *m.mode.add(lf) } == 0 {
        c_int::from(unsafe { *m.phys_col.add(lf) })
    } else {
        -1
    }
}

pub(crate) unsafe fn pr_part(p_raw: *const c_void, hc: bool, d_raw: *const c_void) -> bool {
    if p_raw.is_null() {
        return false;
    }
    let p = unsafe { &*p_raw.cast::<PruneStateRs>() };
    let d = unsafe { &*d_raw.cast::<CSiftPartDesc>() };
    pr_kp(p, hc, d)
        && !unsafe { sift_f2_part_overlaps(d_raw.cast(), ptr::from_ref(&p.keys).cast()) }
}

pub(crate) unsafe fn pr_slab(p_raw: *const c_void, tv: *const c_void) -> bool {
    let p = unsafe { &*p_raw.cast::<PruneStateRs>() };
    let ks = if p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0 {
        ptr::from_ref(&p.keys).cast()
    } else {
        ptr::null()
    };
    let sig = unsafe { sift_f2_spec_key_sig(ptr::from_ref(&p.f.spec).cast()) };
    !unsafe { sift_f2_l0_bounds_wanted(tv.cast(), ks, ptr::from_ref(&p.tw).cast(), sig) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pr_spans_try(
    p_raw: *const c_void,
    rel: *mut c_void,
    st: *mut c_void,
    e_raw: *const c_void,
    hc: bool,
    d_raw: *const c_void,
    sp_raw: *mut c_void,
    o: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let d = unsafe { &*d_raw.cast::<CSiftPartDesc>() };
        let e = unsafe { &*e_raw.cast::<CSiftPartitionEntry>() };
        let pr = !p_raw.is_null() && pr_kp(unsafe { &*p_raw.cast::<PruneStateRs>() }, hc, d);
        let mut ng = d.ngranules;
        let mut ns = -1i32;
        if pr || ng == 0 {
            let mut pin_raw = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_pin_open(
                    rel,
                    st,
                    d_raw.cast(),
                    e.part_id as u32,
                    false,
                    &mut pin_raw,
                    eb,
                )
            })?;
            let held = hold_pin_try(pin_raw)?;
            let pin = unsafe { &*held.cast::<CSiftF2PartPin>() };
            if pr && pin.col_map.is_null() {
                let p = unsafe { &*p_raw.cast::<PruneStateRs>() };
                let cur = unsafe { sift_r3_mcxt_current() };
                ns = unsafe {
                    sift_f2_granule_spans(
                        rel,
                        pin.part.cast(),
                        ptr::from_ref(&p.f).cast(),
                        ptr::from_ref(&p.keys).cast(),
                        ptr::from_ref(&p.plan).cast(),
                        sp_raw.cast(),
                        cur.cast(),
                    )
                };
            }
            ng = unsafe { (*pin.part).hdr.ngranules };
            unsafe { sift_f2_pin_unhold(held) };
        }
        if ns >= 0 {
            unsafe { *o = ns };
        } else {
            let sp = unsafe { &mut *sp_raw.cast::<CSiftF2Spans>() };
            sp.items = sp.local.as_mut_ptr();
            sp.local[0] = [0, ng];
            unsafe { *o = c_int::from(ng > 0) };
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pr_granule_try(
    p_raw: *const c_void,
    rel: *mut c_void,
    st_raw: *const c_void,
    pin_raw: *mut c_void,
    g: u32,
    gm_raw: *const c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let pm = unsafe { &mut *p_raw.cast_mut().cast::<PruneStateRs>() };
        if !gm_raw.is_null()
            && (unsafe { (*gm_raw.cast::<CSiftColDeltaGranMap>()).attnum_bloom } & pm.attnum_bloom)
                != 0
        {
            unsafe { *o = false };
            return Ok(());
        }
        if unsafe {
            sift_f2_store_zones_exclude(
                rel,
                st_raw.cast(),
                pin_raw.cast(),
                pm.preds.cast(),
                pm.npreds,
                g,
                pm.psets.cast(),
            )
        } {
            unsafe { *o = true };
            return Ok(());
        }
        let st = unsafe { &*st_raw.cast::<CSiftF2Store>() };
        let pin = unsafe { &*pin_raw.cast::<CSiftF2PartPin>() };
        let map = pin.col_map.cast::<CSiftF2ColMapPrefix>();
        let np = pm.npreds.max(0) as usize;
        if pm.part_cached != pin.part.cast() {
            if pm.part_cxt.is_null() {
                let cur = unsafe { sift_r3_mcxt_current() };
                host_try(|eb| unsafe {
                    sift_f2_pg_gc_op_try(
                        11,
                        ptr::null_mut(),
                        cur,
                        c"sift_tbl_f2_prune_part".as_ptr().cast_mut().cast(),
                        0,
                        0,
                        ptr::from_mut(&mut pm.part_cxt).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        eb,
                    )
                })?;
            } else {
                unsafe { pg_mcxt_reset(pm.part_cxt) };
            }
            let old = unsafe { sift_r3_mcxt_switch(pm.part_cxt) };
            pm.part_cached = pin.part.cast();
            pm.part_dict = vec![ptr::null_mut(); np];
            pm.part_sq = vec![ptr::null_mut(); np];
            pm.part_miss = vec![false; np];
            pm.part_skip = unsafe { sift_skip_open(rel, pin.part.cast()).cast() };
            for k in 0..np {
                let pr_ptr = unsafe { pm.preds.cast::<u8>().add(k * 32) };
                let pr = unsafe { &*pr_ptr.cast::<CSiftColPredPrefix>() };
                let lf = pr.col as usize;
                let ph = cmap_direct(map, lf);
                let df = unsafe { (*st.schema).cols.add(lf) };
                if ph < 0
                    || unsafe { *st.kinds.add(lf) } != SIFT_CELL_STR as i32
                    || pr.op >= 100
                    || unsafe { sift_f2_undecided(df.cast(), pr_ptr.cast()) }
                {
                    continue;
                }
                let mut dio = CSiftF2PgIo {
                    p0: rel,
                    cp0: pin.part.cast(),
                    a: 2,
                    b: ph as u32,
                    ..Default::default()
                };
                let _ = d_op(23, &mut dio);
                if !dio.p1.is_null() {
                    let mut pio = CSiftF2PgIo {
                        cp0: pr_ptr.cast(),
                        cp1: dio.p1,
                        a: 3,
                        ..Default::default()
                    };
                    let _ = d_op(23, &mut pio);
                    let dc = pio.p2.cast::<CSiftDictPredCache>();
                    pm.part_dict[k] = dc;
                    pm.part_miss[k] =
                        !dc.is_null() && unsafe { (*dc).n_matches + (*dc).n_maybe == 0 };
                }
                if !pm.part_skip.is_null() {
                    let pset_k = unsafe { pm.psets.cast::<CSiftPredSet>().add(k) };
                    pm.part_sq[k] = unsafe {
                        sift_skip_query(
                            pm.part_skip.cast(),
                            df.cast(),
                            pr_ptr.cast(),
                            pm.part_dict[k].cast(),
                            pset_k.cast(),
                        )
                        .cast()
                    };
                }
            }
            unsafe { sift_r3_mcxt_switch(old) };
        }
        let mut nexc = 0i32;
        let exc = unsafe { sift_f2_pin_exc(rel, pin_raw.cast(), &mut nexc) };
        let mut ex = false;
        for k in 0..np {
            if ex {
                break;
            }
            let pr_ptr = unsafe { pm.preds.cast::<u8>().add(k * 32) };
            let pr = unsafe { &*pr_ptr.cast::<CSiftColPredPrefix>() };
            let lf = pr.col as usize;
            let ph = cmap_direct(map, lf);
            if ph < 0 {
                continue;
            }
            if pm.part_miss[k]
                && !unsafe {
                    sift_f2_exc_blocks_pred(
                        rel,
                        pin_raw.cast(),
                        pin.part.cast(),
                        (*st.schema).cols.add(lf).cast(),
                        pr_ptr.cast(),
                        exc,
                        nexc,
                        g,
                        ph,
                    )
                }
            {
                ex = true;
            } else if !pm.part_sq[k].is_null() {
                let z = unsafe { sift_f2_pin_zones(rel, pin_raw.cast(), ph) };
                let no_nulls =
                    !z.is_null() && unsafe { (*z.cast::<CSiftZone>().add(g as usize)).nnull == 0 };
                if unsafe {
                    sift_skip_probe(
                        rel,
                        pin.part.cast(),
                        pm.part_skip.cast(),
                        pm.part_sq[k].cast(),
                        g,
                        no_nulls,
                    )
                } == SIFT_SKIP_PRUNE
                {
                    ex = true;
                }
            }
        }
        unsafe { *o = ex };
        Ok(())
    })
}

pub(crate) unsafe fn pr_rows_try(
    p_raw: *const c_void,
    gb_raw: *mut c_void,
    sel: *mut u64,
    o: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let p = unsafe { &*p_raw.cast::<PruneStateRs>() };
        let gb = unsafe { &mut *gb_raw.cast::<CSiftF2GranuleBuf>() };
        let st = unsafe { &*(*gb_raw.cast::<u8>().add(24).cast::<*const CSiftF2Store>()) };
        let map = unsafe { (*gb.pin).col_map.cast::<CSiftF2ColMapPrefix>() };
        let nrows = usize::from(gb.nrows);
        for k in 0..p.npreds.max(0) as usize {
            let pr_ptr = unsafe { p.preds.cast::<u8>().add(k * 32) };
            let pr = unsafe { &*pr_ptr.cast::<CSiftColPredPrefix>() };
            let lf = pr.col as usize;
            let at = unsafe { *st.leaf_attno.add(lf) } as usize;
            let ph = cmap_direct(map, lf);
            let kd = unsafe { *st.kinds.add(lf) } as u32;
            let mut nlio = CSiftF2PgIo {
                cp0: unsafe { (*st.schema).cols }.cast(),
                cp1: pr_ptr.cast(),
                a: 4,
                ..Default::default()
            };
            d_op(23, &mut nlio)?;
            if unsafe { *st.att_first.add(at) } != lf as c_int
                || ph < 0
                || (kd != SIFT_CELL_INT && kd != SIFT_CELL_F8 && kd != SIFT_CELL_STR)
                || (!map.is_null() && u32::from(unsafe { *(*map).phys_kind.add(lf) }) != kd)
                || nlio.b != 1
            {
                continue;
            }
            let phu = ph as usize;
            let pset_k = unsafe { p.psets.cast::<CSiftPredSet>().add(k) };
            let df = unsafe { (*st.schema).cols.add(lf) };
            if kd == SIFT_CELL_STR {
                let mut done = false;
                if gb.patch.is_null() {
                    let mut cd = vec![0u32; nrows];
                    let mut nl = vec![false; nrows];
                    let mut tg = vec![0u8; nrows];
                    let mut dt: CSiftGranuleDict = unsafe { zeroed() };
                    let mut cio = CSiftF2PgIo {
                        cp0: gb_raw,
                        p1: cd.as_mut_ptr().cast(),
                        p2: nl.as_mut_ptr().cast(),
                        p3: ptr::from_mut(&mut dt).cast(),
                        a: 0,
                        b: ph as u32,
                        ..Default::default()
                    };
                    d_op(23, &mut cio)?;
                    let wb = if cio.b0 {
                        d_op(
                            23,
                            &mut CSiftF2PgIo {
                                cp0: gb_raw,
                                p1: tg.as_mut_ptr().cast(),
                                a: 1,
                                b: ph as u32,
                                ..Default::default()
                            },
                        )?;
                        unsafe { sift_rs_f2_tags_has_wide(tg.as_ptr(), gb.nrows) }
                    } else {
                        true
                    };
                    if !wb {
                        let v = CColView {
                            kind: SIFT_CELL_STR,
                            i: ptr::null(),
                            f: ptr::null(),
                            s: ptr::null(),
                            slen: ptr::null(),
                            isnull: nl.as_ptr(),
                            tag: tg.as_ptr(),
                            keyp: ptr::null(),
                            xpay: ptr::null(),
                            xplen: ptr::null(),
                            dcode: cd.as_ptr(),
                            dict: ptr::from_ref(&dt).cast(),
                        };
                        unsafe {
                            sift_f2_pred_refuse(
                                df.cast(),
                                pr_ptr.cast(),
                                pset_k.cast(),
                                ptr::from_ref(&v).cast(),
                                c_int::from(gb.nrows),
                                sel,
                            )
                        };
                        done = true;
                    }
                }
                if !done {
                    if !unsafe { *gb.col_decoded.add(phu) } {
                        host_try(|eb| unsafe {
                            sift_r3_gbuf_decode(gb_raw, ph, SIFT_CELL_STR as c_int, eb)
                        })?;
                    }
                    let tg = unsafe { *gb.col_tag.add(phu) };
                    if !unsafe { sift_rs_f2_tags_has_wide(tg, gb.nrows) } {
                        let mut ss = Vec::with_capacity(nrows);
                        let mut ln = Vec::with_capacity(nrows);
                        let col_s = unsafe { *gb.col_s.add(phu) };
                        for r in 0..nrows {
                            let sc = unsafe { *col_s.add(r) };
                            ss.push(sc.p);
                            ln.push(sc.len);
                        }
                        let v = CColView {
                            kind: SIFT_CELL_STR,
                            i: ptr::null(),
                            f: ptr::null(),
                            s: ss.as_ptr(),
                            slen: ln.as_ptr(),
                            isnull: unsafe { *gb.col_isnull.add(phu) },
                            tag: tg,
                            keyp: ptr::null(),
                            xpay: ptr::null(),
                            xplen: ptr::null(),
                            dcode: ptr::null(),
                            dict: ptr::null(),
                        };
                        unsafe {
                            sift_f2_pred_refuse(
                                df.cast(),
                                pr_ptr.cast(),
                                pset_k.cast(),
                                ptr::from_ref(&v).cast(),
                                c_int::from(gb.nrows),
                                sel,
                            )
                        };
                    }
                }
            } else {
                if !unsafe { *gb.col_decoded.add(phu) } {
                    host_try(|eb| unsafe { sift_r3_gbuf_decode(gb_raw, ph, kd as c_int, eb) })?;
                }
                let v = CColView {
                    kind: kd,
                    i: unsafe { *gb.col_i.add(phu) },
                    f: unsafe { *gb.col_f.add(phu) },
                    s: ptr::null(),
                    slen: ptr::null(),
                    isnull: unsafe { *gb.col_isnull.add(phu) },
                    tag: unsafe { *gb.col_tag.add(phu) },
                    keyp: ptr::null(),
                    xpay: ptr::null(),
                    xplen: ptr::null(),
                    dcode: ptr::null(),
                    dict: ptr::null(),
                };
                let p_v = ptr::from_ref(&v).cast();
                unsafe {
                    sift_f2_pred_refuse(
                        df.cast(),
                        pr_ptr.cast(),
                        pset_k.cast(),
                        p_v,
                        c_int::from(gb.nrows),
                        sel,
                    )
                };
            }
        }
        unsafe { *o = sift_rs_f2_sel_popcount(sel, gb.nrows) };
        Ok(())
    })
}

pub(crate) unsafe fn pr_init_hook() {
    unsafe { sift_f2_pg_pr_init_hook() };
}

unsafe extern "C" fn sp_flush_slab_cb(
    r: *mut c_void,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    _v: u64,
    a: *mut c_void,
) -> bool {
    let tv = unsafe { &*t };
    if tv.l0_head != INVALID_BLOCK_NUMBER {
        let ent = unsafe { &*e };
        let st = unsafe { &*a.cast::<CSiftF2Store>() };
        unsafe {
            sift_l0_slab_flush(
                r,
                ent.part_id,
                ent.key_lo.as_ptr(),
                ptr::from_ref(&st.spec).cast(),
            )
        };
    }
    false
}

pub(crate) unsafe fn sp_freeze_required_try(
    rel: *mut c_void,
    st: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let guard = StructReadGuard::begin(rel)?;
        let rd = guard.as_ref();
        let fr = rd.meta != 0;
        if !fr {
            let mut w = unsafe { sift_manifest_walk_open(rd) };
            unsafe {
                sift_manifest_walk_partitions(&mut w, sp_flush_slab_cb as *const c_void, st);
                sift_manifest_walk_close(&mut w);
            }
        }
        unsafe { *o = fr };
        Ok(())
    })
}

pub(crate) unsafe fn sp_freeze_parts(
    par_raw: *mut c_void,
    view_raw: *const c_void,
    mut end: usize,
) {
    let par = unsafe { &mut *par_raw.cast::<CSiftTblF2Parallel>() };
    let v = unsafe { &*view_raw.cast::<CSiftPlanSnapshot>() };
    par.root.version = v.manifest_version;
    par.root.block = INVALID_BLOCK_NUMBER;
    for i in 0..v.npartitions.max(0) as usize {
        let mut tv = unsafe { *v.tails.cast::<CSiftPartTailView>().add(i) };
        let bytes = (tv.ncd_entries as usize) * size_of::<CSiftColDeltaDirEntry>();
        if bytes > 0 {
            end -= bytes;
            unsafe {
                ptr::copy_nonoverlapping(
                    tv.cd_entries.cast::<u8>(),
                    par_raw.cast::<u8>().add(end),
                    bytes,
                );
            }
            tv.cd_entries = ptr::null_mut();
        }
        let pl = unsafe { &*v.partlists.add(i) };
        let ent = unsafe { *v.partitions.add(i) };
        for j in 0..pl.nparts.max(0) as usize {
            let idx = par.nfrozen as usize;
            par.nfrozen += 1;
            unsafe {
                *par.frozen.as_mut_ptr().add(idx) = CScanPartRef {
                    entry: ent,
                    desc: *pl.parts.add(j),
                    tail: tv,
                    manifest_ver: v.manifest_version,
                    cd_off: if bytes > 0 { end } else { 0 },
                };
            }
        }
    }
}

pub(crate) unsafe fn sp_read_root_try(
    rel: *mut c_void,
    o: *mut CScanRoot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut m = SiftColMetaPageData::default();
        host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut m, eb) })?;
        unsafe {
            sift_f2_pg_gate(SIFT_F2_GATE_SCAN_VIEW);
            *o = CScanRoot {
                block: m.partdir_root_blk,
                level: m.partdir_level as u16,
                version: m.manifest_version,
            };
        }
        Ok(())
    })
}

pub(crate) unsafe fn sp_reinit(p_raw: *mut c_void) {
    let par = unsafe { &mut *p_raw.cast::<CSiftTblF2Parallel>() };
    par.cursor = unsafe { zeroed() };
    par.has_image = false;
    par.window.n = 0;
    par.next = 0;
    par.taken = 0;
}

fn sp_rd_dir(
    rel: *mut c_void,
    c: &mut CUnitCursor,
    blk: u32,
    lv: usize,
    w: &mut CSiftScanWork,
) -> Result<(), SiftError> {
    let page = read_dir_buf(rel, blk, lv as u16)?;
    let n = u16::from_ne_bytes([page[SIFT_PAGE_HDR_SIZE + 6], page[SIFT_PAGE_HDR_SIZE + 7]]);
    w.directory_pages += 1;
    c.next[lv] = 0;
    c.count[lv] = n;
    let body = unsafe { page.as_ptr().add(SIFT_PAGE_HDR_SIZE + 24) };
    if lv == 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                body.cast::<CSiftPartitionEntry>(),
                c.entries.as_mut_ptr(),
                usize::from(n),
            )
        };
    } else {
        for i in 0..usize::from(n) {
            c.children[lv - 1][i] = unsafe { *body.add(i * 64).cast::<u32>() };
        }
    }
    Ok(())
}

pub(crate) unsafe fn sp_next_partition_try(
    rel: *mut c_void,
    rt: CScanRoot,
    c_raw: *mut c_void,
    w_raw: *mut c_void,
    o: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let c = unsafe { &mut *c_raw.cast::<CUnitCursor>() };
        let w = unsafe { &mut *w_raw.cast::<CSiftScanWork>() };
        if !c.started {
            sp_rd_dir(rel, c, rt.block, usize::from(rt.level), w)?;
            c.started = true;
        }
        let mut lv = 0usize;
        while lv <= usize::from(rt.level) && c.next[lv] == c.count[lv] {
            lv += 1;
        }
        if lv > usize::from(rt.level) {
            unsafe { *o = false };
            return Ok(());
        }
        while lv > 0 {
            let b = c.children[lv - 1][c.next[lv] as usize];
            c.next[lv] += 1;
            lv -= 1;
            sp_rd_dir(rel, c, b, lv, w)?;
        }
        let e = c.entries[c.next[0] as usize];
        c.next[0] += 1;
        part_tail_read_captured_inner(
            rel,
            unsafe { &*ptr::from_ref(&e).cast::<SiftPartitionEntry>() },
            rt.version,
            unsafe { &mut *ptr::from_mut(&mut c.tail).cast() },
        )?;
        unsafe { sift_source_begin(&mut c.source, ptr::from_ref(&e).cast()) };
        c.open = true;
        unsafe { *o = true };
        Ok(())
    })
}

#[derive(Copy, Clone)]
struct ParRegEntry {
    prune: *const c_void,
    orig: *const c_void,
    is_real: bool,
}

#[derive(Copy, Clone)]
struct EpqRegEntry {
    left_ps: usize,
    mt_orig: *const c_void,
    left_orig: *const c_void,
    scope_id: u64,
    prev_active: u64,
}

thread_local! {
    static PAR_REG: core::cell::RefCell<std::collections::HashMap<usize, ParRegEntry>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
    static EPQ_MT_REG: core::cell::RefCell<std::collections::HashMap<usize, EpqRegEntry>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
    static EPQ_LEFT_REG: core::cell::RefCell<std::collections::HashMap<usize, usize>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_par_reg_add(
    ps: *mut c_void,
    prune: *const c_void,
    orig: *const c_void,
    is_real: bool,
) {
    PAR_REG.with(|m| {
        m.borrow_mut().insert(
            ps as usize,
            ParRegEntry {
                prune,
                orig,
                is_real,
            },
        );
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_par_reg_take(
    ps: *mut c_void,
    prune_out: *mut *const c_void,
    orig_out: *mut *const c_void,
    is_real_out: *mut bool,
) -> bool {
    PAR_REG.with(|m| {
        if let Some(e) = m.borrow_mut().remove(&(ps as usize)) {
            unsafe {
                *prune_out = e.prune;
                *orig_out = e.orig;
                *is_real_out = e.is_real;
            }
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_par_reg_gone(ps: *mut c_void) {
    PAR_REG.with(|m| {
        m.borrow_mut().remove(&(ps as usize));
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_has(kind: c_int, ps: *mut c_void) -> bool {
    if kind == 0 {
        EPQ_MT_REG.with(|m| m.borrow().contains_key(&(ps as usize)))
    } else {
        EPQ_LEFT_REG.with(|m| m.borrow().contains_key(&(ps as usize)))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_add(
    mt_ps: *mut c_void,
    mt_orig: *const c_void,
    left_ps: *mut c_void,
    left_orig: *const c_void,
    scope_id: u64,
) {
    let mk = mt_ps as usize;
    let lk = left_ps as usize;
    EPQ_MT_REG.with(|m| {
        m.borrow_mut().insert(
            mk,
            EpqRegEntry {
                left_ps: lk,
                mt_orig,
                left_orig,
                scope_id,
                prev_active: 0,
            },
        );
    });
    if lk != 0 {
        EPQ_LEFT_REG.with(|m| {
            m.borrow_mut().insert(lk, mk);
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_mt_enter(
    ps: *mut c_void,
    orig_out: *mut *const c_void,
    scope_out: *mut u64,
    prev_out: *mut u64,
) {
    EPQ_MT_REG.with(|m| {
        if let Some(e) = m.borrow_mut().get_mut(&(ps as usize)) {
            let prev = crate::flip4_table_f2::cd_epq::sift_rs_epq_scope_enter(e.scope_id);
            e.prev_active = prev;
            unsafe {
                *orig_out = e.mt_orig;
                *scope_out = e.scope_id;
                *prev_out = prev;
            }
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_left_clear(ps: *mut c_void) -> *const c_void {
    let mk = EPQ_LEFT_REG.with(|m| m.borrow().get(&(ps as usize)).copied());
    let Some(mk) = mk else {
        return ptr::null();
    };
    EPQ_MT_REG.with(|m| {
        if let Some(e) = m.borrow().get(&mk) {
            crate::flip4_table_f2::cd_epq::sift_rs_epq_scope_clear(e.scope_id);
            e.left_orig
        } else {
            ptr::null()
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_gone(ps: *mut c_void) {
    let ent = EPQ_MT_REG.with(|m| m.borrow_mut().remove(&(ps as usize)));
    if let Some(e) = ent {
        crate::flip4_table_f2::cd_epq::sift_rs_epq_scope_gone(e.scope_id, e.prev_active);
        if e.left_ps != 0 {
            EPQ_LEFT_REG.with(|m| {
                m.borrow_mut().remove(&e.left_ps);
            });
        }
    }
}
