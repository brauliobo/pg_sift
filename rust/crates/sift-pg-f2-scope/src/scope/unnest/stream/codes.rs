//! The keys of a stream that its groups hold as codes, because their values are not integers.

use crate::f2::scope::unnest::two_plan::{t_pg_genkeys_intern, t_pg_genkeys_new, t_pg_genkeys_slice_apply};
use crate::host::{sift_agg_genkeys_bytes, sift_agg_genkeys_datum, sift_agg_genkeys_is};
use crate::shared::{CSiftAggSpec, CSiftBatchSel, CSiftVec};
use core::ffi::c_int;
use core::marker::PhantomData;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftAggGenKeys;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

/// The dictionaries of the coded keys. They live as long as the memory of the scan.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Codes<'a> {
    keys: *mut SiftAggGenKeys,
    coded: u32,
    life: PhantomData<&'a SiftAggGenKeys>,
}

impl<'a> Codes<'a> {
    /// # Safety
    /// The memory context lives for `'a`.
    pub(crate) fn new(cx: &HostMemCtx, spec: &CSiftAggSpec) -> Result<Self, SiftError> {
        unsafe {
            let keys = t_pg_genkeys_new(cx, spec)?;
            let is_coded = |&key: &c_int| !keys.is_null() && sift_agg_genkeys_is(keys.cast(), key);
            let coded = (0..spec.keys.count()).filter(is_coded).fold(0, |coded, key| coded | 1 << key);
            Ok(Self { keys, coded, life: PhantomData })
        }
    }

    pub(crate) const fn has(&self, key: usize) -> bool {
        self.coded >> key & 1 != 0
    }

    /// The value of a coded key.
    pub(crate) fn datum(&self, key: usize, code: i64) -> usize {
        debug_assert!(self.has(key));
        // SAFETY: `keys` is not null when a key is coded, and lives for `'a`.
        unsafe { sift_agg_genkeys_datum(&*self.keys.cast(), key as c_int, code) }
    }

    pub(crate) fn intern(&self, key: usize, datum: usize) -> Result<i64, SiftError> {
        // SAFETY: as in `datum`; the value is one that PostgreSQL made for a key of this type.
        t_pg_genkeys_intern(unsafe { &mut *self.keys }, key as c_int, datum)
    }

    /// The keys of a slice with codes in place of values. `None` when the dictionaries outgrow the budget.
    ///
    /// # Safety
    /// `keys` holds the columns of the slice, one for each key of the arm.
    pub(crate) fn apply<'k>(
        &self,
        rows: &'k CSiftBatchSel,
        keys: &'k [*mut CSiftVec],
        budget: u64,
    ) -> Result<Option<&'k [*mut CSiftVec]>, SiftError> {
        if self.keys.is_null() {
            return Ok(Some(keys));
        }
        // SAFETY: `keys` of this struct lives for `'a`.
        unsafe {
            let bytes = || sift_agg_genkeys_bytes(&*self.keys.cast());
            let Some(left) = budget.checked_sub(bytes()).filter(|&left| left > 0) else {
                return Ok(None);
            };
            let (mut coded, mut ok) = (keys.as_ptr(), false);
            t_pg_genkeys_slice_apply(&mut *self.keys.cast(), left, rows, keys, &mut coded, &mut ok)?;
            Ok((ok && bytes() <= budget).then(|| opt_slice(coded, keys.len())))
        }
    }
}
