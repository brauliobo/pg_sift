//! C-ABI FFI entrypoints for `SiftRsTournament` (`src/agg/topn/tourn.h`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::topn::tourn::{TOURN_MAX_K, TOURN_MAX_KEYS, TOURN_NO_TIE};
use sift_host::{SiftError, check_interrupts};

use crate::agg::plan::order::tournament::{
    MAX_ALLOC_SIZE, SEEK_SET, STOK_GRANULE, STOK_KEY_FRONTIER, STOK_PART, STOK_PARTITION,
    SiftRsTournament, SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournSpec,
    SiftTournStats, TOURN_STEP_EXPAND, TOURN_STEP_FRONTIER_SCAN, TOURN_STEP_SCAN, TOURN_STEP_SKIP,
    TOURN_STEP_STOP, Verdict, best_of, row_cmp, tournament_bytes,
};
use crate::c_host::{CAbiHost, sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::ffi_guard;

/// Checks if a tournament for `rows` fits `budget` (`sift_tourn_fits`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_fits(rows: u64, budget: u64) -> bool {
    tournament_bytes(rows) <= budget
}

/// Creates a `SiftRsTournament`, validating `nkeys` and `offset + limit`.
///
/// # Safety
/// `spec`, `out` valid; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_tourn_create(
    spec: *const SiftTournSpec,
    max_bytes: u64,
    out: *mut *mut SiftRsTournament,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `spec` and `out`.
        let sp = unsafe { spec.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_create: null spec".to_owned(),
        })?;
        // SAFETY: caller passes valid writable `out`.
        let out_slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_create: null out".to_owned(),
        })?;
        if sp.nkeys < 1 || usize::from(sp.nkeys) > TOURN_MAX_KEYS {
            return Err(SiftError::limit(
                format!(
                    "a Top-N of {} sort keys is not run by the tournament",
                    sp.nkeys
                ),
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
        let t = SiftRsTournament::new(*sp, k, max_tie_rows);
        *out_slot = Box::into_raw(Box::new(t));
        Ok(())
    })
}

/// Drops a `SiftRsTournament`.
///
/// # Safety
/// `t` must be null or returned by `sift_rs_tourn_create` and not yet dropped.
pub unsafe extern "C" fn sift_rs_tourn_drop(t: *mut c_void) {
    if !t.is_null() {
        // SAFETY: `t` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(t.cast::<SiftRsTournament>())) };
    }
}

/// Returns mutable pointer to embedded `SiftTournStats` (`sift_tourn_stats`).
///
/// # Safety
/// `t` must be a valid mutable `SiftRsTournament`.
pub unsafe extern "C" fn sift_rs_tourn_stats(t: *mut SiftRsTournament) -> *mut SiftTournStats {
    // SAFETY: caller passes valid handle.
    unsafe { t.as_mut() }.map_or(ptr::null_mut(), |tr| &raw mut tr.st)
}

/// Enables fixed-capacity paged frontier mode (`sift_tourn_page_frontier`).
///
/// # Safety
/// `t` valid; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_tourn_page_frontier(
    t: *mut SiftRsTournament,
    capacity: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_page_frontier: null handle".to_owned(),
        })?;
        if capacity < 4 {
            return Err(SiftError::InvalidParam {
                msg: "a Top-N frontier needs at least four tokens".to_owned(),
            });
        }
        tr.sched.reserve_exact(capacity as usize);
        tr.sched_cap_limit = capacity;
        tr.depth = 1;
        tr.st.frontier_capacity = capacity;
        tr.st.frontier_bytes =
            (capacity as usize) * size_of::<SiftTopNSchedTok>() + size_of::<SiftRsTournament>();
        Ok(())
    })
}

/// Pushes a unit token onto the frontier if it can beat `theta`.
///
/// # Safety
/// `t`, `accepted_out`, `tokens_out` valid; `k0`, `k1`, `err` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_tourn_push(
    t: *mut SiftRsTournament,
    kind: u8,
    part_slot: u32,
    local_g: u32,
    part_idx: u32,
    k0: *const SiftTournBound,
    k1: *const SiftTournBound,
    shared_theta: u64,
    accepted_out: *mut bool,
    tokens_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_push: null handle".to_owned(),
        })?;
        if tr.k == 0 {
            // SAFETY: caller passes valid `accepted_out`.
            if let Some(a) = unsafe { accepted_out.as_mut() } {
                *a = false;
            }
            return Ok(());
        }
        // SAFETY: `k0` and `k1` are null or valid readable `SiftTournBound`.
        let (k0_ref, k1_ref) = unsafe { (k0.as_ref(), k1.as_ref()) };
        let (best_val, null_prio) = best_of(tr.spec.keys[0], k0_ref);
        let (best_tie, tie_prio) = if tr.spec.nkeys > 1
            && let Some(b1) = k1_ref
            && b1.known
        {
            best_of(tr.spec.keys[1], Some(b1))
        } else {
            (0, TOURN_NO_TIE)
        };
        let tok = SiftTopNSchedTok {
            best_val,
            best_tie,
            part_slot,
            local_g,
            part_idx,
            kind,
            null_prio,
            tie_prio,
            pad: 0,
        };
        if tr.tok_verdict(&tok, shared_theta) != Verdict::Beat {
            tr.count_pruned(&tok);
            // SAFETY: `accepted_out` is null or valid writable.
            if let Some(a) = unsafe { accepted_out.as_mut() } {
                *a = false;
            }
            return Ok(());
        }
        tr.sched_add(tok)?;
        // SAFETY: `accepted_out` is null or valid writable.
        if let Some(a) = unsafe { accepted_out.as_mut() } {
            *a = true;
        }
        // SAFETY: `tokens_out` is null or valid writable.
        if let Some(tk) = unsafe { tokens_out.as_mut() } {
            *tk = tr.frontier_tokens();
        }
        Ok(())
    })
}

