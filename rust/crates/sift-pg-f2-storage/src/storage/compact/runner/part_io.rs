use crate::storage::compact::runner::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result_out;
pub(crate) unsafe fn sift_compact_open_input(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
    cx: &mut *mut sift_abi::HostMemCtx,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        pg_try::run_pg_call_out(rel.as_ptr(), ptr::null_mut(), || {
            sift_f2d_compact_open_input_raw_try(rel.as_ptr(), d, part_id, cx)
        })
    }
}
pub(crate) unsafe fn sift_compact_adopt_part_dicts(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
    parent: *mut sift_abi::HostMemCtx,
    cx: &mut *mut sift_abi::HostMemCtx,
) -> *const c_void {
    unsafe {
        pg_result_out(rel.as_ptr(), ptr::null(), |out| {
            sift_f2d_compact_adopt_dicts_try(rel.as_ptr(), ptr::from_ref(d).cast(), part_id, parent, cx, out)
        })
    }
}
pub unsafe fn sift_compact_release_part(
    p_0: *const sift_pg_col::host::types::CSiftPart,
    p_1: *mut *mut CExtent,
    p_2: *mut c_int,
) {
    unsafe { sift_pg_base::pg::frame::global::result(|| sift_f2d_compact_release_part_try(p_0, p_1, p_2)) };
}

pub(crate) fn sift_compact_preagg_slack(parts: &[CSiftPartDesc], gens: &[u64]) -> u64 {
    let (mut mine, mut all) = (0u64, 0u64);
    for p in parts {
        let live = p.nrows.saturating_sub(p.ndead);
        all += live;
        for &generation in gens {
            if p.part_gen == generation {
                mine += live;
            }
        }
    }
    SIFT_PAG_BUDGET_SLACK.saturating_mul(mine).checked_div(all).unwrap_or(SIFT_PAG_BUDGET_SLACK)
}
pub unsafe fn sift_compact_release_outputs_dv(p_0: &sift_abi::HostRel, p_1: *const c_void) {
    unsafe { sift_pg_base::pg::frame::pg_result(p_0.as_ptr(), || sift_r3_dv_release(p_0, &*p_1.cast())) };
}
pub(crate) use crate::f2::storage::l0::delvec::sift_r3_dv_release;
pub unsafe fn sift_compact_release_outputs(p_0: *mut sift_abi::HostRel, p_1: u64, p_2: *mut u8, p_3: c_int) {
    unsafe { sift_pg_base::pg::frame::pg_result(p_0, || sift_f2d_compact_release_outputs_try(p_0, p_1, p_2, p_3)) };
}

pub unsafe fn sift_compact_release_outputs_quiet(rel: &sift_abi::HostRel, part_id: u64, out: *mut u8, nout: c_int) {
    if out.is_null() || nout <= 0 {
        return;
    }
    unsafe { sift_f2d_compact_release_outputs_quiet(rel.as_ptr(), part_id, out, nout) };
}
pub unsafe fn sift_compact_join_outputs(
    rel: &sift_abi::HostRel,
    part_id: u64,
    out: *mut u8,
    slots: *const c_int,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    res: *mut u8,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || {
            sift_f2d_compact_join_outputs_try(rel, part_id, out, slots, n, spec, cut, bounds_hold, horizon, res)
        });
    }
}

