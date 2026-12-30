use super::*;
use crate::f2::storage::common::{err_from_buf, status_from_eb};
use crate::f2::storage::granule::part::write_abi::{CSecInput, CZone};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

pub(crate) use crate::f2::storage::abi::base::sift_f2d_fsm_release_try as sift_r3_bs_fsm_release_try;
pub use crate::f2::storage::build::core::pg::build::{
    sift_r3_bs_alloc_grow_try, sift_r3_bs_bulk_abort, sift_r3_bs_bulk_begin_try,
    sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_extend_try, sift_r3_bs_bulk_run_end_try,
    sift_r3_bs_count_stream_part, sift_r3_bs_derived_add_try, sift_r3_bs_derived_begin_try,
    sift_r3_bs_derived_finish_try, sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try,
    sift_r3_bs_dsa_get_address, sift_r3_bs_emit_page_io_try, sift_r3_bs_fsm_alloc_bulk_extent_try,
    sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try, sift_r3_bs_fuse_can_begin_try,
    sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try, sift_r3_bs_fuse_finish_try,
    sift_r3_bs_fuse_flush_try, sift_r3_bs_fuse_part_try, sift_r3_bs_manifest_commit_many_try,
    sift_r3_bs_needs_unique_sort_try, sift_r3_bs_preagg_add_granule_try,
    sift_r3_bs_preagg_begin_try, sift_r3_bs_shred_reset_keys_try,
};
pub(crate) use crate::f2::storage::granule::part::sift_granule_xid_bounds as sift_r3_bs_granule_xid_bounds;
pub(crate) use crate::f2::storage::l0::delvec::sift_r3_dv_fsm_alloc_meta as sift_r3_bs_fsm_alloc_meta_page_try;
pub(crate) use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free as sift_r3_bs_rowbuf_free;
pub(crate) use crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows as sift_r3_bs_granule_rows;
pub(crate) use crate::f2::storage::meta::key_marks::sift_key_marks_aux_bytes as sift_r3_bs_key_marks_aux_bytes;
pub(crate) use crate::f2::storage::part::base::format_abi::sift_r3_pf_preagg_cell_counts_try as sift_r3_bs_preagg_cell_counts_try;

pub(crate) unsafe fn bs_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let cx = crate::f2::storage::abi::base::sift_f2d_mcxt_create(parent, name, &mut eb);
        if cx.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        Ok(cx)
    }
}

pub(crate) unsafe fn bs_rowbuf_new(spec: *const CPartSpec) -> Result<*mut CRowBuf, SiftError> {
    unsafe {
        sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named(
                spec,
                c"sift f2 rowbuf".as_ptr(),
                out,
                eb,
            )
        })
    }
}

pub fn sift_r3_bs_part_inline_sec_bytes(secs: &[CSecInput]) -> u64 {
    use crate::f2::storage::abi::consts::{SEC_DICTS, SEC_GRANULES};
    secs.iter()
        .filter(|s| s.tag != SEC_GRANULES && s.tag != SEC_DICTS)
        .map(|s| s.len)
        .sum()
}

pub unsafe fn sift_r3_bs_part_zones_time_bounds(
    zones: *const CZone,
    ng: u32,
    zstride: usize,
    nc: c_int,
    time_cols: *const c_int,
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32 {
    unsafe {
        let mut flags = 0u32;
        for (s, &tc) in opt_slice(time_cols, SIFT_MANIFEST_TIME_COLS)
            .iter()
            .enumerate()
        {
            if tc <= 0 {
                continue;
            }
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for g in 0..ng as usize {
                let z = &*zones.add(((tc - 1) as usize) * zstride + g * (nc as usize));
                if (z.flags & sift_abi::format::SIFT_ZONE_NONE) == 0 {
                    lo = lo.min(z.min);
                    hi = hi.max(z.max);
                }
            }
            *tmin.add(s) = lo;
            *tmax.add(s) = hi;
            flags |= sift_abi::format::SIFT_PART_FLAG_HAS_TIME0 << s;
        }
        flags
    }
}

pub unsafe fn sift_r3_bs_abort_release_quiet(
    cx: *mut sift_abi::HostMemCtx,
    rel: *mut sift_abi::HostRel,
    part_gen: u64,
    part_id: u32,
    extents: *const CExtent,
    nextents: c_int,
    extlist_blk: u32,
    extlist_n: c_int,
    hdr_blk: u32,
) {
    unsafe {
        let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx);
        let (mut pages, mut npages) = (ptr::null_mut(), 0);
        let mut eb = SiftErrBuf::default();
        if extlist_blk != sift_abi::pg::INVALID_BLOCK_NUMBER {
            let mut ext_ign = ptr::null_mut();
            let _ = crate::f2::manifest::core_ext_vis::sift_rs_extlist_read(
                rel,
                extlist_blk,
                part_gen,
                part_id,
                extlist_n,
                &mut pages,
                &mut npages,
                &mut ext_ign,
            );
        }
        let mut back: Vec<CExtent> = Vec::with_capacity(
            (nextents.max(0) as usize)
                + (npages.max(0) as usize)
                + usize::from(hdr_blk != sift_abi::pg::INVALID_BLOCK_NUMBER),
        );
        for i in 0..nextents.max(0) as usize {
            back.push(*extents.add(i));
        }
        for i in 0..npages.max(0) as usize {
            back.push(CExtent {
                start: *pages.add(i),
                nblocks: 1,
            });
        }
        if hdr_blk != sift_abi::pg::INVALID_BLOCK_NUMBER {
            back.push(CExtent {
                start: hdr_blk,
                nblocks: 1,
            });
        }
        if !back.is_empty() {
            let _ = crate::f2::storage::abi::base::sift_f2d_fsm_release_try(
                rel,
                opt_slice(back.as_ptr(), back.len()),
                back.len() as i32,
                &mut eb,
            );
        }
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old);
    }
}

pub unsafe fn sift_r3_bs_release_one_part_quiet(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    hdr_blk: u32,
    part_gen: u64,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut part = ptr::null_mut();
        if crate::f2::storage::part::base::sift_r3_part_open(
            rel,
            hdr_blk,
            part_gen,
            part_id as u32,
            &mut part,
            &mut eb,
        ) != SiftStatus::Ok
        {
            return;
        }
        let (mut nb, mut blocks) = (0, ptr::null_mut());
        if crate::f2::storage::part::base::read::sift_r3_part_blocks(part, &mut nb, &mut blocks)
            .is_err()
        {
            return;
        }
        if nb > 0 {
            let _ = crate::f2::storage::abi::base::sift_f2d_fsm_release_try(
                rel,
                opt_slice(blocks, nb.max(0) as usize),
                nb,
                &mut eb,
            );
        }
        if !blocks.is_null() {
            crate::c::sift_host_free(blocks);
        }
    }
}
