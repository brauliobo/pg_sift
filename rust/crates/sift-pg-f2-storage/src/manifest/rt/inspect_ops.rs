use crate::f2::manifest::fsm_quarantine::sift_rs_fsm_shrink_block;
use crate::guard::opt_slice;
use crate::manifest::CSiftPartTailView;
use crate::manifest::mf::io::{free_opt, rel_name_str};
use crate::manifest::mf::rt_parts::read_scopes_inner;
use crate::manifest::pg_io::{BUFFER_LOCK_EXCLUSIVE, PgBuf, PgXlog, pg_call_res, rel_nblocks};
use crate::manifest::rt::inspect::*;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_manifest::inspect::{
    ComputeStatusBytesArgs, compute_maintain_result, compute_status_bytes, due_name,
    extract_live_pend_tids, part_section_sizes, stamp_quarantine_meta_page, tally_part_levels,
};
use sift_f2_manifest::wire::{SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry};
use sift_f2_wire::page::BLCKSZ;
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
fn due_cstr(d: u32) -> *const c_char {
    match due_name(d) {
        Some("slab_flush") => c"slab_flush".as_ptr(),
        Some("pend_del") => c"pend_del".as_ptr(),
        Some("col_delta_fold") => c"col_delta_fold".as_ptr(),
        Some("l0_compact") => c"l0_compact".as_ptr(),
        Some("dead_rewrite") => c"dead_rewrite".as_ptr(),
        Some("scope_refresh") => c"scope_refresh".as_ptr(),
        Some("split") => c"split".as_ptr(),
        Some("merge") => c"merge".as_ptr(),
        Some("tail_shrink") => c"tail_shrink".as_ptr(),
        _ => ptr::null(),
    }
}
fn tally_one_partition(
    t: &mut F2Tally,
    rel: *mut sift_abi::HostRel,
    e: &SiftPartitionEntry,
    tail: &CSiftPartTailView,
    parts: &[SiftPartDesc],
) -> Result<(), SiftError> {
    unsafe {
        let mut slab_rows = 0u32;
        if tail.l0_head != INVALID_BLOCK_NUMBER {
            (sift_f2i_pg_slab_rows_try(rel, e.part_id, tail.l0_head, &mut slab_rows))?;
        }
        let (mut dirty_del, mut pend_px) = (0i64, ptr::null_mut());
        if tail.pd_head != INVALID_BLOCK_NUMBER {
            let mut raw_ptr = ptr::null_mut();
            let raw_n: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                sift_f2i_pg_pend_read_live_try(
                    rel,
                    e.part_id,
                    tail.pd_head,
                    &mut raw_ptr,
                    output,
                    eb,
                )
            })?;
            let raw_slice = if raw_ptr.is_null() || raw_n <= 0 {
                &[]
            } else {
                slice::from_raw_parts(raw_ptr, raw_n as usize)
            };
            let tids = extract_live_pend_tids(raw_slice);
            dirty_del = tids.len() as i64;
            if !tids.is_empty() {
                (sift_f2i_pg_pdel_idx_build_try(tids.as_ptr(), tids.len() as i32, &mut pend_px))?;
            }
        }
        struct PdelGuard(*mut c_void);
        impl Drop for PdelGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { sift_f2i_pg_pdel_idx_free(self.0) };
                }
            }
        }
        let _pg = PdelGuard(pend_px);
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
                let (mut secs, mut nsec, mut stream_bytes) = (ptr::null(), 0i32, 0u64);
                let mut ngranules = 0u32;
                let dirty = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_f2i_pg_part_open_inspect_try(SiftF2iPgPartOpenInspectTryArgs {
                        rel,
                        part_id: e.part_id as u32,
                        d: p,
                        pend_px,
                        out_secs: &mut secs,
                        out_nsec: &mut nsec,
                        out_stream_bytes: &mut stream_bytes,
                        out_ngranules: &mut ngranules,
                        out_dirty_granules: output,
                        err: eb,
                    })
                })?;
                let sec_slice = opt_slice(secs, nsec.max(0) as usize);
                let (d, s, sl) = part_section_sizes(sec_slice, stream_bytes);
                t.data_bytes += d;
                t.skip_bytes += s;
                t.slack_bytes += sl;
                t.granules += i64::from(ngranules);
                t.dirty_granules += i64::from(dirty);
            } else {
                let dirty = sift_pg_base::guard::host_out(0u32, |output, eb| {
                    sift_f2i_pg_part_dirty_remote_try(rel, p, pend_px, output, eb)
                })?;
                t.dirty_granules += i64::from(dirty);
            }
        }
        if tail.l0_head != INVALID_BLOCK_NUMBER {
            t.due_note(DUE_SLAB_FLUSH);
        }
        if tail.pd_head != INVALID_BLOCK_NUMBER {
            let mut pd_pages = 0;
            (sift_f2i_pg_pend_del_pages_try(rel, e.part_id, tail.pd_head, &mut pd_pages))?;
            t.due_note(if pd_pages >= SIFT_PEND_DEL_FOLD_PAGES {
                DUE_PEND_DEL
            } else {
                DUE_PEND_DEL_SHORT
            });
        }
        if tail.has_col_delta {
            let mut fold_due = false;
            (sift_f2i_pg_fold_due_try(rel, &tail.col_delta, e.total_bytes, &mut fold_due))?;
            if fold_due {
                t.due_note(DUE_COL_DELTA_FOLD);
            }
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
                let (mut chain_due, mut dead_due) = (false, false);
                (sift_f2i_pg_compact_due_try(SiftF2iPgCompactDueTryArgs {
                    rel,
                    part_id: e.part_id,
                    pd: parts.as_ptr(),
                    np: parts.len() as i32,
                    l0_crowded: t.l0_crowded,
                    want_chain,
                    want_dead,
                    out_chain_due: &mut chain_due,
                    out_dead_due: &mut dead_due,
                }))?;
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
}
pub unsafe extern "C" fn sift_rs_f2_fill(
    row: *mut c_void,
    r: *const CInspectRelation,
    sp: *const CInspectSpace,
) {
    unsafe {
        let (rel, space) = ((*r).rel, &*sp);
        pg_call_res(rel, || {
            let meta = col_meta_read(rel)?;
            let mut crowded = false;
            (sift_f2i_pg_l0_crowded_try(rel, &mut crowded))?;
            let mut t = F2Tally {
                l0_crowded: crowded,
                ..F2Tally::default()
            };
            let count = inspect_partitions_with(rel, true, |e, tail, parts| {
                tally_one_partition(&mut t, rel, e, tail, parts)?;
                Ok(true)
            })?;
            let mut scope_refs = ptr::null_mut();
            let mut nscopes: c_int = 0;
            read_scopes_inner(rel, &meta, &mut scope_refs, &mut nscopes)?;
            struct ScopeDrop(*mut SiftManifestScopeRef);
            impl Drop for ScopeDrop {
                fn drop(&mut self) {
                    unsafe { free_opt(self.0) };
                }
            }
            let _sd = ScopeDrop(scope_refs);
            let scopes = opt_slice(scope_refs, nscopes.max(0) as usize);
            for sr in scopes {
                if (sr.flags & SIFT_SCOPEREF_ACTIVE) == 0 || sr.header_blk == INVALID_BLOCK_NUMBER {
                    continue;
                }
                t.scopes += 1;
                let (mut sbytes, mut stale) = (0u64, false);
                (sift_f2i_pg_scope_inspect_try(
                    rel,
                    sr.header_blk,
                    sr.meta_gen,
                    sr.scope_ord,
                    &mut sbytes,
                    &mut stale,
                ))?;
                t.scope_bytes += sbytes as i64;
                if stale {
                    t.stale_scopes += 1;
                    t.due_note(DUE_SCOPE_REFRESH);
                }
            }
            let (tail_due, meta_bytes, used_bytes, size) =
                compute_status_bytes(ComputeStatusBytesArgs {
                    compat_flags: meta.common.compat_flags,
                    relation_blocks: space.relation_blocks,
                    high_water: space.high_water,
                    free_blocks: space.free_blocks,
                    reusable_blocks: space.reusable_blocks,
                    tail_blocks: space.tail_blocks,
                    data_bytes: t.data_bytes,
                    scope_bytes: t.scope_bytes,
                    skip_bytes: t.skip_bytes,
                    slack_bytes: t.slack_bytes,
                });
            if tail_due {
                t.due_note(DUE_TAIL_SHRINK);
            }
            let fill = CF2StatusFill {
                data_bytes: t.data_bytes,
                meta_bytes,
                scope_bytes: t.scope_bytes,
                skip_bytes: t.skip_bytes,
                slack_bytes: t.slack_bytes,
                used_bytes,
                size,
                partitions: count.partitions,
                slabs: count.slabs as i32,
                l0_parts: t.l0_parts,
                l1_parts: t.l1_parts,
                l2_parts: t.l2_parts,
                hot_parts: t.hot_parts,
                cold_parts: t.cold_parts,
                granules: t.granules,
                dirty_rows: t.dirty_rows,
                scopes: t.scopes as i16,
                due_name: if t.due != DUE_NONE {
                    due_cstr(t.due)
                } else {
                    ptr::null()
                },
                maint_failures: meta.failures_consec as i32,
                last_maint_at: meta.maint_ok_at,
                dirty_granules: t.dirty_granules,
                stale_scopes: t.stale_scopes as i16,
                struct_pending_blocks: space.struct_pending_blocks,
            };
            sift_f2i_pg_fill_status_row_try(row, &fill)
        });
    }
}
fn read_shape(rel: *mut sift_abi::HostRel) -> Result<(u64, CSiftF2Counts, i64), SiftError> {
    let dead = col_meta_read(rel)?.total_dead;
    let cnt = inspect_partitions_with(rel, false, |_, _, _| Ok(true))?;
    let blks = i64::from(rel_nblocks(rel)?);
    Ok((dead, cnt, blks))
}
pub unsafe extern "C" fn sift_rs_f2_maintain(
    r: *const CInspectRelation,
    res: *mut CManifestMaintainResult,
    force: bool,
) {
    unsafe {
        let rel_info = &*r;
        let rel = rel_info.rel;
        pg_call_res(rel, || {
            let out = &mut *res;
            let col = rel_info.am == SIFT_API_COL;
            if !col && rel_info.am != SIFT_API_TABLE {
                return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                    sqlstate: make_sqlstate(b'4', b'2', b'8', b'0', b'9') as u32,
                    msg: format!(
                        "\"{}\" is not a sift_col index or a sift_table",
                        rel_name_str(rel)
                    ),
                    detail: String::new(),
                    hint: String::new(),
                }));
            }
            let mut got = false;
            (sift_f2i_pg_maintain_acl_and_lock_try(rel, col, &mut got))?;
            if !got {
                let blks = i64::from(rel_nblocks(rel)?);
                out.busy = true;
                out.step = SIFT_MSTEP_BUSY;
                out.blocks_before = blks;
                out.blocks_after = blks;
                return Ok(());
            }
            struct MaintUnlock {
                rel: *mut sift_abi::HostRel,
                col: bool,
            }
            impl Drop for MaintUnlock {
                fn drop(&mut self) {
                    unsafe { sift_f2i_pg_maintain_unlock(self.rel, self.col) };
                }
            }
            let _ul = MaintUnlock { rel, col };
            let (b_dead, b_cnt, b_blks) = read_shape(rel)?;
            let mut step = SIFT_MSTEP_DONE;
            (sift_f2i_pg_maintain_run_try(rel, col, force, &mut step))?;
            if col {
                out.step = step;
            }
            let (a_dead, a_cnt, a_blks) = read_shape(rel)?;
            let sb_raw = col_meta_read(rel)?.shrink_blocked;
            let mut sb: c_int = 0;
            (sift_rs_fsm_shrink_block(rel, sb_raw, &mut sb))?;
            out.shrink_blocked = sb as u16;
            drop(_ul);
            out.blocks_before = b_blks;
            out.blocks_after = a_blks;
            let (dead_rows, promoted, merged) = compute_maintain_result(
                b_dead,
                a_dead,
                b_cnt.slabs,
                a_cnt.slabs,
                b_cnt.parts,
                a_cnt.parts,
            );
            out.dead_rows = dead_rows;
            out.promoted = promoted;
            out.merged = merged;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_f2_progress_total(
    rel: *mut sift_abi::HostRel,
    _promote: bool,
) -> i64 {
    pg_call_res(rel, || {
        Ok(inspect_partitions_with(rel, false, |_, _, _| Ok(true))?.parts)
    })
}
pub unsafe extern "C" fn sift_rs_f2_quarantine_mark(
    rel: *mut sift_abi::HostRel,
    already_flagged: bool,
    sqlerrcode: c_int,
    reason: *const c_char,
) {
    unsafe {
        pg_call_res(rel, || {
            if !already_flagged {
                let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
                let mut xlog = PgXlog::start(rel, INVALID_BUFFER)?;
                let page = xlog.register_owned(buf, 0)?;
                let r_str = if reason.is_null() {
                    ""
                } else {
                    CStr::from_ptr(reason).to_str().unwrap_or("")
                };
                let arr = &mut *page.cast::<[u8; BLCKSZ]>();
                stamp_quarantine_meta_page(arr, sqlerrcode, r_str);
                xlog.finish()?;
            }
            sift_f2i_pg_shm_mf_invalidate(rel);
            Ok(())
        });
    }
}
