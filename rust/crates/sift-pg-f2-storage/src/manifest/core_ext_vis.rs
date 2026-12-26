//! Live C-ABI cutover replacing `src/core/f2/extent.c` and `src/core/f2/vis.c`.
//!
//! Format 2 indirect extent list chain read/write (`SIFT_PT_EXTLIST`) and
//! Format 2 heap visibility map guard & granule row filtering.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::io::{SIFT_EXTLIST_CAP, decode_extlist_page, format_extlist_page};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;

use crate::f2::manifest::CSiftExtent;
use crate::ffi_guard;
use crate::host::{
    sift_rs_vis_blocks_allvisible, sift_rs_vis_filter_page, sift_rs_vis_range_allvisible,
    sift_rs_vis_stream_begin, sift_vis_stream_end,
};
use sift_pg_base::abi::engine::CSiftVis;

use super::{
    INVALID_BLOCK_NUMBER, corrupt_err, r3_alloc, sift_r3_alloc_size_valid, sift_r3_current_mcxt,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVisF2Guard {
    pub index: *mut c_void,
    pub scan_ver: u64,
    pub checked_ver: u64,
    pub part_id: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub part_gen: u64,
    pub dv_gen: u64,
    pub dv_blk: u32,
    pub dv_len: u32,
    pub moved: bool,
    pub remapped: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct DirtyBlocks {
    blks: *const u32,
    n: c_int,
    i: c_int,
}

use super::fm_leaf::{
    sift_r3_extlist_chain_read_try, sift_r3_extlist_chain_write_try, sift_r3_vis_dv_stream_len_try,
    sift_r3_vis_f2_desc_try, sift_r3_vis_f2_manifest_now_try, sift_r3_vis_f2_part_try,
    sift_r3_vis_part_unchanged_try,
};

/* ---- extent.c ---- */

/// Direct Rust page filler called by `sift_f2_chain_write` for `SIFT_PT_EXTLIST`.
///
/// # Safety
/// `img` must point to a writable `BLCKSZ` buffer; `ext` valid for `from + cnt`.
pub(crate) unsafe fn sift_rs_extlist_fill_page(
    img: *mut u8,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    from: c_int,
    cnt: c_int,
    next: u32,
) {
    // SAFETY: caller provides a writable `BLCKSZ` buffer and `cnt` readable extents starting at `from`.
    let buf = unsafe { &mut *img.cast::<[u8; BLCKSZ]>() };
    let pairs: Vec<(u32, u32)> = if cnt > 0 && !ext.is_null() {
        // SAFETY: `ext.add(from)` holds `cnt` readable `CSiftExtent`s.
        let slice = unsafe { core::slice::from_raw_parts(ext.add(from as usize), cnt as usize) };
        slice.iter().map(|e| (e.start, e.nblocks)).collect()
    } else {
        Vec::new()
    };
    let _ = format_extlist_page(buf, part_gen, part_id, &pairs, next);
}

/// Validates and copies one `SIFT_PT_EXTLIST` page during `sift_f2_chain_read`.
///
/// # Safety
/// `page`, `out_ext`, `got`, `np`, `next_out` must be valid; `out_pages` and `err` valid or null.
pub(crate) unsafe fn sift_rs_extlist_decode_page(
    blk: u32,
    page: *const u8,
    part_gen: u64,
    n: c_int,
    out_ext: *mut CSiftExtent,
    out_pages: *mut u32,
    got: *mut c_int,
    np: *mut c_int,
    next_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller guarantees `page` is a readable `BLCKSZ` buffer and `got` is valid.
        let (buf, cur_got) = unsafe { (&*page.cast::<[u8; BLCKSZ]>(), *got) };
        let remaining = (n - cur_got).max(0) as usize;
        let (next_blk, exts) = decode_extlist_page(blk, buf, part_gen, remaining)?;
        // SAFETY: caller allocated `out_ext` for `n >= cur_got + exts.len()` and valid output pointers.
        unsafe {
            let dst = core::slice::from_raw_parts_mut(out_ext.add(cur_got as usize), exts.len());
            for (d, (start, nblocks)) in dst.iter_mut().zip(exts.iter().copied()) {
                *d = CSiftExtent { start, nblocks };
            }
            *got = cur_got + exts.len() as c_int;
            let cur_np = *np;
            if !out_pages.is_null() {
                *out_pages.add(cur_np as usize) = blk;
            }
            *np = cur_np + 1;
            *next_out = next_blk;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_extlist_write_guarded`.
///
/// # Safety
/// `rel`, `ext`, `out_head` must be valid; `guard` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_extlist_write_guarded(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CSiftExtent,
    n: c_int,
    guard: *mut c_void,
    out_head: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut head = INVALID_BLOCK_NUMBER;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_extlist_chain_write_try(
                    rel,
                    n,
                    SIFT_EXTLIST_CAP as c_int,
                    guard,
                    part_gen,
                    part_id,
                    ext,
                    &mut head,
                    eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_head = head };
        Ok(())
    })
}

/// FFI entrypoint for `sift_extlist_read`.
///
/// # Safety
/// `rel` and `out_ext` must be valid; `pages`, `npages`, `err` valid or null.
pub unsafe extern "C" fn sift_rs_extlist_read(
    rel: *mut c_void,
    head: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    pages: *mut *mut u32,
    npages: *mut c_int,
    out_ext: *mut *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let count = n.max(1) as usize;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if n < 0 || !unsafe { sift_r3_alloc_size_valid(count * size_of::<CSiftExtent>()) } {
            return Err(corrupt_err(format!(
                "The part {part_gen} names {n} extents, more than one allocation holds."
            )));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_current_mcxt() };
        let ext_buf: *mut CSiftExtent =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { r3_alloc(cx, count * size_of::<CSiftExtent>(), false, false)?.cast() };
        let pages_buf: *mut u32 = if pages.is_null() {
            ptr::null_mut()
        } else {
            let p: *mut u32 =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { r3_alloc(cx, count * size_of::<u32>(), false, false)?.cast() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *pages = p };
            p
        };
        let mut got: c_int = 0;
        let mut np: c_int = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_extlist_chain_read_try(
                    rel, head, part_gen, part_id, n, ext_buf, pages_buf, &mut got, &mut np, eb,
                )
            }
        })?;
        if got != n {
            return Err(corrupt_err(format!(
                "The extent list of part {part_gen} holds {got} extents, its header says {n}."
            )));
        }
        if !npages.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *npages = np };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ext = ext_buf };
        Ok(())
    })
}

/* ---- vis.c ---- */

/// Direct C-ABI export replacing `sift_vis_f2_begin`.
///
/// # Safety
/// `g` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_f2_begin(
    g: *mut CSiftVisF2Guard,
    index: *mut c_void,
    manifest_ver: u64,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *g = CSiftVisF2Guard {
            index,
            scan_ver: manifest_ver,
            checked_ver: 0,
            part_id: 0,
            key_lo: [0u8; SIFT_BOUND_BYTES],
            part_gen: 0,
            dv_gen: 0,
            dv_blk: 0,
            dv_len: 0,
            moved: false,
            remapped: false,
        };
    }
}

/// FFI entrypoint for `sift_vis_f2_part`.
///
/// # Safety
/// `g`, `e`, `d` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_vis_f2_part(
    g: *mut CSiftVisF2Guard,
    e: *const c_void,
    d: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let guard = unsafe { &mut *g };
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_vis_f2_part_try(
                    guard.index,
                    e,
                    d,
                    &mut guard.part_id,
                    guard.key_lo.as_mut_ptr(),
                    &mut guard.part_gen,
                    &mut guard.dv_gen,
                    &mut guard.dv_blk,
                    &mut guard.dv_len,
                    &mut guard.moved,
                    eb,
                )
            }
        })?;
        guard.checked_ver = guard.scan_ver;
        guard.remapped = false;
        Ok(())
    })
}

/// FFI entrypoint for `sift_vis_f2_manifest_now`.
///
/// # Safety
/// `index` and `out_ver` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_vis_f2_manifest_now(
    index: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ver = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_vis_f2_manifest_now_try(index, &mut ver, eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ver = ver };
        Ok(())
    })
}

/// FFI entrypoint for `sift_vis_f2_desc`.
///
/// # Safety
/// `g` must be valid; `d` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_vis_f2_desc(
    g: *mut CSiftVisF2Guard,
    d: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let guard = unsafe { &mut *g };
        if d.is_null() {
            guard.part_gen = 0;
            guard.moved = true;
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_vis_f2_desc_try(guard.index, guard.scan_ver, d, g, eb) }
        })?;
        Ok(())
    })
}

unsafe fn vis_f2_current_inner(g: &mut CSiftVisF2Guard) -> Result<bool, SiftError> {
    if g.moved {
        return Ok(false);
    }
    if g.dv_len != 0 {
        let mut cur_len = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_vis_dv_stream_len_try(g.index, g.dv_blk, &mut cur_len, eb) }
        })?;
        g.moved = cur_len != g.dv_len;
    }
    fence(Ordering::Acquire);
    let mut now = 0u64;
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_vis_f2_manifest_now_try(g.index, &mut now, eb) }
    })?;
    if !g.moved && now != g.checked_ver {
        let mut same = false;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_vis_part_unchanged_try(
                    g.index,
                    g.part_id,
                    g.key_lo.as_ptr(),
                    g.part_gen,
                    g.dv_gen,
                    &mut same,
                    eb,
                )
            }
        })?;
        g.moved = !same;
        g.checked_ver = now;
    }
    Ok(!g.moved)
}

/// FFI entrypoint for `sift_vis_f2_current`.
///
/// # Safety
/// `g` and `out_cur` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_vis_f2_current(
    g: *mut CSiftVisF2Guard,
    out_cur: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cur = unsafe { vis_f2_current_inner(&mut *g)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_cur = cur };
        Ok(())
    })
}

unsafe extern "C" fn dirty_next(arg: *mut c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d = unsafe { &mut *arg.cast::<DirtyBlocks>() };
    if d.i < d.n {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let blk = unsafe { *d.blks.add(d.i as usize) };
        d.i += 1;
        blk
    } else {
        INVALID_BLOCK_NUMBER
    }
}

unsafe fn filter_run(
    v: *mut c_void,
    tids: *const u64,
    cand: &[(u32, u16)],
    sel: *mut u64,
) -> Result<(), SiftError> {
    let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
    let blk = cand[0].0;
    for &(_, row) in cand {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let off = (unsafe { *tids.add(usize::from(row)) } & 0xFFFF) as usize;
        if off == 0 || off > SIFT_OFFMASK_WORDS * 64 {
            return Err(corrupt_err(format!(
                "A row of block {blk} names the heap offset {off}."
            )));
        }
        offmask[(off - 1) / 64] |= 1u64 << ((off - 1) % 64);
    }
    let mut left_dummy: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: calls Rust visibility page filter directly with validated `CSiftVis`.
        unsafe {
            sift_rs_vis_filter_page(
                v.cast::<CSiftVis>(),
                blk,
                offmask.as_mut_ptr(),
                &mut left_dummy,
                eb,
            )
        }
    })?;
    for &(_, row) in cand {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let off = (unsafe { *tids.add(usize::from(row)) } & 0xFFFF) as usize;
        if ((offmask[(off - 1) / 64] >> ((off - 1) % 64)) & 1) == 0 {
            let r = usize::from(row);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *sel.add(r >> 6) &= !(1u64 << (r & 63)) };
        }
    }
    Ok(())
}

/// FFI entrypoint for `sift_vis_f2_granule_filter`.
///
/// # Safety
/// `v`, `g`, `tids`, `sel`, `out_left` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_vis_f2_granule_filter(
    v: *mut c_void,
    g: *mut CSiftVisF2Guard,
    tid_min: u64,
    tid_max: u64,
    tids: *const u64,
    nrows: u16,
    sel: *mut u64,
    out_left: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vis_ptr = v.cast::<CSiftVis>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let guard = unsafe { &mut *g };
        let mut range_av = false;
        crate::guard::host_try(|eb| {
            // SAFETY: calls Rust visibility range check directly with validated `CSiftVis`.
            unsafe {
                sift_rs_vis_range_allvisible(
                    vis_ptr,
                    (tid_min >> 16) as u32,
                    (tid_max >> 16) as u32,
                    &mut range_av,
                    eb,
                )
            }
        })?;
        let fast_ok = if range_av {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { vis_f2_current_inner(guard)? }
        } else {
            false
        };
        let nwords = usize::from(nrows).div_ceil(64);
        if !fast_ok {
            let mut cand: Vec<(u32, u16)> = Vec::new();
            for w in 0..nwords {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let mut m = unsafe { *sel.add(w) };
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let r = w * 64 + tz;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let blk = (unsafe { *tids.add(r) } >> 16) as u32;
                    cand.push((blk, r as u16));
                }
            }
            cand.sort_unstable();
            let blks: Vec<u32> = cand.iter().map(|c| c.0).collect();
            let mut bits = vec![0u64; cand.len().div_ceil(64) + 1];
            crate::guard::host_try(|eb| {
                // SAFETY: calls Rust visibility blocks check directly with validated `CSiftVis`.
                unsafe {
                    sift_rs_vis_blocks_allvisible(
                        vis_ptr,
                        blks.as_ptr(),
                        blks.len() as u32,
                        bits.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { vis_f2_current_inner(guard)? } {
                for w in &mut bits[..cand.len().div_ceil(64)] {
                    *w = 0;
                }
            }
            let mut dirty: Vec<u32> = Vec::new();
            for (i, &(blk, _)) in cand.iter().enumerate() {
                if ((bits[i / 64] >> (i % 64)) & 1) == 0 && (i == 0 || blk != cand[i - 1].0) {
                    dirty.push(blk);
                }
            }
            // SAFETY: `vis_ptr` points to a valid `CSiftVis`.
            let own_stream = unsafe { (*vis_ptr).stream.is_null() } && dirty.len() > 1;
            let mut db = DirtyBlocks {
                blks: dirty.as_ptr(),
                n: dirty.len() as c_int,
                i: 0,
            };
            if own_stream {
                crate::guard::host_try(|eb| {
                    // SAFETY: calls Rust visibility stream begin directly with validated `CSiftVis`.
                    unsafe {
                        sift_rs_vis_stream_begin(
                            vis_ptr,
                            dirty_next,
                            (&raw mut db).cast(),
                            false,
                            eb,
                        )
                    }
                })?;
            }
            let mut run_res = Ok(());
            let mut i = 0usize;
            while i < cand.len() {
                let mut j = i + 1;
                while j < cand.len() && cand[j].0 == cand[i].0 {
                    j += 1;
                }
                if ((bits[i / 64] >> (i % 64)) & 1) == 0
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    && let Err(e) = unsafe { filter_run(v, tids, &cand[i..j], sel) }
                {
                    run_res = Err(e);
                    break;
                }
                i = j;
            }
            if own_stream {
                // SAFETY: `vis_ptr` points to a valid `CSiftVis` with active stream.
                unsafe { sift_vis_stream_end(vis_ptr) };
            }
            run_res?;
        }
        let mut left = 0u16;
        for w in 0..nwords {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            left += unsafe { *sel.add(w) }.count_ones() as u16;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_left = left };
        Ok(())
    })
}
