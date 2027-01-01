use super::*;
use crate::cube::out::ScopeOut;
pub(crate) use crate::f2::cube::ent_month::finish::sift_rs_f2a_em_add_row_map as sift_f2a_em_add_row_map;
pub(crate) use crate::f2::cube::ent_month::finish::sift_rs_f2a_em_get as sift_f2a_em_get;
pub(crate) use crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_flush_frame as sift_f2a_em_flush_frame;
pub(crate) use crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_merge_slot as sift_f2a_em_merge_slot;
pub(crate) use crate::f2::cube::ent_month_read::cursor::sift_em_presence_done as sift_f2a_em_presence_done;
pub(crate) use crate::f2::cube::join_coal::merge_l2::sift_rs_f2a_scope_dayblocks_unpack_key as sift_f2a_dayblocks_unpack_key;
pub(crate) use crate::f2::cube::object::query::sift_rs_f2a_scope_dayblocks_range_read as sift_f2a_dayblocks_range_read;
use core::ffi::c_void;
#[inline]
pub(crate) unsafe fn sift_f2a_em_read_cube_presence(
    meta: *const c_void,
    hdr: *const SiftScopeEntityMonthHeaderC,
    e: *const SiftScopeEntityMonthEntryC,
    meas_mask: SiftMeasMaskC,
    whole_month: bool,
    any_row: &mut bool,
    present: *mut SiftMeasMaskC,
    skip: *mut SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::ent_month_read::cursor::sift_rs_f2a_em_read_cube_presence(
            &*meta.cast(),
            hdr,
            e,
            meas_mask,
            whole_month,
            any_row,
            present,
            skip,
        )
    }
}
pub(crate) use crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_rehash as sift_f2a_em_rehash;
pub(crate) use crate::f2::cube::ent_month::sift_rs_f2a_em_slot_add_row as sift_f2a_em_slot_add_row;
pub(crate) use crate::f2::cube::ent_month::spill::sift_rs_f2a_em_spill as sift_f2a_em_spill;
#[inline]
pub(crate) unsafe fn sift_f2a_emit_begin_section(
    out: &mut dyn ScopeOut,
    dir: *mut c_void,
    nsec: &mut u32,
    tag: u16,
    off_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::f2::cube::emit::sections::sift_rs_f2a_emit_begin_section(out, dir.cast(), nsec, tag, off_out) }
}
pub(crate) use crate::f2::cube::build_run::codec::{
    sift_rs_f2a_key_tables_fold as sift_f2a_key_tables_fold, sift_rs_f2a_key_tables_put as sift_f2a_key_tables_put,
};
pub(crate) use crate::f2::cube::emit::sift_rs_f2a_put_refs as sift_f2a_put_refs;
pub(crate) use crate::f2::cube::evict::fold::sift_rs_f2a_sbld_l1_materialize as sift_f2a_sbld_l1_materialize;
pub(crate) use crate::f2::cube::evict::unspill::sift_rs_f2a_sbld_ensure_excl as sift_f2a_sbld_ensure_excl;
pub(crate) use crate::f2::cube::join_coal::{
    sift_rs_f2a_l1_encode_full as sift_f2a_l1_encode_full, sift_rs_f2a_l1_encode_full_ex as sift_f2a_l1_encode_full_ex,
};
pub(crate) use crate::f2::cube::part_contrib::fold::sift_rs_f2a_plan_drops_part_local as sift_f2a_plan_drops_part_local;
pub(crate) use crate::f2::cube::topk::monthmap::{
    sift_rs_f2a_scope_monthmap_bucket_granules as sift_f2a_monthmap_bucket_granules,
    sift_rs_f2a_scope_monthmap_ngranules as sift_f2a_monthmap_ngranules,
    sift_rs_f2a_scope_monthmap_nmonths as sift_f2a_monthmap_nmonths,
};
pub(crate) use crate::f2::cube::topk::rings::sift_rs_f2a_scope_monthmap_granules as sift_f2a_monthmap_granules;
pub(crate) use crate::f2::cube::topk::{
    sift_ring_count as sift_f2a_ring_count, sift_ring_start as sift_f2a_ring_start,
    sift_rings_bytes as sift_f2a_rings_bytes,
};
