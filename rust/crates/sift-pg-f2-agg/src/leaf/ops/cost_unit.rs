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
use sift_abi::HostRel;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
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
) -> Result<(), SiftError> {
    unsafe {
        let hdr_ptr = hdr_out.as_mut_ptr();
        let fm_ptr = fm_out.as_mut_ptr();
        if !syn.is_null() {
            let syn_m = syn.cast_mut();
            let mut sa = leaf::preaggregate::Hdr::new(1, syn_m.cast(), hdr_ptr.cast());
            pg_try(|eb| sa.call(eb))?;
            let flags = sa.oid0;
            let ncubes = sa.oid1 as usize;
            let sample_bytes = sa.value0;
            *syn_flags_out = flags;
            if (flags & SIFT_PSYN_HAS_CUBE_STATS as u32) != 0
                && ncubes > 0
                && ncubes <= SIFT_PREAGG_MAX_CUBES
            {
                stats_out.ncubes = ncubes as c_int;
                for k in 0..ncubes {
                    let mut ca = leaf::preaggregate::Cube::new(1, k as u32, syn_m.cast());
                    let _ = pg_try(|eb| ca.call(eb));
                    stats_out.cube_bytes[k] = ca.value0;
                    stats_out.cube_cells[k] = ca.value1 as f64;
                    stats_out.soa_blocks[k] = ca.oid0;
                    stats_out.lead_keys[k] = ca.oid2;
                    stats_out.total_cube_bytes += ca.value0;
                }
                stats_out.sample_part_bytes = sample_bytes;
                stats_out.valid = true;
            }
            if (flags & SIFT_PSYN_HAS_FAMILY_META) != 0 {
                let mut fa = leaf::preaggregate::PreaggCostSynopsisToFamilyMeta::new(
                    syn_m.cast(),
                    fm_ptr.cast(),
                );
                pg_try(|eb| fa.call(eb))?;
            }
            return Ok(());
        }
        let meta_m = meta.cast_mut();
        let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut la = leaf::preaggregate::DerivedLedgerRead {
            flag0: true,
            arg0: index.cast(),
            arg1: meta_m.cast(),
            arg2: (&raw mut ledger).cast(),
        };
        pg_try(|eb| la.call(eb))?;
        sift_pg_base::guard::copy_opt(
            (&raw const ledger.header).cast::<u8>(),
            hdr_ptr,
            size_of::<SiftDerivedLinkHeader>(),
        );
        let nlinks = leaf::preaggregate::LinkInfo::new(meta_m.cast()).query().links;
        if u32::from(ledger.header.derived_state) != SIFT_DERIVED_READY as u32
            || ledger.header.total_linked_rows == 0
            || nlinks == 0
        {
            return Ok(());
        }
        let old = pg_mcxt_current();
        let mut scratch = ptr::null_mut();
        pg_try(|eb| {
            let (st, sc) = leaf::pg_create_small_mcxt(old, c"sift preagg cost sample".as_ptr(), eb);
            scratch = sc;
            st
        })?;
        let res = (|| -> Result<(), SiftError> {
            let _mcxt = PgMcxtGuard::switch(scratch);
            let mut l2: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut sample: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut have_sample = false;
            let mut hd = leaf::preaggregate::HasDirectory::new(meta_m.cast());
            pg_try(|eb| hd.call(eb))?;
            if hd.present {
                read_directory_sample(index, meta, &raw mut l2, &raw mut sample)?;
                have_sample = sample.link.derived_gen != 0;
            } else {
                let mut lr = leaf::preaggregate::DerivedLedgerRead::new(
                    index.cast(),
                    meta_m.cast(),
                    (&raw mut l2).cast(),
                );
                pg_try(|eb| lr.call(eb))?;
                let read_sample = |record: *mut SiftDerivedRecord| {
                    record.as_ref().copied().filter(|r| r.link.derived_gen != 0)
                };
                let global = global_record(&raw mut l2);
                let record = read_sample(global).or_else(|| {
                    (0..l2.n).find_map(|i| {
                        let mut item: SiftDerivedRecord =
                            sift_pg_base::zero::FromZeros::new_zeroed();
                        read_sample(ledger_record(&raw mut l2, &raw mut item, i))
                    })
                });
                if let Some(record) = record {
                    sample = record;
                    have_sample = true;
                }
            }
            if have_sample {
                let mut po = leaf::preaggregate::PartOpenDesc::new(
                    true,
                    index.cast(),
                    (&raw mut sample.part).cast(),
                );
                pg_try(|eb| po.call(eb))?;
                if !po.arg0.is_null() {
                    let mut so =
                        leaf::preaggregate::PreaggSummaryOpen::new(index.cast(), po.arg0.cast());
                    pg_try(|eb| so.call(eb))?;
                    let pp = so.arg0;
                    if !pp.is_null() {
                        let ppr = &*pp
                            .cast::<sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart>();
                        let ncubes = usize::from(ppr.hdr.ncubes);
                        if ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                            stats_out.ncubes = ncubes as c_int;
                            for k in 0..ncubes {
                                let mut cst =
                                    crate::two::core::abi::CSiftPreaggCubeStats::default();
                                let mut cs = leaf::preaggregate::PreaggPartCubeStats::new(
                                    k as c_int,
                                    pp.cast(),
                                    (&raw mut cst).cast(),
                                );
                                let _ = pg_try(|eb| cs.call(eb));
                                let mut sm = leaf::preaggregate::PreaggSampleSoaCube::new(
                                    3,
                                    k as c_int,
                                    cst.est_cells,
                                    index.cast(),
                                    pp.cast(),
                                );
                                pg_try(|eb| sm.call(eb))?;
                                stats_out.cube_bytes[k] = cst.bytes;
                                stats_out.cube_cells[k] = sm.cost0;
                                stats_out.soa_blocks[k] = sm.oid0;
                                stats_out.lead_keys[k] = sm.oid1;
                                stats_out.total_cube_bytes += cst.bytes;
                            }
                            stats_out.sample_part_bytes = sample.part.nbytes;
                            stats_out.valid = true;
                        }
                    }
                }
            }
            Ok(())
        })();
        let del_res = pg_try(|eb| sift_host_pg_mcxt_delete(scratch, eb));
        res.and(del_res)
    }
}

