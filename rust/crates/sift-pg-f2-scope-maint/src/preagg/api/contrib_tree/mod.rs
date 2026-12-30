use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::api::cd_stamp::sift_part_open_desc;
use crate::f2::preagg::common::sift_part_write;
use crate::f2::preagg::pdl::derived_run::run_with_try_with;
use crate::f2::preagg::pdl::preagg::{sift_host_preagg_check_interrupts, sift_host_preagg_repalloc};
use crate::host::sift_part_read_section;
use sift_abi::handles::SiftUncommittedGuard;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline]
unsafe fn sift_uncommitted_guard_transfer(dst: *mut sift_abi::HostBuildGuard, src: *mut u8) {
    unsafe { crate::host::sift_uncommitted_guard_transfer(dst.cast(), src.cast()) }
}
use crate::f2::preagg::api::build_idx::sift_dicts_section;
mod build;
use super::super::derived_ledger_api::{
    CDerivedOutput, sift_derived_append, sift_derived_append_carried, sift_derived_get, sift_derived_lower,
    sift_derived_record,
};
use super::super::distinct::SiftDictEnc;
use super::super::merge::{PartCodes, SiftPreaggMergeDictsC};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::delta_merge::{sift_preagg_contrib_patch_parts, sift_preagg_merge_parts, sift_preagg_union_part_dicts};
use super::engine_v2::{sift_preagg_gran_read, sift_preagg_part_open};
use super::{CContribTreeOut, CPreaggMergePart, try_append_copied_sec};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::host::{host_alloc_bytes, sift_part_section, sift_uncommitted_guard_finish, sift_uncommitted_guard_init};
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::shared::{CPartIn, CPreaggGran, CPreaggPart, CSecInput};
pub(crate) use build::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::record::{SIFT_DERIVED_CONTRIB_GEN_BASE, SIFT_DERIVED_GLOBAL_GEN, is_synthetic_gen};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_CONTRIB_FANOUT, SerializeContribSecArgs,
    contrib_children_hash, contrib_node_within_budget, contrib_sec_len, decode_contrib_children,
    plan_contrib_node_diff, serialize_contrib_sec,
};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_MEAS;
const CONTRIB_TREE_LEVELS: usize = 5;
use crate::f2::consts::{SIFT_DERIVED_CONTRIB_NODE, SIFT_PSTREAM_ADDITIVE};
use crate::f2::preagg::common::{SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_PART_ID, SIFT_PREAGG_PART};
const SIFT_STAT_GLOBAL_ROLLUP_INPUTS: c_int = 32;
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub static mut sift_test_fail_contrib_level: c_int;
}
#[derive(Copy, Clone)]
pub(crate) struct ContribNodeRef {
    rec: SiftDerivedRecord,
    child: ContribChild,
}
impl ContribNodeRef {
    /// Node over the sources `src_gens`, whose record names it and its part.
    fn new(
        rec: SiftDerivedRecord,
        src_gens: (u64, u64),
        stream_caps: u32,
        keys: (ContribKeyBound, ContribKeyBound),
    ) -> Self {
        let child = ContribChild {
            logical_id: rec.link.src_gen,
            derived_gen: rec.link.derived_gen,
            src_gen_lo: src_gens.0,
            src_gen_hi: src_gens.1,
            block_ref: rec.part.header_blk,
            stream_caps,
            key_lo: keys.0,
            key_hi: keys.1,
        };
        Self { rec, child }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CContribSpecInfo {
    ncols: c_int,
    ncubes: c_int,
    cube0_nmeasures: c_int,
    _pad0: u32,
    summary_flags: u32,
    _pad1: u32,
    meas_flags: *const [u32; SIFT_PREAGG_MAX_MEAS],
    dict_leaves: *const c_void,
    image_leaves: *const c_void,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_merge_width: u64;
    fn sift_uncommitted_guard_rethrow(guard: *mut SiftUncommittedGuard, armed: bool) -> !;
}
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::sift_uncommitted_guard_track_part;
use crate::f2::preagg::common::{MemoryContextDelete, sift_manifest_new_gen};
use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;
use sift_pg_core::sys::runtime::spool::{sift_spool_budget, sift_spool_close, sift_spool_rewind, sift_spool_write};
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
/// Lowest and highest group keys of a part, or empty bounds if it has no groups.
unsafe fn part_key_bounds(index: *mut sift_abi::HostRel, pa: *const CPreaggPart) -> (ContribKeyBound, ContribKeyBound) {
    unsafe {
        if pa.is_null() || (*pa).hdr.ncubes < 1 || (*pa).hdr.ngranules < 1 {
            return Default::default();
        }
        let mut gran = CPreaggGran::default();
        sift_preagg_gran_read(index, pa, 0, 0, &mut gran);
        if gran.ncells == 0 {
            sift_pg_base::guard::free_opt(gran.cells);
            return Default::default();
        }
        let cd = &(*pa).cube[0];
        let bound = |cell: u32| {
            let hdr = &*gran.cells.byte_add(cell as usize * cd.cell_size()).cast::<crate::shared::SiftPreaggGroupHdr>();
            ContribKeyBound { dim_null_mask: u32::from(hdr.dim_null_mask), ndims: u32::from(cd.ndims), keys: hdr.keys }
        };
        let bounds = (bound(0), bound(gran.ncells as u32 - 1));
        sift_host_free(gran.cells);
        bounds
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
        let sec_ref = &mut *sec;
        let ncols = si.ncols;
        let nmu = nm as usize;
        let maps = host_alloc_array::<PartCodes>(nmu, false);
        let parts = host_alloc_array::<CPreaggMergePart>(nmu, false);
        let dicts =
            host_alloc_bytes((ncols.max(1) as usize) * size_of::<*mut SiftDictEnc>(), true).cast::<*mut SiftDictEnc>();
        for (i, &sp) in opt_slice(src_parts, nmu).iter().enumerate() {
            let pp = sift_preagg_part_open(index, sp);
            if pp.is_null() {
                return false;
            }
            let base = host_alloc_array::<*const u32>(ncols.max(0) as usize, true);
            maps.add(i).write(PartCodes { base, derived: [ptr::null(); 2] });
            parts.add(i).write(CPreaggMergePart::whole(index, pp, maps.add(i)));
        }
        for leaf in sift_pg_base::pg::ast::bms_iter(si.dict_leaves.cast()) {
            let mut codes = [ptr::null::<u32>(); SIFT_CONTRIB_FANOUT + 1];
            let is_img = bms_is_member(leaf, si.image_leaves.cast());
            if !sift_preagg_union_part_dicts(
                index,
                leaf,
                src_parts,
                nm,
                is_img,
                dicts.add(leaf as usize),
                codes.as_mut_ptr(),
            ) {
                return false;
            }
            for p in 0..nmu {
                *(*maps.add(p)).base.add(leaf as usize) = codes[p];
            }
        }
        let merge_dicts = SiftPreaggMergeDictsC { base: dicts.cast(), derived: ptr::null(), ncols, nderived: 0 };
        sec_ref.data =
            sift_preagg_merge_parts(parts, nm, SIFT_PREAGG_PART as i32, &merge_dicts, &raw mut sec_ref.len).cast();
        if sec_ref.data.is_null() {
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
fn node_children(nodes: &[ContribNodeRef]) -> [ContribChild; SIFT_CONTRIB_FANOUT] {
    let mut children = [ContribChild::default(); SIFT_CONTRIB_FANOUT];
    for (child, node) in children.iter_mut().zip(nodes) {
        *child = node.child;
    }
    children
}
fn source_range(nodes: &[ContribNodeRef]) -> (u64, u64) {
    let (first, last) = (nodes.first(), nodes.last());
    (first.map_or(0, |n| n.child.src_gen_lo), last.map_or(0, |n| n.child.src_gen_hi))
}
unsafe fn build_contrib_node(
    index: *mut sift_abi::HostRel,
    si: &CContribSpecInfo,
    previous: *const SiftDerivedLedger,
    build: *mut SiftDerivedBuildPrefix,
    guard: *mut sift_abi::HostBuildGuard,
    level: u32,
    ordinal: u32,
    is_root: bool,
    nodes: &[ContribNodeRef],
    prev_match: *const SiftDerivedRecord,
) -> Option<ContribNodeRef> {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_MERGE_OPENED_PARTS);
    unsafe {
        #[cfg(feature = "testing")]
        if sift_test_fail_contrib_level > 0 && level >= sift_test_fail_contrib_level as u32 {
            return None;
        }
        let ncols = si.ncols;
        let logical_id = if is_root { SIFT_DERIVED_GLOBAL_GEN } else { contrib_node_gen(level, ordinal) };
        let cube_mask = if si.ncubes >= 32 { u32::MAX } else { (1u32 << (si.ncubes as u32)) - 1 };
        let stream_caps = si.summary_flags | SIFT_PSTREAM_ADDITIVE;
        let nchildren = nodes.len();
        let children = &node_children(nodes)[..nchildren];
        let mut child_bytes = [0u64; SIFT_CONTRIB_FANOUT];
        let mut total_rows = 0u64;
        for (bytes, node) in child_bytes.iter_mut().zip(nodes) {
            *bytes = node.rec.part.nbytes;
            total_rows += node.rec.part.nrows;
        }
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx = sift_mem_allocset_create(outer.cast(), c"sift contrib node build".as_ptr());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let mut sec = [CSecInput::default(); 3];
        sec[0].tag = sift_f2_wire::tags::SiftSectionTag::SecPreagg as u16;
        let mut nsections: c_int = 1;
        let mut patched = false;
        if !prev_match.is_null() && !previous.is_null() {
            let prior_part = sift_part_open_desc(index, &(*prev_match).part, SIFT_DERIVED_PART_ID);
            let mut raw_len = 0u64;
            let raw = if !sift_part_section(prior_part, sift_f2_wire::tags::SiftSectionTag::SecPreaggContrib as u16)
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
            let mut prior_children = [ContribChild::default(); SIFT_CONTRIB_FANOUT];
            let nprior = decode_contrib_children(opt_slice(raw.cast::<u8>(), raw_len as usize), &mut prior_children);
            let open_child =
                |i: usize| -> *const u8 { sift_part_open_desc(index, &nodes[i].rec.part, SIFT_DERIVED_PART_ID).cast() };
            match plan_contrib_node_diff(&prior_children[..nprior.unwrap_or(0)], children, stream_caps) {
                ContribNodeStrategy::FullRebuild => {}
                ContribNodeStrategy::AppendMerge { added } => {
                    let mut mparts = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT + 1];
                    mparts[0] = prior_part.cast();
                    for (slot, i) in mparts[1..].iter_mut().zip(added.iter()) {
                        *slot = open_child(i);
                    }
                    patched = merge_contrib_parts(
                        index,
                        si,
                        mparts.as_ptr().cast(),
                        1 + added.len() as c_int,
                        sec.as_mut_ptr(),
                        &mut nsections,
                    );
                }
                ContribNodeStrategy::RetractPatch { retired, added } => {
                    let mut retired_parts = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT];
                    let mut added_parts = [ptr::null::<u8>(); SIFT_CONTRIB_FANOUT];
                    let mut all_found = true;
                    for (slot, i) in retired_parts.iter_mut().zip(retired.iter()) {
                        let pc = &prior_children[i];
                        let old_rec = sift_derived_record(previous, pc.logical_id);
                        if old_rec.is_null() || (*old_rec).link.derived_gen != pc.derived_gen {
                            all_found = false;
                            break;
                        }
                        *slot = sift_part_open_desc(index, &(*old_rec).part, SIFT_DERIVED_PART_ID).cast();
                    }
                    if all_found {
                        for (slot, i) in added_parts.iter_mut().zip(added.iter()) {
                            *slot = open_child(i);
                        }
                        sec[0].data = sift_preagg_contrib_patch_parts(
                            index,
                            prior_part,
                            retired_parts.as_ptr().cast(),
                            retired.len() as c_int,
                            added_parts.as_ptr().cast(),
                            added.len() as c_int,
                            &mut sec[0].len,
                        )
                        .cast();
                        if !sec[0].data.is_null() {
                            patched = true;
                            let nchanged = (retired.len() + added.len()) as i64;
                            sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, nchanged);
                            #[cfg(feature = "testing")]
                            {
                                sift_preagg_refresh_stats.contrib_children_merged += nchanged;
                            }
                            if !sift_part_section(prior_part, sift_f2_wire::tags::SiftSectionTag::SecDicts as u16)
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
            let fixed = (size_of::<PartCodes>()
                + size_of::<CPreaggMergePart>()
                + size_of::<CPreaggPart>()
                + 256
                + (ncols as usize) * size_of::<*const u32>()) as u64;
            if !contrib_node_within_budget((*build).budget, &child_bytes[..nchildren], fixed, BLCKSZ as u64) {
                ok = false;
            } else {
                #[cfg(feature = "testing")]
                {
                    sift_merge_width = sift_merge_width.max(nchildren as u64);
                }
                for (slot, node) in src_parts.iter_mut().zip(nodes) {
                    *slot = sift_part_open_desc(index, &node.rec.part, SIFT_DERIVED_PART_ID).cast();
                }
                if !merge_contrib_parts(
                    index,
                    si,
                    src_parts.as_ptr().cast(),
                    nchildren as c_int,
                    sec.as_mut_ptr(),
                    &mut nsections,
                ) {
                    ok = false;
                }
            }
        }
        let mut node = None;
        if ok {
            let mut rec = SiftDerivedRecord::default();
            let pgen = sift_manifest_new_gen(index, 1);
            rec.link.derived_gen = pgen;
            let contrib = host_alloc_array::<u8>(contrib_sec_len(nchildren), true);
            serialize_contrib_sec(
                SerializeContribSecArgs {
                    level,
                    logical_id,
                    derived_gen: pgen,
                    block_ref: INVALID_BLOCK_NUMBER,
                    nbytes: 0,
                    ncubes: si.ncubes as u32,
                    nmeasures: si.cube0_nmeasures as u32,
                    cube_mask,
                    stream_caps,
                    meas_caps: &*si.meas_flags,
                    key_lo: &ContribKeyBound::default(),
                    key_hi: &ContribKeyBound::default(),
                    children,
                },
                opt_slice_mut(contrib, contrib_sec_len(nchildren)),
            );
            sec[nsections as usize] = CSecInput {
                tag: sift_f2_wire::tags::SiftSectionTag::SecPreaggContrib as u16,
                data: contrib.cast(),
                len: contrib_sec_len(nchildren) as u64,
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
            rec.link.src_dv_gen = contrib_children_hash(children);
            rec.link.src_ndead = (level << 16) | (nchildren as u32);
            rec.link.flags = SIFT_DERIVED_CONTRIB_NODE;
            rec.granule = stream_caps;
            let src_gens = source_range(nodes);
            rec.lookup_stamp[0].lineage = src_gens.0;
            rec.lookup_stamp[1].lineage = src_gens.1;
            let written = sift_part_open_desc(index, &rec.part, SIFT_DERIVED_PART_ID);
            let keys = part_key_bounds(index, sift_preagg_part_open(index, written));
            node = Some(ContribNodeRef::new(rec, src_gens, stream_caps, keys));
        }
        drop(_mcxt);
        MemoryContextDelete(cx.cast());
        node
    }
}