/// Offers a candidate row to the winner heap; writes `theta_out` (> 0) when shared theta updates.
///
/// # Safety
/// `t`, `row` valid; `accepted_out`, `theta_out`, `win_added_out`, `err` null or valid writable.
pub unsafe extern "C" fn sift_rs_tourn_offer(
    t: *mut SiftRsTournament,
    row: *const SiftTopNWinRow,
    accepted_out: *mut bool,
    theta_out: *mut u64,
    win_added_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle and row.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_offer: null handle".to_owned(),
        })?;
        // SAFETY: caller passes valid readable row.
        let r = unsafe { row.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_offer: null row".to_owned(),
        })?;
        let was_filling = (tr.win.len() as u64) < tr.k;
        let (acc, pub_theta) = tr.offer(*r)?;
        // SAFETY: `accepted_out` is null or valid writable.
        if let Some(a) = unsafe { accepted_out.as_mut() } {
            *a = acc;
        }
        // SAFETY: `theta_out` is null or valid writable.
        if let Some(th) = unsafe { theta_out.as_mut() } {
            *th = pub_theta.unwrap_or(0);
        }
        // SAFETY: `win_added_out` is null or valid writable.
        if let Some(wa) = unsafe { win_added_out.as_mut() } {
            *wa = was_filling && acc;
        }
        Ok(())
    })
}

/// Returns current local theta if `k` rows are held (`sift_tourn_theta`).
///
/// # Safety
/// `t`, `key0`, `null0` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tourn_theta(
    t: *const SiftRsTournament,
    key0: *mut i64,
    null0: *mut bool,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(tr), Some(k0), Some(n0)) =
        (unsafe { t.as_ref() }, unsafe { key0.as_mut() }, unsafe {
            null0.as_mut()
        })
    else {
        return false;
    };
    if tr.k == 0 || (tr.win.len() as u64) < tr.k {
        return false;
    }
    *k0 = tr.win[0].key[0];
    *n0 = (tr.win[0].nulls & 1) != 0;
    true
}

/// Merges winners, ties, and spilled ties from `src` into `dst`.
///
/// # Safety
/// `dst`, `src` valid; `theta_out`, `err` null or valid writable.
pub unsafe extern "C" fn sift_rs_tourn_merge(
    dst: *mut SiftRsTournament,
    src: *const SiftRsTournament,
    theta_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handles.
        let d = unsafe { dst.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_merge: null dst".to_owned(),
        })?;
        // SAFETY: caller passes valid readable `src`.
        let s = unsafe { src.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_merge: null src".to_owned(),
        })?;
        let mut best_th = 0u64;
        for &r in &s.win {
            if let (_, Some(th)) = d.offer(r)? {
                best_th = best_th.max(th);
            }
        }
        for &r in &s.tie {
            if let (_, Some(th)) = d.offer(r)? {
                best_th = best_th.max(th);
            }
        }
        if !s.tie_spill.is_null() && s.tie_spilled > 0 {
            host_call(|eb| {
                // SAFETY: `s.tie_spill` is valid; callback uses `SIFT_HOST_TRY`.
                unsafe { sift_host_buffile_seek(s.tie_spill, 0, 0, SEEK_SET, eb) }
            })?;
            let host = CAbiHost;
            for _ in 0..s.tie_spilled {
                check_interrupts(&host)?;
                let mut row = SiftTopNWinRow::default();
                let mut eb2 = SiftErrBuf::zeroed();
                // SAFETY: `row` is valid for `size_of::<SiftTopNWinRow>()` writable bytes.
                let st2 = unsafe {
                    sift_host_buffile_read_exact(
                        s.tie_spill,
                        (&raw mut row).cast::<u8>(),
                        size_of::<SiftTopNWinRow>(),
                        &mut eb2,
                    )
                };
                if !st2.is_ok() {
                    return Err(SiftError::from_err_buf(st2, &eb2));
                }
                if let (_, Some(th)) = d.offer(row)? {
                    best_th = best_th.max(th);
                }
            }
        }
        // SAFETY: `theta_out` is null or valid writable.
        if let Some(th) = unsafe { theta_out.as_mut() } {
            *th = best_th;
        }
        Ok(())
    })
}

fn host_call(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let st = f(&mut eb);
    if st.is_ok() {
        Ok(())
    } else {
        Err(SiftError::from_err_buf(st, &eb))
    }
}

