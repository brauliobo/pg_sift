use crate::f2::manifest::mf::rt_read::lock_part_inner;
use crate::f2::storage::l0::del::bulk::sift_rs_del_apply_dv_delta;
use crate::f2::storage::l0::del::route_slab::wait_reason;
use crate::f2::storage::l0::del::slab_flush::del_slab_flush_impl;
use crate::f2::storage::l0::delvec::sift_r3_dv_extents_push;
use crate::f2::storage::l0::ops::hot::lock_range;
use crate::storage::l0::del::bulk_orch::api::*;
use crate::storage::l0::del::bulk_orch::*;
use sift_f2_l0::staged::PartRange;

pub(super) enum LockedDelete<'a> {
    Done(c_int),
    Flush(u32, &'a sift_pg_base::abi::CSiftPartSpec),
}

pub(super) unsafe fn del_bulk_locked<'a>(
    rel: &HostRel,
    mut part_id: u64,
    key_lo: &BoundBytes,
    key_hi: Option<&BoundBytes>,
    recs_in: &[CPendDelRec],
    mut fold: bool,
    spec: Option<&'a sift_pg_base::abi::CSiftPartSpec>,
    mem: &mut MemGuard<'_>,
    allow_flush: bool,
) -> Result<LockedDelete<'a>, SiftError> {
    unsafe {
        let state = crate::manifest::fsm::release_guard::UncommittedGuard::new(rel);
        let mut guard = BulkDeleteGuard::new(state);
        let mut entry: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
        let (_lock, now) = if let Some(hi) = key_hi {
            let range = PartRange { part_id, key_lo: *key_lo, key_hi: *hi };
            let Some(locked) = lock_range(rel, &range)? else {
                guard.disarm();
                return Ok(LockedDelete::Done(-1));
            };
            locked
        } else {
            let (now, lock) = lock_part_inner(rel, &mut part_id, key_lo)?;
            (lock, now)
        };
        (&raw mut entry).cast::<sift_f2_manifest::SiftPartitionEntry>().write(now);
        let key_lo = &now.key_lo;
        let mut pend_rb = PendRollbackGuard {
            rel,
            part_id,
            key_lo: Some(key_lo),
            pend_head: INVALID_BLOCK_NUMBER,
            pend_base: INVALID_BLOCK_NUMBER,
            settled: INVALID_BLOCK_NUMBER,
            settled_pages: &[],
            active: true,
        };
        let mut tv = CPartTailViewBuf([0; 264]);
        sift_r3_del_part_tail_read_try(rel, (&raw const entry).cast::<CPartitionEntryBuf>(), &mut tv)?;
        if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
            fold = sift_r3_pend_del_chain_ready_at(rel, &entry, allow_flush)?;
        }
        if recs_in.is_empty() && (!fold || tv.pd_head() == INVALID_BLOCK_NUMBER) {
            guard.disarm();
            pend_rb.active = false;
            return Ok(LockedDelete::Done(0));
        }
        let (mut pend, mut npend, mut pend_pages) = (ptr::null_mut(), 0, ptr::null_mut());
        let (mut npend_pages, mut settled_pages, mut nsettled_pages) = (0, ptr::null_mut(), 0);
        let mut settled = INVALID_BLOCK_NUMBER;
        if fold && tv.pd_head() != INVALID_BLOCK_NUMBER {
            sift_pg_base::guard::call_host(|err| {
                sift_r3_pend_del_read_chain(
                    rel,
                    part_id,
                    tv.pd_head(),
                    &mut settled,
                    &mut npend,
                    &mut pend_pages,
                    SiftR3PendDelReadChainArgs {
                        npages_out: &mut npend_pages,
                        snap: ptr::null_mut(),
                        do_trim: true,
                        released: &mut settled_pages,
                        nreleased: &mut nsettled_pages,
                        out: &mut pend,
                        err,
                    },
                )
            })?;
        }
        pend_rb.settled = settled;
        pend_rb.settled_pages = sift_pg_base::guard::opt_slice(settled_pages, nsettled_pages as usize);
        let comb = combine_recs(sift_pg_base::guard::opt_slice(pend, npend.max(0) as usize), recs_in)?;
        let nsettle = if fold { comb.keep.len() as c_int } else { 0 };
        let check_np = if fold && nsettled_pages == 0 { npend_pages } else { 0 };
        let (nin_recs, npin, pend_base) =
            compute_pend_settleable(rel, part_id, pend_pages, check_np, nsettle, settled)?;
        pend_rb.pend_base = pend_base;
        let mut done = vec![false; comb.recs.len().max(1)];
        let (mut resolved, mut slab_busy) = (0, false);
        if tv.l0_head() != INVALID_BLOCK_NUMBER && !comb.recs.is_empty() {
            let spec = spec.ok_or_else(|| SiftError::invariant("slab deletes need a row layout"))?;
            let absorbed = del_slab_flush_impl(rel, part_id, key_lo, spec, tv.l0_head(), comb.recs, &mut done)?;
            slab_busy = absorbed == SIFT_DEL_SLAB_BUSY;
            if slab_busy && allow_flush {
                sift_r3_del_pend_release_trimmed_try(
                    rel,
                    part_id,
                    pend_rb.key_lo,
                    pend_rb.settled,
                    pend_rb.settled_pages,
                    false,
                )?;
                guard.disarm();
                pend_rb.active = false;
                return Ok(LockedDelete::Flush(tv.l0_head(), spec));
            }
            if absorbed >= 0 {
                resolved += absorbed;
                sift_r3_del_manifest_find_key_try(rel, key_lo.as_ptr(), (&raw mut entry).cast::<CPartitionEntryBuf>())?;
                sift_r3_del_part_tail_read_try(rel, (&raw const entry).cast::<CPartitionEntryBuf>(), &mut tv)?;
            }
        }
        let rm_ptr = sift_r3_del_cdi_remap_load_try(rel, &entry, &tv, 0)?;
        let rm_guard = RemapGuard(rm_ptr);
        let mut updated = Vec::new();
        let (mut rel_ext, mut nrel) = (ptr::null_mut(), 0);
        append_pend_release_extents(&mut rel_ext, &mut nrel, pend_pages, npin, npend_pages, pend_rb.settled_pages)?;
        let remapped = build_remapped_set(rm_ptr.as_ref());
        let budgeted = recs_in.is_empty() && (crate::host::bindings().maint.sift_maint_step_active)();
        let remaining = (0..comb.recs.len()).filter(|&i| !done[i]).count() as c_int;
        let (mut dv_gen_cur, mut gen_end) = (0u64, 0u64);
        let mut scan = PartScanArgs {
            rel,
            part_id,
            entry: &entry,
            comb: &comb,
            done: &mut done,
            remapped: &remapped,
            remap: rm_ptr.as_ref(),
            budgeted,
            remaining,
        };
        scan_parts_until_budget(&mut scan, c"sift del bulk part".as_ptr(), |left, d, hit, pcx| {
            let nm = hit.marks.len() as c_int;
            let mut push_ext = false;
            let app = try_prepare_dv_delta(d, &hit, sift_pg_base::pg::context(pcx.cx))?;
            if !app.is_null() {
                sift_rs_del_apply_dv_delta(rel, d, app, &mut updated)?;
            } else if nm > 0 {
                updated.push(write_merged_dv(
                    rel,
                    part_id as u32,
                    d,
                    &hit,
                    &mut dv_gen_cur,
                    &mut gen_end,
                    left,
                    &mut guard.state,
                )?);
                push_ext = true;
            }
            if nm > 0 {
                sift_r3_del_derived_req_try(rel, d.level > 0, nm)?;
            }
            resolved += nm;
            pcx.restore();
            if push_ext {
                sift_r3_dv_extents_push(rel, d, &mut rel_ext, &mut nrel)?;
            }
            mem.note_usage();
            Ok(nm)
        })?;
        drop(rm_guard);
        let wait = wait_reason(rel, slab_busy);
        sift_r3_del_gate_try(0)?;
        let waiting = collect_unresolved_waiting(&comb, &done, wait, budgeted)?;
        build_stage_and_commit(
            rel,
            part_id,
            key_lo,
            &entry,
            &tv,
            &updated,
            rel_ext,
            nrel,
            fold,
            &comb.keep[nin_recs as usize..nsettle as usize],
            waiting,
            wait,
            &[],
            0,
            &mut guard,
            &mut pend_rb,
        )?;
        append_pd_recs(rel, part_id, key_lo, &comb.keep[nsettle as usize..], 0)?;
        if !fold {
            append_pd_recs(rel, part_id, key_lo, waiting, wait)?;
        }
        mem.note_usage();
        Ok(LockedDelete::Done(resolved))
    }
}
