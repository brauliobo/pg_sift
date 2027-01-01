use crate::c::CAbiHost;
use crate::plan::order::tournament::{
    MAX_ALLOC_SIZE, STOK_GRANULE, STOK_KEY_FRONTIER, STOK_PART, STOK_PARTITION, SiftRsTournament, SiftTopNSchedTok,
    SiftTopNWinRow, SiftTournBound, SiftTournSpec, TOURN_STEP_EXPAND, TOURN_STEP_FRONTIER_SCAN, TOURN_STEP_SCAN,
    TOURN_STEP_SKIP, TOURN_STEP_STOP, Verdict, best_of, row_cmp, tournament_bytes,
};
use core::ffi::c_void;
use core::mem::size_of;
use sift_agg_exec::topn::tourn::{TOURN_MAX_K, TOURN_MAX_KEYS, TOURN_NO_TIE};
use sift_host::{SiftError, check_interrupts};
use sift_pg_base::pg::SpillFile;
pub fn sift_tourn_fits(rows: u64, budget: u64) -> bool {
    tournament_bytes(rows) <= budget
}
pub fn sift_rs_tourn_create(sp: &SiftTournSpec, max_bytes: u64) -> Result<Box<SiftRsTournament>, SiftError> {
    if sp.nkeys < 1 || usize::from(sp.nkeys) > TOURN_MAX_KEYS {
        return Err(SiftError::limit(
            format!("a Top-N of {} sort keys is not run by the tournament", sp.nkeys),
            format!("Use at most {TOURN_MAX_KEYS} sort keys."),
        ));
    }
    let k_raw = sp.offset.wrapping_add(sp.limit);
    if k_raw < sp.offset || k_raw > TOURN_MAX_K as u64 {
        return Err(SiftError::limit(
            format!("a Top-N of more than {TOURN_MAX_K} rows is not run by the tournament"),
            "Use a smaller LIMIT plus OFFSET.",
        ));
    }
    let k = if sp.limit == 0 { 0 } else { k_raw };
    let reserved = tournament_bytes(k);
    let max_tie_rows = if reserved >= max_bytes {
        0
    } else {
        (max_bytes - reserved).min(MAX_ALLOC_SIZE) / (size_of::<SiftTopNWinRow>() as u64)
    };
    Ok(Box::new(SiftRsTournament::new(*sp, k, max_tie_rows)))
}
pub unsafe extern "C" fn sift_rs_tourn_drop(t: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(t.cast::<SiftRsTournament>()) };
}
pub fn sift_rs_tourn_page_frontier(tr: &mut SiftRsTournament, capacity: u32) -> Result<(), SiftError> {
    if capacity < 4 {
        return Err(SiftError::invalid("a Top-N frontier needs at least four tokens"));
    }
    tr.sched.reserve_exact(capacity as usize);
    tr.sched_cap_limit = capacity;
    tr.depth = 1;
    tr.st.frontier_capacity = capacity;
    tr.st.frontier_bytes = (capacity as usize) * size_of::<SiftTopNSchedTok>() + size_of::<SiftRsTournament>();
    Ok(())
}
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_tourn_push(
    tr: &mut SiftRsTournament,
    kind: u8,
    part_slot: u32,
    local_g: u32,
    part_idx: u32,
    k0_ref: Option<&SiftTournBound>,
    k1_ref: Option<&SiftTournBound>,
    shared_theta: u64,
) -> Result<Option<u32>, SiftError> {
    if tr.k == 0 {
        return Ok(None);
    }
    let (best_val, null_prio) = best_of(tr.spec.keys[0], k0_ref);
    let (best_tie, tie_prio) = if tr.spec.nkeys > 1
        && let Some(b1) = k1_ref
        && b1.known
    {
        best_of(tr.spec.keys[1], Some(b1))
    } else {
        (0, TOURN_NO_TIE)
    };
    let tok = SiftTopNSchedTok { best_val, best_tie, part_slot, local_g, part_idx, kind, null_prio, tie_prio, pad: 0 };
    if tr.tok_verdict(&tok, shared_theta) != Verdict::Beat {
        tr.count_pruned(&tok);
        return Ok(None);
    }
    tr.sched_add(tok)?;
    Ok(Some(tr.frontier_tokens()))
}
pub fn sift_rs_tourn_offer(tr: &mut SiftRsTournament, row: &SiftTopNWinRow) -> Result<(bool, u64, bool), SiftError> {
    let was_filling = (tr.win.len() as u64) < tr.k;
    let (accepted, theta) = tr.offer(*row)?;
    Ok((accepted, theta.unwrap_or(0), was_filling && accepted))
}
pub fn sift_rs_tourn_theta(tr: &SiftRsTournament) -> Option<(i64, bool)> {
    if tr.k == 0 || (tr.win.len() as u64) < tr.k {
        return None;
    }
    Some((tr.win[0].key[0], (tr.win[0].nulls & 1) != 0))
}
pub fn sift_rs_tourn_merge(d: &mut SiftRsTournament, s: &SiftRsTournament) -> Result<u64, SiftError> {
    let mut best_th = 0u64;
    for &r in s.win.iter().chain(&s.tie) {
        if let (_, Some(th)) = d.offer(r)? {
            best_th = best_th.max(th);
        }
    }
    if let Some(file) = s.tie_spill.as_ref().filter(|_| s.tie_spilled > 0) {
        file.rewind()?;
        for _ in 0..s.tie_spilled {
            check_interrupts(&CAbiHost)?;
            if let (_, Some(th)) = d.offer(file.read_one()?)? {
                best_th = best_th.max(th);
            }
        }
    }
    Ok(best_th)
}
pub fn sift_rs_tourn_rewind(tr: &mut SiftRsTournament, skip: u64) -> Result<(), SiftError> {
    tr.result_at = (tr.win.len() as u64).min(tr.spec.offset.saturating_add(skip));
    tr.tie_spill.as_ref().map_or(Ok(()), SpillFile::rewind)
}
pub fn sift_rs_tourn_finish(tr: &mut SiftRsTournament) -> Result<(), SiftError> {
    let spec = tr.spec;
    if tr.win.len() > 1 {
        sift_host::sort::sort_by(&mut tr.win[..], &mut |a, b| row_cmp(&spec, a, b));
    }
    sift_rs_tourn_rewind(tr, 0)
}
pub fn sift_rs_tourn_next(tr: &mut SiftRsTournament) -> Result<Option<SiftTopNWinRow>, SiftError> {
    let win_len = tr.win.len() as u64;
    let tie_len = tr.tie.len() as u64;
    let at = tr.result_at;
    let row = if at < win_len {
        tr.win[at as usize]
    } else if at - win_len < tie_len {
        tr.tie[(at - win_len) as usize]
    } else if at - win_len - tie_len < tr.tie_spilled {
        let file = tr.tie_spill.as_ref().ok_or_else(|| SiftError::invariant("spilled ties have no file"))?;
        file.read_one()?
    } else {
        return Ok(None);
    };
    tr.result_at += 1;
    Ok(Some(row))
}
pub fn sift_rs_tourn_pop_step(
    tr: &mut SiftRsTournament,
    shared_theta: u64,
    tok_slot: &mut SiftTopNSchedTok,
    base_slot: &mut u32,
) -> i32 {
    if tr.sched.len() == tr.sched_base {
        return TOURN_STEP_STOP;
    }
    let tok = tr.sched_pop();
    match tr.tok_verdict(&tok, shared_theta) {
        Verdict::CannotKey0 => {
            tr.count_pruned(&tok);
            let base = tr.sched_base;
            let rem: Vec<SiftTopNSchedTok> = tr.sched.drain(base..).collect();
            for r in &rem {
                tr.count_pruned(r);
            }
            tr.st.early_terminated = tr.depth == 0;
            return TOURN_STEP_STOP;
        }
        Verdict::Cannot => {
            tr.count_pruned(&tok);
            return TOURN_STEP_SKIP;
        }
        Verdict::Beat => {}
    }
    *tok_slot = tok;
    *base_slot = tr.sched_base as u32;
    match tok.kind {
        STOK_PARTITION | STOK_PART => {
            if tr.depth != 0 {
                tr.sched_base = tr.sched.len();
                tr.depth += 1;
            }
            TOURN_STEP_EXPAND
        }
        STOK_KEY_FRONTIER => {
            tr.st.granules_scanned += 1;
            TOURN_STEP_FRONTIER_SCAN
        }
        STOK_GRANULE => {
            tr.st.granules_scanned += 1;
            TOURN_STEP_SCAN
        }
        _ => TOURN_STEP_SCAN,
    }
}
pub fn sift_rs_tourn_expand_end(tr: &mut SiftRsTournament, saved_base: u32) {
    if tr.depth != 0 {
        tr.sched_base = saved_base as usize;
        tr.depth -= 1;
    }
}
pub fn sift_rs_tourn_progress(tr: &SiftRsTournament) -> (u32, u32) {
    (tr.frontier_tokens(), tr.win.len() as u32)
}
