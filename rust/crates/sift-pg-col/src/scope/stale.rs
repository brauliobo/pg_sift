//! Rust orchestration for `SiftScopeStale` refresh balance and floor staleness (`col_scope_journal.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::host::f2::sift_rs_f2b_journal_floor_changed;
use crate::{pg_prim::register_box_drop, pg_prim::sift_cpg_mcxt_disarm_drop};
use crate::{
    scope::journal::ACCESS_SHARE_LOCK, scope::journal::SIFT_CONN_OK,
    scope::journal::SIFT_SCOPE_JOURNALS, scope::journal::ScopeJournals,
    scope::journal::SiftConnKeysC, scope::journal::SiftConnStampC,
    scope::journal::journals_changed, scope::journal::journals_open,
    scope::journal::take_journals_loop,
};

use crate::host::types::MAINT_HALF;

/* ---- SiftScopeStale ---- */

struct StaleScopeEntry {
    j: ScopeJournals,
    now: [SiftConnStampC; SIFT_SCOPE_JOURNALS],
    vouches: bool,
    members: f64,
}

struct ScopeStaleState {
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    priced: i8,
    floored: i8,
    drop_slot: *mut c_void,
    entries: Vec<StaleScopeEntry>,
}

unsafe extern "C" fn drop_stale_state(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<ScopeStaleState>()) });
    }
}

/// `sift_scope_stale_begin` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_stale_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    out_st: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_st = ptr::null_mut() };
        let mut oc_count: i64 = Default::default();
        let mut oc_heap: *mut c_void = Default::default();
        let mut oc_snapshot: *mut c_void = Default::default();
        crate::guard::host_try(|eb| unsafe {
            super::host_b2::stale_open(index, &mut oc_count, &mut oc_heap, &mut oc_snapshot, eb)
        })?;
        let n = oc_count as usize;
        if n == 0 {
            return Ok(());
        }
        let heap = oc_heap;
        let snap = oc_snapshot;
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let mut j = ScopeJournals::empty(index, i as c_int);
            let mut now = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            let mut vouches = false;
            let mut members = 1.0f64;
            if journals_open(index, i as c_int, ACCESS_SHARE_LOCK as i64, &mut j)? {
                let why = take_journals_loop(&j, snap, now.as_mut_ptr())?;
                vouches = why == SIFT_CONN_OK;
                let mut rc0_rows: f64 = Default::default();
                crate::guard::host_try(|eb| unsafe {
                    super::ffi::sift_sc_rows(j.rel[0], &mut rc0_rows, eb)
                })?;
                let mut rsum = rc0_rows;
                if j.n > 1 {
                    let mut rc2_rows: f64 = Default::default();
                    crate::guard::host_try(|eb| unsafe {
                        super::ffi::sift_sc_rows(j.rel[2], &mut rc2_rows, eb)
                    })?;
                    rsum += rc2_rows;
                }
                members = rsum.max(1.0);
            }
            entries.push(StaleScopeEntry {
                j,
                now,
                vouches,
                members,
            });
        }
        let raw = Box::into_raw(Box::new(ScopeStaleState {
            index,
            heap,
            snap,
            priced: 0,
            floored: 0,
            drop_slot: ptr::null_mut(),
            entries,
        }));
        let slot = unsafe { register_box_drop(mcxt, raw, drop_stale_state)? };
        unsafe { (*raw).drop_slot = slot };
        unsafe { *out_st = raw.cast() };
        Ok(())
    })
}

fn compute_refresh_balance(st: &ScopeStaleState) -> Result<(u64, f64), SiftError> {
    let mut vouch_mask = 0u64;
    for (i, e) in st.entries.iter().enumerate() {
        if e.vouches {
            vouch_mask |= 1u64 << i;
        }
    }
    let mut dc_paid: u64 = Default::default();
    let mut dc_rows: u64 = Default::default();
    let mut dc_entries: u64 = Default::default();
    let mut dc_columns: f64 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_b2::dir_summary(
            st.index,
            st.entries.len() as i64,
            vouch_mask,
            &mut dc_paid,
            &mut dc_rows,
            &mut dc_entries,
            &mut dc_columns,
            &mut Default::default(),
            eb,
        )
    })?;
    let paid = dc_paid;
    let rows = dc_rows;
    let entries = dc_entries;
    let entry_columns = dc_columns;
    let mut pc_price: f64 = Default::default();
    crate::guard::host_try(|eb| unsafe {
        super::host_b2::refresh_price(rows, entries, entry_columns, &mut pc_price, eb)
    })?;
    Ok((paid, MAINT_HALF * pc_price))
}

