use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_BATCH_DV;
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_PROJ, SIFT_DERIVED_GRANULE_LINKS, SIFT_ROCOMPAT_SCOPE_BASE_ROWS,
};
use crate::f2::preagg::derived::abi::SiftDerivedLedger;
use crate::f2::preagg::derived::check::{ledger_totals_agree, packed_dv_src_gens, source_extent};
use crate::f2::preagg::derived::ledger::payload_reps;
use crate::f2::preagg::derived::maintenance::{sift_host_derived_check_proj_begin, sift_host_derived_check_scope_part};
use crate::f2::preagg::derived_ledger_api::dir::sift_derived_ledger_read;
use crate::f2::preagg::derived_ledger_api::sift_derived_record;
use crate::f2::preagg::derived_run::{
    sift_host_derived_check_base_manifest_ver, sift_host_derived_check_collect_base_parts,
    sift_host_derived_check_open_base_dir, sift_host_derived_check_packed_dv, sift_host_derived_check_part_blocks,
    sift_host_derived_check_part_open, sift_host_derived_check_preagg_part, sift_host_derived_check_proj_part,
    sift_host_derived_check_route_sec, sift_host_derived_check_scope_cow_part, sift_host_derived_dir_offset,
};
use crate::f2::preagg::lookup::route::sift_lookup_route_validate;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_check_bind_base;
use crate::f2::preagg::pdl::derived_run::{
    derived_damage, sift_host_derived_check_interrupts, sift_host_derived_check_kind,
    sift_host_derived_check_run_steps, sift_host_derived_corrupt, sift_host_derived_seg_corrupt,
};
use crate::host::sift_horizon_read_unguard;
use crate::shared::SiftPartDesc;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::handles::SiftCheck;
use sift_f2_derived::check::{PlanDvCheckExtentArgs, granules_agree, plan_dv_check_extent};
use sift_f2_derived::record::is_lookup_route_gen;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[repr(C)]
struct DerivedCheckCtx {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CCheckBaseInfo {
    pub has_rel: bool,
    pub _pad0: [u8; 3],
    pub relnumber: u32,
    pub spc_oid: u32,
    pub _pad1: u32,
    pub rel: *mut sift_abi::HostRel,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_check_base_walks: c_int;
    #[cfg(feature = "testing")]
    static mut sift_test_check_base_dirs: c_int;
}
use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
use crate::host::sift_mem_allocset_create;
unsafe extern "C" fn check_storage_cb(arg: *mut c_void) {
    unsafe {
        let ctx = &*arg.cast::<DerivedCheckCtx>();
        let index = ctx.index;
        let kind = sift_host_derived_check_kind(index.cast::<sift_abi::HostRel>().as_ref());
        let mut proj_layout = ptr::null_mut();
        if kind == SIFT_AM_PROJ {
            sift_host_derived_check_proj_begin(&*ctx.heap, &*index, &mut proj_layout);
        }
        let guarded = sift_horizon_read_guard(index);
        let totals = crate::preagg::derived_run::sift_col_meta_read(index);
        let mut ledger = SiftDerivedLedger::default();
        sift_derived_ledger_read(index, ptr::from_ref(&totals).cast(), &mut ledger, false);
        let check_dv = kind == SIFT_AM_PREAGG && ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let mut dv_base = None;
        let mut dv_info = CCheckBaseInfo::default();
        let (mut dv_base_matches, mut base_guarded) = (false, false);
        if check_dv {
            dv_base = Some(crate::pg_result_val(index.as_ref(), || {
                sift_host_derived_check_bind_base(&*ctx.heap, &*index, &mut dv_info)
            }));
            dv_base_matches = sift_f2_derived::check::dv_base_identity_matches(
                dv_info.has_rel,
                dv_info.relnumber,
                dv_info.spc_oid,
                ledger.header.base_relnumber,
                ledger.header.base_spc_oid,
            );
            if dv_base_matches {
                base_guarded = sift_horizon_read_guard(dv_info.rel);
            }
        }
        let mut bp_loaded = false;
        let mut bp_ngens: c_int = 0;
        let mut bp_gens: *mut u64 = ptr::null_mut();
        let mut bp_found: *mut bool = ptr::null_mut();
        let mut bp_descs: *mut SiftPartDesc = ptr::null_mut();
        let mut bp_pids: *mut u32 = ptr::null_mut();
        let part_cx = sift_mem_allocset_create(sift_f2c_current_mem_ctx(), c"sift check derived part".as_ptr());
        let records = &ledger.records[..];
        let reps = host_alloc_array::<c_int>(records.len(), false);
        let nreps = payload_reps(records, true, opt_slice_mut(reps, records.len()));
        for &i in opt_slice(reps.cast_const(), nreps as usize) {
            sift_host_derived_check_interrupts();
            let i = i as usize;
            let r = &records[i];
            let saved = sift_pg_base::pg::mcxt_current();
            let _mcxt_saved = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
            let (mut part_ng, mut part_nrows, mut has_dv_sec) = (0u32, 0u64, false);
            let part = sift_host_derived_check_part_open(
                index.cast::<sift_abi::HostRel>().as_ref(),
                &r.part,
                &mut part_ng,
                &mut part_nrows,
                &mut has_dv_sec,
            );
            if (r.part.flags & (SIFT_PART_FLAG_SCOPE as u16)) != 0 {
                sift_host_derived_check_scope_part(&*ctx.heap, &*index, &mut *part);
            } else if is_lookup_route_gen(r.link.src_gen) {
                let (mut rdata, mut rlen) = (ptr::null(), 0u64);
                sift_host_derived_check_route_sec(&*index, &mut *part, &mut rdata, &mut rlen);
                let rerr = sift_lookup_route_validate(rdata, rlen);
                if !rerr.is_null() {
                    let why = sift_pg_base::cstr::cstr_lossy(rerr);
                    derived_damage(Some(&*index), &format!("The lookup routing directory is damaged: {why}."));
                }
            } else if kind == SIFT_AM_PREAGG {
                sift_host_derived_check_preagg_part(&*index, &mut *part);
                let is_batch_dv = (r.link.flags & SIFT_DERIVED_BATCH_DV) != 0;
                if check_dv
                    && (sift_f2_derived::check::is_packed_dv_root(r.link.derived_gen, r.granule, r.link.flags)
                        || is_batch_dv)
                {
                    let (mut rest_granules, mut rest_rows, mut full_source_granules) = (0, 0, 0);
                    if !is_batch_dv {
                        (rest_granules, rest_rows) = source_extent(&records[i + 1..], r.link.src_gen);
                    } else if has_dv_sec && dv_base_matches {
                        let first = sift_derived_record(&ledger, r.link.src_gen);
                        if !first.is_null() {
                            let first = first.offset_from(ledger.records.as_ptr()) as usize;
                            full_source_granules = source_extent(&records[first..], r.link.src_gen).0;
                        }
                    }
                    let extent = plan_dv_check_extent(PlanDvCheckExtentArgs {
                        batch_dv: is_batch_dv,
                        has_delvec_sec: has_dv_sec,
                        dv_base_matches,
                        part_ngranules: part_ng,
                        part_nrows,
                        rec_span: r.granule_span(),
                        rest_granules,
                        rest_rows,
                        full_source_granules,
                    });
                    let mut dir: *const c_void = ptr::null();
                    if has_dv_sec {
                        if !dv_info.has_rel {
                            sift_host_derived_seg_corrupt(
                                index,
                                r.part.part_gen,
                                c"The packed pre-aggregate deletion vector has no base index.".as_ptr(),
                            );
                        }
                        if dv_base_matches {
                            if !bp_loaded {
                                let _mcxt_old_cx = sift_pg_base::pg::PgMcxtGuard::switch(saved);
                                bp_gens = host_alloc_array::<u64>(records.len(), false);
                                bp_ngens = packed_dv_src_gens(records, opt_slice_mut(bp_gens, records.len()));
                                let cap = bp_ngens.max(1) as usize;
                                bp_found = host_alloc_array::<bool>(cap, true);
                                bp_descs = host_alloc_array::<SiftPartDesc>(cap, true);
                                bp_pids = host_alloc_array::<u32>(cap, true);
                                let ng = bp_ngens.max(0) as usize;
                                sift_host_derived_check_collect_base_parts(
                                    dv_info.rel.cast::<sift_abi::HostRel>().as_ref(),
                                    opt_slice(bp_gens, ng),
                                    opt_slice_mut(bp_found, ng),
                                    opt_slice_mut(bp_descs, ng),
                                    opt_slice_mut(bp_pids, ng),
                                );
                                #[cfg(feature = "testing")]
                                {
                                    sift_test_check_base_walks += 1;
                                }
                                bp_loaded = true;
                                drop(_mcxt_old_cx);
                            }
                            let mut match_idx: Option<usize> = None;
                            for j in 0..(bp_ngens as usize) {
                                if *bp_gens.add(j) == r.link.src_gen && *bp_found.add(j) {
                                    match_idx = Some(j);
                                    break;
                                }
                            }
                            match match_idx {
                                None => {
                                    let bver = sift_host_derived_check_base_manifest_ver(
                                        dv_info.rel.cast::<sift_abi::HostRel>().as_ref(),
                                    );
                                    if sift_f2_derived::check::missing_base_part_is_corrupt(
                                        bver,
                                        ledger.header.synced_base_manifest_version,
                                    ) {
                                        sift_host_derived_seg_corrupt(
                                            index,
                                            r.link.src_gen,
                                            c"The packed pre-aggregate names a base part that is gone.".as_ptr(),
                                        );
                                    }
                                }
                                Some(j) => {
                                    let (mut bng, mut bdir) = (0u32, ptr::null());
                                    sift_host_derived_check_open_base_dir(
                                        sift_pg_base::pg::held(dv_info.rel.cast::<sift_abi::HostRel>()),
                                        &*bp_descs.add(j),
                                        *bp_pids.add(j),
                                        &mut bng,
                                        &mut bdir,
                                    );
                                    let resumed =
                                        (ledger.resume.src_gen == r.link.src_gen).then_some(ledger.resume.granule);
                                    let synced = ledger.header.synced_base_manifest_version;
                                    if !granules_agree(bng, extent.base_ng, synced, resumed) {
                                        sift_host_derived_seg_corrupt(
                                            index,
                                            r.link.src_gen,
                                            c"The packed pre-aggregate granule count differs from its base part."
                                                .as_ptr(),
                                        );
                                    }
                                    #[cfg(feature = "testing")]
                                    {
                                        sift_test_check_base_dirs += 1;
                                    }
                                    dir = if is_batch_dv && !bdir.is_null() {
                                        let base_g = r.granule - r.slice_offset();
                                        sift_host_derived_dir_offset(bdir.cast(), base_g)
                                    } else {
                                        bdir
                                    };
                                }
                            }
                        }
                        sift_host_derived_check_packed_dv(
                            &*index,
                            r,
                            &mut *part,
                            extent.ngranules,
                            extent.nrows,
                            dir.cast::<sift_abi::ffi::CSiftGranuleDesc>().as_ref(),
                        );
                    }
                }
            } else if kind == SIFT_AM_PROJ {
                sift_host_derived_check_proj_part(&*index, &*proj_layout.cast(), &r.part);
            } else {
                sift_host_derived_check_scope_cow_part(&*index, &mut *part);
            }
            sift_host_derived_check_part_blocks(&mut *part);
            drop(_mcxt_saved);
            MemoryContextReset(part_cx.cast());
        }
        sift_host_free(reps);
        MemoryContextDelete(part_cx.cast());
        if let Some(mut base) = dv_base {
            sift_horizon_read_unguard(base.rel, base_guarded);
            crate::preagg::pdl::derived_bind::sift_derived_base_close(&mut base, ctx.heap.as_ref());
        }
        let scope_base_rows = (totals.ro_compat_flags & SIFT_ROCOMPAT_SCOPE_BASE_ROWS) != 0;
        if !ledger_totals_agree(&ledger, totals.total_rows, totals.total_bytes, scope_base_rows) {
            sift_host_derived_corrupt(index, c"The derived link ledger totals do not agree with its parts.".as_ptr());
        }
        sift_horizon_read_unguard(index, guarded);
    }
}
pub extern "C" fn sift_derived_check(ck: Option<&mut SiftCheck>, indexoid: u32) {
    sift_host_derived_check_run_steps(ck.map_or(ptr::null_mut(), ptr::from_mut).cast(), indexoid, check_storage_cb);
}
