//! `src/col/f1/scan/unit.c` live Rust implementation.

use crate::common::host_out;
use crate::scan::source::{src_field, src_field_mut};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::abi::ws::cseg_zone_try;
use crate::abi::ws::{SiftColUnitC, SiftColZoneC};
use crate::core::ctest::SiftColPredC;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCZoneC, SiftColBatchC};
use crate::pagg::types::SiftCHistDimC;
use crate::scan::prune_point::scan_point_count_impl;
use crate::scan::view_mem::{col_hf_block_any_impl, col_hf_block_gone_impl};
use crate::scan::{
    COLO_TABLE, CS_OFF_ARENA, CS_OFF_CHUNK_UNITS, CS_OFF_DIR, CS_OFF_DIR_CHECKED,
    CS_OFF_DIR_CURRENT, CS_OFF_DIRBUF, CS_OFF_FLAGS, CS_OFF_INDEX, CS_OFF_INL_SEQ, CS_OFF_MCXT,
    CS_OFF_SCHEMA, CS_OFF_VISIBILITY, CSEG_OFF_ENTRY, CSEG_OFF_SCHEMA, ColCursorC, ColInlineC,
    ColUnitC, DIR_OFF_NSEGS, DIR_OFF_SEGS, DIR_OFF_VERSION, INL_ID_FLAG, SIFT_COLENC_ISTR,
    SIFT_COLZ_NOSUM, SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SiftColRangeC, SiftColVisibilityC,
    alloc_zero_in_try, bit_test, bms_add_member_try, cchunk_istr_codes_try, check_status,
    cseg_dict_count_try, cseg_dict_counted, cseg_dict_try, cseg_dirty_any_try,
    cseg_gorder_count_try, cseg_gorder_each_exact_try, cseg_gorder_group, cseg_gorder_info_try,
    cseg_gorder_strkeys_try, cseg_keyed, cseg_ktab_try, cseg_super_at, cseg_super_fan,
    cseg_super_of, cseg_super_range, cseg_unit_fill_try, cseg_unit_pagemask_try,
    cseg_unit_pagemasks_try, cseg_unit_sb, cunit_keyed_load_try, dir_read_segs_try, err_to_status,
    hf_deleted_pg_try, hf_on_pg_try, hf_open_pg_try, hf_stamped_pg, jitter, palloc_try, pfree_try,
    sb_pages, seg_xstamp, tomb_deleted_in_try, vis_blocks_av_try, vis_has_heap, vis_range_av_try,
    vis_sb_mask_try,
};
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, SiftColValueC};
use crate::wbuf::SiftSegEntryC;
use sift_host::SiftError;

pub use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW};

use crate::leaf::scan_visibility::{hf_ignore_tombs, hf_taken_add};

#[inline]
pub(crate) const fn col_nwords(n: u32) -> usize {
    (n as usize).div_ceil(512) * 8
}

#[inline]
unsafe fn seg_entry(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> *const SiftSegEntryC {
    // SAFETY: `seg` is a valid `SiftColSegment`.
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}

#[inline]
unsafe fn seg_schema(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
) -> *const SiftColSchema {
    // SAFETY: `seg` is a valid `SiftColSegment`.
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SCHEMA) as *const *const SiftColSchema) }
}

