use crate::cd::dir_cov_pg::CSiftColDeltaDirEntry;
use crate::common::CSiftF2ColMap as CSiftF2ColMapPrefix;
use crate::common::{CSiftF2Spans, INVALID_BLOCK_NUMBER, SIFT_PAGE_HDR_SIZE};
use crate::f2::scan_prune::CScanRoot;
use crate::f2::vac_dml_scan::{sift_rs_f2_sel_popcount, sift_rs_f2_tags_has_wide};
use crate::host::{
    part_tail_read_captured_inner, pg_mcxt_reset, read_dir_buf, sift_f2_exc_blocks_pred,
    sift_f2_granule_spans, sift_f2_l0_bounds_wanted, sift_f2_part_overlaps, sift_f2_pin_exc,
    sift_f2_pin_unhold, sift_f2_pin_zones, sift_f2_pred_refuse, sift_f2_spec_key_sig,
    sift_f2_store_zones_exclude, sift_f2_undecided, sift_l0_slab_flush, sift_manifest_walk_close,
    sift_manifest_walk_open, sift_manifest_walk_partitions, sift_r3_gbuf_decode,
    sift_r3_mcxt_current, sift_r3_pin_open, sift_skip_open, sift_skip_probe, sift_skip_query,
    sift_source_begin,
};
use crate::leaf::scan::{CScanPartRef, CScanWindow, CSiftScanWork, CUnitCursor};
use crate::leaf::{CSiftF2PgIo, d_op, hold_pin_try, sift_f2_pg_gate, sift_f2_pg_pr_init_hook};
use crate::types::{
    CColView, CF2KeySet, CF2TimeWin, CSiftColDeltaGranMap, CSiftDictPredCache, CSiftF2GranuleBuf,
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftKeyPlan, CSiftPartTailView, CSiftPartitionEntry,
    CSiftPlanSnapshot, CSiftPredSet, CSiftZone,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::BLCKSZ;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::{
    SIFT_F2_GATE_SCAN_VIEW, SIFT_KEY_PLAN_RANGES, SIFT_SKIP_PRUNE,
};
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
pub(crate) struct PruneStateRs {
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
pub unsafe fn sift_rs_f2_prune_new(
    preds: (*const c_void, *mut c_void, c_int),
    att_bloom: u64,
    f: *const CSiftF2Rel,
    keys: *const CF2KeySet,
    tw: *const CF2TimeWin,
    plan: *const CSiftKeyPlan,
) -> *mut c_void {
    let (preds, psets, npreds) = preds;
    unsafe {
        let st = PruneStateRs {
            preds,
            psets,
            npreds,
            f: ptr::read_unaligned(f.cast::<CSiftF2Rel>()),
            keys: ptr::read_unaligned(keys.cast::<CF2KeySet>()),
            tw: ptr::read_unaligned(tw.cast::<CF2TimeWin>()),
            plan: *plan,
            attnum_bloom: att_bloom,
            part_cxt: ptr::null_mut(),
            part_cached: ptr::null(),
            part_dict: Vec::new(),
            part_skip: ptr::null_mut(),
            part_sq: Vec::new(),
            part_miss: Vec::new(),
        };
        let cur = sift_r3_mcxt_current();
        let Ok((raw, _)) = sift_pg_base::pg::mcxt::pg_own_box(cur, st) else {
            return ptr::null_mut();
        };
        let state = &mut *raw;
        if !state.keys.bound_plan.is_null() {
            state.keys.bound_plan = ptr::from_ref(&state.plan).cast();
        }
        raw.cast()
    }
}
#[inline]
fn pr_kp(p: &PruneStateRs, d: &CSiftPartDesc) -> bool {
    (p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0)
        && (d.ext_flags & SIFT_PART_EXT_SLAB) == 0
}
#[inline]
fn cmap_direct(map: Option<&CSiftF2ColMapPrefix>, lf: usize) -> c_int {
    let Some(m) = map else {
        return lf as c_int;
    };
    unsafe {
        if sift_pg_base::guard::opt_slice(m.mode, lf + 1)[lf] == 0 {
            c_int::from(sift_pg_base::guard::opt_slice(m.phys_col, lf + 1)[lf])
        } else {
            -1
        }
    }
}
pub(crate) unsafe fn pr_part(
    p_raw: *const PruneStateRs,
    _hc: bool,
    d_raw: *const CSiftPartDesc,
) -> bool {
    if p_raw.is_null() {
        return false;
    }
    let p = unsafe { &*p_raw };
    let d = unsafe { &*d_raw };
    pr_kp(p, d) && !unsafe { sift_f2_part_overlaps(d_raw.cast(), ptr::from_ref(&p.keys)) }
}
pub(crate) unsafe fn pr_slab(p_raw: *const PruneStateRs, tv: *const c_void) -> bool {
    let p = unsafe { &*p_raw };
    let ks = if p.plan.state == SIFT_KEY_PLAN_RANGES || p.keys.n_in_vals > 0 {
        ptr::from_ref(&p.keys)
    } else {
        ptr::null()
    };
    let sig = unsafe { sift_f2_spec_key_sig(ptr::from_ref(&p.f.spec)) };
    !unsafe { sift_f2_l0_bounds_wanted(tv.cast(), ks, ptr::from_ref(&p.tw), sig) }
}
pub(crate) unsafe fn pr_spans_try(
    p_raw: *const PruneStateRs,
    rel: *mut HostRel,
    st: *mut crate::types::CSiftF2Store,
    e_raw: *const CSiftPartitionEntry,
    _hc: bool,
    d_raw: *const CSiftPartDesc,
    sp_raw: *mut CSiftF2Spans,
) -> Result<c_int, sift_host::SiftError> {
    let d = unsafe { &*d_raw };
    let e = unsafe { &*e_raw };
    let pr = !p_raw.is_null() && pr_kp(unsafe { &*p_raw }, d);
    let mut ng = d.ngranules;
    let mut ns = -1i32;
    if pr || ng == 0 {
        let mut pin_raw = ptr::null_mut();
        unsafe { sift_r3_pin_open(rel, st, d_raw.cast(), e.part_id as u32, false, &mut pin_raw) }?;
        let held = hold_pin_try(pin_raw)?;
        let pin = unsafe { &*held.cast::<CSiftF2PartPin>() };
        if pr && pin.col_map.is_null() {
            let p = unsafe { &*p_raw };
            let cur = unsafe { sift_r3_mcxt_current() };
            ns = unsafe {
                sift_f2_granule_spans(
                    rel,
                    pin.part,
                    ptr::from_ref(&p.f).cast(),
                    ptr::from_ref(&p.keys),
                    ptr::from_ref(&p.plan).cast(),
                    sp_raw.cast(),
                    cur,
                )
            };
        }
        let part = unsafe { &*pin.part };
        ng = part.hdr.ngranules;
        unsafe { sift_f2_pin_unhold(held.cast()) };
    }
    if ns >= 0 {
        Ok(ns)
    } else {
        let sp = unsafe { &mut *sp_raw };
        sp.items = sp.local.as_mut_ptr();
        sp.local[0] = [0, ng];
        Ok(c_int::from(ng > 0))
    }
}
pub unsafe fn pr_granule_try(
    p_raw: *const c_void,
    rel: *mut HostRel,
    st_raw: *const CSiftF2Store,
    pin_raw: *mut CSiftF2PartPin,
    g: u32,
    gm_raw: *const CSiftColDeltaGranMap,
    o: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let pm = unsafe { &mut *p_raw.cast::<PruneStateRs>().cast_mut() };
    if unsafe { sift_pg_base::view::opt_ref(gm_raw) }
        .is_some_and(|gm| (gm.attnum_bloom & pm.attnum_bloom) != 0)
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
            pm.psets,
        )
    } {
        unsafe { *o = true };
        return Ok(());
    }
    let (pin, map, np, schema_cols, st_kinds, preds, psets) = unsafe {
        let st = &*st_raw;
        let pin = &*pin_raw;
        let map = sift_pg_base::view::opt_ref(pin.col_map.cast::<CSiftF2ColMapPrefix>());
        let np = pm.npreds.max(0) as usize;
        let ncols = st.ncols.max(0) as usize;
        let schema = &*st.schema;
        let psets_ptr = pm.psets.cast::<CSiftPredSet>();
        (
            pin,
            map,
            np,
            sift_pg_base::guard::opt_slice(schema.cols, ncols),
            sift_pg_base::guard::opt_slice(st.kinds, ncols),
            sift_pg_base::guard::opt_slice(pm.preds.cast::<[u8; 32]>(), np),
            sift_pg_base::guard::opt_slice_mut(psets_ptr, np),
        )
    };
    if pm.part_cached != pin.part.cast() {
        if pm.part_cxt.is_null() {
            let cur = unsafe { sift_r3_mcxt_current() };
            pm.part_cxt = crate::leaf::alloc_mcxt(cur, c"sift_tbl_f2_prune_part")?.cast();
        } else {
            unsafe { pg_mcxt_reset(pm.part_cxt) };
        }
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pm.part_cxt) };
        pm.part_cached = pin.part.cast();
        pm.part_dict = vec![ptr::null_mut(); np];
        pm.part_sq = vec![ptr::null_mut(); np];
        pm.part_miss = vec![false; np];
        pm.part_skip = unsafe { sift_skip_open(rel, pin.part).cast() };
        for (k, pred_raw) in preds.iter().enumerate() {
            let pr_ptr = pred_raw.as_ptr();
            let pr = unsafe { &*pr_ptr.cast::<CSiftColPredPrefix>() };
            let lf = pr.col as usize;
            let ph = cmap_direct(map, lf);
            let df = &raw const schema_cols[lf];
            if ph < 0
                || st_kinds[lf] != SIFT_CELL_STR as i32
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
                pm.part_miss[k] = unsafe { sift_pg_base::view::opt_ref(dc) }
                    .is_some_and(|d| d.n_matches + d.n_maybe == 0);
            }
            if !pm.part_skip.is_null() {
                let pset_k = &raw mut psets[k];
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
        drop(_old_mcxt);
    }
    let mut nexc = 0i32;
    let exc = unsafe { sift_f2_pin_exc(rel, pin_raw.cast(), &mut nexc) };
    let mut ex = false;
    for (k, pred_raw) in preds.iter().enumerate() {
        if ex {
            break;
        }
        let pr_ptr = pred_raw.as_ptr();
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
                    pin.part,
                    &raw const schema_cols[lf],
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
            let z_ptr = z.cast::<CSiftZone>();
            let zones = unsafe { sift_pg_base::guard::opt_slice(z_ptr, g as usize + 1) };
            let no_nulls = zones.get(g as usize).is_some_and(|zn| zn.nnull == 0);
            if unsafe {
                sift_skip_probe(
                    rel,
                    pin.part,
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
}
pub(crate) unsafe fn pr_rows_try(
    p_raw: *const PruneStateRs,
    gb_raw: *mut CSiftF2GranuleBuf,
    sel: *mut u64,
    o: &mut u16,
) -> Result<(), sift_host::SiftError> {
    let (gb, map, nrows, schema, schema_cols, leaf_attno, st_kinds, att_first, preds, psets) = unsafe {
        let (p, gb) = (&*p_raw, &mut *gb_raw);
        let st = &*gb.store;
        let pin = &*gb.pin;
        let map = sift_pg_base::view::opt_ref(pin.col_map.cast::<CSiftF2ColMapPrefix>());
        let nrows = usize::from(gb.nrows);
        let np = p.npreds.max(0) as usize;
        let ncols = st.ncols.max(0) as usize;
        let natts = (st.natts.max(0) as usize) + 1;
        let schema = &*st.schema;
        let psets_ptr = p.psets.cast::<CSiftPredSet>();
        (
            gb,
            map,
            nrows,
            schema,
            sift_pg_base::guard::opt_slice(schema.cols, ncols),
            sift_pg_base::guard::opt_slice(st.leaf_attno, ncols),
            sift_pg_base::guard::opt_slice(st.kinds, ncols),
            sift_pg_base::guard::opt_slice(st.att_first, natts),
            sift_pg_base::guard::opt_slice(p.preds.cast::<[u8; 32]>(), np),
            sift_pg_base::guard::opt_slice_mut(psets_ptr, np),
        )
    };
    for (k, pred_raw) in preds.iter().enumerate() {
        let pr_ptr = pred_raw.as_ptr();
        let pr = unsafe { &*pr_ptr.cast::<CSiftColPredPrefix>() };
        let lf = pr.col as usize;
        let at = leaf_attno[lf] as usize;
        let ph = cmap_direct(map, lf);
        let kd = st_kinds[lf] as u32;
        let mut nlio = CSiftF2PgIo {
            cp0: schema.cols.cast(),
            cp1: pr_ptr.cast(),
            a: 4,
            ..Default::default()
        };
        d_op(23, &mut nlio)?;
        let kind_mismatch = map.is_some_and(|m| {
            u32::from(unsafe { sift_pg_base::guard::opt_slice(m.phys_kind, lf + 1)[lf] }) != kd
        });
        if att_first[at] != lf as c_int
            || ph < 0
            || (kd != SIFT_CELL_INT && kd != SIFT_CELL_F8 && kd != SIFT_CELL_STR)
            || kind_mismatch
            || nlio.b != 1
        {
            continue;
        }
        let phu = ph as usize;
        let pset_k = &raw mut psets[k];
        let df = &raw const schema_cols[lf];
        if kd == SIFT_CELL_STR {
            let mut done = false;
            if gb.patch.is_null() {
                let mut cd = vec![0u32; nrows];
                let mut nl = vec![false; nrows];
                let mut tg = vec![0u8; nrows];
                let mut dt: CSiftGranuleDict = FromZeros::new_zeroed();
                let mut cio = CSiftF2PgIo {
                    cp0: gb_raw.cast(),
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
                            cp0: gb_raw.cast(),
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
                        dict: ptr::from_ref(&dt),
                    };
                    unsafe {
                        sift_f2_pred_refuse(
                            df.cast(),
                            pr_ptr.cast(),
                            pset_k,
                            ptr::from_ref(&v),
                            c_int::from(gb.nrows),
                            sel,
                        )
                    };
                    done = true;
                }
            }
            if !done {
                if !unsafe { sift_pg_base::guard::opt_slice(gb.col_decoded, phu + 1)[phu] } {
                    unsafe { sift_r3_gbuf_decode(gb_raw.cast(), ph, SIFT_CELL_STR as c_int) }?;
                }
                let tg = unsafe { sift_pg_base::guard::opt_slice(gb.col_tag, phu + 1)[phu] };
                if !unsafe { sift_rs_f2_tags_has_wide(tg, gb.nrows) } {
                    let mut ss = Vec::with_capacity(nrows);
                    let mut ln = Vec::with_capacity(nrows);
                    let col_s = unsafe { sift_pg_base::guard::opt_slice(gb.col_s, phu + 1)[phu] };
                    for &sc in unsafe { sift_pg_base::guard::opt_slice(col_s, nrows) } {
                        ss.push(sc.p);
                        ln.push(sc.len);
                    }
                    let v = CColView {
                        kind: SIFT_CELL_STR,
                        i: ptr::null(),
                        f: ptr::null(),
                        s: ss.as_ptr(),
                        slen: ln.as_ptr(),
                        isnull: unsafe {
                            sift_pg_base::guard::opt_slice(gb.col_isnull, phu + 1)[phu]
                        },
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
                            pset_k,
                            ptr::from_ref(&v),
                            c_int::from(gb.nrows),
                            sel,
                        )
                    };
                }
            }
        } else {
            if !unsafe { sift_pg_base::guard::opt_slice(gb.col_decoded, phu + 1)[phu] } {
                unsafe { sift_r3_gbuf_decode(gb_raw.cast(), ph, kd as c_int) }?;
            }
            let v = CColView {
                kind: kd,
                i: unsafe { sift_pg_base::guard::opt_slice(gb.col_i, phu + 1)[phu] },
                f: unsafe { sift_pg_base::guard::opt_slice(gb.col_f, phu + 1)[phu] },
                s: ptr::null(),
                slen: ptr::null(),
                isnull: unsafe { sift_pg_base::guard::opt_slice(gb.col_isnull, phu + 1)[phu] },
                tag: unsafe { sift_pg_base::guard::opt_slice(gb.col_tag, phu + 1)[phu] },
                keyp: ptr::null(),
                xpay: ptr::null(),
                xplen: ptr::null(),
                dcode: ptr::null(),
                dict: ptr::null(),
            };
            let p_v = ptr::from_ref(&v);
            unsafe {
                sift_f2_pred_refuse(
                    df.cast(),
                    pr_ptr.cast(),
                    pset_k,
                    p_v,
                    c_int::from(gb.nrows),
                    sel,
                )
            };
        }
    }
    unsafe { *o = sift_rs_f2_sel_popcount(sel, gb.nrows) };
    Ok(())
}
pub unsafe fn pr_init_hook() {
    unsafe { sift_f2_pg_pr_init_hook() };
}
unsafe extern "C" fn sp_flush_slab_cb(
    r: *mut sift_abi::HostRel,
    e: *const sift_f2_manifest::wire::SiftPartitionEntry,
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
            sift_manifest_walk_partitions(&mut w, sp_flush_slab_cb, st.cast());
            sift_manifest_walk_close(&mut w);
        }
        *o = fr;
        Ok(())
    }
}
pub unsafe fn sp_freeze_parts(
    par_raw: *mut CSiftTblF2Parallel,
    view_raw: *const CSiftPlanSnapshot,
    mut end: usize,
) {
    let par = unsafe { &mut *par_raw };
    let v = unsafe { &*view_raw };
    par.root.version = v.manifest_version;
    par.root.block = INVALID_BLOCK_NUMBER;
    let nparts = v.npartitions.max(0) as usize;
    let tails = unsafe { sift_pg_base::guard::opt_slice(v.tails, nparts) };
    let partlists = unsafe { sift_pg_base::guard::opt_slice(v.partlists, nparts) };
    let partitions = unsafe { sift_pg_base::guard::opt_slice(v.partitions, nparts) };
    for i in 0..nparts {
        let mut tv = tails[i];
        let bytes = (tv.ncd_entries as usize) * size_of::<CSiftColDeltaDirEntry>();
        if bytes > 0 {
            end -= bytes;
            unsafe {
                sift_pg_base::guard::copy_opt(
                    tv.cd_entries.cast::<u8>(),
                    par_raw.cast::<u8>().byte_add(end),
                    bytes,
                );
            }
            tv.cd_entries = ptr::null_mut();
        }
        let (pl, ent) = (&partlists[i], partitions[i]);
        let parts = unsafe { sift_pg_base::guard::opt_slice(pl.parts, pl.nparts.max(0) as usize) };
        for &desc in parts {
            let idx = par.nfrozen as usize;
            par.nfrozen += 1;
            unsafe {
                sift_pg_base::guard::opt_slice_mut(par.frozen.as_mut_ptr(), idx + 1)[idx] =
                    CScanPartRef {
                        entry: ent,
                        desc,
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
pub unsafe fn sp_reinit(p_raw: *mut CSiftTblF2Parallel) {
    let par = unsafe { &mut *p_raw };
    par.cursor = FromZeros::new_zeroed();
    par.has_image = false;
    par.window.n = 0;
    par.next = 0;
    par.taken = 0;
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
        let body = &page[SIFT_PAGE_HDR_SIZE + 24..];
        if lv == 0 {
            sift_pg_base::guard::copy_opt(
                body.as_ptr().cast::<CSiftPartitionEntry>(),
                c.entries.as_mut_ptr(),
                usize::from(n),
            );
        } else {
            for (i, child) in c.children[lv - 1]
                .iter_mut()
                .enumerate()
                .take(usize::from(n))
            {
                let off = i * 64;
                *child =
                    u32::from_ne_bytes([body[off], body[off + 1], body[off + 2], body[off + 3]]);
            }
        }
        Ok(())
    }
}
pub unsafe fn sp_next_partition_try(
    rel: *mut HostRel,
    rt: CScanRoot,
    c_raw: *mut CUnitCursor,
    w_raw: *mut CSiftScanWork,
    o: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let c = unsafe { &mut *c_raw };
    let w = unsafe { &mut *w_raw };
    if !c.started {
        sp_rd_dir(rel, c, rt.block, usize::from(rt.level), w)?;
        c.started = true;
    }
    let Some(mut lv) = (0..=usize::from(rt.level)).find(|&lv| c.next[lv] != c.count[lv]) else {
        *o = false;
        return Ok(());
    };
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
        unsafe { &mut *ptr::from_mut(&mut c.tail) },
    )?;
    unsafe { sift_source_begin(&mut c.source, ptr::from_ref(&e).cast()) };
    c.open = true;
    *o = true;
    Ok(())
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
    ps: *mut sift_abi::handles::PlanState,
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
    ps: *mut sift_abi::handles::PlanState,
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
pub unsafe extern "C" fn sift_rs_f2_par_reg_gone(ps: *mut sift_abi::handles::PlanState) {
    PAR_REG.with(|m| {
        m.borrow_mut().remove(&(ps as usize));
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_has(
    kind: c_int,
    ps: *mut sift_abi::handles::PlanState,
) -> bool {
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
    ps: *mut sift_abi::handles::PlanState,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_epq_reg_left_clear(
    ps: *mut sift_abi::handles::PlanState,
) -> *const c_void {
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
pub unsafe extern "C" fn sift_rs_epq_reg_gone(ps: *mut sift_abi::handles::PlanState) {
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
    sift_rs_f2_par_reg_add as *const (),
    sift_rs_f2_par_reg_take as *const (),
    sift_rs_epq_reg_has as *const (),
    sift_rs_epq_reg_add as *const (),
    sift_rs_epq_reg_mt_enter as *const (),
    sift_rs_epq_reg_left_clear as *const (),
]);
