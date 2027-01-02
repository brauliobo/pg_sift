#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use crate::cube::out::ScopeOut;
#[inline]
pub fn sift_f2a_mpost_close_files(a: &mut SiftMpostAccC) {
    unsafe { super::cube_bld::close_sort_files(&mut *((&raw mut (*a).recs).cast())) };
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_mpost_write_v2() -> bool => sift_format_version >= core::ffi::c_int::from(sift_abi::format::SIFT_F2_FMT_2_4);
}
#[inline]
pub fn sift_f2a_mpost_stat_add(postings: u64, slices: u64) {
    {
        #[cfg(feature = "testing")]
        unsafe {
            sift_preagg_refresh_stats[10] += postings as i64;
            sift_preagg_refresh_stats[11] += slices as i64;
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = (postings, slices);
        }
    }
}
#[inline]
pub fn sift_f2a_mpost_map_gidx(msrc: &SiftScopeMergeSrcC, gidx: u32) -> u32 {
    unsafe {
        let m = &*msrc;
        sift_f2a_src_map_gidx(
            sift_pg_base::guard::opt_slice(m.part_gidx_map.cast(), m.npart_gidx_map as usize),
            m.gidx_shift,
            gidx,
        )
    }
}
#[inline]
pub(in crate::cube) fn sift_f2a_pck2_probe_write(
    pm: &SiftScopePairMapC,
    out: &mut dyn ScopeOut,
    handled_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if let Some(pr) = probe_of(pm)
            && let Some(f) = pr.write_pck2
        {
            *handled_out = true;
            f(pr.arg, out)?;
        } else {
            *handled_out = false;
        }
        Ok(())
    }
}
#[inline]
pub fn sift_f2a_em_test_note_slot_cache_hit() {
    {
        #[cfg(feature = "testing")]
        unsafe {
            (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr()).em_slot_cache_hits += 1;
        }
    }
}
#[inline]
pub fn sift_f2a_em_default_pool_limit() -> u64 {
    // SAFETY: `temp_file_limit` is a PostgreSQL GUC global; `sift_mem_par_budget` is safe.
    unsafe {
        if sift_pg_sys::pg::temp_file_limit == 0 {
            crate::f2::consts::SIFT_MEM_POOL_MAX_INLINE
        } else {
            let pb = crate::host::sift_mem_par_budget(1, 1, 1) as u64;
            let cap = (pb / 8).min(crate::f2::consts::SIFT_MEM_POOL_MAX_INLINE).max(sift_abi::pg::BLCKSZ as u64);
            crate::cube::api_build::sift_scope_inline_pool_cap(cap)
                .min(crate::f2::cube::common::SIFT_EMIT_STREAM_POOL_CAP)
        }
    }
}
pub unsafe fn sift_f2a_scope_meta_fit(
    m: *const SiftScopeMetaC,
    out: &mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    let (m, a) = unsafe { (&*m, &mut *out) };
    let maps = &m.map_meas;
    let b = m.list_meas[0].to_ne_bytes();
    let list_n = u16::from_ne_bytes([b[0], b[1]]);
    if maps.n == 0 || list_n != 0 || a.shape.nmeas == 0 || a.shape.nmeas >= maps.entry[0].slot + maps.n {
        return Ok(());
    }
    let mut to = a.shape;
    to.nmeas = maps.entry[0].slot + maps.n;
    let entries = &maps.entry[..usize::from(maps.n)];
    for e in entries {
        if let Some(first) = entries.iter().find(|f| f.val_leaf == e.val_leaf)
            && e.slot >= a.shape.nmeas
        {
            if crate::f2::cube::extrema::mm_test(a.shape.float_meas, u32::from(first.slot)) {
                crate::f2::cube::extrema::mm_set(&mut to.float_meas, u32::from(e.slot));
            }
            if crate::f2::cube::extrema::mm_test(a.shape.bin_meas, u32::from(first.slot)) {
                crate::f2::cube::extrema::mm_set(&mut to.bin_meas, u32::from(e.slot));
            }
        }
    }
    crate::cube::dim::sift_rs_f2a_scube_widen(a, &to)
}
#[inline]
pub fn sift_f2a_em_budget_limit(budget: usize) -> usize {
    // SAFETY: `sift_host_limit_get` reads a testing override or returns the derived default.
    unsafe {
        sift_pg_base::c::sift_host_limit_get(c"scope_em_budget".as_ptr(), (budget.max(64 * 1024)) as i64) as usize
    }
}
#[cfg(feature = "testing")]
unsafe extern "C" {
    fn sift_table_pg_gate(in_phase: i32, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
}
pub fn sift_f2a_em_gate() -> Result<(), sift_host::SiftError> {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `sift_table_pg_gate` wraps `sift_test_phase_wait_id` in `SIFT_LEAF_TRY`.
        crate::call_host_ptr(|err| unsafe { sift_table_pg_gate(24, err) })?;
    }
    Ok(())
}
#[inline]
#[cfg(feature = "testing")]
pub fn sift_f2a_em_spill_debug_log(file: &sift_pg_base::pg::SpillFile, n: u64) -> Result<(), sift_host::SiftError> {
    let sift_pg_base::pg::SpillPos { part, at } = file.position()?;
    crate::scope::store::pg_leaf::debug1_str(&format!(
        "sift entity-month spill: {n} records, {part} segments, {at} bytes"
    ));
    Ok(())
}
#[inline]
pub fn sift_f2a_em_test_note_sparse_drop() {
    {
        #[cfg(feature = "testing")]
        unsafe {
            (*crate::scope::store::pg::test_sql::sift_f2_scope_proj_em_stats.as_ptr()).em_sparse_drops += 1;
        }
    }
}
