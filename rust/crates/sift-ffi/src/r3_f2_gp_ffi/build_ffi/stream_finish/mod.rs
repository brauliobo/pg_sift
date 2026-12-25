//! Live C-ABI cutover replacing `src/col/f2/build/stream_finish.c`.

mod exports;
pub use self::exports::{
    sift_r3_part_stream_abort, sift_r3_part_stream_finish, sift_r3_part_stream_release_parts,
};

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartBuf, CPartDesc, CPendDelRec};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::build_ffi::stream_write::stream_flush_granule_impl;
use crate::r3_f2_gp_ffi::build_ffi::{
    CStreamPtr, INVALID_BLOCK_NUMBER, SIFT_AUX_BUDGET_SIZE, SIFT_F2_FMT_2_4,
    SIFT_INLINE_EXTENT_RESERVE, SIFT_PACKED_SLOT_MAX_BYTES, SIFT_PAGE_PAYLOAD, SIFT_PART_HDR_SIZE,
    SIFT_STREAM_EXTENT_BLKS, SIFT_STREAM_STAGE_BYTES, f2rel_spec, shared_dicts, shared_dictsec,
    shared_npromo, shared_promos, sift_r3_bs_abort_release_quiet, sift_r3_bs_agg_totals_finish_try,
    sift_r3_bs_aux_begin, sift_r3_bs_aux_charge, sift_r3_bs_aux_col_stats, sift_r3_bs_aux_kll_k,
    sift_r3_bs_aux_marks, sift_r3_bs_build_note_tiny, sift_r3_bs_bulk_abort,
    sift_r3_bs_bulk_begin_try, sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_extend_try,
    sift_r3_bs_bulk_run_abort, sift_r3_bs_bulk_run_end_try, sift_r3_bs_col_stats_codes_try,
    sift_r3_bs_col_stats_finish_try, sift_r3_bs_daymask_add_section_try,
    sift_r3_bs_derived_finish_try, sift_r3_bs_emit_page_io_try, sift_r3_bs_extlist_write_try,
    sift_r3_bs_format_version, sift_r3_bs_fsm_alloc_bulk_extent_try,
    sift_r3_bs_fsm_alloc_meta_page_try, sift_r3_bs_fsm_release_try, sift_r3_bs_granule_rows,
    sift_r3_bs_key_marks_aux_bytes, sift_r3_bs_key_marks_cap_subgran,
    sift_r3_bs_key_marks_finish_try, sift_r3_bs_key_marks_sound_try,
    sift_r3_bs_kll_add_section_try, sift_r3_bs_mstats_finish_try, sift_r3_bs_mstats_free,
    sift_r3_bs_part_add_section_try, sift_r3_bs_part_add_tstride_try, sift_r3_bs_part_build_desc,
    sift_r3_bs_part_encode_schema_try, sift_r3_bs_part_inline_sec_bytes,
    sift_r3_bs_part_inline_sections, sift_r3_bs_part_prepare_sections_try,
    sift_r3_bs_part_publish_caps_try, sift_r3_bs_part_secdir_init,
    sift_r3_bs_part_write_header_try, sift_r3_bs_part_write_try, sift_r3_bs_part_write_version_try,
    sift_r3_bs_part_zones_time_bounds, sift_r3_bs_preagg_cell_counts_try,
    sift_r3_bs_preagg_finish_ng_try, sift_r3_bs_release_one_part_quiet,
    sift_r3_bs_stream_point_free, sift_r3_bs_uniq_filter_finish_try,
    sift_r3_bs_vers_maybe_compact_try,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::payload_pages;
use crate::r3_f2_gp_ffi::granule_abi::{
    sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_r3_part_buf_append,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::sb_init;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CPartIn, CSecInput, CTidIndexEntry, CZone, SEC_AGG_TOTALS, SEC_COL_STATS, SEC_DERIVED_LIST,
    SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULES, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_POINT,
    SEC_PREAGG, SEC_RANGE_ZONES, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_SKIP_INDEX, SEC_TID_INDEX,
    SEC_TID_OFFSETS, SEC_UNIQUE_FILTER, SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES,
    SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_EXT_PREAGG,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN,
    SIFT_PART_FLAG_UNKEYED, SIFT_SEC_FLAG_NO_CRC, SIFT_SEC_FLAG_REQUIRED,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    SIFT_BOUND_BYTES, sift_r3_rb_ctx_delete, sift_r3_rb_repalloc_huge,
};
use crate::r3_f2_gp_ffi::stream_aux_ffi::{
    sift_r3_saux_meta_minor, sift_r3_stream_point_finish, sift_r3_stream_skip_finish,
};
use crate::r3_f2_gp_ffi::{
    err_from_buf, maxalign_u64, scope_alloc, scope_alloc_huge, scope_free, status_from_eb,
};

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

pub(crate) unsafe fn stream_emit_page_impl(
    w: CStreamPtr,
    payload: *const u8,
    used: u32,
    finishing: bool,
    remaining_pages: u64,
) -> Result<(), SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter` and `payload` has `used` readable bytes.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        if *w.cur_ext_blk() == (*w.cur_ext()).nblocks {
            if !(*w.bulk_run()).is_null() {
                crate::guard::host_try(|eb| sift_r3_bs_bulk_run_end_try(*w.bulk_run(), eb))?;
                *w.bulk_run() = ptr::null_mut();
            }
            let want = if finishing {
                remaining_pages.max(1).min(SIFT_STREAM_EXTENT_BLKS as u64) as u32
            } else {
                let mut est_pages = *w.est_pages();
                let pw = *w.pages_written();
                if *w.est_rows() > 0 && *w.total_rows() > 0 && pw > 0 {
                    let projected =
                        (*w.est_rows() as f64) * ((pw as f64) / (*w.total_rows() as f64));
                    est_pages = (pw as f64).max(projected) as u64;
                }
                let rem_est = if est_pages > pw { est_pages - pw } else { 64 };
                rem_est.max(64).min(SIFT_STREAM_EXTENT_BLKS as u64) as u32
            };
            if *w.nextents() == *w.ext_cap() {
                let new_cap = (*w.ext_cap() * 2).max(16);
                let bytes = (new_cap as usize) * core::mem::size_of::<CExtent>();
                let p = if !(*w.extents()).is_null() {
                    let q =
                        sift_host_realloc((*w.extents()).cast(), ptr::null_mut(), bytes, &mut eb);
                    if q.is_null() {
                        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                    }
                    q.cast::<CExtent>()
                } else {
                    scope_alloc(bytes, false)?.cast::<CExtent>()
                };
                *w.extents() = p;
                *w.ext_cap() = new_cap;
            }
            crate::guard::host_try(|eb| {
                sift_r3_bs_fsm_alloc_bulk_extent_try(*w.rel(), want, w.cur_ext(), w.bulk_run(), eb)
            })?;
            *w.cur_ext_blk() = 0;
            let idx = *w.nextents() as usize;
            *(*w.extents()).add(idx) = *w.cur_ext();
            *w.nextents() += 1;
            if (*w.bulk_run()).is_null() {
                if !*w.fallback_open() {
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_bulk_begin_try(w.fallback_w(), *w.rel(), eb)
                    })?;
                    *w.fallback_open() = true;
                }
                crate::guard::host_try(|eb| {
                    sift_r3_bs_bulk_extend_try(*w.rel(), w.cur_ext(), 1, eb)
                })?;
            }
        }
        let blk = (*w.cur_ext()).start + *w.cur_ext_blk();
        *w.cur_ext_blk() += 1;
        crate::guard::host_try(|eb| {
            sift_r3_bs_emit_page_io_try(
                *w.bulk_run(),
                w.fallback_w(),
                blk,
                *w.part_gen(),
                *w.part_id(),
                payload,
                used,
                eb,
            )
        })?;
        *w.pages_written() += 1;
        Ok(())
    }
}

pub(crate) unsafe fn stream_write_bytes_impl(
    w: CStreamPtr,
    data: *const u8,
    len: u64,
    finishing: bool,
    tail_pages: u64,
) -> Result<(), SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter` and `data` has `len` readable bytes.
    unsafe {
        let target = if *w.split_epochs() {
            SIFT_STREAM_STAGE_BYTES.min(*w.budget() / 4)
        } else {
            SIFT_STREAM_STAGE_BYTES
        };
        crate::guard::host_try(|eb| sift_r3_part_buf_append(w.stream_buf(), data.cast(), len, eb))?;
        *w.stream_off() += len;
        let sb = &mut *w.stream_buf();
        if !*w.streaming_started() && (sb.len as usize) >= target {
            *w.streaming_started() = true;
        }
        if !*w.streaming_started() {
            return Ok(());
        }
        let mut pos = 0u64;
        while sb.len - pos >= (SIFT_PAGE_PAYLOAD as u64) {
            let avail = sb.len - pos;
            let rem_pages = if finishing {
                payload_pages(avail) + tail_pages
            } else {
                64
            };
            stream_emit_page_impl(
                w,
                sb.data.add(pos as usize),
                SIFT_PAGE_PAYLOAD as u32,
                finishing,
                rem_pages,
            )?;
            pos += SIFT_PAGE_PAYLOAD as u64;
        }
        let rem = sb.len - pos;
        if pos > 0 && rem > 0 {
            ptr::copy(sb.data.add(pos as usize), sb.data, rem as usize);
        }
        sb.len = rem;
        Ok(())
    }
}

