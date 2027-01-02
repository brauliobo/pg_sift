use crate::common::closed;
use crate::common::host_arg;
use crate::consts::{SIFT_DERIVED_READY, SIFT_PAR_PART_L0_SLAB, SIFT_PSYN_HAS_CUBE_STATS, SIFT_PSYN_HAS_FAMILY_META};
use crate::preagg::cost_hdr::CPreaggCubeStatsCache;
use crate::scan::unit_zones::{CSiftUnitZone, sift_rs_unit_zone_apply_patch, sift_rs_unit_zone_from_granule};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use sift_pg_f2_storage::consts::SIFT_DERIVED_GLOBAL_GEN;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PREAGG_MAX_CUBES};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_current;
use sift_pg_table::col::api::SiftColSchema;
pub(crate) fn sift_f2e_pg_cost_hdr_load_miss(
    index: &HostRel,
    meta: &crate::preagg::core::abi::CSiftColMetaPageData,
    syn: Option<&sift_pg_f2_scope::preagg::corr::SiftPreaggCostSynopsisC>,
    hdr_out: &mut SiftDerivedLinkHeader,
    stats_out: &mut CPreaggCubeStatsCache,
    syn_flags_out: &mut u32,
    fm_out: &mut sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta,
) -> Result<(), SiftError> {
    unsafe {
        let hdr_ptr = ptr::from_mut(hdr_out);
        let fm_ptr = ptr::from_mut(fm_out).cast::<u8>();
        let index = index.as_ptr();
        let meta = ptr::from_ref(meta).cast::<c_void>();
        if let Some(syn) = syn {
            let syn_m = ptr::from_ref(syn).cast_mut();
            let mut sa = crate::leaf::preaggregate::Hdr::new(1, syn_m.cast(), hdr_ptr.cast());
            pg_try(|eb| sa.call(eb))?;
            let flags = sa.oid0;
            let ncubes = sa.oid1 as usize;
            let sample_bytes = sa.value0;
            *syn_flags_out = flags;
            if (flags & SIFT_PSYN_HAS_CUBE_STATS as u32) != 0 && ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                stats_out.ncubes = ncubes as c_int;
                for k in 0..ncubes {
                    let mut ca = crate::leaf::preaggregate::Cube::new(1, k as u32, syn_m.cast());
                    pg_try(|eb| ca.call(eb))?;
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
                let mut fa =
                    crate::leaf::preaggregate::PreaggCostSynopsisToFamilyMeta::new(syn_m.cast(), fm_ptr.cast());
                pg_try(|eb| fa.call(eb))?;
            }
            return Ok(());
        }
        let meta_m = meta.cast_mut();
        let mut ledger: SiftDerivedLedger = FromZeros::new_zeroed();
        let mut la = crate::leaf::preaggregate::DerivedLedgerRead {
            flag0: true,
            arg0: index.cast(),
            arg1: meta_m.cast(),
            arg2: (&raw mut ledger).cast(),
        };
        pg_try(|eb| la.call(eb))?;
        *hdr_out = ledger.header;
        let nlinks = crate::leaf::preaggregate::LinkInfo::new(meta_m.cast()).query().links;
        if u32::from(ledger.header.derived_state) != SIFT_DERIVED_READY as u32
            || ledger.header.total_linked_rows == 0
            || nlinks == 0
        {
            return Ok(());
        }
        let old = pg_mcxt_current();
        let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift preagg cost sample".as_ptr().cast_mut(),
        );
        pg_try(|eb| mc.call(eb))?;
        let scratch = mc.arg0.cast();
        let res = (|| -> Result<(), SiftError> {
            let _mcxt = PgMcxtGuard::switch(scratch);
            let mut l2: SiftDerivedLedger = FromZeros::new_zeroed();
            let mut sample: SiftDerivedRecord = FromZeros::new_zeroed();
            let mut have_sample = false;
            let mut hd = crate::leaf::preaggregate::HasDirectory::new(meta_m.cast());
            pg_try(|eb| hd.call(eb))?;
            if hd.present {
                read_directory_sample(&*index, meta, &mut l2, &mut sample)?;
                have_sample = sample.link.derived_gen != 0;
            } else {
                let mut lr = crate::leaf::preaggregate::DerivedLedgerRead::new(
                    index.cast(),
                    meta_m.cast(),
                    (&raw mut l2).cast(),
                );
                pg_try(|eb| lr.call(eb))?;
                let read_sample =
                    |record: *mut SiftDerivedRecord| record.as_ref().copied().filter(|r| r.link.derived_gen != 0);
                let mut record = read_sample(global_record(&mut l2)?);
                for i in 0..l2.n {
                    if record.is_some() {
                        break;
                    }
                    let mut item: SiftDerivedRecord = FromZeros::new_zeroed();
                    record = read_sample(ledger_record(&mut l2, &mut item, i)?);
                }
                if let Some(record) = record {
                    sample = record;
                    have_sample = true;
                }
            }
            if have_sample {
                let mut po =
                    crate::leaf::preaggregate::PartOpenDesc::new(true, index.cast(), (&raw mut sample.part).cast());
                pg_try(|eb| po.call(eb))?;
                if !po.arg0.is_null() {
                    let mut so = crate::leaf::preaggregate::PreaggSummaryOpen::new(index.cast(), po.arg0.cast());
                    pg_try(|eb| so.call(eb))?;
                    let pp = so.arg0;
                    if !pp.is_null() {
                        let ppr = &*pp.cast::<sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart>();
                        let ncubes = usize::from(ppr.hdr.ncubes);
                        if ncubes > 0 && ncubes <= SIFT_PREAGG_MAX_CUBES {
                            stats_out.ncubes = ncubes as c_int;
                            for k in 0..ncubes {
                                let mut cst = crate::two::core::abi::CSiftPreaggCubeStats::default();
                                let mut cs = crate::leaf::preaggregate::PreaggPartCubeStats::new(
                                    k as c_int,
                                    pp.cast(),
                                    (&raw mut cst).cast(),
                                );
                                pg_try(|eb| cs.call(eb))?;
                                let mut sm = crate::leaf::preaggregate::PreaggSampleSoaCube::new(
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
        let del_res = host_mcxt_delete(scratch);
        res.and(del_res)
    }
}
fn accum_part_family_meta(
    index: &HostRel,
    rec: Option<&SiftDerivedRecord>,
    out: &mut sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(rr) = rec else {
            return Ok(false);
        };
        if rr.link.derived_gen == 0 || rr.part.header_blk == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let mut po =
            crate::leaf::preaggregate::PartOpenDesc::new(true, index.as_ptr().cast(), host_arg((&raw const rr.part)));
        pg_try(|eb| po.call(eb))?;
        if po.arg0.is_null() {
            return Ok(false);
        }
        let mut pm = [0u8; 4096];
        let mut rd = crate::leaf::preaggregate::PreaggFamilyMetaRead::new(
            index.as_ptr().cast(),
            po.arg0.cast(),
            pm.as_mut_ptr().cast(),
        );
        pg_try(|eb| rd.call(eb))?;
        if !rd.flag0 {
            return Ok(false);
        }
        let mut sh = crate::leaf::preaggregate::DerivedPartShare::new(host_arg(ptr::from_ref(rr)));
        pg_try(|eb| sh.call(eb))?;
        let mut sc = crate::leaf::preaggregate::PreaggFamilyMetaScale::new(sh.cost0, pm.as_mut_ptr().cast());
        pg_try(|eb| sc.call(eb))?;
        let mut ac =
            crate::leaf::preaggregate::PreaggFamilyMetaAccum::new(ptr::from_mut(out).cast(), pm.as_mut_ptr().cast());
        pg_try(|eb| ac.call(eb))?;
        Ok(true)
    }
}
pub(crate) fn sift_f2e_pg_cost_hdr_sample_family_meta(
    index: &HostRel,
    meta: &crate::preagg::core::abi::CSiftColMetaPageData,
    is_global: bool,
    fm_out: &mut sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta,
) -> Result<bool, SiftError> {
    unsafe {
        let fm_ptr = ptr::from_mut(fm_out).cast::<u8>();
        let index = index.as_ptr();
        let meta = ptr::from_ref(meta).cast::<c_void>();
        let meta_m = meta.cast_mut();
        let nlinks = crate::leaf::preaggregate::LinkInfo::new(meta_m.cast()).query().links;
        if nlinks == 0 {
            return Ok(false);
        }
        let mut hg = crate::leaf::preaggregate::HorizonReadGuard::new(index.cast());
        pg_try(|eb| hg.call(eb))?;
        let guarded = hg.flag0;
        let old = pg_mcxt_current();
        let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift preagg family meta sample".as_ptr().cast_mut(),
        );
        if let Err(e) = pg_try(|eb| mc.call(eb)) {
            let _ug = crate::leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
            return Err(e);
        }
        let scratch = mc.arg0.cast();
        let res = (|| -> Result<bool, SiftError> {
            let _mcxt = PgMcxtGuard::switch(scratch);
            let mut has = false;
            let mut hd = crate::leaf::preaggregate::HasDirectory::new(meta_m.cast());
            pg_try(|eb| hd.call(eb))?;
            if hd.present {
                let mut ledger: SiftDerivedLedger = FromZeros::new_zeroed();
                if is_global {
                    let mut cf = crate::leaf::preaggregate::DerivedCursorFind::new(
                        SIFT_DERIVED_GLOBAL_GEN,
                        index.cast(),
                        meta_m.cast(),
                        (&raw mut ledger).cast(),
                    );
                    pg_try(|eb| cf.call(eb))?;
                    has = accum_part_family_meta(&*index, cf.arg0.cast::<SiftDerivedRecord>().as_ref(), fm_out)?;
                } else {
                    let mut sample: SiftDerivedRecord = FromZeros::new_zeroed();
                    read_directory_sample(&*index, meta, &mut ledger, &mut sample)?;
                    has = accum_part_family_meta(&*index, Some(&sample), fm_out)?;
                    if has && nlinks > 1 {
                        let mut sc = crate::leaf::preaggregate::PreaggFamilyMetaScale::new(
                            f64::from(nlinks),
                            ptr::from_mut(fm_out).cast(),
                        );
                        pg_try(|eb| sc.call(eb))?;
                    }
                }
            } else {
                let mut fl: SiftDerivedLedger = FromZeros::new_zeroed();
                let mut lr = crate::leaf::preaggregate::DerivedLedgerRead::new(
                    index.cast(),
                    meta_m.cast(),
                    (&raw mut fl).cast(),
                );
                pg_try(|eb| lr.call(eb))?;
                if is_global {
                    let record = global_record(&mut fl)?;
                    has = accum_part_family_meta(&*index, record.cast::<SiftDerivedRecord>().as_ref(), fm_out)?;
                } else {
                    let (mut total_parts, mut probed, mut sampled) = (0u32, 0u32, 0u32);
                    for i in 0..fl.n {
                        let mut item: SiftDerivedRecord = FromZeros::new_zeroed();
                        let Some(rec) = ledger_record(&mut fl, &mut item, i)?.as_ref() else {
                            continue;
                        };
                        if rec.link.derived_gen == 0 || rec.part.header_blk == INVALID_BLOCK_NUMBER {
                            continue;
                        }
                        total_parts += 1;
                        if probed >= 4 {
                            continue;
                        }
                        probed += 1;
                        if accum_part_family_meta(&*index, Some(rec), fm_out)? {
                            has = true;
                            sampled += 1;
                        }
                    }
                    if has && sampled > 0 && total_parts > sampled {
                        let mut sc = crate::leaf::preaggregate::PreaggFamilyMetaScale::new(
                            f64::from(total_parts) / f64::from(sampled),
                            fm_ptr.cast(),
                        );
                        pg_try(|eb| sc.call(eb))?;
                    }
                }
            }
            Ok(has)
        })();
        let del_res = host_mcxt_delete(scratch);
        let _ug = crate::leaf::preaggregate::HorizonReadUnguard::new(guarded, index.cast()).query();
        let has = res?;
        del_res?;
        Ok(has)
    }
}
pub(crate) unsafe fn sift_f2e_pg_unit_zones_run(
    scan: &crate::scan::fill::CAggScan<'_>,
    plan: &sift_pg_base::abi::agg_types::CSiftParPlan,
    attno: i16,
    out: *mut CSiftUnitZone,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(index) = scan.scan else { return Ok(false) };
        let host = scan.host()?.as_ptr();
        let snap = (*core::ptr::from_ref(index).cast::<sift_pg_sys::pg::IndexScanDescData>()).xs_snapshot.cast();
        let mut rm = leaf::primitives::RelationGetDescr::new(host);
        pg_try(|eb| rm.call(eb))?;
        if attno <= 0 || i32::from(attno) > rm.index0 {
            return Ok(false);
        }
        let mut sm = leaf::primitives::F2StoreOpen { arg0: host, ..Default::default() };
        pg_try(|eb| sm.call(eb))?;
        let schema = &*sm.arg1.cast::<SiftColSchema>();
        let first: *const c_int = sm.arg2.cast();
        let leaf = opt_slice(first, attno as usize + 1)[attno as usize];
        if leaf < 0 {
            return Ok(false);
        }
        let cols: *const SiftColDef = schema.cols_ptr();
        if opt_slice(cols, leaf as usize + 1)[leaf as usize].store != SIFT_COLS_INT {
            return Ok(false);
        }
        let mut cur = out;
        for part_ref in opt_slice(plan.refs.cast::<crate::scan::fill::scan::CSiftParPartRef>(), plan.nrefs as usize) {
            let (ngrans, hdr_flags) = (part_ref.hdr.ngranules, part_ref.hdr.flags);
            let (part_id, g_base, entry_flags, l0_head) =
                (part_ref.part_id, part_ref.g_base, part_ref.entry_flags, part_ref.l0_head);
            if (u32::from(hdr_flags) & SIFT_PAR_PART_L0_SLAB as u32) != 0 {
                let mut l0 = crate::leaf::preaggregate::L0SlabRows::new(l0_head, part_id as i32, host);
                pg_try(|eb| l0.call(eb))?;
                *cur = CSiftUnitZone { rows: l0.value0.min(u64::from(u32::MAX)) as u32, ..Default::default() };
            } else {
                let mut pn = crate::leaf::preaggregate::F2PinHold {
                    oid1: part_id as u32,
                    flag0: true,
                    arg0: host,
                    arg1: host_arg(&part_ref.desc),
                    ..Default::default()
                };
                pg_try(|eb| pn.call(eb))?;
                let (pin, part, exc, nexc) = (pn.arg0, pn.arg1, pn.arg3, pn.index0);
                let gdir: *const CSiftGranuleDesc = pn.arg2.cast();
                let read = (|| -> Result<(), SiftError> {
                    let z: *const SiftZone = if pn.flag0 {
                        ptr::null()
                    } else {
                        let mut pz = crate::leaf::preaggregate::F2PinZones::new(leaf, host, pin.cast());
                        pg_try(|eb| pz.call(eb))?;
                        pz.arg0.cast()
                    };
                    let gdirs = opt_slice(gdir, (g_base + ngrans) as usize);
                    let zs = opt_slice(z, (g_base + ngrans) as usize);
                    let dsts = opt_slice_mut(cur, ngrans as usize);
                    for (j, dst) in dsts.iter_mut().enumerate() {
                        let g = g_base + j as u32;
                        let ex = crate::leaf::preaggregate::F2ExcHas::new(g, nexc, leaf, exc).query();
                        *dst = sift_rs_unit_zone_from_granule(
                            zs.get(g as usize),
                            u32::from(gdirs[g as usize].nrows),
                            ex.flag0,
                        );
                    }
                    if !z.is_null() && (entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        let mut xc_buf = [0u64; 256];
                        let mut rd_buf = [0u64; 64];
                        let mut op = crate::leaf::preaggregate::ParPartEntry::new(
                            host,
                            host_arg(part_ref),
                            part.cast(),
                            xc_buf.as_mut_ptr().cast(),
                            rd_buf.as_mut_ptr().cast(),
                            snap,
                        );
                        pg_try(|eb| op.call(eb))?;
                        let merged = (|| loop {
                            let mut nx = crate::leaf::preaggregate::Next::new(rd_buf.as_mut_ptr().cast());
                            pg_try(|eb| nx.call(eb))?;
                            let Some(gm) = nx.arg0.cast::<CSiftColDeltaGranMap>().as_ref() else {
                                return Ok(());
                            };
                            if gm.granule_id >= g_base && gm.granule_id < g_base + ngrans {
                                let dst = &mut dsts[(gm.granule_id - g_base) as usize];
                                for pt in opt_slice(gm.patches, gm.npatches as usize) {
                                    if i32::from(pt.attnum) - 1 == leaf {
                                        sift_rs_unit_zone_apply_patch(Some(dst), pt.flags, pt.val_bits as i64);
                                    }
                                }
                            }
                        })();
                        let mut cl = crate::leaf::preaggregate::Close::new(rd_buf.as_mut_ptr().cast());
                        closed(merged, pg_try(|eb| cl.call(eb)))?;
                    }
                    Ok(())
                })();
                let _uh = crate::leaf::preaggregate::F2PinUnhold::new(pin.cast()).query();
                read?;
            }
            cur = opt_slice_mut(cur, ngrans as usize)[ngrans as usize..].as_mut_ptr();
        }
        Ok(true)
    }
}
fn global_record(ledger: &mut SiftDerivedLedger) -> Result<*mut SiftDerivedRecord, SiftError> {
    let mut r = crate::leaf::preaggregate::GlobalRecord::new(ptr::from_mut(ledger).cast(), SIFT_DERIVED_GLOBAL_GEN);
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.record.cast())
}
fn ledger_record(
    ledger: &mut SiftDerivedLedger,
    item: &mut SiftDerivedRecord,
    index: i32,
) -> Result<*mut SiftDerivedRecord, SiftError> {
    let mut r =
        crate::leaf::preaggregate::LedgerRecord::new(ptr::from_mut(ledger).cast(), ptr::from_mut(item).cast(), index);
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.record.cast())
}
fn read_directory_sample(
    index: &HostRel,
    meta: *const c_void,
    ledger: &mut SiftDerivedLedger,
    sample: &mut SiftDerivedRecord,
) -> Result<(), SiftError> {
    let mut r = crate::leaf::preaggregate::DerivedDirRead::new(
        true,
        index.as_ptr().cast(),
        host_arg(meta),
        ptr::from_mut(ledger).cast(),
        ptr::from_mut(sample).cast(),
    );
    pg_try(|eb| unsafe { r.call(eb) })
}
pub(crate) fn sift_f2e_pg_tz_date_trunc_eq(d0: i32, d1: i32, stride: i64) -> bool {
    let mut a = leaf::primitives::CalendarUnitName::new(d0, d1, stride);
    unsafe { crate::preagg::core::host::run_pg_res((), || pg_try(|eb| a.call(eb))) };
    a.flag0
}
