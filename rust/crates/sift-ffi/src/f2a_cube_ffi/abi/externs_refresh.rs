#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use super::*;
use crate::f2a_cube_ffi::{palloc, pfree, set_err};
use crate::r3_core_ffi::memtrack::{
    sift_mem_delete_release, sift_mem_end, sift_mem_init_sub, sift_mem_reset_release,
    sift_mem_shared_pressure, sift_mem_used,
};
use crate::r3_core_ffi::progress_ops::{
    sift_progress_build_count, sift_progress_build_mem, sift_progress_build_phase,
    sift_progress_build_rows, sift_progress_build_unit,
};

#[inline]
pub unsafe fn sift_f2a_rjob_alloc(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let p = unsafe { palloc(core::mem::size_of::<RustRefreshJob>(), true) };
    if p.is_null() {
        return set_err(err, SiftStatus::ErrOom, "rjob palloc failed");
    }
    unsafe { *out = p.cast() };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2a_rjob_get(job: *const c_void, out: *mut SiftRefreshJobSnapC) {
    unsafe { fill_rjob_snap(&*job.cast::<RustRefreshJob>(), &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_rjob_spec_info(job: *const c_void, out: *mut SiftRefreshSpecInfoC) {
    unsafe { fill_refresh_spec_info(&(*job.cast::<RustRefreshJob>()).spec, &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_refresh_spec_info_raw(spec: *const c_void, out: *mut SiftRefreshSpecInfoC) {
    unsafe { fill_refresh_spec_info(&*spec.cast::<SiftScopeBuildSpecC>(), &mut *out) };
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_base_order(job: *mut c_void, base_order: *mut u32) {
    unsafe { (*job.cast::<RustRefreshJob>()).base_order = base_order };
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_changed(job: *mut c_void, changed: *mut i64, nchanged: u32) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        j.changed = changed;
        j.nchanged = nchanged;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_set_plans(job: *mut c_void, plans: *mut SiftKeyPlanC, nplans: u32) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        j.plans = plans;
        j.nplans = nplans;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_sub_granules_ptr(job: *mut c_void) -> *mut u64 {
    unsafe { &raw mut (*job.cast::<RustRefreshJob>()).sub_granules }
}

#[inline]
pub unsafe fn sift_f2a_rjob_add_stats(
    job: *mut c_void,
    exact_g: u64,
    after_part_g: u64,
    after_key_g: u64,
    em_rows: u64,
) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        j.exact_posting_hit_granules += exact_g;
        j.granules_after_part_expand += after_part_g;
        j.granules_after_key_expand += after_key_g;
        j.em_repair_rows += em_rows;
    }
}

#[inline]
pub unsafe fn sift_f2a_rjob_flush_stats(job: *const c_void, stats: *mut c_void) {
    if stats.is_null() {
        return;
    }
    unsafe {
        let j = &*job.cast::<RustRefreshJob>();
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 10;
        a.p[0] = stats;
        a.u[0] = j.exact_posting_hit_granules;
        a.u[1] = j.granules_after_part_expand;
        a.u[2] = j.granules_after_key_expand;
        a.u[3] = j.em_repair_rows;
        f2a_q(6, &mut a);
    }
}

pub unsafe fn sift_f2a_rjob_init_fields(
    job: *mut c_void,
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    sub: *mut SiftScopePairMapC,
    pairs: *const SiftScopePairMapC,
    plans: *mut SiftKeyPlanC,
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
        let j = &mut *job.cast::<RustRefreshJob>();
        j.old = old;
        j.spec = *spec.cast::<SiftScopeBuildSpecC>();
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
    spec: *const c_void,
    keys: *const i64,
    nkeys: u32,
    cost_granules: u64,
    live: u64,
    rebuild_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 15;
    a.n[1] = nkeys;
    a.p[0] = spec.cast_mut();
    a.p[1] = keys.cast_mut().cast();
    a.u[0] = cost_granules;
    a.u[1] = live;
    unsafe { f2a_op_bool(15, a, rebuild_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_refresh_set_dirty_out(spec: *const c_void, keys: *mut i64, nkeys: u32) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *sp.dirty_keys_out = keys;
        *sp.ndirty_keys_out = nkeys;
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_walk_touched(
    pm: *const SiftScopePairMapC,
    src: *const c_void,
    lo: u32,
    hi: u32,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 10;
    a.n[1] = lo;
    a.n[2] = hi;
    a.b[0] = true;
    a.p[0] = pm.cast_mut().cast();
    a.p[1] = src.cast_mut();
    a.p[2] = ctx;
    unsafe { f2a_op(16, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_gran_source_member_mask(
    src: *const c_void,
    members: *const i64,
    nmembers: u32,
    base: u32,
    ng: u32,
    keep: *mut bool,
    has_cb_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 5;
    a.n[1] = nmembers;
    a.n[2] = base;
    a.n[3] = ng;
    a.p[0] = src.cast_mut();
    a.p[1] = members.cast_mut().cast();
    a.p[3] = keep.cast();
    unsafe { f2a_op_bool(12, a, has_cb_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_bld_view(vb: *mut c_void, v: *mut SiftBuildViewC) {
    unsafe { fill_bld_view(&mut *vb.cast::<RustScopeBuild>(), &mut *v) };
}

#[inline]
pub unsafe fn sift_f2a_bld_spec_snap(vspec: *const c_void, out: *mut SiftBuildSpecSnapC) {
    unsafe { fill_spec_snap(&*vspec.cast::<SiftScopeBuildSpecC>(), &mut *out) };
}

pub unsafe fn sift_f2a_bld_alloc_build(
    vspec: *const c_void,
    pm: *mut SiftScopePairMapC,
    budget: u64,
    out_b: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = &*vspec.cast::<SiftScopeBuildSpecC>();
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let st = sift_f2a_allocset_create(
            crate::r3_f2_fm_ffi::sift_r3_current_mcxt(),
            c"scope summary build".as_ptr(),
            &mut cx,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let mut pa = SiftF2aPgArgs::default();
        pa.n[0] = 5;
        pa.p[0] = cx.cast();
        f2a_q(8, &mut pa);
        let out_cx = pa.p[1].cast::<HostMemCtx>();
        let old = sift_f2a_mcxt_switch(cx);
        let b = palloc(core::mem::size_of::<RustScopeBuild>(), true).cast::<RustScopeBuild>();
        sift_f2a_mcxt_switch(old);
        if b.is_null() {
            return set_err(err, SiftStatus::ErrOom, "RustScopeBuild palloc failed");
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
            cx.cast(),
            false,
            br.budget,
        );
        br.mem.parent = spec.envelope;
        let st_cb = crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            cx,
            crate::f2a_cube_ffi::build_time::sift_scope_build_reset_cb,
            b.cast(),
            err,
        );
        if st_cb != SiftStatus::Ok {
            return st_cb;
        }
        for (slot, label) in [
            (&mut br.gran_cx, c"scope summary build granule"),
            (&mut br.run_cx, c"scope summary build run"),
            (&mut br.acc_cx, c"scope summary build keys"),
        ] {
            let st_cx = sift_f2a_allocset_exact_create(cx, label.as_ptr(), slot, err);
            if st_cx != SiftStatus::Ok {
                return st_cx;
            }
        }
        *out_b = b.cast();
        SiftStatus::Ok
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_register_run_cb(vb: *mut c_void) {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        let mut eb = SiftErrBuf::zeroed();
        let _ = crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            b.run_cx,
            crate::f2a_cube_ffi::build_time::sift_scope_build_run_reset_cb,
            vb,
            &mut eb,
        );
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_register_key_cb(vb: *mut c_void, key_cx: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        let _ = crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            key_cx,
            crate::f2a_cube_ffi::build_time::sift_sbld_key_reset_cb,
            vb,
            &mut eb,
        );
    }
}

pub unsafe fn sift_f2a_bld_run_init_pg(vb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        let st = b.key_index.init(b.acc_cx, 128, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 2;
        a.p[0] = b.acc_cx.cast();
        a.p[1] = c"scope summary build excluded rows"
            .as_ptr()
            .cast_mut()
            .cast();
        a.u[0] = core::mem::size_of::<KeyExclAccC>() as u64;
        let st2 = f2a_op(10, &mut a, err);
        if st2 == SiftStatus::Ok {
            b.excl_cx = a.p[2].cast();
        }
        st2
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_key_index_insert(
    vb: *mut c_void,
    ord: u32,
    idx_io: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        b.key_index
            .insert(b.acc_cx, ord, &mut *idx_io, &mut *found_out, err)
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_key_index_set_idx(vb: *mut c_void, ord: u32, idx: u32) {
    unsafe { (*vb.cast::<RustScopeBuild>()).key_index.set_idx(ord, idx) };
}

#[inline]
pub unsafe fn sift_f2a_bld_mem_used(vb: *mut c_void) -> usize {
    unsafe { sift_mem_used(&raw mut (*vb.cast::<RustScopeBuild>()).mem) }
}

#[inline]
pub unsafe fn sift_f2a_bld_env_info(
    vb: *const c_void,
    used_out: *mut usize,
    budget_out: *mut usize,
    soft_out: *mut usize,
) -> bool {
    unsafe {
        let env = (*vb.cast::<RustScopeBuild>()).spec.envelope;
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
pub unsafe fn sift_f2a_bld_mem_pressure_ok(vb: *const c_void) -> bool {
    unsafe { sift_mem_shared_pressure(&raw const (*vb.cast::<RustScopeBuild>()).mem) == 0 }
}

#[inline]
pub unsafe fn sift_f2a_bld_mem_end(vb: *mut c_void) {
    unsafe { sift_mem_end(&raw mut (*vb.cast::<RustScopeBuild>()).mem) };
}

#[inline]
pub unsafe fn sift_f2a_bld_progress_mem(used: u64, budget: u64, spills: u64) {
    sift_progress_build_mem(used, budget, spills);
}

#[inline]
pub unsafe fn sift_f2a_bld_progress_phase(phase: *const c_char, total: u64) {
    unsafe { sift_progress_build_phase(phase, total) };
}

#[inline]
pub unsafe fn sift_f2a_bld_progress_rows(rows: u64) {
    sift_progress_build_rows(rows as u32);
}

#[inline]
pub unsafe fn sift_f2a_bld_progress_unit() {
    sift_progress_build_unit();
}

#[inline]
pub unsafe fn sift_f2a_bld_colz_available(alg: i32) -> bool {
    crate::r3_col_ffi::compress::sift_colz_available(alg)
}

#[inline]
pub unsafe fn sift_f2a_bld_colz_decompress(
    alg: i32,
    src: *const c_char,
    slen: usize,
    dst: *mut c_char,
    dlen: usize,
) -> bool {
    unsafe {
        crate::r3_col_ffi::compress::sift_colz_decompress(alg, src.cast(), slen, dst.cast(), dlen)
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_scope_pool_inline_limit() -> u64 {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    unsafe { f2a_q(8, &mut a) };
    a.u[0]
}

#[inline]
pub unsafe fn sift_f2a_bld_base_bins_of(
    bin_meas: SiftMeasMaskC,
    bin_cut: *const [f64; 2],
    maps: *const c_void,
    out: *mut SiftScopeBaseBinsC,
) {
    unsafe {
        crate::flip3_f2_storage::cube_meas_ffi::sift_scope_base_bins_of(
            crate::flip3_f2_storage::cube_meas_ffi::CMeasMask { w: bin_meas.w },
            bin_cut,
            maps.cast(),
            out.cast(),
        );
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_stats_copy(vb: *const c_void, stats: *mut c_void) {
    if stats.is_null() {
        return;
    }
    unsafe {
        let b = &*vb.cast::<RustScopeBuild>();
        (*stats.cast::<SiftScopeBuildStatsBaseC>()).core = b.stats_core;
        let mut a = SiftF2aPgArgs::default();
        a.n[0] = 11;
        a.p[0] = stats;
        a.u[0] = b.testing_before_evict as u64;
        f2a_q(6, &mut a);
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_before_evict(vb: *mut c_void, live: usize) {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        b.testing_before_evict = b.testing_before_evict.max(live);
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_fanout_folds(add: u64) {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 5;
    a.u[0] = add;
    unsafe { f2a_q(6, &mut a) };
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_memberships(vb: *mut c_void, row_total: u64, spilled: bool) {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        b.memberships += row_total;
        if spilled {
            b.membership_spills += 1;
            let mut a = SiftF2aPgArgs::default();
            a.n[0] = 6;
            a.u[0] = 1;
            f2a_q(6, &mut a);
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_dir_hash(vb: *mut c_void, e: *const SiftScopeL0SliceEntryC) {
    #[cfg(feature = "testing")]
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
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
pub unsafe fn sift_f2a_bld_testing_log_fanout(vb: *const c_void, l0_nentries: u32) {
    #[cfg(feature = "testing")]
    {
        if l0_nentries == 0 {
            return;
        }
        unsafe {
            let b = &*vb.cast::<RustScopeBuild>();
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
            let mut a = SiftF2aPgArgs::default();
            a.n[0] = 0;
            a.p[0] = msg.as_ptr().cast_mut().cast();
            f2a_q(6, &mut a);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (vb, l0_nentries);
}

#[inline]
pub unsafe fn sift_f2a_bld_source_active(
    vb: *const c_void,
    active_gen: *mut u64,
    active_part_id: *mut u64,
    has_source: *mut bool,
    has_write_owners: *mut bool,
) {
    unsafe {
        let src = (*vb.cast::<RustScopeBuild>()).spec.source;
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
    src: *const c_void,
    gidx: u32,
    ring: u32,
    max: u32,
    out: *mut SiftScopeTailC,
    nt_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 4;
    a.n[1] = gidx;
    a.n[3] = ring;
    a.n[4] = max;
    a.p[0] = src.cast_mut();
    a.p[1] = out.cast();
    unsafe { f2a_op_u32(12, a, 2, nt_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_bld_src_has_preagg(src: *const c_void) -> bool {
    unsafe { !(*src.cast::<SiftScopeGranSourceC>()).part_preagg.is_null() }
}

unsafe extern "C" fn f2a_cmp_u32(a: *const c_void, b: *const c_void) -> i32 {
    let va = unsafe { *a.cast::<u32>() };
    let vb = unsafe { *b.cast::<u32>() };
    if va < vb {
        -1
    } else if va > vb {
        1
    } else {
        0
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_cmp_u32_cb() -> Option<SiftSortCmpFn> {
    Some(f2a_cmp_u32)
}

#[inline]
pub unsafe fn sift_f2a_bld_coalesced_cmp_cb() -> Option<SiftSortCmpFn> {
    Some(crate::f2a_cube_ffi::build_end::sift_rs_f2a_sbld_coalesced_cmp)
}

#[inline]
pub unsafe fn sift_f2a_bld_zero_time_runs(vb: *mut c_void) {
    unsafe {
        let b = &mut *vb.cast::<RustScopeBuild>();
        ptr::write_bytes(&raw mut b.end_work.time_order, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_cubes, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_directory, 0, 1);
        ptr::write_bytes(&raw mut b.end_work.time_block, 0, 1);
    }
}
