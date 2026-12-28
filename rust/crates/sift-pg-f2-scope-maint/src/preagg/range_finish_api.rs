use super::api::CPreaggMergePart;
use super::api::build_idx::sift_preagg_write_payload;
use super::api::cd_stamp::{SiftPreaggRollupPartialsArgs, sift_preagg_rollup_partials};
use super::api::contrib_tree::{
    sift_preagg_contrib_tree_finish, sift_preagg_mark_global_members, sift_preagg_record_mergeable,
};
use super::api::delta_merge::{
    SiftPreaggDvSubtractSectionArgs, SiftPreaggGlobalSubtractLedgerArgs, SiftPreaggMergeInputsArgs,
    sift_preagg_dv_subtract_section, sift_preagg_global_subtract_ledger, sift_preagg_merge_inputs,
};
use super::api::engine_v2::sift_preagg_part_open;
use super::api::merge_idx::{SiftPreaggGlobalMergeArgs, sift_preagg_global_merge};
use super::derived_ledger_api::{
    sift_derived_append, sift_derived_append_carried, sift_derived_get, sift_derived_lower,
    sift_derived_record,
};
use super::f2c_phase_visit;
use super::ops::{SiftPreaggRangeC, SiftWriteRangesPlanC, sift_rs_preagg_plan_write_ranges};
use super::overlay::{
    sift_preagg_global_incremental, sift_preagg_global_merge_inputs,
    sift_preagg_global_partial_carries, sift_preagg_global_step, sift_preagg_global_tally_add,
};
use super::plan::SiftPreaggPlan;
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
pub(crate) use crate::host::sift_meta_resolve_minor;
use crate::host::{host_alloc_bytes, sift_f2_store_attr_leaves};
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::shared::{CPartIn, CSecDirEntry, CSecInput, CSiftPart, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_f2_preagg::global_finish::SiftGlobalTally;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
const F2C_PV_PREAGG_INDEX_FINISH: c_int = 57;
const F2C_PV_MARK_INPUTS: c_int = 58;
use crate::f2::consts::{
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GLOBAL_GEN,
    SIFT_PREAGG_GLOBAL, SIFT_PSTREAM_MERGE_ONLY, SIFT_SEC_FLAG_INLINE,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_PART_ID, SIFT_DERIVED_PART_PARTIALS, SIFT_PREAGG_GRANULE,
};
const SIFT_GLOBAL_DROP: c_int = 0;
const SIFT_GLOBAL_REUSE: c_int = 1;
const SIFT_GLOBAL_SUBTRACT_MEMBERS: c_int = 2;
const SIFT_GLOBAL_SUBTRACT_ROWS: c_int = 3;
const FIRST_LOW_INVALID_HEAP_ATTR: c_int = -7;
type RangeReadFn = unsafe extern "C" fn(*const c_void, c_int) -> *const c_void;
#[repr(C)]
struct RangeInputs {
    index: *mut sift_abi::HostRel,
    ranges: *const SiftPreaggRangeC,
    read: RangeReadFn,
    arg: *const c_void,
    ncols: c_int,
}
/// C-ABI mirror of `SiftDerivedBase` (`src/col/f2/derived/derived.h`, 32 bytes).
#[repr(C)]
pub(crate) struct SiftDerivedBaseC {
    rel: *mut sift_abi::HostRel,
    store: *mut c_void,
    leaf: *mut i16,
    required: *mut sift_abi::PgBitmapset,
}
/// C-ABI mirror of `SiftDerivedOutput` (`src/col/f2/preagg/ffi.h`, prefix).
#[repr(C)]
struct SiftDerivedOutputPrefix {
    records: *mut c_void,
    sort: *mut c_void,
    pending: *mut c_void,
}
/// C-ABI mirror of `SiftPreaggDvState` (`src/col/f2/journal.h`).
#[repr(C)]
struct SiftPreaggDvStateC {
    base_rel: *mut sift_abi::HostRel,
    ndeltas: c_int,
    cap: c_int,
    deltas: *mut c_void,
}
#[derive(Default)]
struct PreaggSpecInfo {
    granularity: c_int,
    ncols: c_int,
    has_lookup: bool,
    summary_flags: u32,
    plan: *const SiftPreaggPlan,
    input_leaves_ptr: *mut *mut sift_abi::PgBitmapset,
}
unsafe fn sift_part_write(rel: *mut sift_abi::HostRel, part_in: *const CPartIn) -> SiftPartDesc {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, core::mem::zeroed(), |d: &mut SiftPartDesc| {
            crate::host::sift_r3_part_write(rel, part_in, core::ptr::from_mut(d).cast())
        })
    }
}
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
        let s = spec.cast::<super::api::abi::CPreaggIndexSpec>();
        PreaggSpecInfo {
            granularity: (*s).granularity,
            ncols: (*s).plan.ncols,
            has_lookup: !(*s).lookup.decl.is_null(),
            summary_flags: (*s).stream_caps.summary_flags,
            plan: &raw const (*s).plan,
            input_leaves_ptr: (&raw const (*s).input_leaves).cast_mut(),
        }
    }
}
unsafe extern "C" {
    fn bms_add_range(
        a: *mut sift_abi::PgBitmapset,
        lower: c_int,
        upper: c_int,
    ) -> *mut sift_abi::PgBitmapset;
}
use crate::f2::preagg::common::{bms_add_member, bms_next_member};
#[inline]
unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut sift_abi::HostBuildGuard,
    part: *const SiftPartDesc,
    part_id: u32,
) {
    unsafe {
        crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), part_id)
    }
}
use crate::f2::preagg::common::sift_manifest_new_gen;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_len, sift_spool_rewind, sift_spool_seek, sift_spool_spilled,
};
unsafe extern "C" fn read_range_cb(arg: *const c_void, at: c_int) -> CPreaggMergePart {
    unsafe {
        let inputs = &*arg.cast::<RangeInputs>();
        let range = &*inputs.ranges.add(at as usize);
        let part = host_alloc_bytes(size_of::<CSiftPart>(), true).cast::<CSiftPart>();
        let secdir = host_alloc_bytes(size_of::<CSecDirEntry>(), true).cast::<CSecDirEntry>();
        (*part).hdr.ncols = inputs.ncols as u16;
        (*part).hdr.ngranules = range.ngranules;
        (*part).hdr.nsec = 1;
        (*secdir).tag = SEC_PREAGG;
        (*secdir).flags = SIFT_SEC_FLAG_INLINE;
        (*secdir).len = range.len;
        (*part).secdir = secdir;
        (*part).inline_payload = (inputs.read)(inputs.arg, at).cast_mut().cast::<c_char>();
        (*part).inline_len = range.len as u32;
        CPreaggMergePart {
            rel: inputs.index,
            part: sift_preagg_part_open(inputs.index, part),
            cube: 0,
            first_gran: 0,
            ngrans: 0,
            _pad0: 0,
            remap: None,
            remap_arg: ptr::null(),
        }
    }
}
pub(crate) unsafe fn sift_preagg_merge_ranges(
    index: *mut sift_abi::HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    ranges: *const SiftPreaggRangeC,
    n: c_int,
    read: RangeReadFn,
    arg: *const c_void,
    len: &mut u64,
) -> *mut c_void {
    unsafe {
        let info = read_spec_info(spec.cast());
        let by_granule = info.granularity == SIFT_PREAGG_GRANULE as i32
            || (n > 0 && ((*ranges).flags & SIFT_DERIVED_PART_PARTIALS) != 0);
        let inputs = RangeInputs {
            index,
            ranges,
            read,
            arg,
            ncols: info.ncols,
        };
        let mut ng = if by_granule { 0u64 } else { 1u64 };
        let mut flags = 0u32;
        for r in opt_slice(ranges, n.max(0) as usize) {
            flags |= r.format_flags;
            if by_granule {
                ng += u64::from(r.ngranules);
            }
        }
        let out_gran = if by_granule {
            SIFT_PREAGG_GRANULE as i32
        } else {
            info.granularity
        };
        sift_preagg_merge_inputs(SiftPreaggMergeInputsArgs {
            read: read_range_cb,
            arg: (&raw const inputs).cast(),
            n,
            ng,
            flags,
            granularity: out_gran,
            dicts: ptr::null(),
            len,
        })
    }
}
unsafe fn write_one_range(
    index: *mut sift_abi::HostRel,
    part: &SiftPartDesc,
    info: &PreaggSpecInfo,
    range: SiftPreaggRangeC,
    data: *const u8,
    partials: CSecInput,
    build: *mut SiftDerivedBuildPrefix,
) {
    unsafe {
        let by_granule = info.granularity == SIFT_PREAGG_GRANULE as i32;
        let gran_links = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
        let batch_dv =
            by_granule || (gran_links && (!partials.data.is_null() || part.ngranules == 1));
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = part.part_gen;
        record.link.flags = range.flags
            | if batch_dv && !data.is_null() {
                SIFT_DERIVED_BATCH_DV
            } else {
                0
            };
        record.part.ngranules = range.ngranules;
        record.granule = range.first;
        if !data.is_null() {
            let sections = [
                CSecInput {
                    tag: SEC_PREAGG,
                    flags: 0,
                    data,
                    len: range.len,
                    ..MaybeUninit::zeroed().assume_init()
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
pub(crate) struct SiftPreaggWriteRangesArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) source: *const SiftDerivedSourcePart,
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) ranges: *const SiftPreaggRangeC,
    pub(crate) n: c_int,
    pub(crate) read: RangeReadFn,
    pub(crate) arg: *const c_void,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}
pub(crate) unsafe fn sift_preagg_write_ranges(
    SiftPreaggWriteRangesArgs {
        index,
        source,
        spec,
        ranges,
        n,
        read,
        arg,
        build,
    }: SiftPreaggWriteRangesArgs,
) {
    unsafe {
        let (info, part, link_mode, first_gran_rows) = (
            read_spec_info(spec.cast()),
            &(*source).part,
            (*build).ledger.header.link_mode,
            (*ranges).granule_rows,
        );
        let by_granule = info.granularity == SIFT_PREAGG_GRANULE as i32;
        let mut wp = SiftWriteRangesPlanC::default();
        pg_global::result(|| {
            sift_rs_preagg_plan_write_ranges(
                info.granularity as u8,
                link_mode,
                part.ngranules,
                opt_slice(ranges, n.max(0) as usize),
                &mut wp,
            )
        });
        let mut whole = SiftPreaggRangeC {
            granule_rows: first_gran_rows,
            rows: part.nrows,
            ngranules: wp.whole_ngranules,
            flags: wp.whole_flags,
            ..SiftPreaggRangeC::default()
        };
        let mut partials: CSecInput = MaybeUninit::zeroed().assume_init();
        let mut data: *const c_void = ptr::null();
        if wp.should_merge {
            data = sift_preagg_merge_ranges(index, spec, ranges, n, read, arg, &mut whole.len);
            if wp.part_partials && !data.is_null() {
                partials.tag = SEC_PREAGG_ROLLUP;
                partials.data = data.cast();
                partials.len = whole.len;
                data = sift_preagg_rollup_partials(SiftPreaggRollupPartialsArgs {
                    index,
                    spec: spec.cast(),
                    dicts: ptr::null(),
                    ng: part.ngranules,
                    rows: part.nrows,
                    granule_rows: whole.granule_rows,
                    level: part.level,
                    partials,
                    out_len: &mut whole.len,
                });
                if data.is_null() {
                    partials = MaybeUninit::zeroed().assume_init();
                    whole.flags &= !SIFT_DERIVED_PART_PARTIALS;
                }
            }
        }
        if !data.is_null() || !by_granule {
            write_one_range(index, part, &info, whole, data.cast(), partials, build);
        } else {
            for i in 0..n.max(0) {
                let r = *ranges.add(i as usize);
                if r.len != 0 {
                    let empty: CSecInput = MaybeUninit::zeroed().assume_init();
                    write_one_range(index, part, &info, r, read(arg, i).cast(), empty, build);
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_preagg_spec_mark_inputs(
    spec: *mut sift_abi::handles::SiftAggSpec,
    base: *const SiftDerivedBaseC,
) {
    f2c_phase_visit(F2C_PV_MARK_INPUTS);
    unsafe {
        let info = read_spec_info(spec.cast());
        let plan = &*info.plan;
        let b = &*base.cast::<SiftDerivedBaseC>();
        let store = b.store.cast::<super::api::abi::CF2Store>();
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
        let mut bit = -1;
        loop {
            bit = bms_next_member(b.required.cast(), bit);
            if bit < 0 {
                break;
            }
            let att = (bit + FIRST_LOW_INVALID_HEAP_ATTR) as usize;
            let first = c_int::from(*b.leaf.add(att));
            let attno = c_int::from(*(*store).leaf_attno.add(first as usize));
            let n = sift_f2_store_attr_leaves(b.store.cast(), attno);
            leaves = bms_add_range(leaves, first, first + n - 1);
        }
        let mut leaf = -1;
        loop {
            leaf = bms_next_member(leaves, leaf);
            if leaf < 0 {
                break;
            }
            let parent = c_int::from((*(*(*store).schema).cols.add(leaf as usize)).parent);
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
            crate::host::lookup_route_finish(index, opaque.cast(), previous, build.cast());
            return;
        }
        let current = &raw mut (*build).ledger;
        if info.granularity != SIFT_PREAGG_GLOBAL || (*current).n == 0 {
            return;
        }
        let st = (*build).am_state.cast::<SiftPreaggDvStateC>();
        let ndeltas = if st.is_null() { 0 } else { (*st).ndeltas };
        let mut item = SiftDerivedRecord::default();
        if (*build).partial_step {
            let keep_root = sift_f2_preagg::global_finish::keep_root(
                (*build).has_missing_prev,
                (*build).global_member_invalidated,
                (*build).repacked_global_delta,
                ndeltas,
            );
            let out_p = (*current).output.cast::<SiftDerivedOutputPrefix>();
            let sp = if out_p.is_null() {
                ptr::null_mut()
            } else {
                (*out_p).records
            };
            let mut appended = false;
            if previous.is_null() || (*previous).n == 0 {
                return;
            }
            let start = sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE);
            for i in start..(*previous).n {
                let r = sift_derived_get(previous, i, &mut item);
                if !sift_preagg_global_partial_carries(&*r, keep_root) {
                    continue;
                }
                if !appended && !sp.is_null() && sift_spool_spilled(sp.cast()) {
                    sift_spool_seek(sp.cast(), sift_spool_len(sp.cast()));
                }
                sift_derived_append_carried(build.cast(), r);
                appended = true;
            }
            if appended && !sp.is_null() {
                sift_spool_rewind(sp.cast());
            }
            return;
        }
        if sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_4
            && sift_preagg_contrib_tree_finish(index, opaque.cast(), previous, build)
        {
            return;
        }
        let prior = if previous.is_null() {
            ptr::null()
        } else {
            sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN)
        };
        let mut old_members: c_int = 0;
        if !previous.is_null() {
            for i in 0..(*previous).n {
                let r = sift_derived_get(previous, i, &mut item);
                if ((*r).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                    old_members += 1;
                }
            }
        }
        let mut tally = SiftGlobalTally::default();
        for i in 0..(*current).n {
            let r = sift_derived_get(current, i, &mut item);
            if sift_preagg_record_mergeable(r) {
                sift_preagg_global_tally_add(&mut tally, &*r);
            }
        }
        let mut incremental = sift_preagg_global_incremental(
            &tally,
            old_members,
            (*build).repacked_global_delta,
            !prior.is_null(),
        );
        let step = sift_preagg_global_step(
            &tally,
            incremental,
            !prior.is_null(),
            (info.summary_flags & SIFT_PSTREAM_MERGE_ONLY) != 0,
            old_members,
            ndeltas,
        );
        let mut record = SiftDerivedRecord::default();
        record.link.src_gen = SIFT_DERIVED_GLOBAL_GEN;
        let guard_ptr: *mut u8 = build.byte_add(size_of::<SiftDerivedBuildPrefix>()).cast();
        if step == SIFT_GLOBAL_REUSE {
            record = *prior;
        } else if step != SIFT_GLOBAL_DROP {
            let mut adjusted: *const sift_pg_col::host::types::CSiftPart = ptr::null();
            let mut desc: SiftPartDesc = MaybeUninit::zeroed().assume_init();
            if step == SIFT_GLOBAL_SUBTRACT_MEMBERS {
                adjusted = sift_preagg_global_subtract_ledger(SiftPreaggGlobalSubtractLedgerArgs {
                    index,
                    previous,
                    current,
                    prior,
                    nret: old_members - tally.retained,
                    ncols: info.ncols,
                    total_nrows: tally.total_nrows,
                    write_direct: tally.added == 0,
                    out_record: &mut record,
                    out_desc: &mut desc,
                });
                if !adjusted.is_null() {
                    incremental = true;
                    if tally.added == 0 {
                        #[cfg(feature = "testing")]
                        {
                            super::sift_preagg_refresh_stats.payload_bytes_written +=
                                record.part.nbytes as i64;
                        }
                        sift_uncommitted_guard_track_part(
                            guard_ptr.cast(),
                            &record.part,
                            SIFT_DERIVED_PART_ID,
                        );
                    } else {
                        tally.largest = tally.largest.max(desc.nbytes);
                    }
                }
            } else if step == SIFT_GLOBAL_SUBTRACT_ROWS {
                let mut sec: [CSecInput; 2] = MaybeUninit::zeroed().assume_init();
                let mut nsections: c_int = 0;
                incremental = sift_preagg_dv_subtract_section(SiftPreaggDvSubtractSectionArgs {
                    index,
                    base_rel: (*st).base_rel.cast(),
                    spec: opaque.cast(),
                    target: prior,
                    deltas: (*st).deltas.cast(),
                    ndeltas: (*st).ndeltas,
                    sec: sec.as_mut_ptr(),
                    nsections: &mut nsections,
                });
                if incremental {
                    let mut part_in = CPartIn {
                        part_id: SIFT_DERIVED_PART_ID,
                        level: 1,
                        ncols: info.ncols as u16,
                        nrows: if tally.added == 0 {
                            tally.total_nrows
                        } else {
                            (*prior).part.nrows
                        },
                        ngranules: 1,
                        sections: sec.as_ptr(),
                        nsections,
                        inline_extent_cap: -1,
                        ..CPartIn::default()
                    };
                    if tally.added == 0 {
                        let new_gen = sift_manifest_new_gen(index, 1);
                        record.link.derived_gen = new_gen;
                        part_in.part_gen = new_gen;
                        part_in._pad3 = 1;
                        record.part = sift_part_write(index, &part_in);
                        #[cfg(feature = "testing")]
                        {
                            super::sift_preagg_refresh_stats.payload_bytes_written +=
                                record.part.nbytes as i64;
                        }
                        sift_uncommitted_guard_track_part(
                            guard_ptr.cast(),
                            &record.part,
                            SIFT_DERIVED_PART_ID,
                        );
                    } else {
                        adjusted = sift_part_in_memory(index, &part_in, &mut desc);
                        tally.largest = tally.largest.max(desc.nbytes);
                    }
                }
            }
            let n = sift_preagg_global_merge_inputs(&tally, incremental);
            if incremental {
                tally.largest = tally.largest.max((*prior).part.nbytes);
            }
            if record.link.derived_gen == 0
                && sift_preagg_global_merge(SiftPreaggGlobalMergeArgs {
                    index: index,
                    spec: opaque.cast(),
                    build: build,
                    prior: if incremental { prior } else { ptr::null() },
                    adjusted: adjusted,
                    count: n,
                    largest: tally.largest,
                    record: &mut record,
                })
            {
                sift_stat_add(32, i64::from(n));
                #[cfg(feature = "testing")]
                {
                    super::sift_preagg_refresh_stats.contrib_children_merged += i64::from(n);
                }
            }
        }
        sift_preagg_mark_global_members(build, record.link.derived_gen != 0, false);
        if record.link.derived_gen != 0 {
            sift_derived_append(build.cast(), &record);
        }
        let out_p = (*current).output.cast::<SiftDerivedOutputPrefix>();
        if !out_p.is_null() {
            sift_spool_rewind((*out_p).records.cast());
        }
    }
}