/// Moves the outputs from `from` on that have rows together and returns how many outputs are left.
pub(crate) fn drop_empty_outputs(out: &mut [CSiftPartDesc], from: usize) -> usize {
    let mut live = from;
    for i in from..out.len() {
        if out[i].nrows != 0 {
            out[live] = out[i];
            live += 1;
        }
    }
    live
}
/* ---- 6. compact/neighbours.c ---- */
use crate::storage::root::stor::{can_join_entries, entry_idle};
use sift_f2_manifest::wire::SiftPartitionEntry;
pub(crate) fn sift_compact_neighbours_due(entries: &[SiftPartitionEntry]) -> bool {
    entries.windows(2).any(|pair| can_join_entries(&pair[0], &pair[1]))
}
pub unsafe fn sift_compact_merge_due(rel: &HostRel, e: &CSiftPartitionEntry) -> bool {
    unsafe { pg_try::run_pg_call_out(rel.as_ptr(), false, || merge_due(rel, &*ptr::from_ref(e).cast())) }
}
fn merge_due(rel: &HostRel, e: &SiftPartitionEntry) -> Result<bool, sift_host::SiftError> {
    use crate::manifest::mf::rt_read::find_key_ver_inner;
    if !entry_idle(e) || e.total_bytes >= SIFT_PARTITION_MERGE_BYTES {
        return Ok(false);
    }
    if e.key_hi[0] != 0 {
        let (_, right) = find_key_ver_inner(rel, Some(&e.key_hi), false)?;
        if can_join_entries(e, &right) {
            return Ok(true);
        }
    }
    if e.key_lo[0] == 0 {
        return Ok(false);
    }
    let mut left = e.key_lo;
    for b in left.iter_mut().rev() {
        let prev = *b;
        *b = prev.wrapping_sub(1);
        if prev != 0 {
            break;
        }
    }
    let (_, neighbour) = find_key_ver_inner(rel, Some(&left), false)?;
    Ok(can_join_entries(&neighbour, e))
}
pub unsafe fn sift_compact_merge_neighbours(p_0: &sift_abi::HostRel) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0.as_ptr(), 0, |out| {
            *out = sift_f2d_compact_merge_neighbours_try(p_0)?;
            Ok(())
        })
    }
}
/* ---- 7. compact/join.c ---- */
pub fn sift_compact_part_follows(ar: &CSiftPartDesc, br: &CSiftPartDesc) -> bool {
    if (ar.flags & br.flags & (SIFT_PART_FLAG_UNKEYED as u16)) != 0 {
        return true;
    }
    ar.key_hi < br.key_lo
}
pub unsafe fn sift_compact_parts_joinable(
    p_0: &sift_abi::HostRel,
    p_1: *const *mut sift_pg_col::host::types::CSiftPart,
    p_2: *const *const c_void,
    p_3: c_int,
    p_4: bool,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0.as_ptr(), false, |out| {
            sift_rs_compact_parts_joinable(p_0, p_1, p_2, p_3, p_4, false, out)
        })
    }
}
pub(crate) unsafe fn sift_rs_compact_parts_joinable(
    rel: &sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    at: *const *const c_void,
    n: c_int,
    freeze: bool,
    allow_micro: bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut total_rows, mut total_granules) = (0u64, 0u64);
        for (i, &sp) in opt_slice(src, n.max(0) as usize).iter().enumerate() {
            if !sift_f2d_part_section(sp, SEC_DERIVED_LIST).is_null() {
                *ok_out = false;
                return Ok(());
            }
            total_rows += (*(*at.add(i)).cast::<CSiftPartDesc>()).nrows;
            total_granules += u64::from((*sp.cast::<CPartHeaderData>()).ngranules);
        }
        if !allow_micro && n > 1 && total_granules > 0 {
            let gran = sift_f2d_granule_rows();
            let packed = total_rows.div_ceil(gran);
            if total_granules > packed + 1 && total_rows < total_granules * (gran / SIFT_JOIN_MICRO_GRAN_DIV) {
                *ok_out = false;
                return Ok(());
            }
        }
        let sources = opt_slice(src, n.max(0) as usize);
        let sources =
            sources.iter().map(|&p| sift_pg_col::host::types::OpenPart::borrow(p)).collect::<Result<Vec<_>, _>>()?;
        *ok_out = sift_f2d_parts_joinable_try(rel, &sources, freeze)?;
        let _ = (
            sift_host_check_interrupts,
            sift_f2_spec_key_sig,
            sift_rs_f2_part_key_sig,
            SIFT_PART_FLAG_UNFROZEN,
            SIFT_PART_FLAG_TIME_HOT,
            SIFT_PART_FLAG_TIME_COLD,
            SEC_PREAGG,
            SEC_KLL,
            core::mem::size_of::<CGranuleDesc>(),
        );
        Ok(())
    }
}
pub unsafe fn sift_compact_join_parts_at_level(
    rel: &sift_abi::HostRel,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
) -> bool {
    unsafe {
        pg_result_out(rel.as_ptr(), false, |j| {
            *j = sift_rs_compact_join_parts(
                rel,
                part_id,
                at,
                n,
                spec,
                cut,
                bounds_hold,
                horizon,
                keep_level,
                false,
                rel_ext,
                nrel,
                res,
                out,
            )?;
            Ok(())
        })
    }
}

pub unsafe fn sift_rs_compact_join_parts(
    rel: &sift_abi::HostRel,
    part_id: u64,
    at: *const *const c_void,
    n: c_int,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cut: *const c_void,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    allow_micro: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut u8,
    out: *mut u8,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_f2d_compact_join_scratch_try(
            rel,
            part_id,
            at,
            n,
            spec,
            cut.cast(),
            bounds_hold,
            horizon,
            keep_level,
            allow_micro,
            rel_ext,
            nrel,
            res,
            out,
        )
    }
}
