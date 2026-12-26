//! Rust orchestration for `SiftScopeStale` refresh balance and floor staleness (`col_scope_journal.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::host::f2::sift_rs_f2b_journal_floor_changed;
use crate::{
    pg_prim::CpgCall, pg_prim::cpg_call, pg_prim::register_box_drop,
    pg_prim::sift_cpg_mcxt_disarm_drop,
};
use crate::{
    scope::journal::ACCESS_SHARE_LOCK, scope::journal::OP_CONN_KEYS_FREE,
    scope::journal::OP_CONN_ROWS, scope::journal::OP_DIR_SUMMARY, scope::journal::OP_REFRESH_PRICE,
    scope::journal::OP_SCOPE_FLOOR_GET, scope::journal::OP_SCOPE_REFRESH_PCT,
    scope::journal::OP_STALE_CLOSE, scope::journal::OP_STALE_OPEN, scope::journal::SIFT_CONN_OK,
    scope::journal::SIFT_SCOPE_JOURNALS, scope::journal::ScopeJournals,
    scope::journal::SiftConnKeysC, scope::journal::SiftConnStampC,
    scope::journal::journals_changed, scope::journal::journals_open,
    scope::journal::sift_cpg_sj_op, scope::journal::take_journals_loop,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_stale_begin(
    index: *mut c_void,
    mcxt: *mut HostMemCtx,
    out_st: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out_st = ptr::null_mut() };
        let mut oc = CpgCall::default();
        oc.p[0] = index;
        cpg_call(sift_cpg_sj_op, OP_STALE_OPEN, &mut oc)?;
        let n = oc.i[0] as usize;
        if n == 0 {
            return Ok(());
        }
        let heap = oc.p[1];
        let snap = oc.p[2];
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            let mut j = ScopeJournals::empty(index, i as c_int);
            let mut now = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
            let mut vouches = false;
            let mut members = 1.0f64;
            if journals_open(index, i as c_int, ACCESS_SHARE_LOCK as i64, &mut j)? {
                let why = take_journals_loop(&j, snap, now.as_mut_ptr())?;
                vouches = why == SIFT_CONN_OK;
                let mut rc0 = CpgCall::default();
                rc0.p[0] = j.rel[0];
                cpg_call(sift_cpg_sj_op, OP_CONN_ROWS, &mut rc0)?;
                let mut rsum = rc0.d[0];
                if j.n > 1 {
                    let mut rc2 = CpgCall::default();
                    rc2.p[0] = j.rel[2];
                    cpg_call(sift_cpg_sj_op, OP_CONN_ROWS, &mut rc2)?;
                    rsum += rc2.d[0];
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
    let mut dc = CpgCall::default();
    dc.p[0] = st.index;
    dc.u[0] = vouch_mask;
    dc.i[0] = st.entries.len() as i64;
    cpg_call(sift_cpg_sj_op, OP_DIR_SUMMARY, &mut dc)?;
    let paid = dc.u[1];
    let rows = dc.u[2];
    let entries = dc.u[3];
    let entry_columns = dc.d[0];
    let mut pc = CpgCall::default();
    pc.u[0] = rows;
    pc.u[1] = entries;
    pc.d[0] = entry_columns;
    cpg_call(sift_cpg_sj_op, OP_REFRESH_PRICE, &mut pc)?;
    Ok((paid, MAINT_HALF * pc.d[1]))
}

/// `sift_scope_refresh_balance` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_refresh_balance(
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_floor_stale(
    st_p: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let st = unsafe { &mut *st_p.cast::<ScopeStaleState>() };
        if st.floored == 0 {
            let mut dc = CpgCall::default();
            dc.p[0] = st.index;
            dc.u[0] = 0;
            dc.i[0] = st.entries.len() as i64;
            cpg_call(sift_cpg_sj_op, OP_DIR_SUMMARY, &mut dc)?;
            let stored = dc.b[0];
            let mut pct_c = CpgCall::default();
            cpg_call(sift_cpg_sj_op, OP_SCOPE_REFRESH_PCT, &mut pct_c)?;
            let pct = pct_c.i[0] as f64;
            let mut stale = false;
            if stored {
                for (i, e) in st.entries.iter().enumerate() {
                    if !e.vouches {
                        continue;
                    }
                    let mut stamp = [SiftConnStampC::default(); SIFT_SCOPE_JOURNALS];
                    let mut fc = CpgCall::default();
                    fc.p[0] = st.index;
                    fc.p[1] = stamp.as_mut_ptr().cast();
                    fc.i[0] = i as i64;
                    cpg_call(sift_cpg_sj_op, OP_SCOPE_FLOOR_GET, &mut fc)?;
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
                    let mut kc = CpgCall::default();
                    kc.p[0] = (&mut keys as *mut SiftConnKeysC).cast();
                    cpg_call(sift_cpg_sj_op, OP_CONN_KEYS_FREE, &mut kc)?;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_stale_end(
    st_p: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if st_p.is_null() {
            return Ok(());
        }
        let mut st = unsafe { Box::from_raw(st_p.cast::<ScopeStaleState>()) };
        unsafe { sift_cpg_mcxt_disarm_drop(st.drop_slot) };
        let mut cc = CpgCall::default();
        cc.p[0] = st.heap;
        cc.p[1] = st.snap;
        cpg_call(sift_cpg_sj_op, OP_STALE_CLOSE, &mut cc)?;
        for e in &mut st.entries {
            e.j.close()?;
        }
        Ok(())
    })
}
