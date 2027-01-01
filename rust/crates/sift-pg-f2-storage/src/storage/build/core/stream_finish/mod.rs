mod exports;
pub use self::exports::sift_part_stream_abort;
pub(crate) use self::exports::{sift_r3_part_stream_abort, sift_r3_part_stream_finish};
use crate::f2::storage::abi::base::sift_f2d_repalloc_huge;
use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, CPartBuf, CPartDesc, CPendDelRec};
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::core::stream_write::stream_flush_granule_impl;
use crate::f2::storage::build::core::{
    INVALID_BLOCK_NUMBER, SIFT_F2_FMT_2_4, SIFT_INLINE_EXTENT_RESERVE, SIFT_PAGE_PAYLOAD, SIFT_PART_HDR_SIZE,
    SIFT_STREAM_EXTENT_BLKS, SIFT_STREAM_STAGE_BYTES, StreamWriter, sift_r3_bs_derived_finish_try,
    sift_r3_bs_fsm_alloc_meta_page_try, sift_r3_bs_fsm_release_try, sift_r3_bs_key_marks_aux_bytes,
    sift_r3_bs_part_inline_sec_bytes, sift_r3_bs_part_zones_time_bounds, sift_r3_bs_preagg_cell_counts_try,
    sift_r3_bs_release_one_part_quiet,
};
use crate::f2::storage::build::stream::{
    sift_r3_saux_meta_minor, sift_r3_stream_point_finish, sift_r3_stream_skip_finish,
};
use crate::f2::storage::common::{maxalign_u64, scope_alloc, scope_alloc_huge};
use crate::f2::storage::granule::enc::sb_init;
use crate::f2::storage::granule::part::write_abi::{
    CPartIn, CSecInput, CTidIndexEntry, CZone, SEC_AGG_TOTALS, SEC_COL_STATS, SEC_DERIVED_LIST, SEC_DICTS,
    SEC_GRANULE_DIR, SEC_GRANULES, SEC_KEY_MARKS, SEC_MERGEABLE_STATS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES,
    SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_SKIP_INDEX, SEC_TID_INDEX, SEC_TID_OFFSETS, SEC_UNIQUE_FILTER,
    SEC_VARIANT_EXC, SEC_VERS, SEC_ZONES, SIFT_PART_EXT_COL_STATS, SIFT_PART_EXT_KEY_MARKS, SIFT_PART_EXT_PREAGG,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_BUILT, SIFT_PART_FLAG_UNFROZEN, SIFT_PART_FLAG_UNKEYED,
    SIFT_SEC_FLAG_NO_CRC, SIFT_SEC_FLAG_REQUIRED,
};
use crate::f2::storage::l0::rowbuf::SIFT_BOUND_BYTES;
use crate::f2::storage::part::base::CSecDirEntry;
use crate::f2::storage::part::base::format_abi::payload_pages;
use crate::manifest::rt::bulk;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, page_set_used};
use sift_host::SiftError;
impl StreamWriter<'_> {
    unsafe fn end_run(&mut self) -> Result<(), SiftError> {
        if let Some(mut run) = self.bulk_run {
            unsafe {
                bulk::bulk_run_end_inner(run.as_mut())?;
                drop(sift_pg_base::pg::PgBox::from_raw(run.as_ptr()));
            }
            self.bulk_run = None;
        }
        Ok(())
    }
    pub(super) unsafe fn abort_run(&mut self) {
        if let Some(run) = self.bulk_run.take() {
            unsafe { bulk::sift_bulk_run_abort(run.as_ptr()) };
        }
    }
    pub(super) fn end_fallback(&mut self) -> Result<(), SiftError> {
        if self.fallback_open {
            bulk::bulk_end_inner(&mut self.fallback_w)?;
            self.fallback_open = false;
        }
        Ok(())
    }
}
unsafe fn stream_emit_page_impl(
    w: &mut StreamWriter<'_>,
    payload: &[u8],
    finishing: bool,
    remaining_pages: u64,
) -> Result<(), SiftError> {
    unsafe {
        if w.cur_ext_blk == w.cur_ext.nblocks {
            w.end_run()?;
            let want = if finishing {
                remaining_pages.max(1).min(SIFT_STREAM_EXTENT_BLKS as u64) as u32
            } else {
                let mut est_pages = w.est_pages;
                let pw = w.pages_written;
                if w.est_rows > 0 && w.total_rows > 0 && pw > 0 {
                    let projected = (w.est_rows as f64) * ((pw as f64) / (w.total_rows as f64));
                    est_pages = (pw as f64).max(projected) as u64;
                }
                let rem_est = if est_pages > pw { est_pages - pw } else { 64 };
                rem_est.max(64).min(SIFT_STREAM_EXTENT_BLKS as u64) as u32
            };
            if w.nextents == w.ext_cap {
                let new_cap = (w.ext_cap * 2).max(16);
                let bytes = (new_cap as usize) * core::mem::size_of::<CExtent>();
                let p = if !w.extents.is_null() {
                    sift_pg_base::pg::grow_typed(w.extents, new_cap as usize)?
                } else {
                    scope_alloc(bytes, false)?.leak().as_mut_ptr().cast::<CExtent>()
                };
                w.extents = p;
                w.ext_cap = new_cap;
            }
            let mut run = None;
            let rel = w.rel;
            sift_pg_base::pg::guard(|| {
                bulk::sift_fsm_alloc_bulk_extent(
                    &*sift_pg_base::pg::mcxt_current(),
                    &*rel,
                    want,
                    &mut w.cur_ext,
                    Some(&mut run),
                )
            })?;
            w.bulk_run = run.map(|run| ptr::NonNull::from(run.leak()));
            w.cur_ext_blk = 0;
            let idx = w.nextents as usize;
            *w.extents.add(idx) = w.cur_ext;
            w.nextents += 1;
            if w.bulk_run.is_none() {
                if !w.fallback_open {
                    sift_pg_base::pg::guard(|| bulk::sift_bulk_begin(&mut w.fallback_w, &*rel))?;
                    w.fallback_open = true;
                }
                bulk::bulk_extend_inner(&*rel, core::slice::from_ref(&w.cur_ext))?;
            }
        }
        let blk = w.cur_ext.start + w.cur_ext_blk;
        w.cur_ext_blk += 1;
        let page = match &mut w.bulk_run {
            Some(run) => bulk::bulk_run_page_inner(run.as_mut())?,
            None => bulk::bulk_page_inner(&mut w.fallback_w, blk)?,
        };
        crate::manifest::page_init(page, crate::storage::build::core::SIFT_PT_DATA as u16, w.part_gen, w.part_id);
        let data = &mut page[SIFT_PAGE_DATA_OFFSET..][..SIFT_PAGE_PAYLOAD];
        let (head, tail) = data.split_at_mut(payload.len());
        head.copy_from_slice(payload);
        tail.fill(0);
        page_set_used(page, payload.len());
        if let Some(run) = &mut w.bulk_run {
            bulk::bulk_run_write_inner(run.as_mut(), blk, page)?;
        }
        w.pages_written += 1;
        Ok(())
    }
}
pub(crate) unsafe fn stream_write_bytes_impl(
    w: &mut StreamWriter<'_>,
    data: &[u8],
    finishing: bool,
    tail_pages: u64,
) -> Result<(), SiftError> {
    unsafe {
        let target = if w.split_epochs { SIFT_STREAM_STAGE_BYTES.min(w.budget / 4) } else { SIFT_STREAM_STAGE_BYTES };
        let len = data.len() as u64;
        sift_pg_col::gran::host::part_buf_append(&mut w.stream_buf, data)?;
        w.stream_off += len;
        let sb = w.stream_buf;
        if !w.streaming_started && (sb.len as usize) >= target {
            w.streaming_started = true;
        }
        if !w.streaming_started {
            return Ok(());
        }
        let mut pos = 0u64;
        while sb.len - pos >= (SIFT_PAGE_PAYLOAD as u64) {
            let avail = sb.len - pos;
            let rem_pages = if finishing { payload_pages(avail) + tail_pages } else { 64 };
            stream_emit_page_impl(
                w,
                crate::guard::opt_slice(sb.data.add(pos as usize).cast(), SIFT_PAGE_PAYLOAD),
                finishing,
                rem_pages,
            )?;
            pos += SIFT_PAGE_PAYLOAD as u64;
        }
        let rem = sb.len - pos;
        if pos > 0 && rem > 0 {
            ptr::copy(sb.data.add(pos as usize), sb.data, rem as usize);
        }
        w.stream_buf.len = rem;
        Ok(())
    }
}
unsafe fn stream_pad8(w: &mut StreamWriter<'_>, finishing: bool, tail_pages: u64) -> Result<(), SiftError> {
    unsafe {
        let zeros = [0u8; 8];
        let pad = (8 - ((w.stream_off & 7) as u32)) & 7;
        if pad > 0 {
            stream_write_bytes_impl(w, &zeros[..pad as usize], finishing, tail_pages)?;
        }
        Ok(())
    }
}
unsafe fn grow_huge(p: *mut c_void, old: usize, new: usize) -> Result<*mut c_void, SiftError> {
    unsafe {
        let q = if !p.is_null() {
            sift_f2d_repalloc_huge(
                sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(p.cast(), old))
                    .ok_or_else(crate::storage::common::oom_err)?,
                new,
            )?
            .into_raw()
            .cast::<core::ffi::c_void>()
        } else {
            scope_alloc_huge(new)?.leak().as_mut_ptr().cast::<core::ffi::c_void>()
        };
        if new > old {
            sift_pg_base::guard::opt_slice_mut(q.cast::<u8>().add(old), new - old).fill(0);
        }
        Ok(q)
    }
}
pub(crate) unsafe fn ensure_gran_arrays_impl(w: &mut StreamWriter<'_>, g: u32) -> Result<(), SiftError> {
    unsafe {
        if g < w.gcap {
            return Ok(());
        }
        let nc = (*w.rel_info).ncols as usize;
        let old_cap = w.gcap;
        let new_cap = ((old_cap as u64) * 2).max(64).max((g as u64) + 1).min(u32::MAX as u64) as u32;
        let zsz = core::mem::size_of::<CZone>();
        for (slot, mult, sz) in [
            (ptr::from_mut(&mut w.dir).cast::<*mut c_void>(), 1usize, core::mem::size_of::<CGranuleDesc>()),
            (ptr::from_mut(&mut w.tix).cast::<*mut c_void>(), 1, core::mem::size_of::<CTidIndexEntry>()),
            (ptr::from_mut(&mut w.tid_end).cast::<*mut c_void>(), 1, 4),
            (ptr::from_mut(&mut w.zones).cast::<*mut c_void>(), nc, zsz),
        ] {
            *slot = grow_huge(*slot, mult * (old_cap as usize) * sz, mult * (new_cap as usize) * sz)?;
        }
        let old_ts = if old_cap == 0 { 0 } else { (old_cap as usize + 1) * 4 };
        w.tstride_off = grow_huge(w.tstride_off.cast(), old_ts, (new_cap as usize + 1) * 4)?.cast();
        w.gcap = new_cap;
        Ok(())
    }
}
unsafe fn zones_by_column(w: &mut StreamWriter<'_>, nc: usize) -> Result<*mut CZone, SiftError> {
    unsafe {
        let ng = w.ngranules as usize;
        let out = scope_alloc_huge(nc * ng * core::mem::size_of::<CZone>())?.leak().as_mut_ptr().cast::<CZone>();
        let src = w.zones;
        for g in 0..ng {
            for c in 0..nc {
                *out.add(c * ng + g) = *src.add(g * nc + c);
            }
        }
        Ok(out)
    }
}
pub(crate) unsafe fn part_stream_release_parts_impl(
    rel: &HostRel,
    part_id: u64,
    descs: *const CPartDesc,
    nparts: c_int,
) {
    unsafe {
        for d in sift_pg_base::guard::opt_slice(descs, nparts.max(0) as usize) {
            if d.header_blk != INVALID_BLOCK_NUMBER {
                sift_r3_bs_release_one_part_quiet(rel, part_id, d.header_blk, d.part_gen);
            }
        }
    }
}
