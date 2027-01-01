use crate::abi::consts::SIFT_SCOPE_MAX;
use crate::host::f2::sift_rs_f2b_journal_floor_changed;
use crate::host::types::MAINT_HALF;
use crate::{
    scope::journal::SIFT_CONN_OK, scope::journal::SIFT_SCOPE_JOURNALS, scope::journal::ScopeJournals,
    scope::journal::ScopeStamps, scope::journal::SiftConnKeysC, scope::journal::journals_changed,
    scope::journal::journals_open, scope::journal::take_journals_loop,
};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, OpenRel, PgBox};
struct StaleScopeEntry<'a> {
    j: ScopeJournals<'a>,
    now: ScopeStamps,
    vouches: bool,
    members: f64,
}
struct ScopeSnapshot(NonNull<HostSnap>);
impl ScopeSnapshot {
    fn register() -> Result<Self, SiftError> {
        let snap =
            sift_pg_base::guard::host_out(ptr::null_mut(), |o, eb| unsafe { super::ffi::sift_sc_snapshot(o, eb) })?;
        NonNull::new(snap).map(Self).ok_or_else(|| SiftError::invariant("missing scope snapshot"))
    }
    fn get(&self) -> &HostSnap {
        // SAFETY: the registration lasts through this borrow.
        unsafe { self.0.as_ref() }
    }
}
impl Drop for ScopeSnapshot {
    fn drop(&mut self) {
        unsafe { super::ffi::sift_sc_release_snapshot(self.0.as_ptr()) };
    }
}
// Field order closes the heap before releasing the snapshot and then the journals.
// On abort the context frees only storage and the resource owner releases the opens.
#[allow(missing_debug_implementations)]
pub struct ScopeStaleState<'a> {
    index: &'a HostRel,
    _heap: OpenRel,
    snap: ScopeSnapshot,
    entries: [Option<StaleScopeEntry<'a>>; SIFT_SCOPE_MAX],
    floored: Option<bool>,
}
pub unsafe fn sift_rs_scope_stale_begin<'a>(
    index: &'a HostRel,
    mcxt: McxtRef<'a>,
) -> Result<Option<PgBox<'a, ScopeStaleState<'a>>>, SiftError> {
    let Some((n, oid)) = (unsafe { super::host_b2::stale_scopes(index) })? else { return Ok(None) };
    if n > SIFT_SCOPE_MAX {
        return Err(SiftError::invariant("invalid scope count"));
    }
    let mut st = mcxt.boxed(ScopeStaleState {
        index,
        _heap: super::decl::open_scope_table(oid)?,
        snap: ScopeSnapshot::register()?,
        entries: [const { None }; SIFT_SCOPE_MAX],
        floored: None,
    })?;
    for i in 0..n {
        let mut j = ScopeJournals::empty(index, i as i32);
        let mut now = ScopeStamps::default();
        let mut vouches = false;
        let mut members = 1.0f64;
        if journals_open(&mut j)? {
            let why = take_journals_loop(&j, st.snap.get(), &mut now)?;
            vouches = why == SIFT_CONN_OK;
            let table = j.table(0)?;
            let rc0_rows: f64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::ffi::sift_sc_rows(table.as_ptr(), output, eb)
            })?;
            let mut rsum = rc0_rows;
            if j.n > 1 {
                let table = j.table(2)?;
                let rc2_rows: f64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                    super::ffi::sift_sc_rows(table.as_ptr(), output, eb)
                })?;
                rsum += rc2_rows;
            }
            members = rsum.max(1.0);
        }
        st.entries[i] = Some(StaleScopeEntry { j, now, vouches, members });
    }
    Ok(Some(st))
}
pub fn sift_rs_scope_refresh_balance(st: &ScopeStaleState<'_>) -> Result<(u64, f64), SiftError> {
    let mut vouch_mask = 0u64;
    for (i, e) in st.entries.iter().flatten().enumerate() {
        if e.vouches {
            vouch_mask |= 1u64 << i;
        }
    }
    let dc = unsafe { super::host_b2::dir_summary(st.index, st.entries.iter().flatten().count() as i64, vouch_mask) }?;
    Ok((dc.paid, MAINT_HALF * super::host_b2::refresh_price(dc.rows, dc.entries, dc.columns)))
}
pub(super) fn sift_rs_scope_floor_stale(st: &mut ScopeStaleState<'_>) -> Result<bool, SiftError> {
    if let Some(stale) = st.floored {
        return Ok(stale);
    }
    unsafe {
        let stored = super::host_b2::dir_summary(st.index, st.entries.iter().flatten().count() as i64, 0)?.stored;
        let pct = super::host_b2::scope_refresh_pct();
        let mut stale = false;
        if stored {
            for (i, e) in st.entries.iter().flatten().enumerate() {
                if !e.vouches {
                    continue;
                }
                let stamp = super::host_b2::scope_floor_get(st.index, i as i32)?;
                let mut stored_lin = [0u64; SIFT_SCOPE_JOURNALS];
                let mut live_lin = [0u64; SIFT_SCOPE_JOURNALS];
                for k in 0..SIFT_SCOPE_JOURNALS {
                    stored_lin[k] = stamp[k].lineage;
                    live_lin[k] = if k < e.j.n { e.now[k].lineage } else { 0 };
                }
                if sift_rs_f2b_journal_floor_changed(
                    stored_lin.as_ptr(),
                    SIFT_SCOPE_JOURNALS as u32,
                    live_lin.as_ptr(),
                    e.j.n as u32,
                ) {
                    stale = true;
                    break;
                }
                let limit = e.members * pct / 100.0;
                let mut keys = SiftConnKeysC::default();
                let why =
                    journals_changed(&e.j, &stamp, st.snap.get(), (limit.max(1.0)) as u32, None, None, &mut keys)?;
                if why != SIFT_CONN_OK {
                    stale = true;
                    break;
                }
                let many = f64::from(keys.n) >= limit;
                crate::host::f1::sift_conn_keys_free(&mut keys);
                if many {
                    stale = true;
                    break;
                }
            }
            if !stale {
                let (paid, half) = sift_rs_scope_refresh_balance(st)?;
                stale = paid as f64 >= half;
            }
        }
        st.floored = Some(stale);
        Ok(stale)
    }
}
