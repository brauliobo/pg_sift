//! Adds to a group the rows that the index of a source finds for its members.
use super::{Members, ScopeScanRun, ScopeScanSource};
use crate::hooks::{sift_agg_par_run, sift_agg_scope_member_key};
use sift_abi::HostSnap;
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc;

use crate::plan::scope::pg::store;
use crate::plan::scope::pg_leaf::guc_snapshot;
use core::ffi::{CStr, c_char};
use core::ptr::{self, NonNull};

use sift_host::SiftError;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::pg::pg_try_call;

/// One group of the run and what every source adds to it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GroupInput<'a> {
    pub source: CSiftAggScanSrc,
    pub group: NonNull<CSiftAggGroup>,
    pub snapshot: &'a HostSnap,
    pub unnest: Option<sift_pg_agg_exec::abi::win_topn::UnnestRun>,
}

impl GroupInput<'_> {
    pub fn read(&self, stats: &mut CSiftAggScanStats) -> Result<(), SiftError> {
        if let Some(run) = self.unnest {
            return store::unnest_run(run, &self.source, self.group, self.snapshot, stats);
        }
        store::scan(&self.source, self.group, self.snapshot, stats)
    }
}

impl ScopeScanSource {
    pub(super) fn add_index_rows(
        &self,
        mut input: GroupInput<'_>,
        members: &Members,
        serial_why: Option<&CStr>,
        run: &mut ScopeScanRun,
    ) -> Result<(), SiftError> {
        let (spec, member) = (&self.plan.spec, self.member_type()?);
        let array = if members.hash_filter(self)? {
            ptr::null_mut()
        } else {
            let values = members.values();
            crate::plan::host::pg::construct_array(
                values.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                member.oid.into(),
                u64::from(member.by_value) | (u64::from(member.align) << 8),
                values.len() as i64,
                i64::from(member.len),
            )?
        };
        run.serial_because = if guc_snapshot()?.2 > 0 { serial_why.map(CStr::to_owned) } else { None };
        let source = &mut input.source;
        if !array.is_null() {
            let column = spec.member_col as i16;
            // SAFETY: qual_scankeys reserved one extra entry after the keys of the query.
            unsafe {
                pg_try_call(|| {
                    sift_agg_scope_member_key(source.keys.add(source.nkeys as usize).cast(), column, array.cast())
                })
            }?;
            source.nkeys += 1;
        }
        if input.unnest.is_some() {
            return input.read(&mut run.stats);
        }
        let mut serial_because: *const c_char = ptr::null();
        let workers = if serial_why.is_none() {
            // SAFETY: the source, the group, the members and the statistics live through the run.
            unsafe {
                pg_try_call(|| {
                    sift_agg_par_run(
                        source,
                        &mut *input.group.as_ptr().cast(),
                        array.cast(),
                        spec.member_col as i16,
                        input.snapshot.as_ptr(),
                        (&raw mut run.stats).cast(),
                        (&raw mut serial_because).cast(),
                    )
                })
            }?
        } else {
            0
        };
        if workers == 0 {
            input.read(&mut run.stats)?;
        }
        run.workers = workers;
        if !serial_because.is_null() {
            run.serial_because = Some(unsafe { CStr::from_ptr(serial_because) }.to_owned());
        }
        Ok(())
    }
}
