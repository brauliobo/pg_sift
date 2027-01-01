//! Adds to a group the rows that the index of a source finds for its members.
use super::{Members, ScopeScanRun, ScopeScanSource};
use crate::hooks::{sift_agg_par_run, sift_agg_scope_member_key};
use crate::plan::host::client::{fd_set, fd_set_ptr, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::pg as host_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::store::{self, IndexRun};
use crate::plan::scope::pg_leaf::guc_snapshot;
use core::ffi::{CStr, c_char};
use core::ptr::{self, NonNull};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::pg::pg_try_call;

/// One group of the run and what every source adds to it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GroupInput {
    pub spec: *mut PgNode,
    pub group: NonNull<CSiftAggGroup>,
    pub snapshot: *mut PgNode,
    pub unnests: bool,
}

impl ScopeScanSource {
    pub(super) fn add_index_rows(
        &self,
        input: GroupInput,
        members: &Members,
        serial_why: Option<&CStr>,
        run: &mut ScopeScanRun,
    ) -> Result<(), SiftError> {
        let (plan, spec, member) = (&self.plan, self.plan.spec(), self.member_type()?);
        let array = if members.hash_filter(self)? {
            ptr::null_mut()
        } else {
            tail::construct_array(
                members.arrays.member.cast(),
                member.oid.into(),
                i64::from(member.len) as u64,
                member.by_value.into(),
                member.align.into(),
                members.arrays.n.into(),
            )?
        };
        let planned = serial_why.map_or(ptr::null(), CStr::as_ptr);
        run.serial_because = if guc_snapshot()?.2 > 0 { planned } else { ptr::null() };
        let source = host_pg::alloc_zero(struct_size(SZ_SIFTAGGSCANSRC))?;
        let nkeys = i64::from(self.nkeys) + i64::from(!array.is_null());
        for (field, value) in [
            (FD_SIFTAGGSCANSRC_SPEC, input.spec),
            (FD_SIFTAGGSCANSRC_HEAP, self.heap),
            (FD_SIFTAGGSCANSRC_INDEX, self.rel),
            (FD_SIFTAGGSCANSRC_OPS, plan.ops),
            (FD_SIFTAGGSCANSRC_KEYS, self.keys.cast()),
        ] {
            fd_set_ptr(source, field, value);
        }
        for (field, value) in [
            (FD_SIFTAGGSCANSRC_ROUTER, members.router),
            (FD_SIFTAGGSCANSRC_NKEYS, nkeys as u64),
            (FD_SIFTAGGSCANSRC_RTKEYS, self.runtime_keys as u64),
            (FD_SIFTAGGSCANSRC_NRT, self.nruntime as u64),
        ] {
            fd_set(source, field, value);
        }
        if !array.is_null() {
            let at = self.keys as u64 + i64::from(self.nkeys) as u64 * struct_size(SZ_SCANKEYDATA);
            let column = spec.member_col as i16;
            // SAFETY: the scan keys of the source have room for the key of the members.
            unsafe { pg_try_call(|| sift_agg_scope_member_key(crate::pg::node_ptr(at).cast(), column, array.cast())) }?;
        }
        let read = IndexRun {
            spec: input.spec,
            group: input.group.as_ptr().cast(),
            heap: self.heap,
            index: self.rel,
            keys: self.keys.cast(),
            nkeys: nkeys as u64,
            snapshot: input.snapshot,
            router: crate::pg::node_ptr(members.router),
            stats: ptr::from_mut(&mut run.stats).cast(),
        };
        if input.unnests {
            return store::unnest_run(plan.ops, read);
        }
        let mut serial_because: *const c_char = run.serial_because;
        let workers = if serial_why.is_none() {
            // SAFETY: the source, the group, the members and the statistics live through the run.
            unsafe {
                pg_try_call(|| {
                    sift_agg_par_run(
                        source.cast(),
                        &mut *input.group.as_ptr().cast(),
                        array.cast(),
                        spec.member_col as i16,
                        input.snapshot.cast(),
                        read.stats.cast(),
                        (&raw mut serial_because).cast(),
                    )
                })
            }?
        } else {
            0
        };
        if workers == 0 {
            store::scan_run(plan.ops, read)?;
        }
        (run.workers, run.serial_because) = (workers, serial_because);
        Ok(())
    }
}
