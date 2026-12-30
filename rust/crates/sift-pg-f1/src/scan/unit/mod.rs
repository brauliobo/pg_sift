use crate::abi::ws::{SiftColUnitC, SiftColZoneC, cseg_zone_try};
use crate::common::{alloc_zero_in_typed, host_out, palloc_typed, pg_free};
pub use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_INLINE, SIFT_COLZ_NAN, SIFT_COLZ_OVERFLOW};
use crate::core::ctest::SiftColPredC;
use crate::core::{SIFT_PAGEMASK_WORDS, SiftCChunkC, SiftCZoneC, SiftColBatchC};
use crate::leaf::scan_visibility::{hf_ignore_tombs, hf_taken_add};
use crate::pagg::types::SiftCHistDimC;
use crate::scan::prune_point::scan_point_count_impl;
use crate::scan::view_mem::{col_hf_block_any_impl, col_hf_block_gone_impl};
use crate::scan::{
    COLO_TABLE, CSEG_OFF_ENTRY, CSEG_OFF_SCHEMA, ColCursorC, ColInlineC, ColUnitC, DIR_OFF_NSEGS,
    DIR_OFF_SEGS, DIR_OFF_VERSION, INL_ID_FLAG, SIFT_COLENC_ISTR, SIFT_COLZ_NOSUM,
    SIFT_SUPER_MAX_FAN, SIFT_SUPER_MIN_FAN, SiftColRangeC, bit_test, bms_add_member_try,
    cchunk_istr_codes_try, cseg_dict_count_try, cseg_dict_counted, cseg_dict_try,
    cseg_dirty_any_try, cseg_gorder_count_try, cseg_gorder_each_exact_try, cseg_gorder_group,
    cseg_gorder_info_try, cseg_gorder_strkeys_try, cseg_keyed, cseg_ktab_try, cseg_super_at,
    cseg_super_fan, cseg_super_of, cseg_super_range, cseg_unit_fill_try, cseg_unit_pagemask_try,
    cseg_unit_pagemasks_try, cseg_unit_sb, cunit_keyed_load_try, dir_read_segs_try,
    hf_deleted_pg_try, hf_on_pg_try, hf_open_pg_try, hf_stamped_pg, jitter, result_to_status,
    sb_pages, seg_xstamp, status_out, tomb_deleted_in_try, vis_blocks_av_try, vis_has_heap,
    vis_range_av_try, vis_sb_mask_try,
};
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, SiftColValueC};
use crate::wbuf::SiftSegEntryC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) const fn col_nwords(n: u32) -> usize {
    (n as usize).div_ceil(512) * 8
}
#[inline]
unsafe fn seg_entry(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> *const SiftSegEntryC {
    unsafe { (seg as *const u8).add(CSEG_OFF_ENTRY) as *const SiftSegEntryC }
}
#[inline]
unsafe fn seg_schema(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
) -> *const SiftColSchema {
    unsafe { ptr::read((seg as *const u8).add(CSEG_OFF_SCHEMA) as *const *const SiftColSchema) }
}
pub(crate) unsafe fn dict_id_impl(cu: *const ColUnitC, col: c_int) -> u64 {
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
) -> Result<bool, SiftError> {
    unsafe {
        let ci = col as usize;
        if !(*cu).loaded.is_null() && *(*cu).loaded.add(ci) == 0 && *(*cu).v.chunk_len.add(ci) > 0 {
            host_result!(cseg_unit_fill_try(
                (*cu).seg,
                (*cu).u,
                *(*cu).v.chunk_off.add(ci),
                *(*cu).v.chunk_len.add(ci)
            ))?;
            *(*cu).loaded.add(ci) = 1;
            let src = (*cu).src;
            let cu_ptr = &raw mut (*src).chunk_units;
            if (*cu_ptr).is_null() {
                let ncols = (*seg_schema((*cu).seg)).ncols as usize;
                *cu_ptr = alloc_zero_in_typed::<u32>((*src).mcxt, ncols)?;
            }
            *(*cu_ptr).add(ci) += 1;
        }
        let mut ok = false;
        host_result!(crate::core::unit_read::sift_rs_cunit_chunk(
            &(*cu).v,
            col,
            c,
            &mut ok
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
) -> Result<bool, SiftError> {
    unsafe {
        if !unit_chunk_raw_impl(cu, col, c)? {
            return Ok(false);
        }
        if (*c).enc == SIFT_COLENC_ISTR {
            let src = (*cu).src;
            let arena = (*src).arena;
            let schema: *const SiftColSchema = (*src).schema;
            if (*cu).istr.is_null() {
                (*cu).istr = alloc_zero_in_typed::<ColInlineC>(arena, (*schema).ncols as usize)?;
            }
            let inl = (*cu).istr.add(col as usize);
            if !(*inl).dict.is_null() && !(*inl).have.is_null() {
                let all = !idx.is_null()
                    && crate::guard::opt_slice(idx, m as usize)
                        .iter()
                        .all(|&x| bit_test((*inl).have, x));
                if !all {
                    (*inl).dict = ptr::null_mut();
                }
            }
            if (*inl).dict.is_null() {
                host_result!(cchunk_istr_codes_try(
                    c,
                    arena,
                    idx,
                    m,
                    &mut (*inl).dict,
                    &mut (*inl).chunk
                ))?;
                let seq_ptr = &raw mut (*src).inl_seq;
                *seq_ptr += 1;
                (*inl).id = INL_ID_FLAG | (*seq_ptr << 8) | (col as u64);
                (*inl).have = ptr::null_mut();
                if !idx.is_null() {
                    let have = alloc_zero_in_typed::<u64>(arena, col_nwords((*c).n))?;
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
) -> Result<bool, SiftError> {
    unsafe { unit_chunk_sel_impl(cu, col, ptr::null(), 0, c) }
}
pub(crate) unsafe fn unit_inline_impl(cu: *mut ColUnitC, col: c_int) -> Result<bool, SiftError> {
    unsafe {
        if (*cu).seg.is_null() {
            return Ok(false);
        }
        let schema: *const SiftColSchema = (*(*cu).src).schema;
        if (*(*schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(false);
        }
        let mut z = SiftCZoneC::default();
        host_result!(cseg_zone_try((*cu).seg, col, (*cu).u, &mut z))?;
        Ok((z.flags & SIFT_COLZ_INLINE) != 0)
    }
}
pub(crate) unsafe fn unit_dict_impl(
    cu: *mut ColUnitC,
    col: c_int,
) -> Result<*mut SiftCDictC, SiftError> {
    unsafe {
        let schema: *const SiftColSchema = (*(*cu).src).schema;
        if (*(*schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(ptr::null_mut());
        }
        if (*cu).seg.is_null() {
            let batch: *mut SiftColBatchC = (*cu).batch;
            return Ok(*(*batch).dict.add(col as usize));
        }
        if !unit_inline_impl(cu, col)? {
            let mut d = ptr::null_mut();
            host_result!(cseg_dict_try((*cu).seg, col, &mut d))?;
            return Ok(d);
        }
        let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
        let _ = unit_chunk_impl(cu, col, &mut c)?;
        Ok(if !(*cu).istr.is_null() {
            (*(*cu).istr.add(col as usize)).dict
        } else {
            ptr::null_mut()
        })
    }
}
pub(crate) unsafe fn segments_current_impl(
    src: *mut crate::abi::src::SiftColSourceC,
) -> Result<bool, SiftError> {
    unsafe {
        let dirbuf: c_int = (*src).dirbuf;
        let v = crate::store::directory_exports::sift_dir_version_peek(dirbuf);
        let checked: u32 = (*src).dir_checked;
        if v != checked {
            let index: *mut HostRel = (*src).index;
            let mut now = ptr::null_mut();
            host_result!(dir_read_segs_try(index, &mut now))?;
            let dir = (*src).dir.cast::<u8>();
            let nsegs = ptr::read(dir.add(DIR_OFF_NSEGS) as *const c_int);
            let segs = dir.add(DIR_OFF_SEGS) as *const SiftSegEntryC;
            let now_b = now as *const u8;
            let now_nsegs = ptr::read(now_b.add(DIR_OFF_NSEGS) as *const c_int);
            let now_segs = now_b.add(DIR_OFF_SEGS) as *const SiftSegEntryC;
            let seg_s = crate::guard::opt_slice(segs, nsegs.max(0) as usize);
            let now_s = crate::guard::opt_slice(now_segs, now_nsegs.max(0) as usize);
            let cur = seg_s
                .iter()
                .all(|s| s.kind != SIFT_SEG_IMMUTABLE || now_s.iter().any(|n| n.r#gen == s.r#gen));
            crate::execution_kernels::sift_dir_free(now.cast());
            (*src).dir_current = cur;
            (*src).dir_checked = v;
        }
        Ok((*src).dir_current)
    }
}
pub(crate) unsafe fn segments_pin_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    flags: u32,
) -> Result<(), SiftError> {
    unsafe {
        let dir = (*src).dir.cast::<u8>();
        let ver = ptr::read_unaligned(dir.add(DIR_OFF_VERSION).cast::<u32>());
        (*src).dir_checked = ver;
        (*src).dir_current = true;
        let dirbuf = if (flags & COLO_TABLE) != 0 {
            0
        } else {
            crate::store::directory_exports::dir_pin_rs((*src).index)?
        };
        (*src).dirbuf = dirbuf;
        Ok(())
    }
}
unsafe fn hf_stamped_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    stamp: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if !hf_stamped_pg(&*src, stamp) {
            return Ok(false);
        }
        let mut on = false;
        host_result!(hf_on_pg_try(src, &mut on))?;
        Ok(on)
    }
}
unsafe fn hf_seg_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
) -> Result<bool, SiftError> {
    unsafe {
        if seg.is_null() {
            return Ok(false);
        }
        let mut stamp = 0u32;
        let _ = seg_xstamp(&*seg_entry(seg), &mut stamp);
        hf_stamped_impl(src, stamp)
    }
}
pub(crate) unsafe fn col_hf_unit_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *const ColUnitC,
) -> Result<bool, SiftError> {
    unsafe {
        if (*cu).lane {
            hf_stamped_impl(src, (*cu).xstamp)
        } else {
            hf_seg_impl(src, (*cu).seg)
        }
    }
}
pub(crate) unsafe fn col_hf_deleted_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
) -> Result<bool, SiftError> {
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut gone = [0u64; SIFT_OFFMASK_WORDS];
        if !col_hf_block_gone_impl(src, blk, gone.as_mut_ptr())? {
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
) -> Result<(), SiftError> {
    unsafe {
        if hf_seg_impl(src, seg)? {
            let mut bad = [0u64; SIFT_PAGEMASK_WORDS];
            let _ = col_hf_deleted_impl(src, sb * sb_pages(), sb_pages(), bad.as_mut_ptr())?;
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
) -> Result<bool, SiftError> {
    unsafe {
        if !hf_seg_impl(src, seg)? || col_hf_block_any_impl(src, blk)? {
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut mine = [0u64; SIFT_PAGEMASK_WORDS];
        let av = if vm.is_null() {
            let vis = &raw const (*src).visibility;
            host_result!(vis_sb_mask_try(vis, sb, mine.as_mut_ptr()))?;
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
        if !hf_seg_impl(src, seg)? {
            return Ok(false);
        }
        let mut lacking = [0u64; SIFT_PAGEMASK_WORDS];
        for (w, slot) in lacking.iter_mut().enumerate() {
            *slot = *pm.add(w) & !*av.add(w);
        }
        if !hf_ignore_tombs() {
            let mut del = false;
            host_result!(tomb_deleted_in_try(
                src,
                sb * sb_pages(),
                sb_pages(),
                lacking.as_ptr(),
                &mut del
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
) -> Result<bool, SiftError> {
    unsafe {
        let mut av = false;
        host_result!(vis_range_av_try(src, lo, hi, &mut av))?;
        if av {
            return Ok(true);
        }
        if !hf_seg_impl(src, seg)? {
            return Ok(false);
        }
        if col_hf_deleted_impl(src, lo, hi - lo + 1, ptr::null_mut())? {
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
) -> Result<(), SiftError> {
    unsafe {
        host_result!(vis_blocks_av_try(src, blocks, n, bits))?;
        if hf_seg_impl(src, seg)? {
            for i in 0..n {
                if !bit_test(bits, i) && !col_hf_block_any_impl(src, *blocks.add(i as usize))? {
                    *bits.add((i / 64) as usize) |= 1u64 << (i % 64);
                    hf_taken_add(1);
                }
            }
        }
        Ok(())
    }
}
unsafe fn unit_allvisible_keyed_impl(cu: *mut ColUnitC) -> Result<*const u64, SiftError> {
    unsafe {
        if !(*cu).av_ready {
            let src = (*cu).src;
            let flags: u32 = (*src).flags;
            if !(*cu).lane
                && col_range_allvisible_impl(src, (*cu).seg, (*cu).v.kblk0, (*cu).v.kblk1)?
                && !(!(*cu).seg.is_null()
                    && (flags & COLO_TABLE) == 0
                    && !segments_current_impl(src)?)
            {
                (*cu).avk = ptr::null_mut();
                (*cu).av_ready = true;
                return Ok(ptr::null());
            }
            (*cu).marked = !(*cu).lane && hf_seg_impl(src, (*cu).seg)?;
            host_result!(cunit_keyed_load_try(&(*cu).v))?;
            let nw = (*cu).v.npages.div_ceil(64).max(1) as usize;
            let bytes = nw * size_of::<u64>();
            (*cu).avk = alloc_zero_in_typed::<u64>((*src).arena, nw)?;
            if !(*cu).lane && vis_has_heap(&*src) {
                col_blocks_allvisible_impl(
                    src,
                    (*cu).seg,
                    (*cu).v.blocks,
                    (*cu).v.npages,
                    (*cu).avk,
                )?;
            }
            if !(*cu).seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(src)? {
                sift_pg_base::zero::zero_slice((*cu).avk as *mut u8, bytes);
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
) -> Result<(), SiftError> {
    unsafe {
        if !cu.seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(src)? {
            *mask = [0u64; SIFT_PAGEMASK_WORDS];
        }
    }
    Ok(())
}
pub(crate) unsafe fn unit_allvisible_vm_impl(cu: *mut ColUnitC) -> Result<*const u64, SiftError> {
    unsafe {
        if (*cu).v.keyed {
            return unit_allvisible_impl(cu);
        }
        if !(*cu).avvm_ready {
            let src = (*cu).src;
            let flags: u32 = (*src).flags;
            if !(*cu).lane {
                let vis = &raw const (*src).visibility;
                host_result!(vis_sb_mask_try(vis, (*cu).sb, (*cu).avvm.as_mut_ptr()))?;
            }
            clear_stale_av_mask(src, &mut *cu, flags, &mut (*cu).avvm)?;
            (*cu).avvm_ready = true;
        }
        Ok((*cu).avvm.as_ptr())
    }
}
pub(crate) unsafe fn unit_allvisible_impl(cu: *mut ColUnitC) -> Result<*const u64, SiftError> {
    unsafe {
        if (*cu).v.keyed {
            return unit_allvisible_keyed_impl(cu);
        }
        if !(*cu).av_ready {
            let src = (*cu).src;
            let flags: u32 = (*src).flags;
            if !(*cu).lane {
                let vm = unit_allvisible_vm_impl(cu)?;
                sift_pg_base::guard::copy_opt(vm, (*cu).av.as_mut_ptr(), SIFT_PAGEMASK_WORDS);
                sb_add_log_impl(src, (*cu).seg, (*cu).sb, (*cu).av.as_mut_ptr())?;
                for w in 0..SIFT_PAGEMASK_WORDS {
                    if ((*cu).v.pagemask[w] & !(*cu).av[w]) != 0 && hf_seg_impl(src, (*cu).seg)? {
                        (*cu).marked = true;
                    }
                }
            }
            clear_stale_av_mask(src, &mut *cu, flags, &mut (*cu).av)?;
            (*cu).av_ready = true;
        }
        Ok((*cu).av.as_ptr())
    }
}
pub(crate) unsafe fn unit_clean_impl(cu: *mut ColUnitC) -> Result<bool, SiftError> {
    unsafe {
        if !(*cu).clean_ready {
            let _ = unit_allvisible_vm_impl(cu)?;
            jitter();
            let mut dirty = false;
            crate::seg::core_exports::sift_rs_unit_dirty((*cu).seg, (*cu).u, &mut dirty)?;
            (*cu).clean = !dirty;
            (*cu).clean_ready = true;
        }
        Ok((*cu).clean)
    }
}
pub(crate) unsafe fn unit_pages_allvisible_impl(cu: *mut ColUnitC) -> Result<bool, SiftError> {
    unsafe {
        let src = (*cu).src;
        let flags: u32 = (*src).flags;
        if !(*cu).v.keyed
            && !(*cu).av_ready
            && !(*cu).lane
            && !(!(*cu).seg.is_null() && (flags & COLO_TABLE) == 0 && !segments_current_impl(src)?)
        {
            let vm = unit_allvisible_vm_impl(cu)?;
            return col_sb_covers_impl(src, (*cu).seg, (*cu).sb, vm, (*cu).v.pagemask.as_ptr());
        }
        let av = unit_allvisible_impl(cu)?;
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