/// `sift_scope_refresh_balance` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_refresh_balance(
    st_p: *mut c_void,
    paid_out: *mut u64,
    half_out: *mut f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let st = unsafe { &*st_p.cast::<ScopeStaleState>() };
        let (paid, half) = compute_refresh_balance(st)?;
        unsafe {
            *paid_out = paid;
            *half_out = half;
        }
        Ok(())
    })
}

/// `sift_scope_floor_stale` in Rust.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_floor_stale(
    st_p: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let st = unsafe { &mut *st_p.cast::<ScopeStaleState>() };
        if st.floored == 0 {
            let mut dc_stored: bool = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_b2::dir_summary(
                    st.index,
                    st.entries.len() as i64,
                    0,
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut Default::default(),
                    &mut dc_stored,
                    eb,
                )
            })?;
            let stored = dc_stored;
            let mut pct_c_percent: i64 = Default::default();
            crate::guard::host_try(|eb| unsafe {
                super::host_b2::scope_refresh_pct(&mut pct_c_percent, eb)
            })?;
            let pct = pct_c_percent as f64;
            let mut stale = false;
            if stored {
                for (i, e) in st.entries.iter().enumerate() {
                    if !e.vouches {
                        continue;
                    }
                    let mut stamp = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                    crate::guard::host_try(|eb| unsafe {
                        super::host_b2::scope_floor_get(
                            st.index,
                            stamp.as_mut_ptr().cast(),
                            i as i64,
                            eb,
                        )
                    })?;
                    let mut stored_lin = [0u64; SIFT_SCOPE_JOURNALS];
                    let mut live_lin = [0u64; SIFT_SCOPE_JOURNALS];
                    for k in 0..SIFT_SCOPE_JOURNALS {
                        stored_lin[k] = stamp[k].lineage;
                        live_lin[k] = if k < e.j.n { e.now[k].lineage } else { 0 };
                    }
                    if unsafe {
                        sift_rs_f2b_journal_floor_changed(
                            stored_lin.as_ptr(),
                            SIFT_SCOPE_JOURNALS as u32,
                            live_lin.as_ptr(),
                            e.j.n as u32,
                        )
                    } {
                        stale = true;
                        break;
                    }
                    let limit = e.members * pct / 100.0;
                    let mut keys = SiftConnKeysC::default();
                    let why = journals_changed(
                        &e.j,
                        stamp.as_ptr(),
                        st.snap,
                        (limit.max(1.0)) as u32,
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                        &mut keys,
                    )?;
                    if why != SIFT_CONN_OK {
                        stale = true;
                        break;
                    }
                    let many = f64::from(keys.n) >= limit;
                    crate::guard::host_try(|eb| unsafe {
                        super::host_b2::conn_keys_free((&mut keys as *mut SiftConnKeysC).cast(), eb)
                    })?;
                    if many {
                        stale = true;
                        break;
                    }
                }
                if !stale {
                    if st.priced == 0 {
                        let (paid, half) = compute_refresh_balance(st)?;
                        st.priced = if (paid as f64) >= half { 1 } else { -1 };
                    }
                    stale = st.priced > 0;
                }
            }
            st.floored = if stale { 1 } else { -1 };
        }
        unsafe { *out = st.floored > 0 };
        Ok(())
    })
}

/// `sift_scope_stale_end` in Rust.
///
/// # Safety
/// `st_p` and `eb` must be valid.
pub unsafe fn sift_rs_scope_stale_end(st_p: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if st_p.is_null() {
            return Ok(());
        }
        let mut st = unsafe { Box::from_raw(st_p.cast::<ScopeStaleState>()) };
        unsafe { sift_cpg_mcxt_disarm_drop(st.drop_slot) };
        crate::guard::host_try(|eb| unsafe { super::host_b2::stale_close(st.heap, st.snap, eb) })?;
        for e in &mut st.entries {
            e.j.close()?;
        }
        Ok(())
    })
}
