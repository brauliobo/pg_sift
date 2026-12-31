//! Reads the cubes of a summary: those of one key month by month, or those of many keys joined.

use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::{SIFT_SCOPE_NO_MONTH, check_interrupts_rs};
use crate::f2::scope::store::added_rows::added_keys;
use crate::f2::scope::store::delta::serve::{CSiftScopeQueryNeeds, key_cube};
use crate::scope::exec::run::abi::{SpecView, flat_need};
use crate::scope::exec::run::cube::{OwnedCube, scope_root_at_or_find, scube_flatten_leaves, scube_none};
use crate::scope::exec::run::dim_fetch::{read_cube, window_month_cube};
use crate::scope::exec::run::exec::add_row;
use crate::scope::exec::run::execution::pg_scope_date_utc_safe;
use crate::scope::exec::run::pg::state_tail;
use crate::scope::exec::run::time_member::{key_months, read_non_month_grain};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::SiftScopeCubeAccC;
use core::ptr;
use sift_abi::PgCustomScanState;
use sift_abi::pg::DATEOID;
use sift_f2_agg::scope::exec::{GRAIN_DAY, GRAIN_MONTH};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;

/// Walks the keys of a summary together with those of rows added since, in their order.
pub(crate) struct AllKeys<'a> {
    sc: &'a ScopeHandle,
    added: std::iter::Peekable<std::vec::IntoIter<i64>>,
    ord: u32,
}

impl<'a> AllKeys<'a> {
    pub(crate) fn new(sc: &'a ScopeHandle) -> Self {
        Self { sc, added: added_keys(sc).into_iter().peekable(), ord: 0 }
    }

    /// The next key, and whether `root` now holds its root; only added rows have it otherwise.
    pub(crate) fn next(&mut self, root: &mut SiftScopeL2RootC) -> Result<Option<(i64, bool)>, SiftError> {
        if self.ord < self.sc.meta().hdr.nkeys
            && let Some(key) = scope_root_at_or_find(self.sc, true, i64::from(self.ord), root)?
            && self.added.peek().is_none_or(|&added| key <= added)
        {
            self.ord += 1;
            self.added.next_if_eq(&key);
            return Ok(Some((key, true)));
        }
        Ok(self.added.next().map(|key| (key, false)))
    }
}

/// Adds the rows of `key`, one cube for each period; false when the summary cannot answer.
///
/// # Safety
/// `st_ref` is the running scan over `sc`, and `root` is `None` or the root of `key`.
pub(crate) unsafe fn read_months(
    st_ref: &mut PgCustomScanState,
    sc: &ScopeHandle,
    root: Option<&SiftScopeL2RootC>,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    // SAFETY: the caller's promises are passed on.
    unsafe {
        let mut inexact = false;
        let done = w.empty || read_periods(st_ref, sc, root, key, q, w, &mut inexact)?;
        let st = state_tail(st_ptr);
        st.inexact |= inexact;
        Ok(done && !st.inexact)
    }
}

unsafe fn read_periods(
    st_ref: &mut PgCustomScanState,
    sc: &ScopeHandle,
    root: Option<&SiftScopeL2RootC>,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    inexact: &mut bool,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    // SAFETY: the caller's promises are passed on; each reader fills an empty cube.
    unsafe {
        let st = state_tail(st_ptr);
        st.keys_read += 1;
        let (sp, grain) = (&*st.spec, st.time_grain);
        let mut add = |cube: &SiftScopeCubeAccC, key: i64, period: i32| add_row(&mut *st_ptr, cube, key, period);
        if grain != GRAIN_MONTH {
            let splits_days = grain == GRAIN_DAY && !st.merge.is_null() && sp.month_shifted && sp.shift_months != 0;
            return Ok(!splits_days && read_non_month_grain(sc, sp, grain, root, key, *q, w, inexact, &mut add)?);
        }
        let months = key_months(sc, root, key, q, Some(w), inexact)?;
        if *inexact {
            return Ok(false);
        }
        let mut in_months = 0u64;
        for month in months {
            check_interrupts_rs()?;
            if w.ranged && !(w.first..=w.last).contains(&month) {
                continue;
            }
            if sp.time_type == DATEOID && sp.month_utc && !pg_scope_date_utc_safe(GRAIN_MONTH, month) {
                state_tail(st_ptr).fallback =
                    c"the months of the summary are those of UTC, not of the session time zone".as_ptr();
                *inexact = true;
                return Ok(false);
            }
            let mut cube = OwnedCube::default();
            if window_month_cube(sc, key, *q, w, month, cube.raw_mut(), inexact)? {
                in_months += cube.row_count;
                add(&cube, key, month)?;
            }
        }
        if w.ranged {
            return Ok(true);
        }
        let (mut all, mut exact) = (OwnedCube::default(), false);
        let whole = CSiftScopeQueryNeeds { month: SIFT_SCOPE_NO_MONTH, ..*q };
        let has = key_cube(sc, key, &whole, all.raw_mut(), &mut exact)?;
        *inexact |= !exact;
        Ok(in_months == if has { all.row_count } else { 0 })
    }
}

/// Adds the joined cube of `keys`, or of all keys; false when the summary cannot answer.
///
/// # Safety
/// `st_ref` is the running scan over `sc`.
pub(crate) unsafe fn read_merged(
    st_ref: &mut PgCustomScanState,
    sc: &ScopeHandle,
    keys: Option<&[i64]>,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    let st_ptr = ptr::from_mut(st_ref);
    // SAFETY: the caller's promise is passed on, and each root belongs to its key.
    unsafe {
        let flat = flat_need(q);
        let (mut keys_read, mut merged_keys, mut inexact) = (0, 0, false);
        let mut all: Option<OwnedCube> = None;
        let mut named = keys.map(<[i64]>::iter);
        let mut every = named.is_none().then(|| AllKeys::new(sc));
        loop {
            let mut root = SiftScopeL2RootC::default();
            let next = match (&mut named, &mut every) {
                (Some(named), _) => match named.next() {
                    Some(&key) => Some((key, scope_root_at_or_find(sc, false, key, &mut root)?.is_some())),
                    None => None,
                },
                (None, Some(every)) => every.next(&mut root)?,
                (None, None) => None,
            };
            let Some((key, has_root)) = next else { break };
            keys_read += 1;
            let root_ref = has_root.then_some(&root);
            let Some(mut cube) = read_cube(sc, root_ref, key, *q, w, &mut inexact)? else { continue };
            merged_keys += i64::from(cube.row_count > 0);
            if flat {
                scube_flatten_leaves(cube.raw_mut());
            }
            match &mut all {
                Some(all) => all.merge(&cube)?,
                None => all = Some(cube),
            }
        }
        let st = state_tail(st_ptr);
        st.keys_read += keys_read;
        st.merged_keys = merged_keys;
        let scalar = st.spec.as_ref().map(SpecView::new).is_some_and(|v| v.is_scalar());
        if let Some(all) = all {
            add_row(st_ref, &all, 0, 0)?;
        } else if scalar {
            add_row(st_ref, &*scube_none(), 0, 0)?;
        }
        let st = state_tail(st_ptr);
        st.inexact |= inexact;
        Ok(!st.inexact)
    }
}
