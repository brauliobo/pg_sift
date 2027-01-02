use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog};
use crate::f2::manifest::fsm_quarantine::shrink_block;
use crate::manifest::CSiftPartTailView;
use crate::manifest::mf::io::rel_name_str;
use crate::manifest::mf::rt_parts::read_scopes_inner;
use crate::manifest::pg_io::{pg_call_res, rel_nblocks};
use crate::manifest::rt::inspect::*;
use core::ffi::{CStr, c_char, c_int};
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE};
use sift_abi::handles::StatusRow;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_manifest::inspect::{
    compute_maintain_result, compute_status_bytes, due_name, stamp_quarantine_meta_page, tally_part_levels,
};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;
#[derive(Default)]
struct F2Tally {
    l0_parts: i32,
    l1_parts: i32,
    l2_parts: i32,
    hot_parts: i32,
    cold_parts: i32,
    scopes: i32,
    stale_scopes: i32,
    granules: i64,
    dirty_granules: i64,
    dirty_rows: i64,
    data_bytes: i64,
    skip_bytes: i64,
    scope_bytes: i64,
    slack_bytes: i64,
    due: u32,
    l0_crowded: bool,
}
impl F2Tally {
    fn due_ranked(&self, d: u32) -> bool {
        self.due != DUE_NONE && self.due < d
    }
    fn due_note(&mut self, d: u32) {
        if self.due == DUE_NONE || d < self.due {
            self.due = d;
        }
    }
}
fn due_cstr(d: u32) -> Option<&'static CStr> {
    match due_name(d) {
        Some("slab_flush") => Some(c"slab_flush"),
        Some("pend_del") => Some(c"pend_del"),
        Some("col_delta_fold") => Some(c"col_delta_fold"),
        Some("l0_compact") => Some(c"l0_compact"),
        Some("dead_rewrite") => Some(c"dead_rewrite"),
        Some("scope_refresh") => Some(c"scope_refresh"),
        Some("split") => Some(c"split"),
        Some("merge") => Some(c"merge"),
        Some("tail_shrink") => Some(c"tail_shrink"),
        _ => None,
    }
}
fn tally_one_partition(
    t: &mut F2Tally,
    rel: &sift_abi::HostRel,
    e: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    parts: &[SiftPartDesc],
) -> Result<(), SiftError> {
    let slab_rows =
        if tail.l0_head != INVALID_BLOCK_NUMBER { sift_f2i_pg_slab_rows_try(rel, e.part_id, tail.l0_head)? } else { 0 };
    let (dirty_del, pending) = pending_deletes(rel, e.part_id, tail.pd_head)?;
    t.dirty_rows += i64::from(slab_rows) + dirty_del;
    if slab_rows > 0 {
        let gr = SIFT_GRANULE_ROWS as u64;
        t.dirty_granules += ((u64::from(slab_rows) + gr - 1) / gr) as i64;
    }
    let (l0, l1, l2, hot, cold) = tally_part_levels(parts);
    t.l0_parts += l0;
    t.l1_parts += l1;
    t.l2_parts += l2;
    t.hot_parts += hot;
    t.cold_parts += cold;
    for p in parts {
        if (p.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
            let ((d, s, sl), ngranules, dirty) =
                sift_f2i_pg_part_open_inspect_try(rel, e.part_id as u32, p, pending.as_ref())?;
            t.data_bytes += d;
            t.skip_bytes += s;
            t.slack_bytes += sl;
            t.granules += i64::from(ngranules);
            t.dirty_granules += i64::from(dirty);
        } else {
            let dirty = sift_f2i_pg_part_dirty_remote_try(rel, p, pending.as_ref())?;
            t.dirty_granules += i64::from(dirty);
        }
    }
    if tail.l0_head != INVALID_BLOCK_NUMBER {
        t.due_note(DUE_SLAB_FLUSH);
    }
    if tail.pd_head != INVALID_BLOCK_NUMBER {
        let pd_pages = sift_f2i_pg_pend_del_pages_try(rel, e.part_id, tail.pd_head)?;
        t.due_note(if pd_pages >= SIFT_PEND_DEL_FOLD_PAGES { DUE_PEND_DEL } else { DUE_PEND_DEL_SHORT });
    }
    if tail.has_col_delta && sift_f2i_pg_fold_due_try(rel, &tail.col_delta, e.total_bytes)? {
        t.due_note(DUE_COL_DELTA_FOLD);
    }
    if (e.flags & SIFT_PARTENTRY_SPLITTING) != 0 {
        t.due_note(DUE_SPLIT);
    }
    if !parts.is_empty() {
        let has_l0 = parts.iter().any(|p| p.level == 0);
        let chain_due_code = if has_l0 { DUE_L0_COMPACT } else { DUE_MERGE };
        let want_chain = !t.due_ranked(chain_due_code);
        let want_dead = !t.due_ranked(DUE_DEAD_REWRITE);
        if want_chain || want_dead {
            let (chain_due, dead_due) =
                sift_f2i_pg_compact_due_try(rel, e.part_id, parts, t.l0_crowded, want_chain, want_dead)?;
            if chain_due {
                t.due_note(chain_due_code);
            }
            if dead_due {
                t.due_note(DUE_DEAD_REWRITE);
            }
        }
    }
    Ok(())
}
pub extern "C" fn sift_rs_f2_fill(row: *mut StatusRow, r: *const CInspectRelation, sp: *const CInspectSpace) {
    unsafe {
        let (rel, space) = (&*(*r).rel, &*sp);
        pg_call_res(Some(rel), || {
            let meta = col_meta_read(rel)?;
            let crowded = sift_f2i_pg_l0_crowded_try(rel)?;
            let mut t = F2Tally { l0_crowded: crowded, ..F2Tally::default() };
            let count = inspect_partitions_with(rel, true, |e, tail, parts| {
                tally_one_partition(&mut t, rel, e, tail, parts)?;
                Ok(true)
            })?;
            let scopes = read_scopes_inner(rel, &meta)?;
            for sr in scopes {
                if (sr.flags & SIFT_SCOPEREF_ACTIVE) == 0 || sr.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                t.scopes += 1;
                let (sbytes, stale) = sift_f2i_pg_scope_inspect_try(rel, sr.header_blk, sr.meta_gen, sr.scope_ord)?;
                t.scope_bytes += sbytes as i64;
                if stale {
                    t.stale_scopes += 1;
                    t.due_note(DUE_SCOPE_REFRESH);
                }
            }
            let (tail_due, meta_bytes, used_bytes, size) = compute_status_bytes(
                meta.common.compat_flags,
                space.relation_blocks,
                space.high_water,
                space.free_blocks,
                space.reusable_blocks,
                space.tail_blocks,
                t.data_bytes,
                t.scope_bytes,
                t.skip_bytes,
                t.slack_bytes,
            );
            if tail_due {
                t.due_note(DUE_TAIL_SHRINK);
            }
            let mut fill = CF2StatusFill {
                due_name: due_cstr(t.due).map_or(core::ptr::null(), CStr::as_ptr),
                ..Default::default()
            };
            fill.data_bytes = t.data_bytes;
            fill.meta_bytes = meta_bytes;
            fill.scope_bytes = t.scope_bytes;
            fill.skip_bytes = t.skip_bytes;
            fill.slack_bytes = t.slack_bytes;
            fill.used_bytes = used_bytes;
            fill.size = size;
            fill.partitions = count.partitions;
            fill.slabs = count.slabs as i32;
            fill.l0_parts = t.l0_parts;
            fill.l1_parts = t.l1_parts;
            fill.l2_parts = t.l2_parts;
            fill.hot_parts = t.hot_parts;
            fill.cold_parts = t.cold_parts;
            fill.granules = t.granules;
            fill.dirty_rows = t.dirty_rows;
            fill.scopes = t.scopes as i16;
            fill.maint_failures = meta.failures_consec as i32;
            fill.last_maint_at = meta.maint_ok_at;
            fill.dirty_granules = t.dirty_granules;
            fill.stale_scopes = t.stale_scopes as i16;
            fill.struct_pending_blocks = space.struct_pending_blocks;
            sift_f2i_pg_fill_status_row_try(&mut *row, &fill)
        });
    }
}
fn read_shape(rel: &sift_abi::HostRel) -> Result<(u64, CSiftF2Counts, i64), SiftError> {
    let dead = col_meta_read(rel)?.total_dead;
    let cnt = inspect_partitions_with(rel, false, |_, _, _| Ok(true))?;
    let blks = i64::from(rel_nblocks(rel)?);
    Ok((dead, cnt, blks))
}
pub extern "C" fn sift_rs_f2_maintain(r: *const CInspectRelation, res: *mut CManifestMaintainResult, force: bool) {
    unsafe {
        let rel_info = &*r;
        let rel = rel_info.rel;
        pg_call_res(rel.as_ref(), || {
            let out = &mut *res;
            let col = rel_info.am == SIFT_API_COL;
            if !col && rel_info.am != SIFT_API_TABLE {
                return Err(SiftError::host_sqlstate(
                    make_sqlstate(b'4', b'2', b'8', b'0', b'9') as u32,
                    format!("\"{}\" is not a sift_col index or a sift_table", rel_name_str(&*rel)),
                ));
            }
            if !sift_f2i_pg_maintain_acl_and_lock_try(&*rel, col)? {
                let blks = i64::from(rel_nblocks(&*rel)?);
                out.busy = true;
                out.step = SIFT_MSTEP_BUSY;
                out.blocks_before = blks;
                out.blocks_after = blks;
                return Ok(());
            }
            struct MaintUnlock<'a> {
                rel: &'a sift_abi::HostRel,
                col: bool,
            }
            impl Drop for MaintUnlock<'_> {
                fn drop(&mut self) {
                    sift_f2i_pg_maintain_unlock(self.rel, self.col);
                }
            }
            let _ul = MaintUnlock { rel: &*rel, col };
            let (b_dead, b_cnt, b_blks) = read_shape(&*rel)?;
            let step = sift_f2i_pg_maintain_run_try(&*rel, col, force)?;
            if col {
                out.step = step;
            }
            let (a_dead, a_cnt, a_blks) = read_shape(&*rel)?;
            let sb_raw = col_meta_read(&*rel)?.shrink_blocked;
            let sb = shrink_block(&*rel, sb_raw)?;
            out.shrink_blocked = sb as u16;
            drop(_ul);
            out.blocks_before = b_blks;
            out.blocks_after = a_blks;
            let (dead_rows, promoted, merged) =
                compute_maintain_result(b_dead, a_dead, b_cnt.slabs, a_cnt.slabs, b_cnt.parts, a_cnt.parts);
            out.dead_rows = dead_rows;
            out.promoted = promoted;
            out.merged = merged;
            Ok(())
        });
    }
}
pub extern "C" fn sift_rs_f2_progress_total(rel: *mut sift_abi::HostRel, _promote: bool) -> i64 {
    pg_call_res(unsafe { rel.as_ref() }, || {
        Ok(inspect_partitions_with(unsafe { &*rel }, false, |_, _, _| Ok(true))?.parts)
    })
}
pub extern "C" fn sift_rs_f2_quarantine_mark(
    rel: *mut sift_abi::HostRel,
    already_flagged: bool,
    sqlerrcode: c_int,
    reason: *const c_char,
) {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            if !already_flagged {
                let mut xlog = PgXlog::start(&*rel)?;
                let meta = xlog.register(PgBuf::lock_meta(&*rel, Lock::Exclusive)?)?;
                let r_str = if reason.is_null() { "" } else { CStr::from_ptr(reason).to_str().unwrap_or("") };
                stamp_quarantine_meta_page(xlog.page_mut(meta), sqlerrcode, r_str);
                xlog.finish()?;
            }
            sift_f2i_pg_shm_mf_invalidate(&*rel)?;
            Ok(())
        });
    }
}
