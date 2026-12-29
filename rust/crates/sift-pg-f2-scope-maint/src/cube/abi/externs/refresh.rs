#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use crate::cube::abi::*;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::palloc;
use crate::host::{
    sift_mem_end, sift_mem_init_sub, sift_mem_shared_pressure, sift_mem_used,
    sift_progress_build_mem, sift_progress_build_phase, sift_progress_build_rows,
    sift_progress_build_unit,
};

#[inline]
pub unsafe fn sift_f2a_rjob_alloc(
    out: &mut *mut crate::cube::abi::RustRefreshJob,
) -> Result<(), sift_host::SiftError> {
    let p = unsafe { palloc(core::mem::size_of::<RustRefreshJob>(), true) };
    if p.is_null() {
        return Err(crate::err_of(SiftStatus::ErrOom, "rjob palloc failed"));
    }
    *out = p.cast();
    Ok(())
}

#[inline]
pub unsafe fn sift_f2a_rjob_get(job: *const RustRefreshJob, out: *mut SiftRefreshJobSnapC) {
    unsafe { fill_rjob_snap(&*job, &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_rjob_spec_info(job: *const RustRefreshJob, out: *mut SiftRefreshSpecInfoC) {
    unsafe { fill_refresh_spec_info(&(*job).spec, &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_refresh_spec_info_raw(
    spec: *const SiftScopeBuildSpecC,
    out: *mut SiftRefreshSpecInfoC,
) {
    unsafe { fill_refresh_spec_info(&*spec, &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_base_order(job: *mut RustRefreshJob, base_order: *mut u32) {
    unsafe { (*job).base_order = base_order };
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_changed(
    job: *mut RustRefreshJob,
    changed: *mut i64,
    nchanged: u32,
) {
    unsafe {
        let j = &mut *job;
        j.changed = changed;
        j.nchanged = nchanged;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_plans(
    job: *mut RustRefreshJob,
    plans: *mut SiftCubeKeyPlanC,
    nplans: u32,
) {
    unsafe {
        let j = &mut *job;
        j.plans = plans;
        j.nplans = nplans;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_sub_granules_ptr(job: *mut RustRefreshJob) -> *mut u64 {
    unsafe { &raw mut (*job).sub_granules }
}

#[inline]
pub unsafe fn sift_f2a_rjob_add_stats(
    job: *mut RustRefreshJob,
    exact_g: u64,
    after_part_g: u64,
    after_key_g: u64,
    em_rows: u64,
) {
    unsafe {
        let j = &mut *job;
        j.exact_posting_hit_granules += exact_g;
        j.granules_after_part_expand += after_part_g;
        j.granules_after_key_expand += after_key_g;
        j.em_repair_rows += em_rows;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_flush_stats(
    job: *const RustRefreshJob,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    if stats.is_null() {
        return;
    }
    #[cfg(feature = "testing")]
    unsafe {
        let j = &*job;
        let st = &mut *stats.cast::<crate::scope::store::stats_test::CScopeBuildStatsIn>();
        st.exact_posting_hit_granules += j.exact_posting_hit_granules;
        st.granules_after_part_expand += j.granules_after_part_expand;
        st.granules_after_key_expand += j.granules_after_key_expand;
        st.em_repair_rows += j.em_repair_rows;
    }
    #[cfg(not(feature = "testing"))]
    let _ = job;
}

pub unsafe fn sift_f2a_rjob_init_fields(
    job: *mut RustRefreshJob,
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    sub: *mut SiftScopePairMapC,
    pairs: *const SiftScopePairMapC,
    plans: *mut SiftCubeKeyPlanC,
    nplans: u32,
    parts: *mut SiftScopePartMapEntryC,
    part_ids: *mut u64,
    part_phys_first: *mut u32,
    dirty_part_ids: *mut u64,
    ndirty_part_ids: u32,
    nparts: u32,
    total_granules: u32,
    max_part_gen: u64,
    all_lo: u32,
    all_hi: u32,
    pass: *const u32,
    npass: u32,
    retired_gens: *const u64,
    nretired_gens: u32,
) {
    unsafe {
        let j = &mut *job;
        j.old = old;
        j.spec = *spec;
        j.sub = sub;
        j.pairs = pairs;
        j.plans = plans;
        j.nplans = nplans;
        j.parts = parts;
        j.part_ids = part_ids;
        j.part_phys_first = part_phys_first;
        j.dirty_part_ids = dirty_part_ids;
        j.ndirty_part_ids = ndirty_part_ids;
        j.nparts = nparts;
        j.total_granules = total_granules;
        j.max_part_gen = max_part_gen;
        j.all_lo = all_lo;
        j.all_hi = all_hi;
        j.pass = pass;
        j.npass = npass;
        j.retired_gens = retired_gens;
        j.nretired_gens = nretired_gens;
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_rebuild_cost(
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    keys: *const i64,
    nkeys: u32,
    cost_granules: u64,
    live: u64,
    rebuild_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        unsafe {
            {
                let status = cube::sift_pg_cube_rebuild_cost(
                    spec.cast_mut().cast(),
                    keys.cast_mut().cast(),
                    cost_granules,
                    live,
                    nkeys,
                    &raw mut a_flag0,
                    err,
                );
                if status == sift_abi::SiftStatus::Ok {
                    *rebuild_out = a_flag0;
                }
                status
            }
        }
    })
}

#[inline]
pub unsafe fn sift_f2a_refresh_set_dirty_out(
    spec: *const SiftScopeBuildSpecC,
    keys: *mut i64,
    nkeys: u32,
) {
    unsafe {
        let sp = &*spec;
        *sp.dirty_keys_out = keys;
        *sp.ndirty_keys_out = nkeys;
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_walk_touched(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_pck2_walk_touched(
            pm.cast_mut().cast(),
            src.cast_mut().cast(),
            ctx,
            lo,
            hi,
            true,
            err,
        )
    })
}

#[inline]
pub unsafe fn sift_f2a_gran_source_member_mask(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    members: *const i64,
    nmembers: u32,
    base: u32,
    ng: u32,
    keep: *mut bool,
    has_cb_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        unsafe {
            {
                let status = cube::sift_pg_cube_memory_context_switch_to_12_5(
                    src.cast_mut().cast(),
                    members.cast_mut().cast(),
                    core::ptr::null_mut(),
                    keep.cast(),
                    nmembers,
                    base,
                    ng,
                    &raw mut a_flag0,
                    err,
                );
                if status == sift_abi::SiftStatus::Ok {
                    *has_cb_out = a_flag0;
                }
                status
            }
        }
    })
}

#[inline]
pub unsafe fn sift_f2a_bld_view(vb: *mut RustScopeBuild, v: *mut SiftBuildViewC) {
    unsafe { fill_bld_view(&mut *vb, &mut *v) };
}

#[inline]
pub unsafe fn sift_f2a_bld_spec_snap(
    vspec: *const SiftScopeBuildSpecC,
    out: *mut SiftBuildSpecSnapC,
) {
    unsafe { fill_spec_snap(&*vspec, &mut *out) };
}

pub unsafe fn sift_f2a_bld_alloc_build(
    vspec: *const SiftScopeBuildSpecC,
    pm: *mut SiftScopePairMapC,
    budget: u64,
    out_b: *mut *mut crate::cube::abi::RustScopeBuild,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = &*vspec;
        let mut cx = ptr::null_mut();
        sift_f2a_allocset_create(
            crate::host::sift_r3_current_mcxt(),
            c"scope summary build".as_ptr(),
            &mut cx,
        )?;
        let mut pa_ptr1 = core::ptr::null_mut();
        cube_reads::sift_pg_cube_read_memory_context_get_parent(cx.cast(), &raw mut pa_ptr1);
        let out_cx = pa_ptr1.cast::<HostMemCtx>();
        let old = sift_f2a_mcxt_switch(cx);
        let b = palloc(core::mem::size_of::<RustScopeBuild>(), true).cast::<RustScopeBuild>();
        sift_f2a_mcxt_switch(old);
        if b.is_null() {
            return Err(crate::err_of(
                SiftStatus::ErrOom,
                "RustScopeBuild palloc failed",
            ));
        }
        let br = &mut *b;
        br.mcxt = cx;
        br.out_cx = out_cx;
        br.spec = *spec;
        br.pm = pm;
        br.budget = budget as usize;
        sift_mem_init_sub(
            &raw mut br.mem,
            c"scope_build".as_ptr(),
            cx,
            false,
            br.budget,
        );
        br.mem.parent = spec.envelope;
        crate::call_host_ptr(|err| {
            crate::host::sift_host_mcxt_register_cb(
                cx,
                crate::f2::cube::build_time::sift_scope_build_reset_cb,
                b.cast(),
                err,
            )
        })?;
        for (slot, label) in [
            (&mut br.gran_cx, c"scope summary build granule"),
            (&mut br.run_cx, c"scope summary build run"),
            (&mut br.acc_cx, c"scope summary build keys"),
        ] {
            sift_f2a_allocset_exact_create(cx, label.as_ptr(), slot)?;
        }
        *out_b = b;
        Ok(())
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_register_run_cb(vb: *mut crate::cube::abi::RustScopeBuild) {
    unsafe {
        let b = &mut *vb;
        let mut eb = SiftErrBuf::default();
        let _ = crate::host::sift_host_mcxt_register_cb(
            b.run_cx,
            crate::f2::cube::build_time::sift_scope_build_run_reset_cb,
            vb.cast(),
            &mut eb,
        );
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_register_key_cb(
    vb: *mut crate::cube::abi::RustScopeBuild,
    key_cx: *mut HostMemCtx,
) {
    let mut eb = SiftErrBuf::default();
    unsafe {
        let _ = crate::host::sift_host_mcxt_register_cb(
            key_cx,
            crate::f2::cube::build_time::sift_sbld_key_reset_cb,
            vb.cast(),
            &mut eb,
        );
    }
}

pub unsafe fn sift_f2a_bld_run_init_pg(
    vb: *mut RustScopeBuild,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let b = &mut *vb;
        let st = b.key_index.init(b.acc_cx, 128, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut a_ptr2: *mut u8 = core::ptr::null_mut();
        let st2 = cube::sift_pg_cube_slab_context_create(
            b.acc_cx.cast(),
            c"scope summary build excluded rows"
                .as_ptr()
                .cast_mut()
                .cast(),
            (&raw mut a_ptr2).cast(),
            core::mem::size_of::<KeyExclAccC>() as u64,
            err,
        );
        if st2 == SiftStatus::Ok {
            b.excl_cx = a_ptr2.cast();
        }
        st2
    })
}

#[inline]
pub unsafe fn sift_f2a_bld_key_index_insert(
    vb: *mut RustScopeBuild,
    ord: u32,
    idx_io: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let b = &mut *vb;
        b.key_index
            .insert(b.acc_cx, ord, &mut *idx_io, &mut *found_out, err)
    })
}

#[inline]
pub unsafe fn sift_f2a_bld_mem_used(vb: *mut RustScopeBuild) -> usize {
    unsafe { sift_mem_used(&raw mut (*vb).mem) }
}

#[inline]
pub unsafe fn sift_f2a_bld_env_info(
    vb: *const RustScopeBuild,
    used_out: &mut usize,
    budget_out: &mut usize,
    soft_out: &mut usize,
) -> bool {
    unsafe {
        let env = (*vb).spec.envelope;
        if env.is_null() {
            return false;
        }
        *used_out = sift_mem_used(env);
        *budget_out = (*env).budget;
        *soft_out = (*env).soft_limit;
        true
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_mem_pressure_ok(vb: *const RustScopeBuild) -> bool {
    unsafe { sift_mem_shared_pressure(&raw const (*vb).mem) == 0 }
}

#[inline]
pub unsafe fn sift_f2a_bld_mem_end(vb: *mut RustScopeBuild) {
    unsafe { sift_mem_end(&raw mut (*vb).mem) };
}

#[inline]
pub fn sift_f2a_bld_progress_mem(used: u64, budget: u64, spills: u64) {
    sift_progress_build_mem(used, budget, spills);
}

#[inline]
pub unsafe fn sift_f2a_bld_progress_phase(phase: *const c_char, total: u64) {
    unsafe { sift_progress_build_phase(phase, total) };
}

#[inline]
pub fn sift_f2a_bld_progress_rows(rows: u64) {
    sift_progress_build_rows(rows as u32);
}

#[inline]
pub fn sift_f2a_bld_progress_unit() {
    sift_progress_build_unit();
}

#[inline]
pub fn sift_f2a_bld_colz_available(alg: i32) -> bool {
    crate::host::sift_colz_available(alg)
}

#[inline]
pub unsafe fn sift_f2a_bld_colz_decompress(
    alg: i32,
    src: *const c_char,
    slen: usize,
    dst: *mut c_char,
    dlen: usize,
) -> bool {
    unsafe { crate::host::sift_colz_decompress(alg, src.cast(), slen, dst.cast(), dlen) }
}

#[inline]
pub unsafe fn sift_f2a_bld_scope_pool_inline_limit() -> u64 {
    let mut a_value0: u64 = Default::default();
    unsafe { cube_reads::sift_pg_cube_read_limit(&raw mut a_value0) };
    a_value0
}

#[inline]
pub unsafe fn sift_f2a_bld_base_bins_of(
    bin_meas: SiftMeasMaskC,
    bin_cut: *const [f64; 2],
    maps: *const c_void,
    out: *mut SiftScopeBaseBinsC,
) {
    unsafe {
        crate::host::sift_scope_base_bins_of(
            crate::shared::CMeasMask { w: bin_meas.w },
            bin_cut,
            maps.cast(),
            out.cast(),
        );
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_stats_copy(
    vb: *const RustScopeBuild,
    stats: *mut sift_abi::HostScopeBuildStats,
) {
    if stats.is_null() {
        return;
    }
    unsafe {
        let b = &*vb;
        (*stats.cast::<SiftScopeBuildStatsBaseC>()).core = b.stats_core;
        #[cfg(feature = "testing")]
        {
            let st = &mut *stats.cast::<crate::scope::store::stats_test::CScopeBuildStatsIn>();
            st.before_evict = st.before_evict.max(b.testing_before_evict as u64);
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_before_evict(vb: *mut RustScopeBuild, live: usize) {
    unsafe {
        let b = &mut *vb;
        b.testing_before_evict = b.testing_before_evict.max(live);
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_fanout_folds(add: u64) {
    #[cfg(feature = "testing")]
    unsafe {
        (*crate::f2::cube::opt_stream::sift_f2_scope_opt_stats.as_ptr()).fanout_folds += add as i64;
    }
    #[cfg(not(feature = "testing"))]
    let _ = add;
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_memberships(
    vb: *mut RustScopeBuild,
    row_total: u64,
    spilled: bool,
) {
    unsafe {
        let b = &mut *vb;
        b.memberships += row_total;
        if spilled {
            b.membership_spills += 1;
            #[cfg(feature = "testing")]
            {
                (*crate::f2::cube::opt_stream::sift_f2_scope_opt_stats.as_ptr())
                    .membership_spills += 1;
            }
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_dir_hash(
    vb: *mut crate::cube::abi::RustScopeBuild,
    e: *const SiftScopeL0SliceEntryC,
) {
    #[cfg(feature = "testing")]
    unsafe {
        let b = &mut *vb;
        b.directory_hash = hash_bytes_extended(
            e.cast(),
            core::mem::size_of::<SiftScopeL0SliceEntryC>() as core::ffi::c_int,
            b.directory_hash,
        );
    }
    #[cfg(not(feature = "testing"))]
    let _ = (vb, e);
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_log_fanout(
    vb: *const crate::cube::abi::RustScopeBuild,
    l0_nentries: u32,
) {
    #[cfg(feature = "testing")]
    {
        if l0_nentries == 0 {
            return;
        }
        unsafe {
            let b = &*vb;
            let msg = format!(
                "scope fanout pid={} granules={} decodes={} runs={} slices={} memberships={} spills={} scratch={} hash={}\0",
                MyProcPid,
                b.stats_core[3],
                b.stats_core[7],
                b.stats_core[13],
                l0_nentries,
                b.memberships,
                b.membership_spills,
                b.gran_peak,
                b.directory_hash
            );
            cube_reads::sift_pg_cube_read_debug(msg.as_ptr().cast_mut().cast());
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (vb, l0_nentries);
}

#[inline]
pub unsafe fn sift_f2a_bld_source_active(
    vb: *const RustScopeBuild,
    active_gen: &mut u64,
    active_part_id: &mut u64,
    has_source: &mut bool,
    has_write_owners: &mut bool,
) {
    unsafe {
        let src = (*vb).spec.source;
        *has_source = !src.is_null();
        *has_write_owners = !src.is_null() && !(*src).write_owners.is_null();
        *active_gen = if src.is_null() { 0 } else { (*src).active_gen };
        *active_part_id = if src.is_null() {
            0
        } else {
            (*src).active_part_id
        };
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_src_tail_ring(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    ring: u32,
    max: u32,
    out: *mut SiftScopeTailC,
    nt_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_number2: u32 = 0;
        unsafe {
            {
                let status = cube::sift_pg_cube_memory_context_switch_to_12_4(
                    src.cast_mut().cast(),
                    out.cast(),
                    Default::default(),
                    gidx,
                    &raw mut a_number2,
                    ring,
                    max,
                    err,
                );
                if status == sift_abi::SiftStatus::Ok {
                    *nt_out = a_number2;
                } else {
                    *nt_out = 0;
                }
                status
            }
        }
    })
}

#[inline]
pub unsafe fn sift_f2a_bld_src_has_preagg(src: *const SiftScopeGranSourceC) -> bool {
    unsafe { !(*src).part_preagg.is_null() }
}

unsafe extern "C" fn f2a_cmp_u32(a: *const c_void, b: *const c_void) -> i32 {
    let (va, vb) = unsafe { (*a.cast::<u32>(), *b.cast::<u32>()) };
    if va < vb {
        -1
    } else if va > vb {
        1
    } else {
        0
    }
}

#[inline]
pub fn sift_f2a_bld_cmp_u32_cb() -> Option<SiftSortCmpFn> {
    Some(f2a_cmp_u32)
}

#[inline]
pub fn sift_f2a_bld_coalesced_cmp_cb() -> Option<SiftSortCmpFn> {
    Some(crate::f2::cube::build_end::sift_rs_f2a_sbld_coalesced_cmp)
}

#[inline]
pub unsafe fn sift_f2a_bld_zero_time_runs(vb: *mut RustScopeBuild) {
    unsafe {
        let b = &mut *vb;
        ptr::write_bytes(&raw mut b.end_work.time_order, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_cubes, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_directory, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_block, 0, 1);
    }
}