pub(crate) unsafe fn dict_id_impl(cu: *const ColUnitC, col: c_int) -> u64 {
    // SAFETY: `cu` is valid.
    unsafe {
        if !(*cu).istr.is_null() && !(*(*cu).istr.add(col as usize)).dict.is_null() {
            return (*(*cu).istr.add(col as usize)).id;
        }
        if !(*cu).seg.is_null() {
            ((*seg_entry((*cu).seg)).r#gen << 8) | (col as u64)
        } else {
            (1u64 << 63) | (((*cu).memid as u64) << 8) | (col as u64)
        }
    }
}

pub(crate) unsafe fn unit_chunk_raw_impl(
    cu: *mut ColUnitC,
    col: c_int,
    c: *mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` and `c` are valid.
    unsafe {
        let ci = col as usize;
        if !(*cu).loaded.is_null() && *(*cu).loaded.add(ci) == 0 && *(*cu).v.chunk_len.add(ci) > 0 {
            check_status(cseg_unit_fill_try(
                (*cu).seg,
                (*cu).u,
                *(*cu).v.chunk_off.add(ci),
                *(*cu).v.chunk_len.add(ci),
                err,
            ))?;
            *(*cu).loaded.add(ci) = 1;
            let src = (*cu).src;
            let cu_ptr = src_field_mut::<*mut u32>(src, CS_OFF_CHUNK_UNITS);
            if (*cu_ptr).is_null() {
                let ncols = (*seg_schema((*cu).seg)).ncols as usize;
                let mcxt = src_field(src, CS_OFF_MCXT);
                let mut p = ptr::null_mut();
                check_status(alloc_zero_in_try(
                    mcxt,
                    ncols * size_of::<u32>(),
                    &mut p,
                    err,
                ))?;
                *cu_ptr = p as *mut u32;
            }
            *(*cu_ptr).add(ci) += 1;
        }
        let mut ok = false;
        check_status(crate::core::unit_read::sift_rs_cunit_chunk(
            &(*cu).v,
            col,
            c,
            &mut ok,
            err,
        ))?;
        Ok(ok)
    }
}

pub(crate) unsafe fn unit_chunk_sel_impl(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    c: *mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` and `c` are valid.
    unsafe {
        if !unit_chunk_raw_impl(cu, col, c, err)? {
            return Ok(false);
        }
        if (*c).enc == SIFT_COLENC_ISTR {
            let src = (*cu).src;
            let arena = src_field(src, CS_OFF_ARENA);
            let schema: *const SiftColSchema = src_field(src, CS_OFF_SCHEMA);
            if (*cu).istr.is_null() {
                let mut p = ptr::null_mut();
                check_status(alloc_zero_in_try(
                    arena,
                    (*schema).ncols as usize * size_of::<ColInlineC>(),
                    &mut p,
                    err,
                ))?;
                (*cu).istr = p as *mut ColInlineC;
            }
            let inl = (*cu).istr.add(col as usize);
            if !(*inl).dict.is_null() && !(*inl).have.is_null() {
                let mut all = !idx.is_null();
                let mut k = 0u32;
                while all && k < m {
                    all = bit_test((*inl).have, *idx.add(k as usize));
                    k += 1;
                }
                if !all {
                    (*inl).dict = ptr::null_mut();
                }
            }
            if (*inl).dict.is_null() {
                check_status(cchunk_istr_codes_try(
                    c,
                    arena,
                    idx,
                    m,
                    &mut (*inl).dict,
                    &mut (*inl).chunk,
                    err,
                ))?;
                let seq_ptr = src_field_mut::<u64>(src, CS_OFF_INL_SEQ);
                *seq_ptr += 1;
                (*inl).id = INL_ID_FLAG | (*seq_ptr << 8) | (col as u64);
                (*inl).have = ptr::null_mut();
                if !idx.is_null() {
                    let mut p = ptr::null_mut();
                    check_status(alloc_zero_in_try(
                        arena,
                        col_nwords((*c).n) * size_of::<u64>(),
                        &mut p,
                        err,
                    ))?;
                    let have = p as *mut u64;
                    for k in 0..m {
                        let r = *idx.add(k as usize);
                        *have.add((r >> 6) as usize) |= 1u64 << (r & 63);
                    }
                    (*inl).have = have;
                }
            }
            *c = (*inl).chunk;
        }
        Ok(true)
    }
}

pub(crate) unsafe fn unit_chunk_impl(
    cu: *mut ColUnitC,
    col: c_int,
    c: &mut SiftCChunkC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: Delegates to `unit_chunk_sel_impl`.
    unsafe { unit_chunk_sel_impl(cu, col, ptr::null(), 0, c, err) }
}

pub(crate) unsafe fn unit_inline_impl(
    cu: *mut ColUnitC,
    col: c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if (*cu).seg.is_null() {
            return Ok(false);
        }
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        if (*(*schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(false);
        }
        let mut z = SiftCZoneC::default();
        check_status(cseg_zone_try((*cu).seg, col, (*cu).u, &mut z, err))?;
        Ok((z.flags & SIFT_COLZ_INLINE) != 0)
    }
}

pub(crate) unsafe fn unit_dict_impl(
    cu: *mut ColUnitC,
    col: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut SiftCDictC, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        if (*(*schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(ptr::null_mut());
        }
        if (*cu).seg.is_null() {
            let batch: *mut SiftColBatchC = (*cu).batch;
            return Ok(*(*batch).dict.add(col as usize));
        }
        if !unit_inline_impl(cu, col, err)? {
            let mut d = ptr::null_mut();
            check_status(cseg_dict_try((*cu).seg, col, &mut d, err))?;
            return Ok(d);
        }
        let mut c = core::mem::zeroed::<SiftCChunkC>();
        let _ = unit_chunk_impl(cu, col, &mut c, err)?;
        Ok(if !(*cu).istr.is_null() {
            (*(*cu).istr.add(col as usize)).dict
        } else {
            ptr::null_mut()
        })
    }
}

pub(crate) unsafe fn segments_current_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let dirbuf: c_int = src_field(src, CS_OFF_DIRBUF);
        let v = crate::store::directory_exports::sift_dir_version_peek(dirbuf);
        let checked: u32 = src_field(src, CS_OFF_DIR_CHECKED);
        if v != checked {
            let index: *mut HostRel = src_field(src, CS_OFF_INDEX);
            let mut now = ptr::null_mut();
            check_status(dir_read_segs_try(index, &mut now, err))?;
            let dir: *const u8 = src_field(src, CS_OFF_DIR);
            let nsegs = ptr::read(dir.add(DIR_OFF_NSEGS) as *const c_int);
            let segs = dir.add(DIR_OFF_SEGS) as *const SiftSegEntryC;
            let now_b = now as *const u8;
            let now_nsegs = ptr::read(now_b.add(DIR_OFF_NSEGS) as *const c_int);
            let now_segs = now_b.add(DIR_OFF_SEGS) as *const SiftSegEntryC;
            let mut cur = true;
            let mut i = 0;
            while i < nsegs && cur {
                let s = &*segs.add(i as usize);
                let mut found = s.kind != SIFT_SEG_IMMUTABLE;
                let mut j = 0;
                while j < now_nsegs && !found {
                    found = (*now_segs.add(j as usize)).r#gen == s.r#gen;
                    j += 1;
                }
                cur = found;
                i += 1;
            }
            crate::execution_kernels::sift_dir_free(now);
            *src_field_mut::<bool>(src, CS_OFF_DIR_CURRENT) = cur;
            *src_field_mut::<u32>(src, CS_OFF_DIR_CHECKED) = v;
        }
        Ok(src_field(src, CS_OFF_DIR_CURRENT))
    }
}