unsafe fn accum_part_family_meta(
    index: *mut HostRel,
    rec: *const SiftDerivedRecord,
    out: *mut u8,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(rr) = rec.as_ref() else {
            return Ok(false);
        };
        if rr.link.derived_gen == 0 || rr.part.header_blk == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let mut po = leaf::preaggregate::PartOpenDesc::new(
            true,
            index.cast(),
            crate::common::host_arg((&raw const rr.part)),
        );
        pg_try(|eb| po.call(eb))?;
        if po.arg0.is_null() {
            return Ok(false);
        }
        let mut pm = [0u8; 4096];
        let mut rd = leaf::preaggregate::PreaggFamilyMetaRead::new(
            index.cast(),
            po.arg0.cast(),
            pm.as_mut_ptr().cast(),
        );
        pg_try(|eb| rd.call(eb))?;
        if !rd.flag0 {
            return Ok(false);
        }
        let mut sh = leaf::preaggregate::DerivedPartShare::new(crate::common::host_arg(rec));
        let _ = pg_try(|eb| sh.call(eb));
        let mut sc = leaf::preaggregate::PreaggFamilyMetaScale::new(sh.cost0, pm.as_mut_ptr().cast());
        let _ = pg_try(|eb| sc.call(eb));
        let mut ac =
            leaf::preaggregate::PreaggFamilyMetaAccum::new(out.cast(), pm.as_mut_ptr().cast());
        let _ = pg_try(|eb| ac.call(eb));
        Ok(true)
    }
}