unsafe fn stream_pad8(w: CStreamPtr, finishing: bool, tail_pages: u64) -> Result<(), SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter`.
    unsafe {
        let zeros = [0u8; 8];
        let pad = (8 - ((*w.stream_off() & 7) as u32)) & 7;
        if pad > 0 {
            stream_write_bytes_impl(w, zeros.as_ptr(), pad as u64, finishing, tail_pages)?;
        }
        Ok(())
    }
}

unsafe fn grow_huge(p: *mut c_void, old: usize, new: usize) -> Result<*mut c_void, SiftError> {
    // SAFETY: `p` is null or a valid huge allocation of at least `old` bytes.
    unsafe {
        let q = if !p.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let r = sift_r3_rb_repalloc_huge(p, new, &mut eb);
            if r.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            r
        } else {
            scope_alloc_huge(new)?
        };
        if new > old {
            ptr::write_bytes(q.cast::<u8>().add(old), 0, new - old);
        }
        Ok(q)
    }
}

pub(crate) unsafe fn ensure_gran_arrays_impl(w: CStreamPtr, g: u32) -> Result<(), SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter`.
    unsafe {
        if g < *w.gcap() {
            return Ok(());
        }
        let nc = (**w.rel_info()).ncols as usize;
        let old_cap = *w.gcap();
        let new_cap = ((old_cap as u64) * 2)
            .max(64)
            .max((g as u64) + 1)
            .min(u32::MAX as u64) as u32;
        let zsz = core::mem::size_of::<CZone>();
        for (slot, mult, sz) in [
            (
                w.dir().cast::<*mut c_void>(),
                1usize,
                core::mem::size_of::<CGranuleDesc>(),
            ),
            (
                w.tix().cast::<*mut c_void>(),
                1,
                core::mem::size_of::<CTidIndexEntry>(),
            ),
            (w.tid_end().cast::<*mut c_void>(), 1, 4),
            (w.zones().cast::<*mut c_void>(), nc, zsz),
        ] {
            *slot = grow_huge(
                *slot,
                mult * (old_cap as usize) * sz,
                mult * (new_cap as usize) * sz,
            )?;
        }
        let old_ts = if old_cap == 0 {
            0
        } else {
            (old_cap as usize + 1) * 4
        };
        *w.tstride_off() = grow_huge(
            (*w.tstride_off()).cast(),
            old_ts,
            (new_cap as usize + 1) * 4,
        )?
        .cast();
        *w.gcap() = new_cap;
        Ok(())
    }
}

unsafe fn zones_by_column(w: CStreamPtr, nc: usize) -> Result<*mut CZone, SiftError> {
    // SAFETY: `w.zones` has `ngranules * nc` initialized `CZone` entries.
    unsafe {
        let ng = *w.ngranules() as usize;
        let out = scope_alloc_huge(nc * ng * core::mem::size_of::<CZone>())?.cast::<CZone>();
        let src = *w.zones();
        for g in 0..ng {
            for c in 0..nc {
                *out.add(c * ng + g) = *src.add(g * nc + c);
            }
        }
        Ok(out)
    }
}

pub(crate) unsafe fn part_stream_release_parts_impl(
    rel: *mut c_void,
    part_id: u64,
    descs: *const CPartDesc,
    nparts: c_int,
) {
    // SAFETY: `descs` has `nparts` valid `CPartDesc` entries.
    unsafe {
        for i in 0..nparts as usize {
            let d = &*descs.add(i);
            if d.header_blk != INVALID_BLOCK_NUMBER {
                sift_r3_bs_release_one_part_quiet(rel, part_id, d.header_blk, d.part_gen);
            }
        }
    }
}