pub(crate) unsafe fn segments_pin_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    flags: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let dir: *const u8 = src_field(src, CS_OFF_DIR);
        let ver = ptr::read(dir.add(DIR_OFF_VERSION) as *const u32);
        *src_field_mut::<u32>(src, CS_OFF_DIR_CHECKED) = ver;
        *src_field_mut::<bool>(src, CS_OFF_DIR_CURRENT) = true;
        let dirbuf = if (flags & COLO_TABLE) != 0 {
            0
        } else {
            let mut b = 0;
            check_status(crate::store::directory_exports::dir_pin_rs(
                src_field(src, CS_OFF_INDEX),
                &mut b,
                err,
            ))?;
            b
        };
        *src_field_mut::<c_int>(src, CS_OFF_DIRBUF) = dirbuf;
        Ok(())
    }
}

unsafe fn hf_stamped_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    stamp: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        if !hf_stamped_pg(src, stamp) {
            return Ok(false);
        }
        let mut on = false;
        check_status(hf_on_pg_try(src, &mut on, err))?;
        Ok(on)
    }
}

unsafe fn hf_seg_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid, `seg` may be null.
    unsafe {
        if seg.is_null() {
            return Ok(false);
        }
        let mut stamp = 0u32;
        let _ = seg_xstamp(seg_entry(seg), &mut stamp);
        hf_stamped_impl(src, stamp, err)
    }
}

pub(crate) unsafe fn col_hf_unit_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `cu` are valid.
    unsafe {
        if (*cu).lane {
            hf_stamped_impl(src, (*cu).xstamp, err)
        } else {
            hf_seg_impl(src, (*cu).seg, err)
        }
    }
}

pub(crate) unsafe fn col_hf_deleted_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: Delegates to `hf_deleted_pg_try`.
    unsafe {
        host_out(false, |output, err| {
            hf_deleted_pg_try(src, first, nblocks, mask, output, err)
        })
    }
}

pub(crate) unsafe fn col_hf_filter_page_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    blk: u32,
    offmask: *mut u64,
    left: *mut c_int,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src`, `offmask`, `left` are valid.
    unsafe {
        let mut gone = [0u64; SIFT_OFFMASK_WORDS];
        if !col_hf_block_gone_impl(src, blk, gone.as_mut_ptr())
            .map_err(|e| err_to_status(e, err))?
        {
            return Ok(false);
        }
        let mut n = 0i32;
        for (w, &gw) in gone.iter().enumerate() {
            let v = *offmask.add(w) & !gw;
            *offmask.add(w) = v;
            n += v.count_ones() as i32;
        }
        *left = n;
        Ok(true)
    }
}

unsafe fn sb_add_log_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    sb: u32,
    av: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src` and `av` are valid.
    unsafe {
        if hf_seg_impl(src, seg, err)? {
            let mut bad = [0u64; SIFT_PAGEMASK_WORDS];
            let mut dummy = false;
            check_status(hf_deleted_pg_try(
                src,
                sb * sb_pages(),
                sb_pages(),
                bad.as_mut_ptr(),
                &mut dummy,
                err,
            ))?;
            for (w, &bw) in bad.iter().enumerate() {
                *av.add(w) |= !bw;
            }
            hf_taken_add(1);
        }
        Ok(())
    }
}