pub(crate) unsafe fn sift_f2e_pg_cost_hdr_sample_family_meta(
    index: *mut HostRel,
    meta: *const c_void,
    is_global: bool,
    fm_out: &mut [u8],
) -> Result<bool, SiftError> {
    unsafe {
        let fm_ptr = fm_out.as_mut_ptr();
        let meta_m = meta.cast_mut();
        let nlinks = leaf::preaggregate::LinkInfo::new(meta_m.cast()).query().links;
        if nlinks == 0 {
            return Ok(false);
        }
        let mut hg = leaf::preaggregate::HorizonReadGuard::new(index.cast());
        pg_try(|eb| hg.call(eb))?;
        let guarded = hg.flag0;
        let old = pg_mcxt_current();
        let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift preagg family meta sample".as_ptr().cast_mut(),
        );
        if let Err(e) = pg_try(|eb| mc.call(eb)) {
            let _ug = leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
            return Err(e);
        }
        let scratch = mc.arg0.cast();
        let res = (|| -> Result<bool, SiftError> {
            let _mcxt = PgMcxtGuard::switch(scratch);
            let mut has = false;
            let mut hd = leaf::preaggregate::HasDirectory::new(meta_m.cast());
            pg_try(|eb| hd.call(eb))?;
            if hd.present {
                let mut ledger: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
                if is_global {
                    let mut cf = leaf::preaggregate::DerivedCursorFind::new(
                        SIFT_DERIVED_GLOBAL_GEN,
                        index.cast(),
                        meta_m.cast(),
                        (&raw mut ledger).cast(),
                    );
                    pg_try(|eb| cf.call(eb))?;
                    has = accum_part_family_meta(index, cf.arg0.cast(), fm_ptr)?;
                } else {
                    let mut sample: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
                    read_directory_sample(index, meta, &raw mut ledger, &raw mut sample)?;
                    has = accum_part_family_meta(index, &raw const sample, fm_ptr)?;
                    if has && nlinks > 1 {
                        let mut sc = leaf::preaggregate::PreaggFamilyMetaScale::new(
                            f64::from(nlinks),
                            fm_ptr.cast(),
                        );
                        let _ = pg_try(|eb| sc.call(eb));
                    }
                }
            } else {
                let mut fl: SiftDerivedLedger = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut lr = leaf::preaggregate::DerivedLedgerRead::new(
                    index.cast(),
                    meta_m.cast(),
                    (&raw mut fl).cast(),
                );
                pg_try(|eb| lr.call(eb))?;
                if is_global {
                    let record = global_record(&raw mut fl);
                    has = accum_part_family_meta(index, record.cast(), fm_ptr)?;
                } else {
                    let (mut total_parts, mut probed, mut sampled) = (0u32, 0u32, 0u32);
                    for i in 0..fl.n {
                        let mut item: SiftDerivedRecord =
                            sift_pg_base::zero::FromZeros::new_zeroed();
                        let Some(rec) = ledger_record(&raw mut fl, &raw mut item, i).as_ref()
                        else {
                            continue;
                        };
                        if rec.link.derived_gen == 0 || rec.part.header_blk == INVALID_BLOCK_NUMBER
                        {
                            continue;
                        }
                        total_parts += 1;
                        if probed >= 4 {
                            continue;
                        }
                        probed += 1;
                        if accum_part_family_meta(index, rec, fm_ptr)? {
                            has = true;
                            sampled += 1;
                        }
                    }
                    if has && sampled > 0 && total_parts > sampled {
                        let mut sc = leaf::preaggregate::PreaggFamilyMetaScale::new(
                            f64::from(total_parts) / f64::from(sampled),
                            fm_ptr.cast(),
                        );
                        let _ = pg_try(|eb| sc.call(eb));
                    }
                }
            }
            Ok(has)
        })();
        let del_res = pg_try(|eb| sift_host_pg_mcxt_delete(scratch, eb));
        let _ug = leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
        let has = res?;
        del_res?;
        Ok(has)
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut av = leaf::preaggregate::Scan::new(s_p);
        let _ = pg_try(|eb| av.call(eb));
        if av.arg0.is_null() {
            return Ok(false);
        }
        let (host, snap) = (av.arg1, av.arg2);
        let mut rm = leaf::primitives::RelationGetDescr::new(host);
        pg_try(|eb| rm.call(eb))?;
        if attno <= 0 || i32::from(attno) > rm.index0 {
            return Ok(false);
        }
        let mut sm = leaf::primitives::F2StoreOpen {
            arg0: host,
            ..Default::default()
        };
        pg_try(|eb| sm.call(eb))?;
        let schema = &*sm.arg1.cast::<SiftColSchema>();
        let first: *const c_int = sm.arg2.cast();
        let leaf = opt_slice(first, attno as usize + 1)[attno as usize];
        if leaf < 0 {
            return Ok(false);
        }
        let cols: *const SiftColDef = schema.cols;
        if opt_slice(cols, leaf as usize + 1)[leaf as usize].store != SIFT_COLS_INT {
            return Ok(false);
        }
        let plan = &*plan_p.cast::<CSiftParPlanPrefix>();
        let mut cur = out;
        for i in 0..plan.nrefs as usize {
            let rptr = plan.refs.add(i * 456);
            let (ngrans, hdr_flags, part_id, g_base, entry_flags) = (
                ptr::read_unaligned(rptr.cast::<u32>()),
                ptr::read_unaligned(rptr.add(4).cast::<u16>()),
                ptr::read_unaligned(rptr.add(328).cast::<u64>()),
                ptr::read_unaligned(rptr.add(392).cast::<u32>()),
                ptr::read_unaligned(rptr.add(396).cast::<u32>()),
            );
            let l0_head = ptr::read_unaligned(rptr.add(404).cast::<u32>());
            if (u32::from(hdr_flags) & SIFT_PAR_PART_L0_SLAB as u32) != 0 {
                let mut l0 = leaf::preaggregate::L0SlabRows::new(l0_head, part_id as i32, host);
                pg_try(|eb| l0.call(eb))?;
                *cur = CSiftUnitZone {
                    rows: l0.value0.min(u64::from(u32::MAX)) as u32,
                    ..Default::default()
                };
            } else {
                let mut pn = leaf::preaggregate::F2PinHold {
                    oid1: part_id as u32,
                    flag0: true,
                    arg0: host,
                    arg1: crate::common::host_arg(rptr.add(16)),
                    ..Default::default()
                };
                pg_try(|eb| pn.call(eb))?;
                let (pin, part, exc, nexc) = (pn.arg0, pn.arg1, pn.arg3, pn.index0);
                let gdir: *const CSiftGranuleDesc = pn.arg2.cast();
                let z: *const SiftZone = if pn.flag0 {
                    ptr::null()
                } else {
                    let mut pz = leaf::preaggregate::F2PinZones::new(leaf, host, pin.cast());
                    if pg_try(|eb| pz.call(eb)).is_err() {
                        let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                        return Ok(false);
                    }
                    pz.arg0.cast()
                };
                let gdirs = opt_slice(gdir, (g_base + ngrans) as usize);
                let dsts = opt_slice_mut(cur, ngrans as usize);
                for (j, dst) in dsts.iter_mut().enumerate() {
                    let g = g_base + j as u32;
                    let ex = leaf::preaggregate::F2ExcHas::new(g, nexc, leaf, exc).query();
                    let zp = if z.is_null() {
                        ptr::null()
                    } else {
                        z.add(g as usize)
                    };
                    *dst = sift_rs_unit_zone_from_granule(zp, u32::from(gdirs[g as usize].nrows), ex.flag0);
                }
                if !z.is_null() && (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                    let mut xc_buf = [0u64; 256];
                    let mut rd_buf = [0u64; 64];
                    let mut op = leaf::preaggregate::ParPartEntry::new(
                        host,
                        crate::common::host_arg(rptr),
                        part.cast(),
                        xc_buf.as_mut_ptr().cast(),
                        rd_buf.as_mut_ptr().cast(),
                        snap,
                    );
                    if pg_try(|eb| op.call(eb)).is_err() {
                        let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                        return Ok(false);
                    }
                    loop {
                        let mut nx = leaf::preaggregate::Next::new(rd_buf.as_mut_ptr().cast());
                        if pg_try(|eb| nx.call(eb)).is_err() {
                            let _cl =
                                leaf::preaggregate::Close::new(rd_buf.as_mut_ptr().cast()).query();
                            let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                            return Ok(false);
                        }
                        let Some(gm) = nx.arg0.cast::<CSiftColDeltaGranMap>().as_ref() else {
                            break;
                        };
                        if gm.granule_id >= g_base && gm.granule_id < g_base + ngrans {
                            let dst = cur.add((gm.granule_id - g_base) as usize);
                            for pt in opt_slice(gm.patches, gm.npatches as usize) {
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
                    let mut cl = leaf::preaggregate::Close::new(rd_buf.as_mut_ptr().cast());
                    let _ = pg_try(|eb| cl.call(eb));
                }
                let _uh = leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
            }
            cur = cur.add(ngrans as usize);
        }
        Ok(true)
    }
}

unsafe fn global_record(ledger: *mut SiftDerivedLedger) -> *mut SiftDerivedRecord {
    let mut r = leaf::preaggregate::GlobalRecord::new(ledger.cast(), SIFT_DERIVED_GLOBAL_GEN);
    let _ = pg_try(|eb| unsafe { r.call(eb) });
    r.record.cast()
}

unsafe fn ledger_record(
    ledger: *mut SiftDerivedLedger,
    item: *mut SiftDerivedRecord,
    index: i32,
) -> *mut SiftDerivedRecord {
    let mut r = leaf::preaggregate::LedgerRecord::new(ledger.cast(), item.cast(), index);
    let _ = pg_try(|eb| unsafe { r.call(eb) });
    r.record.cast()
}

unsafe fn read_directory_sample(
    index: *mut HostRel,
    meta: *const c_void,
    ledger: *mut SiftDerivedLedger,
    sample: *mut SiftDerivedRecord,
) -> Result<(), SiftError> {
    let mut r = leaf::preaggregate::DerivedDirRead::new(
        true,
        index.cast(),
        crate::common::host_arg(meta),
        ledger.cast(),
        sample.cast(),
    );
    pg_try(|eb| unsafe { r.call(eb) })
}
