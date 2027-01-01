use crate::f2::storage::l0::del::bulk::{sift_rs_del_apply_dv_delta, sift_rs_del_lf_raced};
use crate::f2::storage::l0::del::pend::sift_r3_pend_del_tail_suffix;
use crate::f2::storage::l0::del::route_slab::wait_reason;
use crate::f2::storage::l0::delvec::{CDvAppend, sift_r3_dv_extents_push};
use crate::f2::storage::root::pg_prims::VacReadGuard;
use crate::storage::l0::del::bulk_orch::api::*;
use crate::storage::l0::del::bulk_orch::*;
use sift_pg_base::pg::{LockMode, PartLock};
enum DeleteWrite<'a> {
    Merge(CSiftPartDesc),
    Append(sift_pg_base::pg::PgBox<'a, CDvAppend>),
}
struct LfWork<'a> {
    desc: CSiftPartDesc,
    write: DeleteWrite<'a>,
    orig_stream_len: u32,
    marks: c_int,
}

pub(super) unsafe fn lf_attempt(
    rel: &HostRel,
    part_id: u64,
    key_lo: &BoundBytes,
    key_hi: Option<&BoundBytes>,
    recs_in: &[CPendDelRec],
    fold: bool,
    mem: &mut MemGuard<'_>,
    resolved_out: &mut c_int,
    range_changed: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let state = crate::manifest::fsm::release_guard::UncommittedGuard::new(rel);
        let mut guard = BulkDeleteGuard::new(state);
        let vac_guard = Some(VacReadGuard::begin(rel)?);
        let mut entry: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut tv = CPartTailViewBuf([0; 264]);
        let (mut ver, mut cd_appends) = (0u64, 0u64);
        let snap_ok =
            sift_r3_del_lf_snapshot_try(rel, part_id, key_lo, &mut entry, &mut tv, &mut ver, &mut cd_appends)?;
        if !snap_ok || tv.l0_head() != INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        let mut fold_pd = false;
        let mut chain = PendingChain::empty(tv.pd_head());
        if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
            let ready = sift_r3_pend_del_chain_ready_at(rel, &entry, false)?;
            if !ready {
                if recs_in.is_empty() {
                    *resolved_out = 0;
                    return Ok(true);
                }
            } else {
                fold_pd = true;
                chain = read_chain(rel, part_id, tv.pd_head(), SIFT_PD_CHAIN_UNSETTLED)?;
            }
        } else if recs_in.is_empty() {
            *resolved_out = 0;
            return Ok(true);
        }
        let snap = chain.snap;
        let comb = combine_recs(&chain.records, recs_in)?;
        let rm_guard = sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, ver)?;

        let remapped = build_remapped_set(rm_guard.as_deref());
        let mut done = vec![false; comb.recs.len().max(1)];
        let mut work = Vec::new();
        let budgeted = recs_in.is_empty() && (crate::host::bindings().maint.sift_maint_step_active)();
        let (mut resolved, mut dv_gen_cur, mut gen_end) = (0, 0u64, 0u64);
        let mut scan = PartScanArgs {
            rel,
            part_id,
            entry: &entry,
            comb: &comb,
            done: &mut done,
            remapped: &remapped,
            remap: rm_guard.as_deref(),
            budgeted,
            remaining: comb.recs.len() as c_int,
        };
        scan_parts_until_budget(&mut scan, c"sift del bulk lockfree part", |left, d, hit, pcx| {
            let nm = hit.marks.len() as c_int;
            if nm > 0 {
                let append = try_prepare_dv_delta(d, &hit, sift_pg_base::pg::context(pcx.old))?;
                let write = match append {
                    Some(delta) => DeleteWrite::Append(delta),
                    None => DeleteWrite::Merge(write_merged_dv(
                        rel,
                        part_id as u32,
                        d,
                        &hit,
                        &mut dv_gen_cur,
                        &mut gen_end,
                        left,
                        &mut guard.state,
                    )?),
                };
                let orig_stream_len = hit.dead_rows.map_or(0, |image| image.header().stream_len);
                work.push(LfWork { desc: *d, write, orig_stream_len, marks: nm });
                resolved += nm;
            }
            pcx.restore();
            mem.note_usage();
            Ok(nm)
        })?;
        drop(rm_guard);
        if fold_pd {
            sift_r3_del_gate_try(0)?;
        }
        if !recs_in.is_empty() {
            sift_r3_del_gate_try(1)?;
        }
        let wait = wait_reason(rel, false);
        let waiting = collect_unresolved_waiting(&comb, &done, wait, budgeted)?;
        drop(vac_guard);
        let lock_guard = PartLock::Change.of(rel, part_id).hold(LockMode::EXCLUSIVE)?;
        let mut now_entry: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut now_tv = CPartTailViewBuf([0; 264]);
        let mut raced = false;
        if key_hi.is_some() && !route_check_inner(rel, part_id, key_lo, key_hi)?.1 {
            *range_changed = true;
            raced = true;
        }
        if !raced && !del_entry_tail(rel, part_id, key_lo, &mut now_entry, &mut now_tv)? {
            raced = true;
        }
        if !raced {
            let (mut is_idx, mut now_cd) = (false, 0u64);
            sift_r3_del_rel_is_index_appends(rel, part_id, &mut is_idx, &mut now_cd);
            sift_rs_del_lf_raced(
                now_entry.manifest_blk,
                entry.manifest_blk,
                now_entry.manifest_gen,
                entry.manifest_gen,
                tv_tail_blk(&now_tv),
                tv_tail_blk(&tv),
                now_tv.l0_head(),
                fold_pd || fold,
                now_tv.pd_head(),
                tv.pd_head(),
                now_entry.flags,
                entry.flags,
                is_idx,
                tv_tail_seq(&now_tv),
                tv_tail_seq(&tv),
                now_cd,
                cd_appends,
                &mut raced,
            )?;
        }
        for w in &work {
            if raced {
                break;
            }
            if w.orig_stream_len != 0 {
                let mut st_dv = CChainStamp::default();
                sift_r3_dv_stamp(rel, w.desc.dv_blk, &mut st_dv)?;
                if st_dv.pages != w.orig_stream_len {
                    raced = true;
                }
            }
        }
        let mut suffix = Vec::new();
        if !raced && fold_pd {
            match sift_r3_pend_del_tail_suffix(rel, part_id, &snap, &chain.records)? {
                Some(rows) => suffix = rows,
                None => raced = true,
            }
        }
        if raced {
            drop(lock_guard);
            drop(guard);
            return Ok(false);
        }
        let mut nsettle = 0;
        let (mut npin, mut nin_recs) = (0, 0);
        let mut pend_rb = PendRollbackGuard {
            rel,
            part_id,
            key_lo: Some(key_lo),
            pend_head: INVALID_BLOCK_NUMBER,
            pend_base: INVALID_BLOCK_NUMBER,
            settled: INVALID_BLOCK_NUMBER,
            settled_pages: Vec::new(),
            active: true,
        };
        if fold_pd {
            (pend_rb.settled, pend_rb.settled_pages) = trim_settled_impl(rel, part_id as u32, chain.settled)?;
            nsettle = comb.keep.len() as c_int;
            let pages =
                if pend_rb.settled_pages.is_empty() && suffix.is_empty() { chain.pages.as_slice() } else { &[] };
            let (ir, np, pb) = compute_pend_settleable(rel, part_id, pages, nsettle, pend_rb.settled)?;
            nin_recs = ir;
            npin = np;
            pend_rb.pend_base = pb;
        }
        let mut updated = Vec::with_capacity(work.len());
        let mut release = pending_extents(&chain.pages[npin..], &pend_rb.settled_pages)?;
        for w in &work {
            sift_r3_del_derived_req_try(rel, w.desc.level > 0, w.marks)?;
            match &w.write {
                DeleteWrite::Merge(merged) => {
                    updated.push(*merged);
                    sift_r3_dv_extents_push(rel, &w.desc, release.release_list())?;
                }
                DeleteWrite::Append(delta) => sift_rs_del_apply_dv_delta(rel, &w.desc, delta, &mut updated)?,
            }
        }
        build_stage_and_commit(
            rel,
            part_id,
            key_lo,
            (&now_entry, &now_tv),
            &updated,
            &release,
            fold_pd,
            &comb.keep[nin_recs as usize..nsettle as usize],
            waiting,
            wait,
            (&suffix, snap.tail_wait),
            &mut guard,
            &mut pend_rb,
        )?;
        if !fold_pd {
            append_pd_recs(rel, part_id, key_lo, &comb.keep, 0)?;
            append_pd_recs(rel, part_id, key_lo, waiting, wait)?;
        }
        mem.note_usage();
        drop(lock_guard);
        *resolved_out = resolved;
        Ok(true)
    }
}