pub(crate) unsafe fn col_hf_page_clear_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    blk: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        if !hf_seg_impl(src, seg, err)?
            || col_hf_block_any_impl(src, blk).map_err(|e| err_to_status(e, err))?
        {
            return Ok(false);
        }
        hf_taken_add(1);
        Ok(true)
    }
}

unsafe fn col_sb_covers_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    sb: u32,
    vm: *const u64,
    pm: *const u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` and `pm` are valid.
    unsafe {
        let mut mine = [0u64; SIFT_PAGEMASK_WORDS];
        let av = if vm.is_null() {
            let vis = (src as *const u8).add(CS_OFF_VISIBILITY) as *const SiftColVisibilityC;
            check_status(vis_sb_mask_try(vis, sb, mine.as_mut_ptr(), err))?;
            mine.as_ptr()
        } else {
            vm
        };
        let mut missing = false;
        for w in 0..SIFT_PAGEMASK_WORDS {
            missing |= (*pm.add(w) & !*av.add(w)) != 0;
        }
        if !missing {
            return Ok(true);
        }
        if !hf_seg_impl(src, seg, err)? {
            return Ok(false);
        }
        let mut lacking = [0u64; SIFT_PAGEMASK_WORDS];
        for (w, slot) in lacking.iter_mut().enumerate() {
            *slot = *pm.add(w) & !*av.add(w);
        }
        if !hf_ignore_tombs() {
            let mut del = false;
            check_status(tomb_deleted_in_try(
                src,
                sb * sb_pages(),
                sb_pages(),
                lacking.as_ptr(),
                &mut del,
                err,
            ))?;
            if del {
                return Ok(false);
            }
        }
        hf_taken_add(1);
        Ok(true)
    }
}

unsafe fn col_range_allvisible_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    lo: u32,
    hi: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `src` is valid.
    unsafe {
        let mut av = false;
        check_status(vis_range_av_try(src, lo, hi, &mut av, err))?;
        if av {
            return Ok(true);
        }
        if !hf_seg_impl(src, seg, err)? {
            return Ok(false);
        }
        let mut del = false;
        check_status(hf_deleted_pg_try(
            src,
            lo,
            hi - lo + 1,
            ptr::null_mut(),
            &mut del,
            err,
        ))?;
        if del {
            return Ok(false);
        }
        hf_taken_add(1);
        Ok(true)
    }
}

pub(crate) unsafe fn col_blocks_allvisible_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    blocks: *const u32,
    n: u32,
    bits: *mut u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src`, `blocks`, `bits` are valid.
    unsafe {
        check_status(vis_blocks_av_try(src, blocks, n, bits, err))?;
        if hf_seg_impl(src, seg, err)? {
            for i in 0..n {
                if !bit_test(bits, i)
                    && !col_hf_block_any_impl(src, *blocks.add(i as usize))
                        .map_err(|e| err_to_status(e, err))?
                {
                    *bits.add((i / 64) as usize) |= 1u64 << (i % 64);
                    hf_taken_add(1);
                }
            }
        }
        Ok(())
    }
}

unsafe fn unit_allvisible_keyed_impl(
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if !(*cu).av_ready {
            let src = (*cu).src;
            let flags: u32 = src_field(src, CS_OFF_FLAGS);
            if !(*cu).lane
                && col_range_allvisible_impl(src, (*cu).seg, (*cu).v.kblk0, (*cu).v.kblk1, err)?
                && !(!(*cu).seg.is_null()
                    && (flags & COLO_TABLE) == 0
                    && !segments_current_impl(src, err)?)
            {
                (*cu).avk = ptr::null_mut();
                (*cu).av_ready = true;
                return Ok(ptr::null());
            }
            (*cu).marked = !(*cu).lane && hf_seg_impl(src, (*cu).seg, err)?;
            check_status(cunit_keyed_load_try(&(*cu).v, err))?;
            let nw = (*cu).v.npages.div_ceil(64);
            let bytes = nw.max(1) as usize * size_of::<u64>();
            let mut p = ptr::null_mut();
            check_status(alloc_zero_in_try(
                src_field(src, CS_OFF_ARENA),
                bytes,
                &mut p,
                err,
            ))?;
            (*cu).avk = p as *mut u64;
            if !(*cu).lane && vis_has_heap(src) {
                col_blocks_allvisible_impl(
                    src,
                    (*cu).seg,
                    (*cu).v.blocks,
                    (*cu).v.npages,
                    (*cu).avk,
                    err,
                )?;
            }
            if !(*cu).seg.is_null()
                && (flags & COLO_TABLE) == 0
                && !segments_current_impl(src, err)?
            {
                ptr::write_bytes((*cu).avk as *mut u8, 0, bytes);
            }
            (*cu).av_ready = true;
        }
        Ok((*cu).avk)
    }
}