fn seek_ties_start(tr: &SiftRsTournament) -> Result<(), SiftError> {
    if !tr.tie_spill.is_null() {
        host_call(|eb| {
            // SAFETY: `tr.tie_spill` is valid; callback uses `SIFT_HOST_TRY`.
            unsafe { sift_host_buffile_seek(tr.tie_spill, 0, 0, SEEK_SET, eb) }
        })?;
    }
    Ok(())
}

/// Rewinds the finalized cursor past `offset + skip` (`sift_tourn_rewind`).
///
/// # Safety
/// `t` valid; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_tourn_rewind(
    t: *mut SiftRsTournament,
    skip: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_rewind: null handle".to_owned(),
        })?;
        tr.result_at = (tr.win.len() as u64).min(tr.spec.offset.saturating_add(skip));
        seek_ties_start(tr)
    })
}

/// Sorts retained winners and rewinds cursor (`sift_tourn_finish`).
///
/// # Safety
/// `t` valid; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_tourn_finish(
    t: *mut SiftRsTournament,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid handle.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_finish: null handle".to_owned(),
        })?;
        let spec = tr.spec;
        if tr.win.len() > 1 {
            tr.win.sort_by(|a, b| row_cmp(&spec, a, b));
        }
        tr.result_at = (tr.win.len() as u64).min(tr.spec.offset);
        seek_ties_start(tr)
    })
}

/// Emits the next finalized winner or tie row (`sift_tourn_next`).
///
/// # Safety
/// `t`, `row`, `has_row_out` valid; `err` null or writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_tourn_next(
    t: *mut SiftRsTournament,
    row: *mut SiftTopNWinRow,
    has_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid pointers.
        let tr = unsafe { t.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_next: null handle".to_owned(),
        })?;
        // SAFETY: caller passes valid writable `row`.
        let out_row = unsafe { row.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_next: null row".to_owned(),
        })?;
        // SAFETY: caller passes valid writable `has_row_out`.
        let has_slot = unsafe { has_row_out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_tourn_next: null has_row_out".to_owned(),
        })?;
        let win_len = tr.win.len() as u64;
        let tie_len = tr.tie.len() as u64;
        let at = tr.result_at;
        if at < win_len {
            *out_row = tr.win[at as usize];
        } else if at - win_len < tie_len {
            *out_row = tr.tie[(at - win_len) as usize];
        } else if at - win_len - tie_len < tr.tie_spilled {
            host_call(|eb| {
                // SAFETY: `out_row` is valid for `size_of::<SiftTopNWinRow>()` writable bytes.
                unsafe {
                    sift_host_buffile_read_exact(
                        tr.tie_spill,
                        (out_row as *mut SiftTopNWinRow).cast::<u8>(),
                        size_of::<SiftTopNWinRow>(),
                        eb,
                    )
                }
            })?;
        } else {
            *has_slot = false;
            return Ok(());
        }
        tr.result_at += 1;
        *has_slot = true;
        Ok(())
    })
}

/// Pops one frontier token and returns the dispatch action (`TOURN_STEP_*`)
/// so the C trampoline invokes `ops->expand` / `ops->frontier_next` / `ops->scan`
/// with zero Rust frames on the stack.
///
/// # Safety
/// `t`, `tok_out`, `saved_base_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tourn_pop_step(
    t: *mut SiftRsTournament,
    shared_theta: u64,
    tok_out: *mut SiftTopNSchedTok,
    saved_base_out: *mut u32,
) -> i32 {
    // SAFETY: caller passes valid pointers.
    let (Some(tr), Some(tok_slot), Some(base_slot)) =
        (unsafe { t.as_mut() }, unsafe { tok_out.as_mut() }, unsafe {
            saved_base_out.as_mut()
        })
    else {
        return TOURN_STEP_STOP;
    };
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

/// Restores paged frontier depth after `ops->expand` completes.
///
/// # Safety
/// `t` must be a valid mutable `SiftRsTournament`.
pub unsafe extern "C" fn sift_rs_tourn_expand_end(t: *mut SiftRsTournament, saved_base: u32) {
    // SAFETY: caller passes valid handle.
    if let Some(tr) = unsafe { t.as_mut() }
        && tr.depth != 0
    {
        tr.sched_base = saved_base as usize;
        tr.depth -= 1;
    }
}

/// Returns current `(frontier_tokens, winners_len)` for progress reporting.
///
/// # Safety
/// `t`, `tokens_out`, `winners_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_tourn_progress(
    t: *const SiftRsTournament,
    tokens_out: *mut u32,
    winners_out: *mut u32,
) {
    // SAFETY: caller passes valid pointers.
    let Some(tr) = (unsafe { t.as_ref() }) else {
        return;
    };
    // SAFETY: `tokens_out` is null or valid writable.
    if let Some(tk) = unsafe { tokens_out.as_mut() } {
        *tk = tr.frontier_tokens();
    }
    // SAFETY: `winners_out` is null or valid writable.
    if let Some(wl) = unsafe { winners_out.as_mut() } {
        *wl = tr.win.len() as u32;
    }
}
