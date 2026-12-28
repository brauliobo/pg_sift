use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::cd_stamp::sift_part_open_desc;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_run_with_try;
use crate::f2::preagg::pdl::preagg::{
    sift_host_preagg_check_interrupts, sift_host_preagg_repalloc,
};
use crate::host::sift_part_read_section;
use sift_abi::handles::SiftUncommittedGuard;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
#[inline]
unsafe fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    part_in: *const CPartIn,
) -> crate::shared::SiftPartDesc {
    unsafe { crate::f2::preagg::common::pod_cast(crate::host::sift_part_write(rel, part_in)) }
}
#[inline]
unsafe fn sift_uncommitted_guard_transfer(dst: *mut sift_abi::HostBuildGuard, src: *mut u8) {
    unsafe { crate::host::sift_uncommitted_guard_transfer(dst.cast(), src.cast()) }
}
use crate::f2::preagg::api::build_idx::sift_dicts_section;
mod build;
use super::super::contrib_cd::{
    SiftContribBucketC, SiftContribDiffPlanC, SiftPreaggContribChildC, SiftPreaggKeyBoundC,
    SiftRsPreaggContribDiffChildrenArgs, SiftRsPreaggContribPlanBucketsArgs,
    SiftRsPreaggContribPrevMatchesArgs, SiftRsPreaggContribSerializeArgs,
    sift_rs_preagg_contrib_budget_ok, sift_rs_preagg_contrib_children_hash,
    sift_rs_preagg_contrib_decode_children, sift_rs_preagg_contrib_diff_children,
    sift_rs_preagg_contrib_plan_buckets, sift_rs_preagg_contrib_prev_matches,
    sift_rs_preagg_contrib_serialize, sift_rs_preagg_record_mergeable,
};
use super::super::derived_ledger_api::{
    CDerivedOutput, sift_derived_append, sift_derived_append_carried, sift_derived_get,
    sift_derived_lower, sift_derived_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::SiftPreaggMergeDictsC;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::delta_merge::{
    sift_preagg_contrib_patch_parts, sift_preagg_merge_parts, sift_preagg_union_part_dicts,
};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::{CContribTreeOut, CPreaggMergePart, try_append_copied_sec};
use crate::c::sift_host_free;
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::host::{
    host_alloc_bytes, sift_part_section, sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{CPartIn, CPreaggGran, CPreaggPart, CSecInput};
pub(crate) use build::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::record::{
    SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen,
};
const SIFT_CONTRIB_FANOUT: usize = 16;
const CONTRIB_TREE_LEVELS: usize = 5;
use crate::f2::consts::{SIFT_DERIVED_CONTRIB_NODE, SIFT_PSTREAM_ADDITIVE};
use crate::f2::preagg::common::{
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PART_ID, SIFT_PREAGG_PART,
};
const SIFT_STAT_GLOBAL_ROLLUP_INPUTS: c_int = 32;
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub static mut sift_test_fail_contrib_level: c_int;
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct ContribNodeRef {
    rec: SiftDerivedRecord,
    src_gen_lo: u64,
    src_gen_hi: u64,
    stream_caps: u32,
    _pad0: u32,
    key_lo: SiftPreaggKeyBoundC,
    key_hi: SiftPreaggKeyBoundC,
    has_keys: bool,
    _pad1: [u8; 7],
}
#[repr(C)]
#[derive(Copy, Clone)]
struct ContribDictInput {
    part: *const sift_pg_col::host::types::CSiftPart,
    codes: *mut *const u32,
}
sift_pg_base::from_zeros!(ContribDictInput);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CContribSpecInfo {
    ncols: c_int,
    ncubes: c_int,
    cube0_nmeasures: c_int,
    _pad0: u32,
    summary_flags: u32,
    _pad1: u32,
    meas_flags: *const u32,
    dict_leaves: *const c_void,
    image_leaves: *const c_void,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_merge_width: u64;
    fn sift_uncommitted_guard_rethrow(guard: *mut SiftUncommittedGuard, armed: bool) -> !;
}
use crate::f2::preagg::common::{MemoryContextDelete, sift_manifest_new_gen};
#[inline]
pub unsafe fn sift_uncommitted_guard_track_part(
    guard: *mut sift_abi::HostBuildGuard,
    part: *const crate::shared::SiftPartDesc,
    pid: u32,
) {
    unsafe { crate::f2::preagg::common::sift_uncommitted_guard_track_part(guard, part.cast(), pid) }
}
use crate::f2::preagg::common::{bms_is_member, bms_next_member};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_rewind, sift_spool_write,
};
#[inline]
fn contrib_node_gen(level: u32, ordinal: u32) -> u64 {
    SIFT_DERIVED_CONTRIB_GEN_BASE | (u64::from(level) << 32) | u64::from(ordinal)
}
#[inline]
fn is_contrib_node(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_CONTRIB_NODE) != 0
}
#[inline]
fn contrib_node_level(r: &SiftDerivedRecord) -> u32 {
    r.link.src_ndead >> 16
}
#[inline]
fn contrib_node_nchildren(r: &SiftDerivedRecord) -> u32 {
    r.link.src_ndead & 0xffff
}
unsafe extern "C" fn contrib_remap_code(arg: *const c_void, leaf: u16, code: u32) -> u32 {
    unsafe {
        let inp = &*arg.cast::<ContribDictInput>();
        let cp = *inp.codes.add(usize::from(leaf));
        if !cp.is_null() {
            *cp.add(code as usize)
        } else {
            code
        }
    }
}
unsafe fn extract_part_key_bounds(
    index: *mut sift_abi::HostRel,
    pa: *const CPreaggPart,
    lo: &mut SiftPreaggKeyBoundC,
    hi: &mut SiftPreaggKeyBoundC,
) -> bool {
    unsafe {
        ptr::write_bytes(lo, 0, 1);
        ptr::write_bytes(hi, 0, 1);
        if pa.is_null() || (*pa).hdr.ncubes < 1 || (*pa).hdr.ngranules < 1 {
            return false;
        }
        let mut gran = CPreaggGran::default();
        sift_preagg_gran_read(index, pa, 0, 0, &mut gran);
        if gran.ncells == 0 {
            if !gran.cells.is_null() {
                sift_host_free(gran.cells);
            }
            return false;
        }
        let cd = &(*pa).cube[0];
        let csz = cd.cell_size();
        let first = &*gran.cells.cast::<crate::shared::SiftPreaggGroupHdr>();
        let last = &*gran
            .cells
            .byte_add(((gran.ncells - 1) as usize) * csz)
            .cast::<crate::shared::SiftPreaggGroupHdr>();
        (*lo).dim_null_mask = u32::from(first.dim_null_mask);
        (*lo).ndims = u32::from(cd.ndims);
        (*lo).keys = first.keys;
        (*hi).dim_null_mask = u32::from(last.dim_null_mask);
        (*hi).ndims = u32::from(cd.ndims);
        (*hi).keys = last.keys;
        sift_host_free(gran.cells);
        true
    }
}
unsafe fn merge_contrib_parts(
    index: *mut sift_abi::HostRel,
    si: &CContribSpecInfo,
    src_parts: *const *const sift_pg_col::host::types::CSiftPart,
    nm: c_int,
    sec: *mut CSecInput,
    nsections: &mut c_int,
) -> bool {
    unsafe {
        let ncols = si.ncols;
        let mut inputs = <[ContribDictInput; SIFT_CONTRIB_FANOUT + 1] as FromZeros>::new_zeroed();
        let mut parts = <[CPreaggMergePart; SIFT_CONTRIB_FANOUT + 1] as FromZeros>::new_zeroed();
        let dicts = host_alloc_bytes(
            (ncols.max(1) as usize) * size_of::<*mut SiftDictEnc>(),
            true,
        )
        .cast::<*mut SiftDictEnc>();
        let nmu = nm as usize;
        for (i, &sp) in opt_slice(src_parts, nmu).iter().enumerate() {
            let pp = sift_preagg_part_open(index, sp);
            if pp.is_null() {
                return false;
            }
            inputs[i] = ContribDictInput {
                part: sp,
                codes: host_alloc_bytes((ncols.max(1) as usize) * size_of::<*const u32>(), true)
                    .cast::<*const u32>(),
            };
            parts[i] = CPreaggMergePart {
                rel: index,
                part: pp,
                cube: 0,
                first_gran: 0,
                ngrans: 0,
                _pad0: 0,
                remap: Some(contrib_remap_code),
                remap_arg: (&raw const inputs[i]).cast(),
            };
        }
        let mut leaf = -1;
        loop {
            leaf = bms_next_member(si.dict_leaves.cast(), leaf);
            if leaf < 0 {
                break;
            }
            let mut pbuf = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT + 1];
            let mut codes = [ptr::null::<u32>(); SIFT_CONTRIB_FANOUT + 1];
            for p in 0..nmu {
                pbuf[p] = inputs[p].part.cast();
            }
            let is_img = bms_is_member(leaf, si.image_leaves.cast());
            if !sift_preagg_union_part_dicts(
                index,
                leaf,
                pbuf.as_ptr().cast(),
                nm,
                is_img,
                dicts.add(leaf as usize),
                codes.as_mut_ptr(),
            ) {
                return false;
            }
            for p in 0..nmu {
                *inputs[p].codes.add(leaf as usize) = codes[p];
            }
        }
        let merge_dicts = SiftPreaggMergeDictsC {
            base: dicts.cast(),
            derived: ptr::null(),
            ncols,
            nderived: 0,
        };
        (*sec).data = sift_preagg_merge_parts(
            parts.as_ptr(),
            nm,
            SIFT_PREAGG_PART as i32,
            &merge_dicts,
            &raw mut (*sec).len,
        )
        .cast();
        if (*sec).data.is_null() {
            return false;
        }
        sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, i64::from(nm));
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.contrib_children_merged += i64::from(nm);
        }
        let dictsec = sift_dicts_section(merge_dicts.base, ncols, 0, ptr::null());
        if dictsec.len > 0 {
            let idx = *nsections as usize;
            *sec.add(idx) = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                data: dictsec.data.cast(),
                len: dictsec.len,
                ..CSecInput::default()
            };
            *nsections += 1;
        }
        true
    }
}
pub(crate) struct BuildContribNodeArgs<'a0> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) si: &'a0 CContribSpecInfo,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
    pub(crate) guard: *mut sift_abi::HostBuildGuard,
    pub(crate) level: u32,
    pub(crate) ordinal: u32,
    pub(crate) is_root: bool,
    pub(crate) children: *const ContribNodeRef,
    pub(crate) nchildren: c_int,
    pub(crate) prev_match: *const SiftDerivedRecord,
    pub(crate) out_node: *mut ContribNodeRef,
}
unsafe fn build_contrib_node(
    BuildContribNodeArgs {
        index,
        si,
        previous,
        build,
        guard,
        level,
        ordinal,
        is_root,
        children,
        nchildren,
        prev_match,
        out_node,
    }: BuildContribNodeArgs<'_>,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_MERGE_OPENED_PARTS);
    unsafe {
        #[cfg(feature = "testing")]
        if sift_test_fail_contrib_level > 0 && level >= sift_test_fail_contrib_level as u32 {
            return false;
        }
        let ncols = si.ncols;
        let logical_id = if is_root {
            SIFT_DERIVED_GLOBAL_GEN
        } else {
            contrib_node_gen(level, ordinal)
        };
        let cube_mask = if si.ncubes >= 32 {
            u32::MAX
        } else {
            (1u32 << (si.ncubes as u32)) - 1
        };
        let stream_caps = si.summary_flags | SIFT_PSTREAM_ADDITIVE;
        let mut cur_ids = [0u64; SIFT_CONTRIB_FANOUT];
        let mut cur_gens = [0u64; SIFT_CONTRIB_FANOUT];
        let mut child_bytes = [0u64; SIFT_CONTRIB_FANOUT];
        let (mut total_rows, nch) = (0u64, nchildren as usize);
        for (i, ch) in opt_slice(children, nch).iter().enumerate() {
            cur_ids[i] = ch.rec.link.src_gen;
            cur_gens[i] = ch.rec.link.derived_gen;
            child_bytes[i] = ch.rec.part.nbytes;
            total_rows += ch.rec.part.nrows;
        }
        let mut chash = 0u64;
        pg_global::result(|| {
            sift_rs_preagg_contrib_children_hash(
                opt_slice(cur_ids.as_ptr(), nchildren.max(0) as usize),
                opt_slice(cur_gens.as_ptr(), nchildren.max(0) as usize),
                nchildren,
                &mut chash,
            )
        });
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx = sift_mem_allocset_create(outer.cast(), c"sift contrib node build".as_ptr());
        MemoryContextSwitchTo(cx.cast());
        let mut sec = [CSecInput::default(); 3];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        let mut nsections: c_int = 1;
        let mut patched = false;
        if !prev_match.is_null() && !previous.is_null() {
            let prior_part = sift_part_open_desc(index, &(*prev_match).part, SIFT_DERIVED_PART_ID);
            let mut raw_len = 0u64;
            let raw = if !sift_part_section(
                prior_part,
                sift_f2_wire::tags::SiftSectionTag::SecPreaggContrib as u16,
            )
            .is_null()
            {
                sift_part_read_section(
                    index,
                    prior_part,
                    sift_f2_wire::tags::SiftSectionTag::SecPreaggContrib as u16,
                    &mut raw_len,
                )
            } else {
                ptr::null_mut()
            };
            let mut pchildren = core::mem::MaybeUninit::new(<[SiftPreaggContribChildC;
                SIFT_CONTRIB_FANOUT] as FromZeros>::new_zeroed(
            ))
            .assume_init();
            let mut pn: c_int = 0;
            let mut dec_ok = false;
            if !raw.is_null() {
                pg_global::result(|| {
                    sift_rs_preagg_contrib_decode_children(
                        raw.cast(),
                        raw_len,
                        pchildren.as_mut_ptr(),
                        &mut pn,
                        &mut dec_ok,
                    )
                });
            }
            if dec_ok && pn > 0 {
                let mut pids = [0u64; SIFT_CONTRIB_FANOUT];
                let mut pgens = [0u64; SIFT_CONTRIB_FANOUT];
                for i in 0..(pn as usize) {
                    pids[i] = pchildren[i].logical_id;
                    pgens[i] = pchildren[i].derived_gen;
                }
                let mut dp = SiftContribDiffPlanC::default();
                pg_global::result(|| {
                    sift_rs_preagg_contrib_diff_children(SiftRsPreaggContribDiffChildrenArgs {
                        prior_ids: opt_slice(pids.as_ptr(), pn.max(0) as usize),
                        prior_gens: opt_slice(pgens.as_ptr(), pn.max(0) as usize),
                        nprior: pn,
                        cur_ids: opt_slice(cur_ids.as_ptr(), nchildren.max(0) as usize),
                        cur_gens: opt_slice(cur_gens.as_ptr(), nchildren.max(0) as usize),
                        ncur: nchildren,
                        stream_caps,
                        out_plan: &mut dp,
                    })
                });
                if dp.mode == 1 {
                    let mut mparts = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT + 1];
                    mparts[0] = prior_part.cast();
                    for i in 0..(dp.nadded as usize) {
                        mparts[1 + i] = sift_part_open_desc(
                            index,
                            &(*children.add(dp.added[i] as usize)).rec.part,
                            SIFT_DERIVED_PART_ID,
                        )
                        .cast();
                    }
                    patched = merge_contrib_parts(
                        index,
                        si,
                        mparts.as_ptr().cast(),
                        1 + dp.nadded,
                        sec.as_mut_ptr(),
                        &mut nsections,
                    );
                } else if dp.mode == 2 {
                    let mut retired = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT];
                    let mut added = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT];
                    let mut all_found = true;
                    for i in 0..(dp.nretired as usize) {
                        let pc = &pchildren[dp.retired[i] as usize];
                        let old_rec = sift_derived_record(previous, pc.logical_id);
                        if old_rec.is_null() || (*old_rec).link.derived_gen != pc.derived_gen {
                            all_found = false;
                            break;
                        }
                        retired[i] =
                            sift_part_open_desc(index, &(*old_rec).part, SIFT_DERIVED_PART_ID)
                                .cast();
                    }
                    if all_found {
                        for i in 0..(dp.nadded as usize) {
                            added[i] = sift_part_open_desc(
                                index,
                                &(*children.add(dp.added[i] as usize)).rec.part,
                                SIFT_DERIVED_PART_ID,
                            )
                            .cast();
                        }
                        sec[0].data = sift_preagg_contrib_patch_parts(
                            index,
                            prior_part,
                            retired.as_ptr().cast(),
                            dp.nretired,
                            added.as_ptr().cast(),
                            dp.nadded,
                            &mut sec[0].len,
                        )
                        .cast();
                        if !sec[0].data.is_null() {
                            patched = true;
                            sift_stat_add(
                                SIFT_STAT_GLOBAL_ROLLUP_INPUTS,
                                i64::from(dp.nretired + dp.nadded),
                            );
                            #[cfg(feature = "testing")]
                            {
                                sift_preagg_refresh_stats.contrib_children_merged +=
                                    i64::from(dp.nretired + dp.nadded);
                            }
                            if !sift_part_section(
                                prior_part,
                                sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                            )
                            .is_null()
                            {
                                try_append_copied_sec(
                                    index,
                                    prior_part,
                                    sift_f2_wire::tags::SiftSectionTag::SecDicts as u16,
                                    sec.as_mut_ptr(),
                                    &mut nsections,
                                    crate::host::sift_part_read_section,
                                );
                            }
                        }
                    }
                }
            }
        }
        let mut ok = true;
        if !patched {
            let mut src_parts = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT];
            let fixed = (size_of::<ContribDictInput>()
                + size_of::<CPreaggMergePart>()
                + size_of::<CPreaggPart>()
                + 256
                + (ncols as usize) * size_of::<*const u32>()) as u64;
            let mut bud_ok = false;
            pg_global::result(|| {
                sift_rs_preagg_contrib_budget_ok(
                    (*build).budget,
                    opt_slice(child_bytes.as_ptr(), nchildren.max(0) as usize),
                    nchildren,
                    fixed,
                    BLCKSZ as u64,
                    &mut bud_ok,
                )
            });
            if !bud_ok {
                ok = false;
            } else {
                #[cfg(feature = "testing")]
                {
                    if u64::from(nchildren as u32) > sift_merge_width {
                        sift_merge_width = u64::from(nchildren as u32);
                    }
                }
                for i in 0..nch {
                    src_parts[i] = sift_part_open_desc(
                        index,
                        &(*children.add(i)).rec.part,
                        SIFT_DERIVED_PART_ID,
                    )
                    .cast();
                }
                if !merge_contrib_parts(
                    index,
                    si,
                    src_parts.as_ptr().cast(),
                    nchildren,
                    sec.as_mut_ptr(),
                    &mut nsections,
                ) {
                    ok = false;
                }
            }
        }
        if ok {
            let mut cdesc = core::mem::MaybeUninit::new(<[SiftPreaggContribChildC;
                SIFT_CONTRIB_FANOUT] as FromZeros>::new_zeroed(
            ))
            .assume_init();
            for (i, ch) in opt_slice(children, nch).iter().enumerate() {
                cdesc[i] = SiftPreaggContribChildC {
                    logical_id: ch.rec.link.src_gen,
                    derived_gen: ch.rec.link.derived_gen,
                    src_gen_lo: ch.src_gen_lo,
                    src_gen_hi: ch.src_gen_hi,
                    block_ref: ch.rec.part.header_blk,
                    stream_caps: ch.stream_caps,
                    key_lo: ch.key_lo,
                    key_hi: ch.key_hi,
                };
            }
            let mut rec = SiftDerivedRecord::default();
            let pgen = sift_manifest_new_gen(index, 1);
            rec.link.derived_gen = pgen;
            let mut key_lo = SiftPreaggKeyBoundC::default();
            let mut key_hi = SiftPreaggKeyBoundC::default();
            let (mut contrib_data, mut contrib_len) = (ptr::null_mut(), 0u64);
            pg_global::result(|| {
                sift_rs_preagg_contrib_serialize(SiftRsPreaggContribSerializeArgs {
                    level,
                    logical_id,
                    derived_gen: pgen,
                    block_ref: INVALID_BLOCK_NUMBER,
                    nbytes: 0,
                    ncubes: si.ncubes as u32,
                    nmeasures: si.cube0_nmeasures as u32,
                    cube_mask,
                    stream_caps,
                    meas_caps: si.meas_flags,
                    key_lo: &key_lo,
                    key_hi: &key_hi,
                    children: opt_slice(cdesc.as_ptr(), nchildren.max(0) as usize),
                    nchildren,
                    out_data: &mut contrib_data,
                    out_len: &mut contrib_len,
                })
            });
            sec[nsections as usize] = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggContrib as u16,
                data: contrib_data.cast(),
                len: contrib_len,
                ..CSecInput::default()
            };
            nsections += 1;
            let mut pin = CPartIn::default();
            pin.part_id = SIFT_DERIVED_PART_ID;
            pin.part_gen = pgen;
            pin.level = 1;
            pin.ncols = ncols as u16;
            pin.nrows = total_rows;
            pin.ngranules = 1;
            pin.sections = sec.as_ptr();
            pin.nsections = nsections;
            pin.inline_extent_cap = -1;
            (*(&raw mut pin._pad3).cast::<bool>()) = true;
            rec.part = sift_part_write(index, &pin);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.payload_bytes_written += rec.part.nbytes as i64;
            }
            sift_uncommitted_guard_track_part(guard, &rec.part, SIFT_DERIVED_PART_ID);
            rec.link.src_gen = logical_id;
            rec.link.src_dv_gen = chash;
            rec.link.src_ndead = (level << 16) | (nchildren as u32);
            rec.link.flags = SIFT_DERIVED_CONTRIB_NODE;
            rec.granule = stream_caps;
            rec.lookup_stamp[0].lineage = (*children).src_gen_lo;
            rec.lookup_stamp[1].lineage = (*children.add(nch - 1)).src_gen_hi;
            let written = sift_part_open_desc(index, &rec.part, SIFT_DERIVED_PART_ID);
            let pa = sift_preagg_part_open(index, written);
            let has_keys = extract_part_key_bounds(index, pa, &mut key_lo, &mut key_hi);
            *out_node = ContribNodeRef {
                rec,
                src_gen_lo: (*children).src_gen_lo,
                src_gen_hi: (*children.add(nch - 1)).src_gen_hi,
                stream_caps,
                _pad0: 0,
                key_lo,
                key_hi,
                has_keys,
                _pad1: [0; 7],
            };
        }
        MemoryContextSwitchTo(outer.cast());
        MemoryContextDelete(cx.cast());
        ok
    }
}
