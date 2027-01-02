//! Asks the predicate of a derived index about rows of a base part.
use super::abi::{CDerivedBase, CPart, CPreaggIndexSpec, CPreaggPartInput, CSiftColRemap};
use super::build_read::{
    retain_passing_rows, sift_preagg_dv_diff_excluded, sift_preagg_physical_columns, sift_preagg_want_predicate,
};
use crate::f2::preagg::derived::v4_api::sift_derived_predicate_end;
use crate::f2::preagg::pdl::derived_run::sift_derived_predicate_begin;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};

pub(crate) struct RowFilter<'a> {
    input: CPreaggPartInput,
    /// The columns that the predicate reads, and where the part stores them.
    columns: (*const bool, *const bool),
    scratch: McxtRef<'a>,
}

impl RowFilter<'_> {
    crate::scope::store::pg::pg_safe_methods! {
            /// Opens the predicate in the current context.
            ///
            /// # Safety
            /// The relations and the part are open, the part stores its columns as `remap` says, and the current context
            /// outlives the filter.
            pub(crate) open(heap: *mut HostRel, base: *const CDerivedBase, spec: &CPreaggIndexSpec, part: *const CPart, remap: *const CSiftColRemap,) -> Result<Self, SiftError> => {
    // SAFETY: the caller upholds the same contract.
            let cx = { McxtRef::from_raw(ptr::null_mut()) };
            // SAFETY: as above.
            let predicate = cx.alloc(guard(|| { sift_derived_predicate_begin(&*heap, sift_pg_base::pg::borrow::PgRef::from_raw(spec.predicate)) })?)?;
            let (dv, cd_map, local_dicts) = (ptr::null(), ptr::null_mut(), ptr::null_mut());
            let input = CPreaggPartInput { base, part, remap, predicate, dv, cd_map, local_dicts };
            let wanted_slice = cx.alloc_zeroed_slice(spec.plan.ncols.max(1) as usize)?;
            let wanted = wanted_slice.as_mut_ptr();
            // SAFETY: `wanted` has an entry for each column.
            let stored = guard(|| {
                sift_preagg_want_predicate(&input, wanted_slice);
                sift_preagg_physical_columns(&input, wanted_slice)
            })?;
            Ok(Self { input, columns: (wanted, stored), scratch: cx.child(c"sift predicate of deleted rows")? })
            };
        }

    crate::scope::store::pg::pg_safe_methods! {
            /// Moves the rows of a granule that pass to the front, and returns their number.
            /// Returns `None` if the predicate cannot be asked.
            ///
            /// # Safety
            /// `desc` is the granule of the part, and the rows are in it.
            pub(crate) retain(&self, granule: u32, desc: &CSiftGranuleDesc, rows: &mut [u16],) -> Result<Option<usize>, SiftError> => {
    let (input, columns, scratch) = (&self.input, self.columns, self.scratch.as_ptr());
            // SAFETY: the caller upholds the same contract, and the part is open.
            guard(|| {
                retain_passing_rows(input, columns, granule, desc, rows, sift_pg_base::pg::context(scratch))
            })?
            };
        }

    /// Whether no row passes that `deletes` have in a granule and `stored` lack in `stored_slot`.
    ///
    /// # Safety
    /// As for [`retain`](Self::retain), and both are lists of deletes of the part.
    pub(crate) fn passes_no_new_delete(
        &self,
        granule: u32,
        desc: &CSiftGranuleDesc,
        (stored, stored_slot): (Option<sift_pg_f2_storage::storage::abi::Deletes<'_>>, u32),
        deletes: Option<sift_pg_f2_storage::storage::abi::Deletes<'_>>,
    ) -> Result<bool, SiftError> {
        let (input, (wanted, columns), scratch) = (&self.input, self.columns, self.scratch.as_ptr());
        let stored = stored.map_or(ptr::null(), |d| core::ptr::from_ref(d.as_raw())).cast();
        let deletes = deletes.map_or(ptr::null(), |d| core::ptr::from_ref(d.as_raw())).cast();
        // SAFETY: the caller upholds the same contract, and the part is open.
        guard(|| unsafe {
            sift_preagg_dv_diff_excluded(
                input,
                desc,
                granule,
                stored,
                stored_slot,
                deletes,
                wanted,
                columns,
                sift_pg_base::pg::context(scratch),
            )
        })?
    }

    pub(crate) fn close(self) -> Result<(), SiftError> {
        // SAFETY: the predicate was opened with the filter.
        Ok(guard(|| unsafe { sift_derived_predicate_end(&mut *self.input.predicate.cast_mut().cast()) })?)
    }
}
