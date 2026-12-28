use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry;
use crate::common::INVALID_BLOCK_NUMBER;
use crate::common::SIFT_PAGE_HDR_SIZE;
use crate::common::{CSiftF2ColMap as CSiftF2ColMapPrefix, CSiftF2Spans};
use crate::f2::scan_prune::CScanRoot;
use crate::f2::vac_dml_scan::{sift_rs_f2_sel_popcount, sift_rs_f2_tags_has_wide};
use crate::host::sift_f2_pin_unhold;
use crate::host::{
    part_tail_read_captured_inner, pg_mcxt_reset, read_dir_buf, sift_f2_exc_blocks_pred,
    sift_f2_granule_spans, sift_f2_l0_bounds_wanted, sift_f2_part_overlaps, sift_f2_pin_exc,
    sift_f2_pin_zones, sift_f2_pred_refuse, sift_f2_spec_key_sig, sift_f2_store_zones_exclude,
    sift_f2_undecided, sift_l0_slab_flush, sift_manifest_walk_close, sift_manifest_walk_open,
    sift_manifest_walk_partitions, sift_r3_gbuf_decode, sift_r3_mcxt_current, sift_r3_mcxt_switch,
    sift_r3_pin_open, sift_skip_open, sift_skip_probe, sift_skip_query, sift_source_begin,
};
use crate::leaf::scan::{CScanPartRef, CScanWindow, CSiftScanWork, CUnitCursor};
use crate::leaf::{CSiftF2PgIo, d_op, hold_pin_try, sift_f2_pg_gate, sift_f2_pg_pr_init_hook};
use crate::types::{
    CColView, CF2KeySet, CF2TimeWin, CSiftColDeltaGranMap, CSiftDictPredCache, CSiftF2GranuleBuf,
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartTailView, CSiftPartitionEntry,
    CSiftPlanSnapshot, CSiftPredSet, CSiftZone, sift_host_mcxt_register_cb,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::SIFT_F2_GATE_SCAN_VIEW;
use sift_pg_base::abi::consts_shared::SIFT_KEY_PLAN_RANGES;
use sift_pg_base::abi::consts_shared::SIFT_SKIP_PRUNE;
use sift_pg_base::abi::sift_types::{CSiftPartDesc, SiftGranuleDict as CSiftGranuleDict};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTblF2Parallel {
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
struct CSiftColPredPrefix {
    col: c_int,
    op: c_int,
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
    part_cxt: *mut sift_abi::HostMemCtx,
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
#[derive(Debug)]
pub struct SiftRsF2PruneNewArgs {
    pub preds: *const c_void,
    pub psets: *mut c_void,
    pub npreds: c_int,
    pub att_bloom: u64,
    pub f: *const c_void,
    pub keys: *const c_void,
    pub tw: *const c_void,
    pub plan: *const CSiftKeyPlan,
}
pub unsafe fn sift_rs_f2_prune_new(
    SiftRsF2PruneNewArgs {
        preds,
        psets,
        npreds,
        att_bloom,
        f,
        keys,
        tw,
        plan,
    }: SiftRsF2PruneNewArgs,
) -> *mut c_void {
    unsafe {
        let mut st = Box::new(PruneStateRs {
            preds,
            psets,
            npreds,
            f: ptr::read(f.cast::<CSiftF2Rel>()),
            keys: ptr::read(keys.cast::<CF2KeySet>()),
            tw: ptr::read(tw.cast::<CF2TimeWin>()),
            plan: *plan,
            attnum_bloom: att_bloom,
            part_cxt: ptr::null_mut(),
            part_cached: ptr::null(),
            part_dict: Vec::new(),
            part_skip: ptr::null_mut(),
            part_sq: Vec::new(),
            part_miss: Vec::new(),
        });
        if !st.keys.bound_plan.is_null() {
            st.keys.bound_plan = ptr::from_ref(&st.plan).cast();
        }
        let raw = Box::into_raw(st);
        let cur = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::default();
        let _ = sift_host_mcxt_register_cb(cur, prune_drop_cb, raw.cast(), &mut eb);
        raw.cast()
    }
}
#[inline]
fn pr_kp(p: &PruneStateRs, hc: bool, d: &CSiftPartDesc) -> bool {
    (p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0)
        && !hc
        && (d.ext_flags & SIFT_PART_EXT_SLAB) == 0
}
#[inline]
fn cmap_direct(map: *const CSiftF2ColMapPrefix, lf: usize) -> c_int {
    unsafe {
        if map.is_null() {
            return lf as i32;
        }
        let m = &*map;
        if *m.mode.add(lf) == 0 {
            c_int::from(*m.phys_col.add(lf))
        } else {
            -1
        }
    }
}
pub unsafe fn pr_part(p_raw: *const c_void, hc: bool, d_raw: *const c_void) -> bool {
    unsafe {
        if p_raw.is_null() {
            return false;
        }
        let p = &*p_raw.cast::<PruneStateRs>();
        let d = &*d_raw.cast::<CSiftPartDesc>();
        pr_kp(p, hc, d) && !(sift_f2_part_overlaps(d_raw, ptr::from_ref(&p.keys)))
    }
}
pub unsafe fn pr_slab(p_raw: *const c_void, tv: *const c_void) -> bool {
    unsafe {
        let p = &*p_raw.cast::<PruneStateRs>();
        let ks = if p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0 {
            ptr::from_ref(&p.keys)
        } else {
            ptr::null()
        };
        let sig = sift_f2_spec_key_sig(ptr::from_ref(&p.f.spec));
        !(sift_f2_l0_bounds_wanted(tv, ks, ptr::from_ref(&p.tw), sig))
    }
}
#[derive(Debug)]
pub struct PrSpansTryArgs<'a0> {
    pub p_raw: *const c_void,
    pub rel: *mut HostRel,
    pub st: *mut crate::types::CSiftF2Store,
    pub e_raw: *const c_void,
    pub hc: bool,
    pub d_raw: *const c_void,
    pub sp_raw: *mut c_void,
    pub o: &'a0 mut c_int,
}
pub unsafe fn pr_spans_try(
    PrSpansTryArgs {
        p_raw,
        rel,
        st,
        e_raw,
        hc,
        d_raw,
        sp_raw,
        o,
    }: PrSpansTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &*d_raw.cast::<CSiftPartDesc>();
        let e = &*e_raw.cast::<CSiftPartitionEntry>();
        let pr = !p_raw.is_null() && pr_kp(&*p_raw.cast::<PruneStateRs>(), hc, d);
        let (mut ng, mut ns) = (d.ngranules, -1i32);
        if pr || ng == 0 {
            let mut pin_raw = ptr::null_mut();
            (sift_r3_pin_open(rel, st, d_raw.cast(), e.part_id as u32, false, &mut pin_raw))?;
            let held = hold_pin_try(pin_raw)?;
            let pin = &*held.cast::<CSiftF2PartPin>();
            if pr && pin.col_map.is_null() {
                let p = &*p_raw.cast::<PruneStateRs>();
                let cur = sift_r3_mcxt_current();
                ns = sift_f2_granule_spans(
                    rel,
                    pin.part,
                    ptr::from_ref(&p.f).cast(),
                    ptr::from_ref(&p.keys),
                    ptr::from_ref(&p.plan).cast(),
                    sp_raw,
                    cur,
                );
            }
            ng = (*pin.part).hdr.ngranules;
            sift_f2_pin_unhold(held);
        }
        if ns >= 0 {
            *o = ns;
        } else {
            let sp = &mut *sp_raw.cast::<CSiftF2Spans>();
            sp.items = sp.local.as_mut_ptr();
            sp.local[0] = [0, ng];
            *o = c_int::from(ng > 0);
        }
        Ok(())
    }
}
pub unsafe fn pr_granule_try(
    p_raw: *const c_void,
    rel: *mut HostRel,
    st_raw: *const c_void,
    pin_raw: *mut c_void,
    g: u32,
    gm_raw: *const c_void,
    o: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let pm = unsafe { &mut *p_raw.cast_mut().cast::<PruneStateRs>() };
    if !gm_raw.is_null()
        && (unsafe { (*gm_raw.cast::<CSiftColDeltaGranMap>()).attnum_bloom } & pm.attnum_bloom) != 0
    {
        *o = false;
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
            pm.psets,
        )
    } {
        *o = true;
        return Ok(());
    }
    let st = unsafe { &*st_raw.cast::<CSiftF2Store>() };
    let pin = unsafe { &*pin_raw.cast::<CSiftF2PartPin>() };
    let map = pin.col_map.cast::<CSiftF2ColMapPrefix>();
    let np = pm.npreds.max(0) as usize;
    if pm.part_cached != pin.part.cast() {
        if pm.part_cxt.is_null() {
            let cur = unsafe { sift_r3_mcxt_current() };
            pm.part_cxt = crate::leaf::alloc_mcxt(cur, c"sift_tbl_f2_prune_part")?.cast();
        } else {
            unsafe { pg_mcxt_reset(pm.part_cxt) };
        }
        let old = unsafe { sift_r3_mcxt_switch(pm.part_cxt) };
        pm.part_cached = pin.part.cast();
        pm.part_dict = vec![ptr::null_mut(); np];
        pm.part_sq = vec![ptr::null_mut(); np];
        pm.part_miss = vec![false; np];
        pm.part_skip = unsafe { sift_skip_open(rel, pin.part) };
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
                p0: rel.cast(),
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
                pm.part_miss[k] = !dc.is_null() && unsafe { (*dc).n_matches + (*dc).n_maybe == 0 };
            }
            if !pm.part_skip.is_null() {
                let pset_k = unsafe { pm.psets.cast::<CSiftPredSet>().add(k) };
                pm.part_sq[k] = unsafe {
                    sift_skip_query(
                        pm.part_skip,
                        df.cast(),
                        pr_ptr.cast(),
                        pm.part_dict[k].cast(),
                        pset_k.cast(),
                    )
                };
            }
        }
        unsafe { sift_r3_mcxt_switch(old) };
    }
    let mut nexc = 0i32;
    let exc = unsafe { sift_f2_pin_exc(rel, pin_raw, &mut nexc) };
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
                    pin_raw,
                    pin.part,
                    (*st.schema).cols.add(lf),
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
            let z = unsafe { sift_f2_pin_zones(rel, pin_raw, ph) };
            let no_nulls =
                !z.is_null() && unsafe { (*z.cast::<CSiftZone>().add(g as usize)).nnull == 0 };
            if unsafe { sift_skip_probe(rel, pin.part, pm.part_skip, pm.part_sq[k], g, no_nulls) }
                == SIFT_SKIP_PRUNE
            {
                ex = true;
            }
        }
    }
    *o = ex;
    Ok(())
}
pub unsafe fn pr_rows_try(
    p_raw: *const c_void,
    gb_raw: *mut c_void,
    sel: *mut u64,
    o: &mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (p, gb, st) = (
            &*p_raw.cast::<PruneStateRs>(),
            &mut *gb_raw.cast::<CSiftF2GranuleBuf>(),
            &*(*gb_raw.byte_add(24).cast::<*const CSiftF2Store>()),
        );
        let map = (*gb.pin).col_map.cast::<CSiftF2ColMapPrefix>();
        let nrows = usize::from(gb.nrows);
        for k in 0..p.npreds.max(0) as usize {
            let pr_ptr = p.preds.cast::<u8>().add(k * 32);
            let pr = &*pr_ptr.cast::<CSiftColPredPrefix>();
            let lf = pr.col as usize;
            let at = (*st.leaf_attno.add(lf)) as usize;
            let ph = cmap_direct(map, lf);
            let kd = (*st.kinds.add(lf)) as u32;
            let mut nlio = CSiftF2PgIo {
                cp0: ((*st.schema).cols).cast(),
                cp1: pr_ptr.cast(),
                a: 4,
                ..Default::default()
            };
            d_op(23, &mut nlio)?;
            if *st.att_first.add(at) != lf as i32
                || ph < 0
                || (kd != SIFT_CELL_INT && kd != SIFT_CELL_F8 && kd != SIFT_CELL_STR)
                || (!map.is_null() && u32::from(*(*map).phys_kind.add(lf)) != kd)
                || nlio.b != 1
            {
                continue;
            }
            let phu = ph as usize;
            let pset_k = p.psets.cast::<CSiftPredSet>().add(k);
            let df = (*st.schema).cols.add(lf);
            if kd == SIFT_CELL_STR {
                let mut done = false;
                if gb.patch.is_null() {
                    let mut cd = vec![0u32; nrows];
                    let mut nl = vec![false; nrows];
                    let mut tg = vec![0u8; nrows];
                    let mut dt: CSiftGranuleDict = FromZeros::new_zeroed();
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
                        sift_rs_f2_tags_has_wide(tg.as_ptr(), gb.nrows)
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
                            dict: ptr::from_ref(&dt),
                        };
                        sift_f2_pred_refuse(
                            df.cast(),
                            pr_ptr.cast(),
                            pset_k,
                            ptr::from_ref(&v),
                            c_int::from(gb.nrows),
                            sel,
                        );
                        done = true;
                    }
                }
                if !done {
                    if !(*gb.col_decoded.add(phu)) {
                        (sift_r3_gbuf_decode(gb_raw, ph, SIFT_CELL_STR as i32))?;
                    }
                    let tg = *gb.col_tag.add(phu);
                    if !sift_rs_f2_tags_has_wide(tg, gb.nrows) {
                        let mut ss = Vec::with_capacity(nrows);
                        let mut ln = Vec::with_capacity(nrows);
                        let col_s = *gb.col_s.add(phu);
                        for &sc in sift_pg_base::guard::opt_slice(col_s, nrows) {
                            ss.push(sc.p);
                            ln.push(sc.len);
                        }
                        let v = CColView {
                            kind: SIFT_CELL_STR,
                            i: ptr::null(),
                            f: ptr::null(),
                            s: ss.as_ptr(),
                            slen: ln.as_ptr(),
                            isnull: *gb.col_isnull.add(phu),
                            tag: tg,
                            keyp: ptr::null(),
                            xpay: ptr::null(),
                            xplen: ptr::null(),
                            dcode: ptr::null(),
                            dict: ptr::null(),
                        };
                        sift_f2_pred_refuse(
                            df.cast(),
                            pr_ptr.cast(),
                            pset_k,
                            ptr::from_ref(&v),
                            c_int::from(gb.nrows),
                            sel,
                        );
                    }
                }
            } else {
                if !(*gb.col_decoded.add(phu)) {
                    (sift_r3_gbuf_decode(gb_raw, ph, kd as i32))?;
                }
                let v = CColView {
                    kind: kd,
                    i: *gb.col_i.add(phu),
                    f: *gb.col_f.add(phu),
                    s: ptr::null(),
                    slen: ptr::null(),
                    isnull: *gb.col_isnull.add(phu),
                    tag: *gb.col_tag.add(phu),
                    keyp: ptr::null(),
                    xpay: ptr::null(),
                    xplen: ptr::null(),
                    dcode: ptr::null(),
                    dict: ptr::null(),
                };
                let p_v = ptr::from_ref(&v);
                sift_f2_pred_refuse(
                    df.cast(),
                    pr_ptr.cast(),
                    pset_k,
                    p_v,
                    c_int::from(gb.nrows),
                    sel,
                );
            }
        }
        *o = sift_rs_f2_sel_popcount(sel, gb.nrows);
        Ok(())
    }
}
pub unsafe fn pr_init_hook() {
    unsafe { sift_f2_pg_pr_init_hook() };
}
unsafe extern "C" fn sp_flush_slab_cb(
    r: *mut c_void,
    e: *const CSiftPartitionEntry,
    t: *const CSiftPartTailView,
    _v: u64,
    a: *mut c_void,
) -> bool {
    unsafe {
        let tv = &*t;
        if tv.l0_head != INVALID_BLOCK_NUMBER {
            let (ent, st) = (&*e, &*a.cast::<CSiftF2Store>());
            sift_l0_slab_flush(
                r.cast(),
                ent.part_id,
                ent.key_lo.as_ptr(),
                ptr::from_ref(&st.spec),
            );
        }
        false
    }
}
pub unsafe fn sp_freeze_required_try(
    rel: *mut HostRel,
    st: *mut sift_abi::HostF2Scan,
    o: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let guard = crate::types::StructReadGuard::begin(rel)?;
        let rd = guard.as_ref();
        let fr = rd.meta != 0;
        if !fr {
            let mut w = sift_manifest_walk_open(rd);
            sift_manifest_walk_partitions(&mut w, sp_flush_slab_cb as *const c_void, st);
            sift_manifest_walk_close(&mut w);
        }
        *o = fr;
        Ok(())
    }
}
pub unsafe fn sp_freeze_parts(par_raw: *mut c_void, view_raw: *const c_void, mut end: usize) {
    unsafe {
        let par = &mut *par_raw.cast::<CSiftTblF2Parallel>();
        let v = &*view_raw.cast::<CSiftPlanSnapshot>();
        par.root.version = v.manifest_version;
        par.root.block = INVALID_BLOCK_NUMBER;
        for i in 0..v.npartitions.max(0) as usize {
            let mut tv = *v.tails.add(i);
            let bytes = (tv.ncd_entries as usize) * size_of::<CSiftColDeltaDirEntry>();
            if bytes > 0 {
                end -= bytes;
                ptr::copy_nonoverlapping(
                    tv.cd_entries.cast::<u8>(),
                    par_raw.cast::<u8>().add(end),
                    bytes,
                );
                tv.cd_entries = ptr::null_mut();
            }
            let (pl, ent) = (&*v.partlists.add(i), *v.partitions.add(i));
            for j in 0..pl.nparts.max(0) as usize {
                let idx = par.nfrozen as usize;
                par.nfrozen += 1;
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
pub unsafe fn sp_read_root_try(
    rel: *mut HostRel,
    o: &mut CScanRoot,
) -> Result<(), sift_host::SiftError> {
    let m = crate::leaf::read_col_meta(rel)?;
    unsafe {
        sift_f2_pg_gate(SIFT_F2_GATE_SCAN_VIEW);
        *o = CScanRoot {
            block: m.partdir_root_blk,
            level: m.partdir_level as u16,
            version: m.manifest_version,
        };
    }
    Ok(())
}
pub unsafe fn sp_reinit(p_raw: *mut c_void) {
    unsafe {
        let par = &mut *p_raw.cast::<CSiftTblF2Parallel>();
        par.cursor = FromZeros::new_zeroed();
        par.has_image = false;
        par.window.n = 0;
        par.next = 0;
        par.taken = 0;
    }
}
fn sp_rd_dir(
    rel: *mut HostRel,
    c: &mut CUnitCursor,
    blk: u32,
    lv: usize,
    w: &mut CSiftScanWork,
) -> Result<(), SiftError> {
    unsafe {
        let page = read_dir_buf(rel, blk, lv as u16)?;
        let n = u16::from_ne_bytes([page[SIFT_PAGE_HDR_SIZE + 6], page[SIFT_PAGE_HDR_SIZE + 7]]);
        w.directory_pages += 1;
        c.next[lv] = 0;
        c.count[lv] = n;
        let body = page.as_ptr().add(SIFT_PAGE_HDR_SIZE + 24);
        if lv == 0 {
            ptr::copy_nonoverlapping(
                body.cast::<CSiftPartitionEntry>(),
                c.entries.as_mut_ptr(),
                usize::from(n),
            );
        } else {
            for i in 0..usize::from(n) {
                c.children[lv - 1][i] = *body.add(i * 64).cast::<u32>();
            }
        }
        Ok(())
    }
}
pub unsafe fn sp_next_partition_try(
    rel: *mut HostRel,
    rt: CScanRoot,
    c_raw: *mut c_void,
    w_raw: *mut c_void,
    o: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let c = &mut *c_raw.cast::<CUnitCursor>();
        let w = &mut *w_raw.cast::<CSiftScanWork>();
        if !c.started {
            sp_rd_dir(rel, c, rt.block, usize::from(rt.level), w)?;
            c.started = true;
        }
        let mut lv = 0usize;
        while lv <= usize::from(rt.level) && c.next[lv] == c.count[lv] {
            lv += 1;
        }
        if lv > usize::from(rt.level) {
            *o = false;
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
            &*ptr::from_ref(&e).cast::<SiftPartitionEntry>(),
            rt.version,
            &mut *ptr::from_mut(&mut c.tail),
        )?;
        sift_source_begin(&mut c.source, ptr::from_ref(&e).cast());
        c.open = true;
        *o = true;
        Ok(())
    }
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
sift_pg_base::pg_backend_local! {
    static PAR_REG: core::cell::RefCell<std::collections::HashMap<usize, ParRegEntry>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
    static EPQ_MT_REG: core::cell::RefCell<std::collections::HashMap<usize, EpqRegEntry>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
    static EPQ_LEFT_REG: core::cell::RefCell<std::collections::HashMap<usize, usize>> =
        core::cell::RefCell::new(std::collections::HashMap::new());
}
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
pub unsafe extern "C" fn sift_rs_f2_par_reg_gone(ps: *mut c_void) {
    PAR_REG.with(|m| {
        m.borrow_mut().remove(&(ps as usize));
    });
}
pub unsafe extern "C" fn sift_rs_epq_reg_has(kind: c_int, ps: *mut c_void) -> bool {
    if kind == 0 {
        EPQ_MT_REG.with(|m| m.borrow().contains_key(&(ps as usize)))
    } else {
        EPQ_LEFT_REG.with(|m| m.borrow().contains_key(&(ps as usize)))
    }
}
pub unsafe extern "C" fn sift_rs_epq_reg_add(
    mt_ps: *mut c_void,
    mt_orig: *const c_void,
    left_ps: *mut c_void,
    left_orig: *const c_void,
    scope_id: u64,
) {
    let (mk, lk) = (mt_ps as usize, left_ps as usize);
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
pub unsafe extern "C" fn sift_rs_epq_reg_mt_enter(
    ps: *mut c_void,
    orig_out: *mut *const c_void,
    scope_out: *mut u64,
    prev_out: *mut u64,
) {
    EPQ_MT_REG.with(|m| {
        if let Some(e) = m.borrow_mut().get_mut(&(ps as usize)) {
            let prev = crate::cd::epq::sift_rs_epq_scope_enter(e.scope_id);
            e.prev_active = prev;
            unsafe {
                *orig_out = e.mt_orig;
                *scope_out = e.scope_id;
                *prev_out = prev;
            }
        }
    });
}
pub unsafe extern "C" fn sift_rs_epq_reg_left_clear(ps: *mut c_void) -> *const c_void {
    let mk = EPQ_LEFT_REG.with(|m| m.borrow().get(&(ps as usize)).copied());
    let Some(mk) = mk else {
        return ptr::null();
    };
    EPQ_MT_REG.with(|m| {
        if let Some(e) = m.borrow().get(&mk) {
            crate::cd::epq::sift_rs_epq_scope_clear(e.scope_id);
            e.left_orig
        } else {
            ptr::null()
        }
    })
}
pub unsafe extern "C" fn sift_rs_epq_reg_gone(ps: *mut c_void) {
    let ent = EPQ_MT_REG.with(|m| m.borrow_mut().remove(&(ps as usize)));
    if let Some(e) = ent {
        crate::cd::epq::sift_rs_epq_scope_gone(e.scope_id, e.prev_active);
        if e.left_ps != 0 {
            EPQ_LEFT_REG.with(|m| {
                m.borrow_mut().remove(&e.left_ps);
            });
        }
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_11_scan_prune: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    sift_rs_f2_par_reg_add as *const core::ffi::c_void,
    sift_rs_f2_par_reg_take as *const core::ffi::c_void,
    sift_rs_epq_reg_has as *const core::ffi::c_void,
    sift_rs_epq_reg_add as *const core::ffi::c_void,
    sift_rs_epq_reg_mt_enter as *const core::ffi::c_void,
    sift_rs_epq_reg_left_clear as *const core::ffi::c_void,
]);
