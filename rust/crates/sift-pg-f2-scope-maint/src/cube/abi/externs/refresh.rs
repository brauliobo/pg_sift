#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;
use sift_pg_base::pg::{McxtOps, McxtRef, xact};

use crate::cube::abi::*;
use crate::f2::cube::abi::pg::cube_reads;
use crate::host::{
    sift_mem_end, sift_mem_init_sub, sift_mem_shared_pressure, sift_mem_used, sift_progress_build_phase,
    sift_progress_build_rows,
};

#[inline]
pub unsafe fn sift_f2a_rjob_spec_info(job: &RustRefreshJob<'_>, out: &mut SiftRefreshSpecInfoC) {
    fill_refresh_spec_info(&(&*job).spec, &mut *out);
}
#[inline]
pub unsafe fn sift_f2a_refresh_spec_info_raw(spec: &SiftScopeBuildSpecC, out: &mut SiftRefreshSpecInfoC) {
    fill_refresh_spec_info(&*spec, &mut *out);
}
#[inline]
pub unsafe fn sift_f2a_rjob_flush_stats(
    job: &RustRefreshJob<'_>,
    stats: Option<&mut crate::cube::abi::direct_orch::BuildStats>,
) {
    let Some(st) = stats else { return };
    #[cfg(feature = "testing")]
    {
        let j = job;

        st.exact_posting_hit_granules += j.exact_posting_hit_granules;
        st.granules_after_part_expand += j.granules_after_part_expand;
        st.granules_after_key_expand += j.granules_after_key_expand;
        st.em_repair_rows += j.em_repair_rows;
    }
    #[cfg(not(feature = "testing"))]
    let _ = (job, st);
}

