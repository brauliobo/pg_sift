pub(crate) use crate::storage::build::compact_hooks::sift_compact_open_input;
use crate::storage::compact::runner::*;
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
pub unsafe fn sift_compact_release_outputs_dv(rel: &HostRel, part: &CSiftPartDesc) {
    unsafe { sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || sift_r3_dv_release(rel, part)) };
}
pub(crate) use crate::f2::storage::l0::delvec::sift_r3_dv_release;
pub unsafe fn sift_compact_release_outputs(rel: &HostRel, part_id: u64, out: &mut [CSiftPartDesc]) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || sift_f2d_compact_release_outputs_try(rel, part_id, out))
    };
}
pub(crate) use crate::storage::build::compact_hooks::sift_f2d_compact_release_outputs_quiet as sift_compact_release_outputs_quiet;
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
    unsafe { pg_try::run_pg_call_out(rel, false, || merge_due(rel, &*ptr::from_ref(e).cast())) }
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
pub(crate) fn sift_compact_parts_joinable(
    rel: &HostRel,
    sources: &[sift_pg_col::host::types::OpenPart<'_>],
    at: &[&CSiftPartDesc],
    freeze: bool,
    allow_micro: bool,
) -> Result<bool, sift_host::SiftError> {
    let (mut rows, mut granules) = (0u64, 0u64);
    for (&source, d) in sources.iter().zip(at) {
        let part = crate::storage::abi::PartViewRef::from(source);
        if part.has(SEC_DERIVED_LIST) {
            return Ok(false);
        }
        rows += d.nrows;
        granules += u64::from(part.ngranules());
    }
    if !allow_micro && sources.len() > 1 && granules > 0 {
        let gran = sift_f2d_granule_rows();
        if granules > rows.div_ceil(gran) + 1 && rows < granules * (gran / SIFT_JOIN_MICRO_GRAN_DIV) {
            return Ok(false);
        }
    }
    sift_f2d_parts_joinable_try(rel, sources, freeze)
}
