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

/// Values a reader can keep while a row callback reborrows the scan.
#[derive(Debug)]
pub struct ReadProgress {
    pub merging: bool,
    pub time_grain: u32,
    pub keys_read: u64,
    pub inexact: bool,
    pub fallback: Option<&'static core::ffi::CStr>,
}

impl ReadProgress {
    pub(crate) fn begin(st: &super::run::abi::CScopeStateTail) -> Self {
        Self {
            merging: !st.merge.is_null(),
            time_grain: st.time_grain,
            keys_read: 0,
            inexact: st.inexact,
            fallback: None,
        }
    }

    pub(crate) fn finish(self, st: &mut super::run::abi::CScopeStateTail) {
        st.keys_read = st.keys_read.wrapping_add(self.keys_read);
        st.inexact |= self.inexact;
        if let Some(msg) = self.fallback {
            st.fallback = msg.as_ptr();
        }
    }

    pub(crate) fn reject(&mut self, reason: &'static core::ffi::CStr) {
        self.inexact = true;
        self.fallback = Some(reason);
    }
}

pub(crate) struct SummaryReader<'a> {
    pub sp: &'a crate::shared::CScopeSpec,
    pub sc: &'a ScopeHandle,
    pub q: &'a CSiftScopeQueryNeeds,
    pub w: &'a ScopeMonthWindowC,
}

impl SummaryReader<'_> {
    pub(crate) unsafe fn read_key(
        &self,
        st_ref: &mut PgCustomScanState,
        root: Option<&SiftScopeL2RootC>,
        key: i64,
    ) -> Result<(), SiftError> {
        unsafe {
            let st = state_tail(st_ref);
            st.keys_read += 1;
            if let Some(cube) = read_cube(self.sc, root, key, *self.q, self.w, &mut st.inexact)? {
                add_row(st_ref, &cube, key, 0)
            } else if SpecView::new(self.sp).is_scalar() {
                add_row(st_ref, &*scube_none(), 0, 0)
            } else {
                Ok(())
            }
        }
    }

    /// Adds the rows of `key`, one cube for each period; false when the summary cannot answer.
    ///
    /// # Safety
    /// `st_ref` is the running scan over `sc`, and `root` is `None` or the root of `key`.
    pub(crate) unsafe fn read_months(
        &self,
        st_ref: &mut PgCustomScanState,
        root: Option<&SiftScopeL2RootC>,
        key: i64,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller's promises are passed on.
        unsafe {
            let mut read = ReadProgress::begin(state_tail(st_ref));
            read.inexact = false;
            let done = self.w.empty || self.read_periods(st_ref, root, key, &mut read)?;
            let st = state_tail(st_ref);
            read.finish(st);
            Ok(done && !st.inexact)
        }
    }

    unsafe fn read_periods(
        &self,
        st_ref: &mut PgCustomScanState,
        root: Option<&SiftScopeL2RootC>,
        key: i64,
        read: &mut ReadProgress,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller's promises are passed on; each reader fills an empty cube.
        unsafe {
            state_tail(st_ref).keys_read += 1;
            let Self { sp, sc, q, w } = *self;
            let grain = read.time_grain;

            let inexact = &mut read.inexact;
            if grain != GRAIN_MONTH {
                let splits_days = grain == GRAIN_DAY && read.merging && sp.month_shifted && sp.shift_months != 0;
                let mut add = |cube: &SiftScopeCubeAccC, key: i64, period: i32| add_row(st_ref, cube, key, period);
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
                    read.reject(c"the months of the summary are those of UTC, not of the session time zone");
                    return Ok(false);
                }
                let mut cube = OwnedCube::default();
                if window_month_cube(sc, key, *q, w, month, cube.raw_mut(), inexact)? {
                    in_months += cube.row_count;
                    add_row(st_ref, &cube, key, month)?;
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
        &self,
        st_ref: &mut PgCustomScanState,
        keys: Option<&[i64]>,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller's promise is passed on, and each root belongs to its key.
        unsafe {
            let Self { sc, q, w, .. } = *self;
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
            let st = state_tail(st_ref);
            st.keys_read += keys_read;
            st.merged_keys = merged_keys;
            let scalar = SpecView::new(self.sp).is_scalar();
            if let Some(all) = all {
                add_row(st_ref, &all, 0, 0)?;
            } else if scalar {
                add_row(st_ref, &*scube_none(), 0, 0)?;
            }
            let st = state_tail(st_ref);
            st.inexact |= inexact;
            Ok(!st.inexact)
        }
    }
}
