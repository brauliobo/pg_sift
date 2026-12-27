//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::common::sift_host_pg_mcxt_delete;
use crate::preagg::cost_hdr::CPreaggCubeStatsCache;
use crate::scan::unit_zones::{
    CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};
use sift_pg_f2_scope::preagg::derived_abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf_bridge::{
    F2AggLeafArgs, call_b, pg_mcxt_current, pg_mcxt_switch,
};
use sift_pg_table::col::api::SiftColSchema;

use crate::consts::{
    SIFT_DERIVED_READY, SIFT_PAR_PART_L0_SLAB, SIFT_PSYN_HAS_CUBE_STATS, SIFT_PSYN_HAS_FAMILY_META,
};
use sift_pg_f2_storage::consts::SIFT_DERIVED_GLOBAL_GEN;
use sift_pg_f2_storage::storage::abi::consts::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PREAGG_MAX_CUBES,
};

// ---- preagg_cost_hdr (migrated loops from f2_agg_pg_f2e_tot.c) ----

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_cost_hdr_load_miss(
    index: *mut HostRel,
    meta: *const c_void,
    syn: *const c_void,
    hdr_out: &mut [u8],
    stats_out: &mut CPreaggCubeStatsCache,
    syn_flags_out: &mut u32,
    fm_out: &mut [u8],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hdr_out = hdr_out.as_mut_ptr();
    let fm_out = fm_out.as_mut_ptr();
    if !syn.is_null() {
        let mut sa = leaf::preaggregate_pg::Hdr::new(1, syn.cast_mut().cast(), hdr_out.cast());
        let st = unsafe { sa.call(err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let flags = sa.oid0;
        let ncubes = sa.oid1 as usize;
        let sample_bytes = sa.value0;
        *syn_flags_out = flags;
        if (flags & SIFT_PSYN_HAS_CUBE_STATS as u32) != 0
            && ncubes > 0
            && ncubes <= SIFT_PREAGG_MAX_CUBES
        {
            let so = stats_out;
            so.ncubes = ncubes as c_int;
            for k in 0..ncubes {
                let mut ca = leaf::preaggregate_pg::Cube::new(1, k as u32, syn.cast_mut().cast());
                unsafe { ca.call(err) };
                so.cube_bytes[k] = ca.value0;
                so.cube_cells[k] = ca.value1 as f64;
                so.soa_blocks[k] = ca.oid0;
                so.lead_keys[k] = ca.oid2;
                so.total_cube_bytes += ca.value0;
            }
            so.sample_part_bytes = sample_bytes;
            so.valid = true;
        }
        if (flags & SIFT_PSYN_HAS_FAMILY_META) != 0 {
            let mut fa = leaf::preaggregate_pg::PreaggCostSynopsisToFamilyMeta::new(
                syn.cast_mut().cast(),
                fm_out.cast(),
            );
            let st = unsafe { fa.call(err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        return SiftStatus::Ok;
    }

    let mut ledger: SiftDerivedLedger = unsafe { zeroed() };
    let mut la = leaf::preaggregate_pg::DerivedLedgerRead {
        flag0: true,
        arg0: index.cast(),
        arg1: meta.cast_mut().cast(),
        arg2: (&raw mut ledger).cast(),
    };
    let st = unsafe { la.call(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const ledger.header).cast::<u8>(),
            hdr_out,
            size_of::<SiftDerivedLinkHeader>(),
        );
    }
    let mk = unsafe {
        sift_pg_f2_storage::storage::leaf_bridge::qb(103, 0, 0, &[ptr::null_mut(), meta.cast_mut()])
    };
    let nlinks = mk.w[1];
    if u32::from(ledger.header.derived_state) != SIFT_DERIVED_READY as u32
        || ledger.header.total_linked_rows == 0
        || nlinks == 0
    {
        return SiftStatus::Ok;
    }
    let old = unsafe { pg_mcxt_current() };
    let (st, scratch) = unsafe {
        sift_pg_f2_storage::storage::leaf_bridge::pg_create_small_mcxt(
            old,
            c"sift preagg cost sample".as_ptr(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { pg_mcxt_switch(scratch) };
    let mut l2: SiftDerivedLedger = unsafe { zeroed() };
    let mut sample: SiftDerivedRecord = unsafe { zeroed() };
    let mut have_sample = false;

    let mut hd =
        F2AggLeafArgs::ws(2, 1).ptrs((ptr::null_mut::<core::ffi::c_void>(), meta.cast_mut()));
    let mut st = unsafe { call_b(103, &mut hd, err) };
    if st == SiftStatus::Ok && hd.b[0] {
        let mut dr = leaf::preaggregate_pg::DerivedDirRead::new(
            true,
            index.cast(),
            meta.cast_mut().cast(),
            (&raw mut l2).cast(),
            (&raw mut sample).cast(),
        );
        st = unsafe { dr.call(err) };
        have_sample = st == SiftStatus::Ok && sample.link.derived_gen != 0;
    } else if st == SiftStatus::Ok {
        let mut lr = leaf::preaggregate_pg::DerivedLedgerRead::new(
            index.cast(),
            meta.cast_mut().cast(),
            (&raw mut l2).cast(),
        );
        st = unsafe { lr.call(err) };
        if st == SiftStatus::Ok {
            let read_sample = |mut args: F2AggLeafArgs| unsafe {
                call_b(103, &mut args, err);
                args.p[0]
                    .cast::<SiftDerivedRecord>()
                    .as_ref()
                    .copied()
                    .filter(|r| r.link.derived_gen != 0)
            };
            let global = F2AggLeafArgs::ws(2, 3)
                .us_arr([SIFT_DERIVED_GLOBAL_GEN])
                .p(2, &raw mut l2);
            let record = read_sample(global).or_else(|| {
                (0..l2.n).find_map(|i| {
                    let mut item: SiftDerivedRecord = unsafe { zeroed() };
                    let args = F2AggLeafArgs::default()
                        .ws_arr([2])
                        .ss_arr([4, i])
                        .p(2, &raw mut l2)
                        .p(3, &raw mut item);
                    read_sample(args)
                })
            });
            if let Some(record) = record {
                sample = record;
                have_sample = true;
            }
        }
    }
    if st == SiftStatus::Ok && have_sample {
        let mut po = leaf::preaggregate_pg::PartOpenDesc::new(
            true,
            index.cast(),
            (&raw mut sample.part).cast(),
        );
        st = unsafe { po.call(err) };
        if st == SiftStatus::Ok && !po.arg0.is_null() {
            let mut so =
                leaf::preaggregate_pg::PreaggSummaryOpen::new(index.cast(), (po.arg0).cast());
            st = unsafe { so.call(err) };
            let pp = so.arg0;
            if st == SiftStatus::Ok && !pp.is_null() {
                let ppr = unsafe {
                    &*pp.cast::<sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart>()
                };
                let ncubes = usize::from(ppr.hdr.ncubes);
                if ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                    let out = stats_out;
                    out.ncubes = ncubes as c_int;
                    for k in 0..ncubes {
                        let mut cst = crate::two::core::abi::CSiftPreaggCubeStats::default();
                        let mut cs = leaf::preaggregate_pg::PreaggPartCubeStats::new(
                            k as c_int,
                            pp.cast(),
                            (&raw mut cst).cast(),
                        );
                        unsafe { cs.call(err) };
                        let mut sm = leaf::preaggregate_pg::PreaggSampleSoaCube::new(
                            3,
                            k as c_int,
                            cst.est_cells,
                            index.cast(),
                            pp.cast(),
                        );
                        st = unsafe { sm.call(err) };
                        if st != SiftStatus::Ok {
                            break;
                        }
                        out.cube_bytes[k] = cst.bytes;
                        out.cube_cells[k] = sm.cost0;
                        out.soa_blocks[k] = sm.oid0;
                        out.lead_keys[k] = sm.oid1;
                        out.total_cube_bytes += cst.bytes;
                    }
                    if st == SiftStatus::Ok {
                        out.sample_part_bytes = sample.part.nbytes;
                        out.valid = true;
                    }
                }
            }
        }
    }
    unsafe {
        pg_mcxt_switch(old);
        sift_host_pg_mcxt_delete(scratch, err);
    }
    st
}

unsafe fn accum_part_family_meta(
    index: *mut HostRel,
    rec: *const SiftDerivedRecord,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if rec.is_null() {
        return Ok(false);
    }
    let rr = unsafe { &*rec };
    if rr.link.derived_gen == 0 || rr.part.header_blk == INVALID_BLOCK_NUMBER {
        return Ok(false);
    }
    let mut po = leaf::preaggregate_pg::PartOpenDesc::new(
        true,
        index.cast(),
        ((&raw const rr.part).cast_mut()).cast(),
    );
    let st = unsafe { po.call(err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if po.arg0.is_null() {
        return Ok(false);
    }
    let mut pm = [0u8; 4096];
    let mut rd = leaf::preaggregate_pg::PreaggFamilyMetaRead::new(
        index.cast(),
        (po.arg0).cast(),
        pm.as_mut_ptr().cast(),
    );
    let st = unsafe { rd.call(err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !rd.flag0 {
        return Ok(false);
    }
    let mut sh = leaf::preaggregate_pg::DerivedPartShare::new(rec.cast_mut().cast());
    unsafe { sh.call(err) };
    let mut sc =
        leaf::preaggregate_pg::PreaggFamilyMetaScale::new(sh.cost0, pm.as_mut_ptr().cast());
    unsafe { sc.call(err) };
    let mut ac =
        leaf::preaggregate_pg::PreaggFamilyMetaAccum::new(out.cast(), pm.as_mut_ptr().cast());
    unsafe { ac.call(err) };
    Ok(true)
}

pub(crate) unsafe fn sift_f2e_pg_cost_hdr_sample_family_meta(
    index: *mut HostRel,
    meta: *const c_void,
    is_global: bool,
    fm_out: &mut [u8],
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let fm_out = fm_out.as_mut_ptr();
    let mk = unsafe {
        sift_pg_f2_storage::storage::leaf_bridge::qb(103, 0, 0, &[ptr::null_mut(), meta.cast_mut()])
    };
    let nlinks = mk.w[1];
    if nlinks == 0 {
        return SiftStatus::Ok;
    }
    let mut hg = leaf::preaggregate_pg::HorizonReadGuard::new(index.cast());
    let st = unsafe { hg.call(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let guarded = hg.flag0;
    let old = unsafe { pg_mcxt_current() };
    let mut mc = leaf::primitives_pg::AllocSetContextCreateInternal::new(
        old.cast(),
        (c"sift preagg family meta sample".as_ptr().cast_mut()).cast(),
    );
    let st = unsafe { mc.call(err) };
    if st != SiftStatus::Ok {
        let _ug = unsafe {
            leaf::preaggregate_pg::HorizonReadUnguard::new(guarded, index.cast()).query()
        };
        return st;
    }
    let scratch: *mut HostMemCtx = mc.arg0.cast();
    unsafe { pg_mcxt_switch(scratch) };
    let mut has = false;
    let mut hd =
        F2AggLeafArgs::ws(2, 1).ptrs((ptr::null_mut::<core::ffi::c_void>(), meta.cast_mut()));
    let mut st = unsafe { call_b(103, &mut hd, err) };
    if st == SiftStatus::Ok && hd.b[0] {
        let mut ledger: SiftDerivedLedger = unsafe { zeroed() };
        if is_global {
            let mut cf = leaf::preaggregate_pg::DerivedCursorFind::new(
                SIFT_DERIVED_GLOBAL_GEN,
                index.cast(),
                meta.cast_mut().cast(),
                (&raw mut ledger).cast(),
            );
            st = unsafe { cf.call(err) };
            if st == SiftStatus::Ok {
                match unsafe { accum_part_family_meta(index, cf.arg0.cast(), fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
            }
        } else {
            let mut sample: SiftDerivedRecord = unsafe { zeroed() };
            let mut dr = leaf::preaggregate_pg::DerivedDirRead::new(
                true,
                index.cast(),
                meta.cast_mut().cast(),
                (&raw mut ledger).cast(),
                (&raw mut sample).cast(),
            );
            st = unsafe { dr.call(err) };
            if st == SiftStatus::Ok {
                match unsafe { accum_part_family_meta(index, &raw const sample, fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
                if has && nlinks > 1 {
                    let mut sc = leaf::preaggregate_pg::PreaggFamilyMetaScale::new(
                        f64::from(nlinks),
                        fm_out.cast(),
                    );
                    unsafe { sc.call(err) };
                }
            }
        }
    } else if st == SiftStatus::Ok {
        let mut fl: SiftDerivedLedger = unsafe { zeroed() };
        let mut lr = leaf::preaggregate_pg::DerivedLedgerRead::new(
            index.cast(),
            meta.cast_mut().cast(),
            (&raw mut fl).cast(),
        );
        st = unsafe { lr.call(err) };
        if st == SiftStatus::Ok {
            if is_global {
                let mut rc = F2AggLeafArgs::ws(2, 3)
                    .us_arr([SIFT_DERIVED_GLOBAL_GEN])
                    .ptrs((
                        ptr::null_mut::<core::ffi::c_void>(),
                        ptr::null_mut::<core::ffi::c_void>(),
                        &raw mut fl,
                    ));
                unsafe { call_b(103, &mut rc, err) };
                match unsafe { accum_part_family_meta(index, rc.p[0].cast(), fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
            } else {
                let (mut total_parts, mut probed, mut sampled) = (0u32, 0u32, 0u32);
                for i in 0..fl.n {
                    let mut item: SiftDerivedRecord = unsafe { zeroed() };
                    let mut gr = F2AggLeafArgs::default().ws_arr([2]).ss_arr([4, i]).ptrs((
                        ptr::null_mut::<core::ffi::c_void>(),
                        ptr::null_mut::<core::ffi::c_void>(),
                        &raw mut fl,
                        &raw mut item,
                    ));
                    unsafe { call_b(103, &mut gr, err) };
                    if gr.p[0].is_null() {
                        continue;
                    }
                    let rec = unsafe { &*gr.p[0].cast::<SiftDerivedRecord>() };
                    if rec.link.derived_gen == 0 || rec.part.header_blk == INVALID_BLOCK_NUMBER {
                        continue;
                    }
                    total_parts += 1;
                    if probed >= 4 {
                        continue;
                    }
                    probed += 1;
                    match unsafe { accum_part_family_meta(index, rec, fm_out, err) } {
                        Ok(true) => {
                            has = true;
                            sampled += 1;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            st = e;
                            break;
                        }
                    }
                }
                if st == SiftStatus::Ok && has && sampled > 0 && total_parts > sampled {
                    let mut sc = leaf::preaggregate_pg::PreaggFamilyMetaScale::new(
                        f64::from(total_parts) / f64::from(sampled),
                        fm_out.cast(),
                    );
                    unsafe { sc.call(err) };
                }
            }
        }
    }
    unsafe {
        pg_mcxt_switch(old);
        sift_host_pg_mcxt_delete(scratch, err);
    }
    let _ug =
        unsafe { leaf::preaggregate_pg::HorizonReadUnguard::new(guarded, index.cast()).query() };
    if st == SiftStatus::Ok {
        *has_out = has;
    }
    st
}

// ---- unit_zones (migrated 4 nested loops from f2_agg_pg_f2e_tot.c) ----

#[repr(C)]
struct CSiftParPlanPrefix {
    refs: *const u8,
    ref_bytes: usize,
    nrefs: u32,
}

pub(crate) unsafe fn sift_f2e_pg_unit_zones_run(
    s_p: *mut c_void,
    plan_p: *const c_void,
    attno: i16,
    out: *mut CSiftUnitZone,
    err: *mut SiftErrBuf,
) -> bool {
    let mut av = leaf::preaggregate_pg::Scan::new(s_p.cast());
    unsafe { av.call(err) };
    if av.arg0.is_null() {
        return false;
    }
    let host = av.arg1;
    let snap = av.arg2;
    let mut rm = leaf::primitives_pg::RelationGetDescr::new(host.cast());
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return false;
    }
    let natts = rm.index0;
    if attno <= 0 || i32::from(attno) > natts {
        return false;
    }
    let mut sm = leaf::primitives_pg::F2StoreOpen {
        arg0: host.cast(),
        ..Default::default()
    };
    if unsafe { sm.call(err) } != SiftStatus::Ok {
        return false;
    }
    let schema = unsafe { &*sm.arg1.cast::<SiftColSchema>() };
    let first: *const c_int = sm.arg2.cast();
    let leaf = unsafe { *first.add(attno as usize) };
    if leaf < 0 {
        return false;
    }
    let cols: *const SiftColDef = schema.cols;
    if unsafe { (*cols.add(leaf as usize)).store } != SIFT_COLS_INT {
        return false;
    }
    let plan = unsafe { &*plan_p.cast::<CSiftParPlanPrefix>() };
    let mut cur = out;
    for i in 0..plan.nrefs as usize {
        // `SiftParPartRef` (456 bytes): hdr(ngranules@0:u32, flags@4:u16), desc@16, part_id@328:u64, g_base@392:u32, entry_flags@396:u32, l0_head@404:u32.
        let rptr = unsafe { plan.refs.add(i * 456) };
        let ngrans = unsafe { *rptr.cast::<u32>() };
        let hdr_flags = unsafe { *rptr.add(4).cast::<u16>() };
        let part_id = unsafe { *rptr.add(328).cast::<u64>() };
        let g_base = unsafe { *rptr.add(392).cast::<u32>() };
        let entry_flags = unsafe { *rptr.add(396).cast::<u32>() };
        let l0_head = unsafe { *rptr.add(404).cast::<u32>() };
        if (u32::from(hdr_flags) & SIFT_PAR_PART_L0_SLAB as u32) != 0 {
            let mut l0 =
                leaf::preaggregate_pg::L0SlabRows::new(l0_head, part_id as i32, host.cast());
            if unsafe { l0.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *cur = CSiftUnitZone {
                    rows: l0.value0.min(u64::from(u32::MAX)) as u32,
                    ..Default::default()
                };
            }
        } else {
            let mut pn = leaf::preaggregate_pg::F2PinHold {
                oid1: part_id as u32,
                flag0: true,
                arg0: host.cast(),
                arg1: (unsafe { rptr.add(16) }.cast_mut()).cast(),
                ..Default::default()
            };
            if unsafe { pn.call(err) } != SiftStatus::Ok {
                return false;
            }
            let pin = pn.arg0;
            let part = pn.arg1;
            let gdir: *const CSiftGranuleDesc = pn.arg2.cast();
            let exc = pn.arg3;
            let nexc = pn.index0;
            let has_col_map = pn.flag0;
            let z: *const SiftZone = if has_col_map {
                ptr::null()
            } else {
                let mut pz = leaf::preaggregate_pg::F2PinZones::new(leaf, host.cast(), pin.cast());
                if unsafe { pz.call(err) } != SiftStatus::Ok {
                    let _uh = unsafe { leaf::preaggregate_pg::F2PinUnhold::new(pin).query() };
                    return false;
                }
                pz.arg0.cast()
            };
            for j in 0..ngrans {
                let g = g_base + j;
                let ex = unsafe {
                    leaf::preaggregate_pg::F2ExcHas::new(g, nexc, leaf, exc.cast()).query()
                };
                let zp = if z.is_null() {
                    ptr::null()
                } else {
                    unsafe { z.add(g as usize) }
                };
                let nrows = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
                unsafe {
                    *cur.add(j as usize) = sift_rs_unit_zone_from_granule(zp, nrows, ex.flag0);
                }
            }
            if !z.is_null() && (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                let mut xc_buf = [0u64; 256];
                let mut rd_buf = [0u64; 64];
                let mut op = leaf::preaggregate_pg::ParPartEntry::new(
                    host.cast(),
                    rptr.cast_mut().cast(),
                    part.cast(),
                    xc_buf.as_mut_ptr().cast(),
                    rd_buf.as_mut_ptr().cast(),
                    snap.cast(),
                );
                if unsafe { op.call(err) } != SiftStatus::Ok {
                    let _uh = unsafe { leaf::preaggregate_pg::F2PinUnhold::new(pin).query() };
                    return false;
                }
                loop {
                    let mut nx = leaf::preaggregate_pg::Next::new(rd_buf.as_mut_ptr().cast());
                    if unsafe { nx.call(err) } != SiftStatus::Ok {
                        let _cl = unsafe {
                            leaf::preaggregate_pg::Close::new(rd_buf.as_mut_ptr().cast()).query()
                        };
                        let _uh = unsafe { leaf::preaggregate_pg::F2PinUnhold::new(pin).query() };
                        return false;
                    }
                    if nx.arg0.is_null() {
                        break;
                    }
                    let gm = unsafe { &*nx.arg0.cast::<CSiftColDeltaGranMap>() };
                    if gm.granule_id >= g_base && gm.granule_id < g_base + ngrans {
                        let dst = unsafe { cur.add((gm.granule_id - g_base) as usize) };
                        // SAFETY: `gm.patches` covers the input range.
                        for pt in unsafe {
                            sift_pg_base::guard::opt_slice(gm.patches, gm.npatches as usize)
                        } {
                            if i32::from(pt.attnum) - 1 == leaf {
                                unsafe {
                                    sift_rs_unit_zone_apply_patch(dst, pt.flags, pt.val_bits as i64)
                                };
                            }
                        }
                    }
                }
                let mut cl = leaf::preaggregate_pg::Close::new(rd_buf.as_mut_ptr().cast());
                unsafe { cl.call(err) };
            }
            let _uh = unsafe { leaf::preaggregate_pg::F2PinUnhold::new(pin).query() };
        }
        cur = unsafe { cur.add(ngrans as usize) };
    }
    true
}
