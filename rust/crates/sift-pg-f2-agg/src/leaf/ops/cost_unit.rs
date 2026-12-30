use crate::common::sift_host_pg_mcxt_delete;
use crate::consts::{
    SIFT_DERIVED_READY, SIFT_PAR_PART_L0_SLAB, SIFT_PSYN_HAS_CUBE_STATS, SIFT_PSYN_HAS_FAMILY_META,
};
use crate::preagg::cost_hdr::CPreaggCubeStatsCache;
use crate::scan::unit_zones::{
    CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_scope::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
};
use sift_pg_f2_storage::consts::SIFT_DERIVED_GLOBAL_GEN;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::abi::consts::{
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PREAGG_MAX_CUBES,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_current;
use sift_pg_table::col::api::SiftColSchema;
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
    unsafe {
        let hdr_out = hdr_out.as_mut_ptr();
        let fm_out = fm_out.as_mut_ptr();
        if !syn.is_null() {
            #[allow(unused_unsafe)]
            let (__st, sa) = unsafe {
                (leaf::preaggregate::Hdr::new(1, syn.cast_mut().cast(), hdr_out.cast()))
                    .with_status(err)
            };
            if __st != sift_abi::SiftStatus::Ok {
                return __st;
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
                    #[allow(unused_unsafe)]
                    let (_, ca) = unsafe {
                        (leaf::preaggregate::Cube::new(1, k as u32, syn.cast_mut().cast()))
                            .with_status(err)
                    };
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
                #[allow(unused_unsafe)]
                let (__st, _fa) = unsafe {
                    (leaf::preaggregate::PreaggCostSynopsisToFamilyMeta::new(
                        syn.cast_mut().cast(),
                        fm_out.cast(),
                    ))
                    .with_status(err)
                };
                if __st != sift_abi::SiftStatus::Ok {
                    return __st;
                }
            }
            return SiftStatus::Ok;
        }
        let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        #[allow(unused_unsafe)]
        let (__st, _la) = unsafe {
            (leaf::preaggregate::DerivedLedgerRead {
                flag0: true,
                arg0: index.cast(),
                arg1: meta.cast_mut().cast(),
                arg2: (&raw mut ledger).cast(),
            })
            .with_status(err)
        };
        if __st != sift_abi::SiftStatus::Ok {
            return __st;
        }

        sift_pg_base::guard::copy_opt(
            (&raw const ledger.header).cast::<u8>(),
            hdr_out,
            size_of::<SiftDerivedLinkHeader>(),
        );

        let nlinks = leaf::preaggregate::LinkInfo::new(meta.cast_mut().cast())
            .query()
            .links;
        if u32::from(ledger.header.derived_state) != SIFT_DERIVED_READY as u32
            || ledger.header.total_linked_rows == 0
            || nlinks == 0
        {
            return SiftStatus::Ok;
        }
        let old = pg_mcxt_current();
        let (st, scratch) = sift_pg_f2_storage::storage::leaf::pg_create_small_mcxt(
            old,
            c"sift preagg cost sample".as_ptr(),
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }

        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let mut l2: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut sample: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut have_sample = false;
        let (mut st, hd) =
            leaf::preaggregate::HasDirectory::new(meta.cast_mut().cast()).with_status(err);
        if st == SiftStatus::Ok && hd.present {
            st = read_directory_sample(index, meta, &raw mut l2, &raw mut sample, err);
            have_sample = st == SiftStatus::Ok && sample.link.derived_gen != 0;
        } else if st == SiftStatus::Ok {
            let mut lr = leaf::preaggregate::DerivedLedgerRead::new(
                index.cast(),
                meta.cast_mut().cast(),
                (&raw mut l2).cast(),
            );
            st = lr.call(err);
            if st == SiftStatus::Ok {
                let read_sample = |record: *mut SiftDerivedRecord| {
                    record.as_ref().copied().filter(|r| r.link.derived_gen != 0)
                };
                let global = global_record(&raw mut l2, err);
                let record = read_sample(global).or_else(|| {
                    (0..l2.n).find_map(|i| {
                        let mut item: SiftDerivedRecord =
                            sift_pg_base::zero::FromZeros::new_zeroed();
                        read_sample(ledger_record(&raw mut l2, &raw mut item, i, err))
                    })
                });
                if let Some(record) = record {
                    sample = record;
                    have_sample = true;
                }
            }
        }
        if st == SiftStatus::Ok && have_sample {
            let mut po = leaf::preaggregate::PartOpenDesc::new(
                true,
                index.cast(),
                (&raw mut sample.part).cast(),
            );
            st = po.call(err);
            if st == SiftStatus::Ok && !po.arg0.is_null() {
                let mut so =
                    leaf::preaggregate::PreaggSummaryOpen::new(index.cast(), po.arg0.cast());
                st = so.call(err);
                let pp = so.arg0;
                if st == SiftStatus::Ok && !pp.is_null() {
                    let ppr =
                        &*pp.cast::<sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart>();
                    let ncubes = usize::from(ppr.hdr.ncubes);
                    if ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                        let out = stats_out;
                        out.ncubes = ncubes as c_int;
                        for k in 0..ncubes {
                            let mut cst = crate::two::core::abi::CSiftPreaggCubeStats::default();
                            #[allow(unused_unsafe)]
                            let (_, _cs) = unsafe {
                                (leaf::preaggregate::PreaggPartCubeStats::new(
                                    k as c_int,
                                    pp.cast(),
                                    (&raw mut cst).cast(),
                                ))
                                .with_status(err)
                            };
                            let mut sm = leaf::preaggregate::PreaggSampleSoaCube::new(
                                3,
                                k as c_int,
                                cst.est_cells,
                                index.cast(),
                                pp.cast(),
                            );
                            st = sm.call(err);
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
        drop(_mcxt);
        sift_host_pg_mcxt_delete(scratch, err);
        st
    }
}
unsafe fn accum_part_family_meta(
    index: *mut HostRel,
    rec: *const SiftDerivedRecord,
    out: *mut u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if rec.is_null() {
            return Ok(false);
        }
        let rr = &*rec;
        if rr.link.derived_gen == 0 || rr.part.header_blk == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let mut po = leaf::preaggregate::PartOpenDesc::new(
            true,
            index.cast(),
            ((&raw const rr.part).cast_mut()).cast(),
        );
        sift_pg_base::host_result!(po.call())?;
        if po.arg0.is_null() {
            return Ok(false);
        }
        let mut pm = [0u8; 4096];
        let mut rd = leaf::preaggregate::PreaggFamilyMetaRead::new(
            index.cast(),
            po.arg0.cast(),
            pm.as_mut_ptr().cast(),
        );
        sift_pg_base::host_result!(rd.call())?;
        if !rd.flag0 {
            return Ok(false);
        }
        let mut eb = SiftErrBuf::default();
        let (_, sh) =
            leaf::preaggregate::DerivedPartShare::new(rec.cast_mut().cast()).with_status(&mut eb);
        let mut sc =
            leaf::preaggregate::PreaggFamilyMetaScale::new(sh.cost0, pm.as_mut_ptr().cast());
        sc.call(&mut eb);
        let mut ac =
            leaf::preaggregate::PreaggFamilyMetaAccum::new(out.cast(), pm.as_mut_ptr().cast());
        ac.call(&mut eb);
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2e_pg_cost_hdr_sample_family_meta(
    index: *mut HostRel,
    meta: *const c_void,
    is_global: bool,
    fm_out: &mut [u8],
    has_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fm_out = fm_out.as_mut_ptr();
        let nlinks = leaf::preaggregate::LinkInfo::new(meta.cast_mut().cast())
            .query()
            .links;
        if nlinks == 0 {
            return SiftStatus::Ok;
        }
        #[allow(unused_unsafe)]
        let (__st, hg) =
            unsafe { (leaf::preaggregate::HorizonReadGuard::new(index.cast())).with_status(err) };
        if __st != sift_abi::SiftStatus::Ok {
            return __st;
        }
        let guarded = hg.flag0;
        let old = pg_mcxt_current();
        let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            (c"sift preagg family meta sample".as_ptr().cast_mut()).cast(),
        );
        let st = mc.call(err);
        if st != SiftStatus::Ok {
            let _ug = leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
            return st;
        }
        let scratch: *mut HostMemCtx = mc.arg0.cast();

        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
        let mut has = false;
        let (mut st, hd) =
            leaf::preaggregate::HasDirectory::new(meta.cast_mut().cast()).with_status(err);
        if st == SiftStatus::Ok && hd.present {
            let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
            if is_global {
                let mut cf = leaf::preaggregate::DerivedCursorFind::new(
                    SIFT_DERIVED_GLOBAL_GEN,
                    index.cast(),
                    meta.cast_mut().cast(),
                    (&raw mut ledger).cast(),
                );
                st = cf.call(err);
                if st == SiftStatus::Ok {
                    match accum_part_family_meta(index, cf.arg0.cast(), fm_out) {
                        Ok(v) => has = v,
                        Err(e) => st = sift_pg_base::guard::write_error(err, &e),
                    }
                }
            } else {
                let mut sample: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
                st = read_directory_sample(index, meta, &raw mut ledger, &raw mut sample, err);
                if st == SiftStatus::Ok {
                    match accum_part_family_meta(index, &raw const sample, fm_out) {
                        Ok(v) => has = v,
                        Err(e) => st = sift_pg_base::guard::write_error(err, &e),
                    }
                    if has && nlinks > 1 {
                        #[allow(unused_unsafe)]
                        let (_, _sc) = unsafe {
                            (leaf::preaggregate::PreaggFamilyMetaScale::new(
                                f64::from(nlinks),
                                fm_out.cast(),
                            ))
                            .with_status(err)
                        };
                    }
                }
            }
        } else if st == SiftStatus::Ok {
            let mut fl: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut lr = leaf::preaggregate::DerivedLedgerRead::new(
                index.cast(),
                meta.cast_mut().cast(),
                (&raw mut fl).cast(),
            );
            st = lr.call(err);
            if st == SiftStatus::Ok {
                if is_global {
                    let record = global_record(&raw mut fl, err);
                    match accum_part_family_meta(index, record.cast(), fm_out) {
                        Ok(v) => has = v,
                        Err(e) => st = sift_pg_base::guard::write_error(err, &e),
                    }
                } else {
                    let (mut total_parts, mut probed, mut sampled) = (0u32, 0u32, 0u32);
                    for i in 0..fl.n {
                        let mut item: SiftDerivedRecord =
                            sift_pg_base::zero::FromZeros::new_zeroed();
                        let record = ledger_record(&raw mut fl, &raw mut item, i, err);
                        if record.is_null() {
                            continue;
                        }
                        let rec = &*record.cast::<SiftDerivedRecord>();
                        if rec.link.derived_gen == 0 || rec.part.header_blk == INVALID_BLOCK_NUMBER
                        {
                            continue;
                        }
                        total_parts += 1;
                        if probed >= 4 {
                            continue;
                        }
                        probed += 1;
                        match accum_part_family_meta(index, rec, fm_out) {
                            Ok(true) => {
                                has = true;
                                sampled += 1;
                            }
                            Ok(false) => {}
                            Err(e) => {
                                st = sift_pg_base::guard::write_error(err, &e);
                                break;
                            }
                        }
                    }
                    if st == SiftStatus::Ok && has && sampled > 0 && total_parts > sampled {
                        #[allow(unused_unsafe)]
                        let (_, _sc) = unsafe {
                            (leaf::preaggregate::PreaggFamilyMetaScale::new(
                                f64::from(total_parts) / f64::from(sampled),
                                fm_out.cast(),
                            ))
                            .with_status(err)
                        };
                    }
                }
            }
        }
        drop(_mcxt);
        sift_host_pg_mcxt_delete(scratch, err);
        let _ug = leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
        if st == SiftStatus::Ok {
            *has_out = has;
        }
        st
    }
}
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
    unsafe {
        #[allow(unused_unsafe)]
        let (_, av) = unsafe { (leaf::preaggregate::Scan::new(s_p)).with_status(err) };
        if av.arg0.is_null() {
            return false;
        }
        let host = av.arg1;
        let snap = av.arg2;
        #[allow(unused_unsafe)]
        let Some(rm) = super::ok_opt(unsafe {
            (leaf::primitives::RelationGetDescr::new(host)).with_status(err)
        }) else {
            return false;
        };
        let natts = rm.index0;
        if attno <= 0 || i32::from(attno) > natts {
            return false;
        }
        #[allow(unused_unsafe)]
        let Some(sm) = super::ok_opt(unsafe {
            (leaf::primitives::F2StoreOpen {
                arg0: host,
                ..Default::default()
            })
            .with_status(err)
        }) else {
            return false;
        };
        let schema = &*sm.arg1.cast::<SiftColSchema>();
        let first: *const c_int = sm.arg2.cast();
        let leaf = *first.add(attno as usize);
        if leaf < 0 {
            return false;
        }
        let cols: *const SiftColDef = schema.cols;
        if (*cols.add(leaf as usize)).store != SIFT_COLS_INT {
            return false;
        }
        let plan = &*plan_p.cast::<CSiftParPlanPrefix>();
        let mut cur = out;
        for i in 0..plan.nrefs as usize {
            let rptr = plan.refs.add(i * 456);
            let (ngrans, hdr_flags, part_id, g_base, entry_flags) = (
                core::ptr::read_unaligned(rptr.cast::<u32>()),
                core::ptr::read_unaligned(rptr.add(4).cast::<u16>()),
                core::ptr::read_unaligned(rptr.add(328).cast::<u64>()),
                core::ptr::read_unaligned(rptr.add(392).cast::<u32>()),
                core::ptr::read_unaligned(rptr.add(396).cast::<u32>()),
            );
            let l0_head = core::ptr::read_unaligned(rptr.add(404).cast::<u32>());
            if (u32::from(hdr_flags) & SIFT_PAR_PART_L0_SLAB as u32) != 0 {
                #[allow(unused_unsafe)]
                let Some(l0) = super::ok_opt(unsafe {
                    (leaf::preaggregate::L0SlabRows::new(l0_head, part_id as i32, host))
                        .with_status(err)
                }) else {
                    return false;
                };
                *cur = CSiftUnitZone {
                    rows: l0.value0.min(u64::from(u32::MAX)) as u32,
                    ..Default::default()
                };
            } else {
                #[allow(unused_unsafe)]
                let Some(pn) = super::ok_opt(unsafe {
                    (leaf::preaggregate::F2PinHold {
                        oid1: part_id as u32,
                        flag0: true,
                        arg0: host,
                        arg1: (rptr.add(16).cast_mut()).cast(),
                        ..Default::default()
                    })
                    .with_status(err)
                }) else {
                    return false;
                };
                let pin = pn.arg0;
                let part = pn.arg1;
                let gdir: *const CSiftGranuleDesc = pn.arg2.cast();
                let exc = pn.arg3;
                let nexc = pn.index0;
                let has_col_map = pn.flag0;
                let z: *const SiftZone = if has_col_map {
                    ptr::null()
                } else {
                    let mut pz = leaf::preaggregate::F2PinZones::new(leaf, host, pin.cast());
                    if pz.call(err) != SiftStatus::Ok {
                        let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                        return false;
                    }
                    pz.arg0.cast()
                };
                for j in 0..ngrans {
                    let g = g_base + j;
                    let ex = leaf::preaggregate::F2ExcHas::new(g, nexc, leaf, exc).query();
                    let zp = if z.is_null() {
                        ptr::null()
                    } else {
                        z.add(g as usize)
                    };
                    let nrows = u32::from((*gdir.add(g as usize)).nrows);
                    *cur.add(j as usize) = sift_rs_unit_zone_from_granule(zp, nrows, ex.flag0);
                }
                if !z.is_null() && (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                    let mut xc_buf = [0u64; 256];
                    let mut rd_buf = [0u64; 64];
                    let mut op = leaf::preaggregate::ParPartEntry::new(
                        host,
                        rptr.cast_mut().cast(),
                        part.cast(),
                        xc_buf.as_mut_ptr().cast(),
                        rd_buf.as_mut_ptr().cast(),
                        snap,
                    );
                    if op.call(err) != SiftStatus::Ok {
                        let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                        return false;
                    }
                    loop {
                        let mut nx = leaf::preaggregate::Next::new(rd_buf.as_mut_ptr().cast());
                        if nx.call(err) != SiftStatus::Ok {
                            let _cl =
                                leaf::preaggregate::Close::new(rd_buf.as_mut_ptr().cast()).query();
                            let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                            return false;
                        }
                        if nx.arg0.is_null() {
                            break;
                        }
                        let gm = &*nx.arg0.cast::<CSiftColDeltaGranMap>();
                        if gm.granule_id >= g_base && gm.granule_id < g_base + ngrans {
                            let dst = cur.add((gm.granule_id - g_base) as usize);
                            for pt in
                                sift_pg_base::guard::opt_slice(gm.patches, gm.npatches as usize)
                            {
                                if i32::from(pt.attnum) - 1 == leaf {
                                    sift_rs_unit_zone_apply_patch(
                                        dst,
                                        pt.flags,
                                        pt.val_bits as i64,
                                    );
                                }
                            }
                        }
                    }
                    #[allow(unused_unsafe)]
                    let (_, _cl) = unsafe {
                        (leaf::preaggregate::Close::new(rd_buf.as_mut_ptr().cast()))
                            .with_status(err)
                    };
                }
                let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
            }
            cur = cur.add(ngrans as usize);
        }
        true
    }
}
unsafe fn global_record(
    ledger: *mut SiftDerivedLedger,
    err: *mut SiftErrBuf,
) -> *mut SiftDerivedRecord {
    unsafe {
        leaf::preaggregate::GlobalRecord::new(ledger.cast(), SIFT_DERIVED_GLOBAL_GEN)
            .with_status(err)
            .1
            .record
            .cast()
    }
}
unsafe fn ledger_record(
    ledger: *mut SiftDerivedLedger,
    item: *mut SiftDerivedRecord,
    index: i32,
    err: *mut SiftErrBuf,
) -> *mut SiftDerivedRecord {
    unsafe {
        leaf::preaggregate::LedgerRecord::new(ledger.cast(), item.cast(), index)
            .with_status(err)
            .1
            .record
            .cast()
    }
}
unsafe fn read_directory_sample(
    index: *mut HostRel,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    sample: *mut SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf::preaggregate::DerivedDirRead::new(
            true,
            index.cast(),
            meta.cast_mut().cast(),
            ledger.cast(),
            sample.cast(),
        )
        .call(err)
    }
}
