//! Rust leaf wrappers & migrated orchestration for `preagg_filter`, `preagg_cells`,
//! `preagg_soa`, `preagg_map`, `preagg_cost_hdr`, `unit_zones`, `card_mstats`, `proj_merge`,
//! `scan_zones`, `scan_chunk_filter`, `preagg_elem*`, and `preagg_count`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::{CRelFileLocator, CSiftGranuleDesc};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColValue, SiftZone};
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::card_mstats::{CSiftCardJoint, CSiftColCardStats};
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_MCXT_CREATE, A_MCXT_QUERY, A_MEM_TRACKER, A_STAT_PHASE, F2AggLeafArgs, call_a, call_b,
    pg_chunk_cx, pg_list_free, pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current,
    pg_mcxt_switch, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_cells::{
    CCellsAggInfo, CPreaggCellsView, CSiftPreaggDistRef, CSiftPreaggMeasure,
};
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPlanSnapshot;
use crate::f2e_f2agg_ffi::preagg_cost_hdr::CPreaggCubeStatsCache;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_filter::{CFilterAggBindInfo, CFilterPredInfo, SiftPreaggFcols};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_soa::CSoaFoldView;
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::f2e_f2agg_ffi::unit_zones::{
    CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaGranMap;
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;

use crate::f2::agg::consts::ASRC_DIM;
use crate::f2::agg::consts::ASRC_DIM_DIST;
use crate::f2::agg::consts::ASRC_DIST;
use crate::f2::agg::consts::ASRC_HLL;
use crate::f2::agg::consts::ASRC_MEAS;
use crate::f2::agg::consts::SEC_ZONES;
use crate::f2::agg::consts::SIFT_CARD_MAX_PREDS;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_NDV;
use crate::f2::agg::consts::SIFT_DERIVED_READY;
use crate::f2::agg::consts::SIFT_PAR_PART_L0_SLAB;
use crate::f2::agg::consts::SIFT_PSYN_HAS_CUBE_STATS;
use crate::f2::agg::consts::SIFT_PSYN_HAS_FAMILY_META;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_AGG_MAX_KEYS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_GLOBAL_GEN;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
use crate::f2::storage::abi::consts::SIFT_VEC_ALIGN;
use crate::f2::storage::abi::consts::SIFT_VEC_PAD;

// ---- preagg_cost_hdr (migrated loops from f2_agg_pg_f2e_tot.c) ----

pub(crate) unsafe fn sift_f2e_pg_cost_hdr_sizes(hdr_bytes: *mut usize, fm_bytes: *mut usize) {
    let mut a = F2AggLeafArgs::default();
    let mut dummy = [0u8; 256];
    a.p[1] = dummy.as_mut_ptr().cast();
    unsafe { call_b(103, &mut a, ptr::null_mut()) };
    unsafe {
        *hdr_bytes = a.u[0] as usize;
        *fm_bytes = a.u[1] as usize;
    }
}

pub(crate) unsafe fn sift_f2e_pg_cost_hdr_meta_key(
    index: *mut c_void,
    meta: *const c_void,
    loc_out: *mut CRelFileLocator,
    link_blk_out: *mut u32,
    nlinks_out: *mut u32,
    link_gen_out: *mut u64,
) {
    let ra = unsafe { F2AggLeafArgs::default().ps([index]).qa(21) };
    let ma = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(103, 0, 0, &[ptr::null_mut(), meta.cast_mut()])
    };
    unsafe {
        *loc_out = CRelFileLocator {
            spc_oid: ra.w[3],
            db_oid: ra.w[4],
            rel_number: ra.w[5],
        };
        *link_blk_out = ma.w[0];
        *nlinks_out = ma.w[1];
        *link_gen_out = ma.u[2];
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_cost_hdr_load_miss(
    index: *mut c_void,
    meta: *const c_void,
    syn: *const c_void,
    hdr_out: *mut u8,
    stats_out: *mut CPreaggCubeStatsCache,
    syn_flags_out: *mut u32,
    fm_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *stats_out = CPreaggCubeStatsCache::default();
        *syn_flags_out = 0;
    }
    if !syn.is_null() {
        let mut sa = F2AggLeafArgs::ws(1, 0).ps([syn.cast_mut(), hdr_out.cast()]);
        let st = unsafe { call_b(103, &mut sa, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let flags = sa.w[0];
        let ncubes = sa.w[1] as usize;
        let sample_bytes = sa.u[0];
        unsafe { *syn_flags_out = flags };
        if (flags & SIFT_PSYN_HAS_CUBE_STATS) != 0 && ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES
        {
            let so = unsafe { &mut *stats_out };
            so.ncubes = ncubes as c_int;
            for k in 0..ncubes {
                let mut ca = F2AggLeafArgs::default()
                    .ws_arr([1, k as u32])
                    .ss_arr([1])
                    .ps([syn.cast_mut()]);
                unsafe { call_b(103, &mut ca, err) };
                so.cube_bytes[k] = ca.u[0];
                so.cube_cells[k] = ca.u[1] as f64;
                so.soa_blocks[k] = ca.w[0];
                so.lead_keys[k] = ca.w[2];
                so.total_cube_bytes += ca.u[0];
            }
            so.sample_part_bytes = sample_bytes;
            so.valid = true;
        }
        if (flags & SIFT_PSYN_HAS_FAMILY_META) != 0 {
            let mut fa = F2AggLeafArgs::ws(1, 2).ps([syn.cast_mut(), fm_out.cast()]);
            let st = unsafe { call_b(103, &mut fa, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        return SiftStatus::Ok;
    }

    let mut ledger: SiftDerivedLedger = unsafe { zeroed() };
    let mut la = F2AggLeafArgs::ws(2, 0).bs_arr([true]).ps([
        index,
        meta.cast_mut(),
        (&raw mut ledger).cast(),
    ]);
    let st = unsafe { call_b(103, &mut la, err) };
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
        crate::f2e_f2agg_ffi::leaf_bridge::qb(103, 0, 0, &[ptr::null_mut(), meta.cast_mut()])
    };
    let nlinks = mk.w[1];
    if u32::from(ledger.header.derived_state) != SIFT_DERIVED_READY
        || ledger.header.total_linked_rows == 0
        || nlinks == 0
    {
        return SiftStatus::Ok;
    }
    let old = unsafe { pg_mcxt_current() };
    let (st, scratch) = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::pg_create_small_mcxt(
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

    let mut hd = F2AggLeafArgs::ws(2, 1).ps([ptr::null_mut(), meta.cast_mut()]);
    let mut st = unsafe { call_b(103, &mut hd, err) };
    if st == SiftStatus::Ok && hd.b[0] {
        let mut dr = F2AggLeafArgs::ws(2, 2).bs_arr([true]).ps([
            index,
            meta.cast_mut(),
            (&raw mut l2).cast(),
            (&raw mut sample).cast(),
        ]);
        st = unsafe { call_b(103, &mut dr, err) };
        have_sample = st == SiftStatus::Ok && sample.link.derived_gen != 0;
    } else if st == SiftStatus::Ok {
        let mut lr = F2AggLeafArgs::ws(2, 0).ps([index, meta.cast_mut(), (&raw mut l2).cast()]);
        st = unsafe { call_b(103, &mut lr, err) };
        if st == SiftStatus::Ok {
            let mut rc = F2AggLeafArgs::ws(2, 3)
                .us_arr([SIFT_DERIVED_GLOBAL_GEN])
                .ps([ptr::null_mut(), ptr::null_mut(), (&raw mut l2).cast()]);
            unsafe { call_b(103, &mut rc, err) };
            if !rc.p[0].is_null() {
                let r = unsafe { &*rc.p[0].cast::<SiftDerivedRecord>() };
                if r.link.derived_gen != 0 {
                    sample = *r;
                    have_sample = true;
                }
            }
            if !have_sample {
                for i in 0..l2.n {
                    let mut item: SiftDerivedRecord = unsafe { zeroed() };
                    let mut gr = F2AggLeafArgs::default().ws_arr([2]).ss_arr([4, i]).ps([
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (&raw mut l2).cast(),
                        (&raw mut item).cast(),
                    ]);
                    unsafe { call_b(103, &mut gr, err) };
                    if !gr.p[0].is_null() {
                        let r = unsafe { &*gr.p[0].cast::<SiftDerivedRecord>() };
                        if r.link.derived_gen != 0 {
                            sample = *r;
                            have_sample = true;
                            break;
                        }
                    }
                }
            }
        }
    }
    if st == SiftStatus::Ok && have_sample {
        let mut po = F2AggLeafArgs::ws(4, 0)
            .bs_arr([true])
            .ps([index, (&raw mut sample.part).cast()]);
        st = unsafe { call_b(102, &mut po, err) };
        if st == SiftStatus::Ok && !po.p[0].is_null() {
            let mut so = F2AggLeafArgs::ws(3, 0).ps([index, po.p[0]]);
            st = unsafe { call_b(103, &mut so, err) };
            let pp = so.p[0];
            if st == SiftStatus::Ok && !pp.is_null() {
                let ppr =
                    unsafe { &*pp.cast::<crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggPart>() };
                let ncubes = usize::from(ppr.hdr.ncubes);
                if ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                    let out = unsafe { &mut *stats_out };
                    out.ncubes = ncubes as c_int;
                    for k in 0..ncubes {
                        let mut cst = crate::r3_f2as_ffi::agg_two_core_ffi::abi::CSiftPreaggCubeStats::default();
                        let mut cs = F2AggLeafArgs::default()
                            .ws_arr([3])
                            .ss_arr([1, k as c_int])
                            .ps([pp, (&raw mut cst).cast()]);
                        unsafe { call_b(103, &mut cs, err) };
                        let mut sm = F2AggLeafArgs::default()
                            .ws_arr([3])
                            .ss_arr([2, k as c_int])
                            .fs_arr([cst.est_cells])
                            .ps([index, pp]);
                        st = unsafe { call_b(103, &mut sm, err) };
                        if st != SiftStatus::Ok {
                            break;
                        }
                        out.cube_bytes[k] = cst.bytes;
                        out.cube_cells[k] = sm.f[0];
                        out.soa_blocks[k] = sm.w[0];
                        out.lead_keys[k] = sm.w[1];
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
        sift_host_pg_mcxt_delete(scratch.cast(), err);
    }
    st
}

unsafe fn accum_part_family_meta(
    index: *mut c_void,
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
    let mut po = F2AggLeafArgs::ws(4, 0)
        .bs_arr([true])
        .ps([index, (&raw const rr.part).cast_mut().cast()]);
    let st = unsafe { call_b(102, &mut po, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if po.p[0].is_null() {
        return Ok(false);
    }
    let mut pm = [0u8; 4096];
    let mut rd = F2AggLeafArgs::ws(3, 3).ps([index, po.p[0], pm.as_mut_ptr().cast()]);
    let st = unsafe { call_b(103, &mut rd, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !rd.b[0] {
        return Ok(false);
    }
    let mut sh = F2AggLeafArgs::ws(3, 6).ps([rec.cast_mut().cast()]);
    unsafe { call_b(103, &mut sh, err) };
    let mut sc = F2AggLeafArgs::ws(3, 4)
        .fs_arr([sh.f[0]])
        .ps([pm.as_mut_ptr().cast()]);
    unsafe { call_b(103, &mut sc, err) };
    let mut ac = F2AggLeafArgs::ws(3, 5).ps([out.cast(), pm.as_mut_ptr().cast()]);
    unsafe { call_b(103, &mut ac, err) };
    Ok(true)
}

pub(crate) unsafe fn sift_f2e_pg_cost_hdr_sample_family_meta(
    index: *mut c_void,
    meta: *const c_void,
    is_global: bool,
    fm_out: *mut u8,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sz_hdr = 0usize;
    let mut sz_fm = 0usize;
    unsafe {
        sift_f2e_pg_cost_hdr_sizes(&mut sz_hdr, &mut sz_fm);
        ptr::write_bytes(fm_out, 0, sz_fm);
        *has_out = false;
    }
    let mk = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(103, 0, 0, &[ptr::null_mut(), meta.cast_mut()])
    };
    let nlinks = mk.w[1];
    if nlinks == 0 {
        return SiftStatus::Ok;
    }
    let mut hg = F2AggLeafArgs::ws(2, 6).ps([index]);
    let st = unsafe { call_b(103, &mut hg, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let guarded = hg.b[0];
    let old = unsafe { pg_mcxt_current() };
    let mut mc = F2AggLeafArgs::ws(2, 0).ps([
        old.cast(),
        c"sift preagg family meta sample".as_ptr().cast_mut().cast(),
    ]);
    let st = unsafe { call_a(A_MCXT_CREATE, &mut mc, err) };
    if st != SiftStatus::Ok {
        let _ug = unsafe {
            F2AggLeafArgs::ws(2, 7)
                .bs_arr([guarded])
                .ps([index])
                .qb(103)
        };
        return st;
    }
    let scratch: *mut HostMemCtx = mc.p[0].cast();
    unsafe { pg_mcxt_switch(scratch) };
    let mut has = false;
    let mut hd = F2AggLeafArgs::ws(2, 1).ps([ptr::null_mut(), meta.cast_mut()]);
    let mut st = unsafe { call_b(103, &mut hd, err) };
    if st == SiftStatus::Ok && hd.b[0] {
        let mut ledger: SiftDerivedLedger = unsafe { zeroed() };
        if is_global {
            let mut cf = F2AggLeafArgs::ws(2, 5)
                .us_arr([SIFT_DERIVED_GLOBAL_GEN])
                .ps([index, meta.cast_mut(), (&raw mut ledger).cast()]);
            st = unsafe { call_b(103, &mut cf, err) };
            if st == SiftStatus::Ok {
                match unsafe { accum_part_family_meta(index, cf.p[0].cast(), fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
            }
        } else {
            let mut sample: SiftDerivedRecord = unsafe { zeroed() };
            let mut dr = F2AggLeafArgs::ws(2, 2).bs_arr([true]).ps([
                index,
                meta.cast_mut(),
                (&raw mut ledger).cast(),
                (&raw mut sample).cast(),
            ]);
            st = unsafe { call_b(103, &mut dr, err) };
            if st == SiftStatus::Ok {
                match unsafe { accum_part_family_meta(index, &raw const sample, fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
                if has && nlinks > 1 {
                    let mut sc = F2AggLeafArgs::ws(3, 4)
                        .fs_arr([f64::from(nlinks)])
                        .ps([fm_out.cast()]);
                    unsafe { call_b(103, &mut sc, err) };
                }
            }
        }
    } else if st == SiftStatus::Ok {
        let mut fl: SiftDerivedLedger = unsafe { zeroed() };
        let mut lr = F2AggLeafArgs::ws(2, 0).ps([index, meta.cast_mut(), (&raw mut fl).cast()]);
        st = unsafe { call_b(103, &mut lr, err) };
        if st == SiftStatus::Ok {
            if is_global {
                let mut rc = F2AggLeafArgs::ws(2, 3)
                    .us_arr([SIFT_DERIVED_GLOBAL_GEN])
                    .ps([ptr::null_mut(), ptr::null_mut(), (&raw mut fl).cast()]);
                unsafe { call_b(103, &mut rc, err) };
                match unsafe { accum_part_family_meta(index, rc.p[0].cast(), fm_out, err) } {
                    Ok(v) => has = v,
                    Err(e) => st = e,
                }
            } else {
                let (mut total_parts, mut probed, mut sampled) = (0u32, 0u32, 0u32);
                for i in 0..fl.n {
                    let mut item: SiftDerivedRecord = unsafe { zeroed() };
                    let mut gr = F2AggLeafArgs::default().ws_arr([2]).ss_arr([4, i]).ps([
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (&raw mut fl).cast(),
                        (&raw mut item).cast(),
                    ]);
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
                    let mut sc = F2AggLeafArgs::ws(3, 4)
                        .fs_arr([f64::from(total_parts) / f64::from(sampled)])
                        .ps([fm_out.cast()]);
                    unsafe { call_b(103, &mut sc, err) };
                }
            }
        }
    }
    unsafe {
        pg_mcxt_switch(old);
        sift_host_pg_mcxt_delete(scratch.cast(), err);
    }
    let _ug = unsafe {
        F2AggLeafArgs::ws(2, 7)
            .bs_arr([guarded])
            .ps([index])
            .qb(103)
    };
    if st == SiftStatus::Ok {
        unsafe { *has_out = has };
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
    let mut av = F2AggLeafArgs::ws(4, 4).ps([s_p]);
    unsafe { call_b(106, &mut av, err) };
    if av.p[0].is_null() {
        return false;
    }
    let host = av.p[1];
    let snap = av.p[2];
    let mut rm = F2AggLeafArgs::default().ps([host]);
    if unsafe { call_a(21, &mut rm, err) } != SiftStatus::Ok {
        return false;
    }
    let natts = rm.s[0];
    if attno <= 0 || i32::from(attno) > natts {
        return false;
    }
    let mut sm = F2AggLeafArgs::default().ps([host]);
    if unsafe { call_a(22, &mut sm, err) } != SiftStatus::Ok {
        return false;
    }
    let schema = unsafe { &*sm.p[1].cast::<SiftColSchema>() };
    let first: *const c_int = sm.p[2].cast();
    let leaf = unsafe { *first.add(attno as usize) };
    if leaf < 0 {
        return false;
    }
    let cols: *const SiftColDef = schema.cols.cast();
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
        if (u32::from(hdr_flags) & SIFT_PAR_PART_L0_SLAB) != 0 {
            let mut l0 = F2AggLeafArgs::default()
                .ws_arr([11, l0_head])
                .ss_arr([part_id as i32])
                .ps([host]);
            if unsafe { call_b(102, &mut l0, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *cur = CSiftUnitZone {
                    rows: l0.u[0].min(u64::from(u32::MAX)) as u32,
                    ..Default::default()
                };
            }
        } else {
            let mut pn = F2AggLeafArgs::default()
                .ws_arr([8, part_id as u32])
                .bs_arr([true])
                .ps([host, unsafe { rptr.add(16) }.cast_mut().cast()]);
            if unsafe { call_b(102, &mut pn, err) } != SiftStatus::Ok {
                return false;
            }
            let pin = pn.p[0];
            let part = pn.p[1];
            let gdir: *const CSiftGranuleDesc = pn.p[2].cast();
            let exc = pn.p[3];
            let nexc = pn.s[0];
            let has_col_map = pn.b[0];
            let z: *const SiftZone = if has_col_map {
                ptr::null()
            } else {
                let mut pz = F2AggLeafArgs::ws(6, leaf).ps([host, pin]);
                if unsafe { call_b(102, &mut pz, err) } != SiftStatus::Ok {
                    let _uh = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(102, 9, 0, &[pin]) };
                    return false;
                }
                pz.p[0].cast()
            };
            for j in 0..ngrans {
                let g = g_base + j;
                let ex = unsafe {
                    F2AggLeafArgs::default()
                        .ws_arr([10, g])
                        .ss_arr([nexc, leaf])
                        .ps([exc])
                        .qb(102)
                };
                let zp = if z.is_null() {
                    ptr::null()
                } else {
                    unsafe { z.add(g as usize) }
                };
                let nrows = u32::from(unsafe { (*gdir.add(g as usize)).nrows });
                unsafe {
                    *cur.add(j as usize) = sift_rs_unit_zone_from_granule(zp, nrows, ex.b[0]);
                }
            }
            if !z.is_null() && (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                let mut xc_buf = [0u64; 256];
                let mut rd_buf = [0u64; 64];
                let mut op = F2AggLeafArgs::ws(18, 2).ps([
                    host,
                    rptr.cast_mut().cast(),
                    part,
                    xc_buf.as_mut_ptr().cast(),
                    rd_buf.as_mut_ptr().cast(),
                    snap,
                ]);
                if unsafe { call_b(102, &mut op, err) } != SiftStatus::Ok {
                    let _uh = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(102, 9, 0, &[pin]) };
                    return false;
                }
                loop {
                    let mut nx = F2AggLeafArgs::ws(18, 3).ps([rd_buf.as_mut_ptr().cast()]);
                    if unsafe { call_b(102, &mut nx, err) } != SiftStatus::Ok {
                        let _cl = unsafe {
                            crate::f2e_f2agg_ffi::leaf_bridge::qb(
                                102,
                                18,
                                4,
                                &[rd_buf.as_mut_ptr().cast()],
                            )
                        };
                        let _uh =
                            unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(102, 9, 0, &[pin]) };
                        return false;
                    }
                    if nx.p[0].is_null() {
                        break;
                    }
                    let gm = unsafe { &*nx.p[0].cast::<CSiftColDeltaGranMap>() };
                    if gm.granule_id >= g_base && gm.granule_id < g_base + ngrans {
                        let dst = unsafe { cur.add((gm.granule_id - g_base) as usize) };
                        for k in 0..gm.npatches as usize {
                            let pt = unsafe { &*gm.patches.add(k) };
                            if i32::from(pt.attnum) - 1 == leaf {
                                unsafe {
                                    sift_rs_unit_zone_apply_patch(dst, pt.flags, pt.val_bits as i64)
                                };
                            }
                        }
                    }
                }
                let mut cl = F2AggLeafArgs::ws(18, 4).ps([rd_buf.as_mut_ptr().cast()]);
                unsafe { call_b(102, &mut cl, err) };
            }
            let _uh = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(102, 9, 0, &[pin]) };
        }
        cur = unsafe { cur.add(ngrans as usize) };
    }
    true
}