unsafe fn clear_stale_av_mask(
    src: *mut crate::abi::src::SiftColSourceC,
    cu: &mut ColUnitC,
    flags: u32,
    mask: &mut [u64; SIFT_PAGEMASK_WORDS],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `src` and `cu` are valid.
    unsafe {
        if !cu.seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(src, err)? {
            *mask = [0u64; SIFT_PAGEMASK_WORDS];
        }
    }
    Ok(())
}

pub(crate) unsafe fn unit_allvisible_vm_impl(
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if (*cu).v.keyed {
            return unit_allvisible_impl(cu, err);
        }
        if !(*cu).avvm_ready {
            let src = (*cu).src;
            let flags: u32 = src_field(src, CS_OFF_FLAGS);
            if !(*cu).lane {
                let vis = (src as *const u8).add(CS_OFF_VISIBILITY) as *const SiftColVisibilityC;
                check_status(vis_sb_mask_try(vis, (*cu).sb, (*cu).avvm.as_mut_ptr(), err))?;
            }
            clear_stale_av_mask(src, &mut *(cu), flags, &mut (*cu).avvm, err)?;
            (*cu).avvm_ready = true;
        }
        Ok((*cu).avvm.as_ptr())
    }
}

pub(crate) unsafe fn unit_allvisible_impl(
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if (*cu).v.keyed {
            return unit_allvisible_keyed_impl(cu, err);
        }
        if !(*cu).av_ready {
            let src = (*cu).src;
            let flags: u32 = src_field(src, CS_OFF_FLAGS);
            if !(*cu).lane {
                let vm = unit_allvisible_vm_impl(cu, err)?;
                ptr::copy_nonoverlapping(vm, (*cu).av.as_mut_ptr(), SIFT_PAGEMASK_WORDS);
                sb_add_log_impl(src, (*cu).seg, (*cu).sb, (*cu).av.as_mut_ptr(), err)?;
                for w in 0..SIFT_PAGEMASK_WORDS {
                    if ((*cu).v.pagemask[w] & !(*cu).av[w]) != 0
                        && hf_seg_impl(src, (*cu).seg, err)?
                    {
                        (*cu).marked = true;
                    }
                }
            }
            clear_stale_av_mask(src, &mut *(cu), flags, &mut (*cu).av, err)?;
            (*cu).av_ready = true;
        }
        Ok((*cu).av.as_ptr())
    }
}

pub(crate) unsafe fn unit_clean_impl(
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if !(*cu).clean_ready {
            let _ = unit_allvisible_vm_impl(cu, err)?;
            jitter();
            let mut dirty = false;
            check_status(crate::guard::run_ffi(err, || {
                crate::seg::seg_core_exports::sift_rs_unit_dirty((*cu).seg, (*cu).u, &mut dirty)
            }))?;
            (*cu).clean = !dirty;
            (*cu).clean_ready = true;
        }
        Ok((*cu).clean)
    }
}

pub(crate) unsafe fn unit_pages_allvisible_impl(
    cu: *mut ColUnitC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        let src = (*cu).src;
        let flags: u32 = src_field(src, CS_OFF_FLAGS);
        if !(*cu).v.keyed
            && !(*cu).av_ready
            && !(*cu).lane
            && !(!(*cu).seg.is_null()
                && (flags & COLO_TABLE) == 0
                && !segments_current_impl(src, err)?)
        {
            let vm = unit_allvisible_vm_impl(cu, err)?;
            return col_sb_covers_impl(
                src,
                (*cu).seg,
                (*cu).sb,
                vm,
                (*cu).v.pagemask.as_ptr(),
                err,
            );
        }
        let av = unit_allvisible_impl(cu, err)?;
        if (*cu).v.keyed {
            if av.is_null() {
                return Ok(true);
            }
            for p in 0..(*cu).v.npages {
                if !bit_test(av, p) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        for w in 0..SIFT_PAGEMASK_WORDS {
            if ((*cu).v.pagemask[w] & !*av.add(w)) != 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub mod seg;
pub use seg::*;
