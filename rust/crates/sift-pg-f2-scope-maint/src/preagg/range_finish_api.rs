use super::api::CPreaggMergePart;
use super::api::abi::{CDerivedBase, CPreaggDvState};
use super::api::build_idx::sift_preagg_write_payload;
use super::api::cd_stamp::sift_preagg_rollup_partials;
use super::api::contrib_tree::{
    sift_preagg_contrib_tree_finish, sift_preagg_mark_global_members, sift_preagg_record_mergeable,
};
use super::api::delta_merge::{
    sift_preagg_dv_subtract_section, sift_preagg_global_subtract_ledger, sift_preagg_merge_inputs,
};
use super::api::engine_v2::sift_preagg_part_open;
use super::api::merge_idx::sift_preagg_global_merge;
use super::derived_ledger_api::CDerivedOutput;
use super::derived_ledger_api::{
    sift_derived_append, sift_derived_append_carried, sift_derived_get, sift_derived_lower, sift_derived_record,
};
use super::f2c_phase_visit;
use super::plan::SiftPreaggPlan;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::host::sift_f2_store_attr_leaves;
pub(crate) use crate::host::sift_meta_resolve_minor;
use crate::preagg::api::abi::{CPreaggIndexSpec, derived_build_guard_ptr};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::shared::{CPartIn, CSecDirEntry, CSecInput, CSiftPart, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_preagg::global_finish::{GlobalStep, RootState, SiftGlobalTally, carried_by_partial_step, keep_root};
use sift_f2_preagg::merge_plan::plan_write_ranges;
use sift_f2_preagg::ops_abi_types::PreaggRange;
use sift_f2_preagg::quantile_walk::is_global_member;
const F2C_PV_PREAGG_INDEX_FINISH: c_int = 57;
const F2C_PV_MARK_INPUTS: c_int = 58;
use crate::f2::consts::{
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GLOBAL_GEN, SIFT_PREAGG_GLOBAL,
    SIFT_PSTREAM_MERGE_ONLY, SIFT_SEC_FLAG_INLINE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS,
    SIFT_PREAGG_GRANULE,
};
const FIRST_LOW_INVALID_HEAP_ATTR: c_int = -7;
#[derive(Default)]
struct PreaggSpecInfo {
    granularity: c_int,
    ncols: c_int,
    has_lookup: bool,
    summary_flags: u32,
    plan: *const SiftPreaggPlan,
    input_leaves_ptr: *mut *mut sift_abi::PgBitmapset,
}
use crate::f2::preagg::common::sift_part_write;
unsafe fn sift_part_in_memory(
    rel: *mut sift_abi::HostRel,
    part_in: *const CPartIn,
    desc: *mut SiftPartDesc,
) -> *const sift_pg_col::host::types::CSiftPart {
    unsafe { crate::host::sift_part_in_memory(rel, part_in, desc.cast()).cast_const() }
}
#[inline]
unsafe fn read_spec_info(spec: *const CPreaggIndexSpec) -> PreaggSpecInfo {
    unsafe {
        let s = &*spec.cast::<super::api::abi::CPreaggIndexSpec>();
        PreaggSpecInfo {
            granularity: s.granularity,
            ncols: s.plan.ncols,
            has_lookup: !s.lookup.decl.is_null(),
            summary_flags: s.stream_caps.summary_flags,
            plan: &raw const s.plan,
            input_leaves_ptr: (&raw const s.input_leaves).cast_mut(),
        }
    }
}
unsafe extern "C" {
    fn bms_add_range(a: *mut sift_abi::PgBitmapset, lower: c_int, upper: c_int) -> *mut sift_abi::PgBitmapset;
}
use crate::f2::preagg::common::bms_add_member;
use crate::f2::preagg::common::{sift_manifest_new_gen, sift_uncommitted_guard_track_part};
use sift_pg_core::sys::runtime::spool::{sift_spool_len, sift_spool_rewind, sift_spool_seek, sift_spool_spilled};
/// Opens the section `data` of `range` as a merge input.
unsafe fn open_range(
    index: *mut sift_abi::HostRel,
    ncols: c_int,
    range: &PreaggRange,
    data: *const u8,
) -> CPreaggMergePart {
    unsafe {
        let secdir = host_alloc_array::<CSecDirEntry>(1, true);
        (*secdir).tag = SEC_PREAGG;
        (*secdir).flags = SIFT_SEC_FLAG_INLINE;
        (*secdir).len = range.len;
        let part = host_alloc_array::<CSiftPart>(1, true);
        let mut parts: sift_pg_col::host::types::CSiftPartParts = sift_pg_base::zero::FromZeros::new_zeroed();
        parts.hdr.ncols = ncols as u16;
        parts.hdr.ngranules = range.ngranules;
        parts.hdr.nsec = 1;
        parts.secdir = secdir;
        parts.inline_payload = data.cast_mut().cast::<c_char>();
        parts.inline_len = range.len as u32;
        if let Ok(p) = CSiftPart::from_parts(parts) {
            *part = p;
        }
        CPreaggMergePart::whole(index, sift_preagg_part_open(index, part), ptr::null())
    }
}
unsafe fn merge_ranges(
    index: *mut sift_abi::HostRel,
    info: &PreaggSpecInfo,
    ranges: &[PreaggRange],
    read: &mut dyn FnMut(usize) -> *const u8,
    len: &mut u64,
) -> *const u8 {
    let by_granule = info.granularity == SIFT_PREAGG_GRANULE as i32
        || ranges.first().is_some_and(|r| r.flags & SIFT_DERIVED_PART_PARTIALS != 0);
    let (granules, granularity) = if by_granule {
        let granules = ranges.iter().map(|r| u64::from(r.ngranules)).sum();
        (granules, SIFT_PREAGG_GRANULE as i32)
    } else {
        (1, info.granularity)
    };
    unsafe {
        sift_preagg_merge_inputs(
            &mut |at| open_range(index, info.ncols, &ranges[at], read(at)),
            ranges.len() as c_int,
            granules,
            ranges.iter().fold(0, |flags, r| flags | r.format_flags),
            granularity,
            ptr::null(),
            len,
        )
        .cast_const()
        .cast()
    }
}
unsafe fn write_one_range(
    index: *mut sift_abi::HostRel,
    part: &SiftPartDesc,
    info: &PreaggSpecInfo,
    range: PreaggRange,
    data: *const u8,
    partials: CSecInput,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let by_granule = info.granularity == SIFT_PREAGG_GRANULE as i32;
        let gran_links = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let batch_dv = by_granule || (gran_links && (!partials.data.is_null() || part.ngranules == 1));
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = part.part_gen;
        record.link.flags = range.flags | if batch_dv && !data.is_null() { SIFT_DERIVED_BATCH_DV } else { 0 };
        record.part.ngranules = range.ngranules;
        record.granule = range.first;
        if !data.is_null() {
            let sections = [
                CSecInput {
                    tag: SEC_PREAGG,
                    flags: 0,
                    data,
                    len: range.len,
                    ..sift_pg_base::zero::FromZeros::new_zeroed()
                },
                partials,
            ];
            let mut part_in = CPartIn {
                part_id: SIFT_DERIVED_PART_ID,
                level: u16::from(part.level),
                ncols: info.ncols as u16,
                nrows: range.rows,
                ngranules: range.ngranules,
                granule_rows: range.granule_rows,
                inline_extent_cap: -1,
                sections: sections.as_ptr(),
                nsections: if partials.data.is_null() { 1 } else { 2 },
                ..CPartIn::default()
            };
            sift_preagg_write_payload(index, &mut part_in, &mut record, build);
        }
        sift_derived_append(build.cast(), &record);
    }
}
/// Writes the summary of `source` from its staged `ranges`, whose bytes `read` returns.
pub(crate) unsafe fn sift_preagg_write_ranges(
    index: *mut sift_abi::HostRel,
    source: &SiftDerivedSourcePart,
    spec: *const CPreaggIndexSpec,
    ranges: &[PreaggRange],
    read: &mut dyn FnMut(usize) -> *const u8,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let info = read_spec_info(spec);
        let part = &source.part;
        let link_mode = (*build).ledger.header.link_mode;
        let plan = plan_write_ranges(info.granularity as u8, link_mode, part.ngranules, ranges);
        let mut whole = PreaggRange {
            granule_rows: ranges[0].granule_rows,
            rows: part.nrows,
            ngranules: plan.whole_ngranules,
            flags: plan.whole_flags,
            ..PreaggRange::default()
        };
        let mut partials = CSecInput::default();
        let mut data: *const u8 = ptr::null();
        if plan.should_merge {
            data = merge_ranges(index, &info, ranges, read, &mut whole.len);
            if plan.part_partials && !data.is_null() {
                partials.tag = SEC_PREAGG_ROLLUP;
                partials.data = data;
                partials.len = whole.len;
                data = sift_preagg_rollup_partials(
                    index,
                    spec,
                    ptr::null(),
                    part.ngranules,
                    part.nrows,
                    whole.granule_rows,
                    part.level,
                    partials,
                    &mut whole.len,
                )
                .cast_const()
                .cast();
                if data.is_null() {
                    partials = CSecInput::default();
                    whole.flags &= !SIFT_DERIVED_PART_PARTIALS;
                }
            }
        }
        if !data.is_null() || info.granularity != SIFT_PREAGG_GRANULE as i32 {
            write_one_range(index, part, &info, whole, data, partials, build);
            return;
        }
        for (at, range) in ranges.iter().enumerate().filter(|(_, r)| r.len != 0) {
            write_one_range(index, part, &info, *range, read(at), CSecInput::default(), build);
        }
    }
}
pub(crate) unsafe fn sift_preagg_spec_mark_inputs(
    spec: *mut sift_abi::handles::SiftAggSpec,
    base: *const CDerivedBase,
) {
    f2c_phase_visit(F2C_PV_MARK_INPUTS);
    unsafe {
        let info = read_spec_info(spec.cast());
        let plan = &*info.plan;
        let b = &*base;
        let store = &*b.store.cast::<super::api::abi::CF2Store>();
        let mut leaves = *info.input_leaves_ptr;
        for k in 0..plan.ncubes.max(0) as usize {
            let c = &plan.cube[k];
            for i in 0..usize::from(c.ndims) {
                let dl = c_int::from(c.dim_leaf[i]);
                if dl < plan.ncols {
                    leaves = bms_add_member(leaves, dl);
                }
            }
            for i in 0..usize::from(c.nmeasures) {
                leaves = bms_add_member(leaves, c_int::from(c.meas_leaf[i]));
            }
            for i in 0..usize::from(c.ndistinct) {
                leaves = bms_add_member(leaves, c_int::from(c.dist_leaf[i]));
            }
            for i in 0..usize::from(c.nsketches) {
                leaves = bms_add_member(leaves, c_int::from(plan.sketches[k][i].leaf));
            }
        }
        for bit in sift_pg_base::pg::ast::bms_iter(b.required.cast()) {
            let att = (bit + FIRST_LOW_INVALID_HEAP_ATTR) as usize;
            let first = c_int::from(*b.leaf.add(att));
            let attno = c_int::from(*store.leaf_attno.add(first as usize));
            let n = sift_f2_store_attr_leaves(b.store.cast(), attno);
            leaves = bms_add_range(leaves, first, first + n - 1);
        }
        for leaf in sift_pg_base::pg::ast::bms_iter(leaves.cast()) {
            let parent = c_int::from((*(*store.schema).cols.add(leaf as usize)).parent);
            if parent >= 0 {
                leaves = bms_add_member(leaves, parent);
            }
        }
        *info.input_leaves_ptr = leaves;
    }
}
pub unsafe extern "C" fn sift_preagg_index_finish(
    index: *mut sift_abi::HostRel,
    opaque: *const c_void,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
) {
    f2c_phase_visit(F2C_PV_PREAGG_INDEX_FINISH);
    unsafe {
        let info = read_spec_info(opaque.cast());
        if info.has_lookup {
            crate::pg_result(index, || {
                crate::host::lookup_route_finish(&*index, opaque.cast(), previous, build.cast())
            });
            return;
        }
        if info.granularity != SIFT_PREAGG_GLOBAL || (*build).ledger.n == 0 {
            return;
        }
        if (*build).partial_step {
            carry_global_nodes(previous, build);
            return;
        }
        if sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_4
            && sift_preagg_contrib_tree_finish(index, opaque.cast(), previous, build)
        {
            return;
        }
        let root = GlobalRoot::follow(index, opaque, &info, previous, build);
        sift_preagg_mark_global_members(build, root.link.derived_gen != 0, false);
        if root.link.derived_gen != 0 {
            sift_derived_append(build.cast(), &root);
        }
        let output = (*build).ledger.output.cast::<CDerivedOutput>();
        if !output.is_null() {
            sift_spool_rewind((*output).records.cast());
        }
    }
}
unsafe fn dv_state<'a>(build: *mut SiftDerivedBuildPrefix) -> Option<&'a CPreaggDvState> {
    unsafe { (*build).am_state.cast::<CPreaggDvState>().as_ref() }
}
/// Keeps the global summaries a partial step leaves valid.
unsafe fn carry_global_nodes(previous: *const SiftDerivedLedger, build: *mut SiftDerivedBuildPrefix) {
    unsafe {
        if previous.is_null() || (*previous).n == 0 {
            return;
        }
        let build_ref = &*build;
        let keep = keep_root(
            build_ref.has_missing_prev,
            build_ref.global_member_invalidated,
            build_ref.repacked_global_delta,
            dv_state(build).map_or(0, |st| st.ndeltas),
        );
        let output = build_ref.ledger.output.cast::<CDerivedOutput>();
        let spool = output.as_ref().map_or(ptr::null_mut(), |out| out.records);
        let mut item = SiftDerivedRecord::default();
        let mut appended = false;
        for i in sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE)..(*previous).n {
            let r = sift_derived_get(previous, i, &mut item);
            if !carried_by_partial_step((*r).link.src_gen, (*r).link.flags, keep) {
                continue;
            }
            if !appended && !spool.is_null() && sift_spool_spilled(spool.cast()) {
                sift_spool_seek(spool.cast(), sift_spool_len(spool.cast()));
            }
            sift_derived_append_carried(build.cast(), r);
            appended = true;
        }
        if appended && !spool.is_null() {
            sift_spool_rewind(spool.cast());
        }
    }
}
/// The global summary of a refreshed index while it is brought up to its members.
struct GlobalRoot<'a> {
    index: *mut sift_abi::HostRel,
    spec: *const c_void,
    info: &'a PreaggSpecInfo,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    prior: *const SiftDerivedRecord,
    old_members: c_int,
    tally: SiftGlobalTally,
    record: SiftDerivedRecord,
}
impl<'a> GlobalRoot<'a> {
    /// The record of the root that covers the refreshed ledger, without a payload when no member is left.
    unsafe fn follow(
        index: *mut sift_abi::HostRel,
        spec: *const c_void,
        info: &'a PreaggSpecInfo,
        previous: *const SiftDerivedLedger,
        build: *mut SiftDerivedBuildPrefix,
    ) -> SiftDerivedRecord {
        unsafe {
            let mut item = SiftDerivedRecord::default();
            let (mut prior, mut old_members) = (ptr::null(), 0);
            if !previous.is_null() {
                prior = sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN);
                for i in 0..(*previous).n {
                    let r = sift_derived_get(previous, i, &mut item);
                    old_members += c_int::from(is_global_member((*r).link.flags));
                }
            }
            let current = &raw const (*build).ledger;
            let mut tally = SiftGlobalTally::default();
            for i in 0..(*current).n {
                let r = &*sift_derived_get(current, i, &mut item);
                if sift_preagg_record_mergeable(r) {
                    tally.add(r.part.nrows, r.part.nbytes, is_global_member(r.link.flags));
                }
            }
            let has_prior = !prior.is_null();
            let deltas = dv_state(build);
            let state = RootState {
                incremental: tally.incremental(old_members, (*build).repacked_global_delta, has_prior),
                has_prior,
                merge_only: info.summary_flags & SIFT_PSTREAM_MERGE_ONLY != 0,
                old_members,
                deltas: deltas.map_or(0, |st| st.ndeltas),
            };
            let mut root = GlobalRoot {
                index,
                spec,
                info,
                previous,
                build,
                prior,
                old_members,
                tally,
                record: SiftDerivedRecord::default(),
            };
            root.record.link.src_gen = SIFT_DERIVED_GLOBAL_GEN;
            let kept = match (tally.step(state), deltas) {
                (GlobalStep::Drop, _) => return root.record,
                (GlobalStep::Reuse, _) => return *prior,
                (GlobalStep::SubtractMembers, _) => root.subtract_members(),
                (GlobalStep::SubtractRows, Some(deltas)) => root.subtract_rows(deltas),
                _ => state.incremental.then_some(ptr::null()),
            };
            if root.record.link.derived_gen == 0 {
                root.merge(kept);
            }
            root.record
        }
    }
    /// Takes the members that left out of the published root; `None` when that is not possible.
    unsafe fn subtract_members(&mut self) -> Option<*const sift_pg_col::host::types::CSiftPart> {
        unsafe {
            let mut desc: SiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
            let whole = self.tally.added == 0;
            let adjusted = sift_preagg_global_subtract_ledger(
                self.index,
                self.previous,
                &raw mut (*self.build).ledger,
                self.prior,
                self.old_members - self.tally.retained,
                self.info.ncols,
                self.tally.total_nrows,
                whole,
                &mut self.record,
                &mut desc,
            );
            if adjusted.is_null() {
                return None;
            }
            if whole {
                self.track_written();
            } else {
                self.tally.largest = self.tally.largest.max(desc.nbytes);
            }
            Some(adjusted)
        }
    }
    /// Takes newly deleted rows out of the published root; `None` when that is not possible.
    unsafe fn subtract_rows(&mut self, deltas: &CPreaggDvState) -> Option<*const sift_pg_col::host::types::CSiftPart> {
        unsafe {
            let mut sections: [CSecInput; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut nsections: c_int = 0;
            if !sift_preagg_dv_subtract_section(
                self.index,
                deltas.base_rel.cast(),
                self.spec.cast(),
                self.prior,
                deltas.deltas.cast(),
                deltas.ndeltas,
                sections.as_mut_ptr(),
                &mut nsections,
            ) {
                return None;
            }
            let whole = self.tally.added == 0;
            let mut part_in = CPartIn {
                part_id: SIFT_DERIVED_PART_ID,
                level: 1,
                ncols: self.info.ncols as u16,
                nrows: if whole { self.tally.total_nrows } else { (*self.prior).part.nrows },
                ngranules: 1,
                sections: sections.as_ptr(),
                nsections,
                inline_extent_cap: -1,
                ..CPartIn::default()
            };
            if !whole {
                let mut desc: SiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
                let adjusted = sift_part_in_memory(self.index, &part_in, &mut desc);
                self.tally.largest = self.tally.largest.max(desc.nbytes);
                return Some(adjusted);
            }
            part_in.part_gen = sift_manifest_new_gen(self.index, 1);
            part_in._pad3 = 1;
            self.record.link.derived_gen = part_in.part_gen;
            self.record.part = sift_part_write(self.index, &part_in);
            self.track_written();
            Some(ptr::null())
        }
    }
    unsafe fn track_written(&self) {
        unsafe {
            #[cfg(feature = "testing")]
            {
                super::sift_preagg_refresh_stats.payload_bytes_written += self.record.part.nbytes as i64;
            }
            let guard = derived_build_guard_ptr(self.build);
            sift_uncommitted_guard_track_part(guard, &self.record.part, SIFT_DERIVED_PART_ID);
        }
    }
    /// Merges the members the root lacks: into what `kept` leaves of the published root, else all of them.
    unsafe fn merge(&mut self, kept: Option<*const sift_pg_col::host::types::CSiftPart>) {
        unsafe {
            let n = self.tally.merge_inputs(kept.is_some());
            let (prior, adjusted, largest) = match kept {
                Some(adjusted) => (self.prior, adjusted, self.tally.largest.max((*self.prior).part.nbytes)),
                None => (ptr::null(), ptr::null(), self.tally.largest),
            };
            if sift_preagg_global_merge(
                self.index,
                self.spec.cast(),
                self.build,
                prior,
                adjusted,
                n,
                largest,
                &mut self.record,
            ) {
                sift_stat_add(32, i64::from(n));
                #[cfg(feature = "testing")]
                {
                    super::sift_preagg_refresh_stats.contrib_children_merged += i64::from(n);
                }
            }
        }
    }
}