#[inline]
pub unsafe fn sift_f2a_refresh_rebuild_cost(
    spec: &crate::cube::abi::SiftScopeBuildSpecC,
    keys: &[i64],
    nkeys: u32,
    cost_granules: u64,
    live: u64,
    rebuild_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sp = &*spec;
        *rebuild_out = if sp.rebuild_cost.is_null() {
            false
        } else {
            let f: unsafe extern "C" fn(*mut u8, *const i64, u32, u64, u64) -> bool =
                crate::cast_fn_ptr(sp.rebuild_cost);
            sift_pg_base::pg::pg_try_call(|| f(sp.rebuild_arg.cast(), keys.as_ptr(), nkeys, cost_granules, live))?
        };
        Ok(())
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_set_dirty_out(spec: &SiftScopeBuildSpecC, keys: &[i64]) {
    unsafe {
        let sp = &*spec;
        let pg_keys = crate::cube::palloc(keys.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        sift_pg_base::guard::write_slice(pg_keys, keys);
        *sp.dirty_keys_out = pg_keys;
        *sp.ndirty_keys_out = keys.len() as u32;
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_spec_snap(vspec: &SiftScopeBuildSpecC, out: &mut SiftBuildSpecSnapC) {
    fill_spec_snap(&*vspec, &mut *out);
}

pub unsafe fn sift_f2a_bld_alloc_build(
    vspec: &SiftScopeBuildSpecC,
    pm: &SiftScopePairMapC,
    budget: u64,
) -> Result<core::ptr::NonNull<RustScopeBuild>, sift_host::SiftError> {
    unsafe {
        let spec = &*vspec;
        let mut cx = ptr::null_mut();
        sift_f2a_allocset_create(sift_pg_base::pg::context(xact::current_context()), c"scope summary build", &mut cx)?;
        let out_cx = crate::host::pg_mcxt_parent(cx);
        let b = sift_pg_base::pg::alloc_typed_in::<RustScopeBuild>(cx, 1, true)?;
        let work = sift_pg_base::pg::alloc_typed_in::<RustEndWork>(cx, 1, true)?;
        (&raw mut (*b).end_work).write(core::ptr::NonNull::from(&mut *work));
        let br = &mut *b;
        br.mcxt = cx;
        br.out_cx = out_cx;
        br.spec = *spec;
        br.pm = pm;
        br.budget = budget as usize;
        sift_mem_init_sub(&raw mut br.mem, c"scope_build".as_ptr(), cx, false, br.budget);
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
            sift_f2a_allocset_exact_create(sift_pg_base::pg::context(cx), label.as_ptr(), slot)?;
        }
        Ok(core::ptr::NonNull::from(br))
    }
}

/// Releases what the run took when its context goes.
#[inline]
pub unsafe fn sift_f2a_bld_register_run_cb(vb: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        McxtRef::from_raw(vb.run_cx)
            .on_reset(crate::f2::cube::build_time::sift_scope_build_run_reset_cb, ptr::from_mut(vb).cast())
    }
}
/// Releases what a key took when its context is reset.
#[inline]
pub unsafe fn sift_f2a_bld_register_key_cb(
    vb: &RustScopeBuild,
    key_cx: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        McxtRef::from_raw(key_cx.as_ptr())
            .on_reset(crate::f2::cube::build_time::sift_sbld_key_reset_cb, vb.end_work.as_ptr().cast())
    }
}

pub unsafe fn sift_f2a_bld_run_init_pg(b: &mut RustScopeBuild) -> Result<(), sift_host::SiftError> {
    unsafe {
        b.key_index.init(b.acc_cx, 128)?;
        b.excl_cx = sift_pg_base::pg::pg_try_call(|| {
            SlabContextCreate(
                b.acc_cx,
                c"scope summary build excluded rows".as_ptr(),
                sift_pg_base::abi::consts::SIFT_MEM_EXACT_BLOCK,
                core::mem::size_of::<KeyExclAccC>(),
            )
        })?;
        Ok(())
    }
}

pub unsafe fn sift_f2a_bld_mem_used(b: &mut RustScopeBuild) -> usize {
    unsafe { sift_mem_used(&mut b.mem) }
}
#[inline]
pub unsafe fn sift_f2a_bld_env_info(b: &RustScopeBuild) -> Option<(usize, usize, usize)> {
    let env = b.spec.envelope;
    if env.is_null() {
        return None;
    }
    unsafe { Some((sift_mem_used(env), (*env).budget, (*env).soft_limit)) }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_bld_mem_pressure_ok(vb: *const RustScopeBuild) -> bool => sift_mem_shared_pressure(ptr::from_ref(&(&*vb).mem)) == 0;
}
#[inline]
pub unsafe fn sift_f2a_bld_mem_end(b: &mut RustScopeBuild) {
    unsafe {
        sift_mem_end(&mut b.mem);
    }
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
pub unsafe fn sift_f2a_bld_scope_pool_inline_limit() -> u64 {
    unsafe {
        let mut a_value0: u64 = Default::default();
        cube_reads::sift_pg_cube_read_limit(&raw mut a_value0);
        a_value0
    }
}
#[inline]
pub unsafe fn sift_f2a_bld_base_bins_of(
    bin_meas: SiftMeasMaskC,
    spec: &SiftBuildSpecSnapC,
    out: &mut SiftScopeBaseBinsC,
) {
    unsafe {
        ptr::from_mut(out).cast::<sift_pg_f2_storage::storage::cube::meas::CBaseBins>().write(
            crate::host::sift_scope_base_bins_of(
                crate::shared::CMeasMask { w: bin_meas.w },
                spec.bin_cut_ptr.cast::<[[f64; 2]; sift_f2_cube::SIFT_SCOPE_MEAS_CAP as usize]>().as_ref(),
                spec.map_meas.cast::<sift_pg_f2_storage::storage::cube::meas::CMapMeasures>().as_ref(),
            ),
        );
    }
}
#[inline]
pub unsafe fn sift_f2a_bld_stats_copy(
    vb: &RustScopeBuild,
    stats: Option<&mut crate::cube::abi::direct_orch::BuildStats>,
) {
    let Some(st) = stats else { return };
    unsafe {
        let b = &*vb;
        (*core::ptr::from_mut(st).cast::<SiftScopeBuildStatsBaseC>()).core = b.stats_core;
        #[cfg(feature = "testing")]
        {
            st.before_evict = st.before_evict.max(b.testing_before_evict as u64);
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_bld_testing_fanout_folds(add: u64) {
    {
        #[cfg(feature = "testing")]
        unsafe {
            (*crate::f2::cube::opt_stream::sift_f2_scope_opt_stats.as_ptr()).fanout_folds += add as i64;
        }
        #[cfg(not(feature = "testing"))]
        let _ = add;
    }
}
#[inline]
pub fn sift_f2a_bld_testing_member_spill() {
    #[cfg(feature = "testing")]
    unsafe {
        (*crate::f2::cube::opt_stream::sift_f2_scope_opt_stats.as_ptr()).membership_spills += 1;
    }
}
#[inline]
pub unsafe fn sift_f2a_bld_source_active(
    vb: &RustScopeBuild,
    active_gen: &mut u64,
    active_part_id: &mut u64,
    has_source: &mut bool,
    has_write_owners: &mut bool,
) {
    unsafe {
        let src = vb.spec.source;
        *has_source = !src.is_null();
        *has_write_owners = !src.is_null() && (*src).has_owners;
        *active_gen = if src.is_null() { 0 } else { (&*src).active_gen };
        *active_part_id = if src.is_null() { 0 } else { (&*src).active_part_id };
    }
}

#[inline]
pub fn sift_f2a_bld_zero_time_runs(work: &mut RustEndWork) {
    work.time_order = sift_pg_base::zero::FromZeros::new_zeroed();
    work.time_cubes = sift_pg_base::zero::FromZeros::new_zeroed();
    work.time_directory = sift_pg_base::zero::FromZeros::new_zeroed();
    work.time_block = sift_pg_base::zero::FromZeros::new_zeroed();
}
