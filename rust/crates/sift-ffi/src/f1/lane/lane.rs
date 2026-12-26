//! Live C-ABI cutover for `src/core/f1/lane.c` (deleted), backed by `sift-f1-store`.

use crate::f1::store::shims::{
    sift_f1lt_check_interrupts_try, sift_f1lt_copy_data_page_try, sift_f1lt_flag_chains_try,
    sift_f1lt_lane_refresh_try, sift_f1lt_lane_verify_cb_try, sift_f1lt_read_next_blk_try,
    sift_f1lt_read_wbuf_hdr_try, sift_f1lt_rel_nblocks_try, sift_f1lt_seal_open_try,
    sift_f1lt_set_page_used,
};
use crate::f1::store::store::rel_name;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SiftSegKind;
use sift_host::SiftError;

use crate::f1::common::corrupt_index_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_LANES;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::store::types::CSiftExtent;
use crate::f1::store::types::CSiftSegEntry;
use crate::ffi_guard;

const EDIT_HEAD_FRAGS: usize = 6;
const EDIT_APPEND_FRAGS: usize = 4;
const EDIT_GAP: usize = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLaneData {
    pub head: u32,
    pub tail: u32,
    pub npages: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWbufHeaderData {
    pub generation: u64,
    pub lanes: [CSiftLaneData; SIFT_LANES],
}

const _: () = assert!(size_of::<CSiftWbufHeaderData>() == 104);

/// Direct C export: `sift_lane_init_page`.
///
/// # Safety
/// `page` must point to a writable 8 KiB PG page; `hdrsize >= 8`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_init_page(page: *mut u8, hdrsize: usize) {
    // SAFETY: initializes lane page header and sets `pd_lower`.
    unsafe {
        let data = page.add(SIFT_PAGE_DATA_OFFSET);
        ptr::write_bytes(data, 0, hdrsize);
        ptr::write_unaligned(data.cast::<u32>(), INVALID_BLOCK_NUMBER);
        sift_f1lt_set_page_used(page, hdrsize as u32);
    }
}

/// Direct C export: `sift_lane_init_header`.
///
/// # Safety
/// `page` must point to a writable 8 KiB PG page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_init_header(
    page: *mut u8,
    generation: u64,
    first: u32,
    nlanes: i32,
) {
    let mut hdr = CSiftWbufHeaderData {
        generation,
        lanes: [CSiftLaneData {
            head: INVALID_BLOCK_NUMBER,
            tail: INVALID_BLOCK_NUMBER,
            npages: 0,
        }; SIFT_LANES],
    };
    let nl = (nlanes.max(0) as usize).min(SIFT_LANES);
    for (l, slot) in hdr.lanes.iter_mut().enumerate().take(nl) {
        let blk = first + l as u32;
        *slot = CSiftLaneData {
            head: blk,
            tail: blk,
            npages: 1,
        };
    }
    // SAFETY: writes 56-byte `SiftWbufHeaderData` and updates `pd_lower`.
    unsafe {
        ptr::write_unaligned(
            page.add(SIFT_PAGE_DATA_OFFSET)
                .cast::<CSiftWbufHeaderData>(),
            hdr,
        );
        sift_f1lt_set_page_used(page, size_of::<CSiftWbufHeaderData>() as u32);
    }
}

/// Direct C export: `sift_lane_npages`.
///
/// # Safety
/// `hdr` must point to a valid `CSiftWbufHeaderData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_npages(hdr: *const CSiftWbufHeaderData) -> u32 {
    // SAFETY: `hdr` is valid.
    let h = unsafe { &*hdr };
    h.lanes.iter().map(|l| l.npages).sum()
}

/// Direct C export: `sift_lane_swap_active`.
///
/// # Safety
/// `dir` must point to a writable `SiftDirectoryData` with room for 1 more segment; `fresh` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_swap_active(
    dir: *mut u8,
    sealed: u64,
    fresh: *const CSiftSegEntry,
) {
    // SAFETY: `SiftDirectoryData` has `version: u32` (0..4), `nsegs: u16` (4..6), `reserved: u16` (6..8), `segs[...]` (8..).
    unsafe {
        let nsegs_p = dir.add(4).cast::<u16>();
        let nsegs = usize::from(*nsegs_p);
        let segs = dir.add(8).cast::<CSiftSegEntry>();
        for i in 0..nsegs {
            let s = &mut *segs.add(i);
            if s.generation == sealed {
                s.kind = SiftSegKind::WbufSealed as u8;
            }
        }
        *segs.add(nsegs) = *fresh;
        *nsegs_p = (nsegs + 1) as u16;
    }
}

/// Computes changed byte fragments for `sift_page_edit_end` (`edit_regions` / `edit_delta`).
///
/// # Safety
/// `page`, `before`, `extra` (when `extra_len > 0`), and `frag_out` (room for 11 `[u16; 2]`) valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_edit_regions(
    page: *const u8,
    before: *const u8,
    headlen: usize,
    old_lower: u16,
    new_lower: u16,
    extra_off: usize,
    extra_len: usize,
    extra: *const u8,
    frag_out: *mut [u16; 2],
) -> i32 {
    // SAFETY: `page` is 8 KiB, `before` has `headlen` bytes, `extra` has `extra_len` bytes.
    let pg = unsafe { slice::from_raw_parts(page, SIFT_BLCKSZ) };
    // SAFETY: `before` has `headlen` bytes.
    let bef = unsafe { slice::from_raw_parts(before, headlen) };

    fn delta(
        after: &[u8],
        before_opt: Option<&[u8]>,
        off: usize,
        cap: usize,
        out: &mut Vec<[u16; 2]>,
    ) {
        let changed = |i: usize| -> bool {
            let b = before_opt.map_or(0, |s| s[i]);
            after[i] != b
        };
        let mut len = after.len();
        while len > 0 && !changed(len - 1) {
            len -= 1;
        }
        let mut nf = 0usize;
        let mut i = 0usize;
        while i < len {
            if !changed(i) {
                i += 1;
                continue;
            }
            let mut end = i + 1;
            if nf == cap - 1 {
                end = len;
            } else {
                let mut j = end;
                while j < len && j - end <= EDIT_GAP {
                    if changed(j) {
                        end = j + 1;
                    }
                    j += 1;
                }
            }
            out.push([(off + i) as u16, (end - i) as u16]);
            nf += 1;
            i = end;
        }
    }

    let mut frags: Vec<[u16; 2]> = Vec::with_capacity(EDIT_HEAD_FRAGS + 1 + EDIT_APPEND_FRAGS);
    delta(&pg[..headlen], Some(bef), 0, EDIT_HEAD_FRAGS, &mut frags);
    if extra_len > 0 {
        if extra_off + extra_len <= usize::from(old_lower) {
            // SAFETY: `extra` holds `extra_len` bytes.
            let ex = unsafe { slice::from_raw_parts(extra, extra_len) };
            delta(
                &pg[extra_off..extra_off + extra_len],
                Some(ex),
                extra_off,
                1,
                &mut frags,
            );
        } else {
            frags.push([extra_off as u16, extra_len as u16]);
        }
    }
    if new_lower > old_lower {
        let lo = usize::from(old_lower);
        let hi = usize::from(new_lower);
        delta(&pg[lo..hi], None, lo, EDIT_APPEND_FRAGS, &mut frags);
    }
    for (idx, f) in frags.iter().enumerate() {
        // SAFETY: `frag_out` holds up to 11 fragments.
        unsafe { *frag_out.add(idx) = *f };
    }
    frags.len() as i32
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_blocks_to_extents`.
pub(crate) unsafe fn sift_rs_f1_blocks_to_extents(
    blks: *mut u32,
    nb: i32,
    header: u32,
    n_out: *mut i32,
    ext_out: *mut *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut v: Vec<u32> = Vec::with_capacity((nb.max(0) as usize) + 1);
        if nb > 0 && !blks.is_null() {
            // SAFETY: `blks` holds `nb` block numbers.
            v.extend_from_slice(unsafe { slice::from_raw_parts(blks, nb as usize) });
        }
        v.push(header);
        // SAFETY: frees caller's `blks` (matches C contract of `sift_blocks_to_extents`).
        unsafe { pg_free(blks.cast::<c_void>()) };
        v.sort_unstable();
        let mut exts: Vec<CSiftExtent> = Vec::with_capacity(v.len());
        for blk in v {
            if let Some(last) = exts.last_mut()
                && last.start + last.nblocks == blk
            {
                last.nblocks += 1;
            } else {
                exts.push(CSiftExtent {
                    start: blk,
                    nblocks: 1,
                });
            }
        }
        // SAFETY: allocates output array in CurrentMemoryContext.
        let out_p = unsafe {
            pg_alloc(
                ptr::null_mut(),
                exts.len().max(1) * size_of::<CSiftExtent>(),
                false,
            )
        }?
        .cast::<CSiftExtent>();
        if !exts.is_empty() {
            // SAFETY: copies coalesced extents.
            unsafe { ptr::copy_nonoverlapping(exts.as_ptr(), out_p, exts.len()) };
        }
        // SAFETY: output pointers are writable.
        unsafe {
            *n_out = exts.len() as i32;
            *ext_out = out_p;
        }
        Ok(())
    })
}

fn lane_step(index: *mut c_void, generation: u64, steps: &mut u32) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: checks interrupts under SIFT_HOST_TRY.
        unsafe { sift_f1lt_check_interrupts_try(eb) }
    })?;
    *steps += 1;
    if *steps > 1024 {
        let mut nb = 0u32;
        crate::guard::host_try(|eb2| {
            // SAFETY: queries relation block count under SIFT_HOST_TRY.
            unsafe { sift_f1lt_rel_nblocks_try(index, &mut nb, eb2) }
        })?;
        if *steps > nb {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!("A lane of write buffer {generation} is a cycle."),
            ));
        }
    }
    Ok(())
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_lane_blocks`.
pub(crate) unsafe fn sift_rs_f1_lane_blocks(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    n_out: *mut i32,
    blks_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `entry` is valid.
        let e = unsafe { &*entry };
        let mut hdr = CSiftWbufHeaderData::default();
        crate::guard::host_try(|eb| {
            // SAFETY: reads write buffer header under SIFT_HOST_TRY.
            unsafe { sift_f1lt_read_wbuf_hdr_try(index, e, &mut hdr, eb) }
        })?;
        let mut blks: Vec<u32> = Vec::with_capacity(64);
        let mut steps = 0u32;
        for l in 0..SIFT_LANES {
            let mut blk = hdr.lanes[l].head;
            while blk != INVALID_BLOCK_NUMBER {
                lane_step(index, e.generation, &mut steps)?;
                blks.push(blk);
                let mut next = INVALID_BLOCK_NUMBER;
                crate::guard::host_try(|eb2| {
                    // SAFETY: reads `next` link under SIFT_HOST_TRY.
                    unsafe { sift_f1lt_read_next_blk_try(index, blk, e.generation, &mut next, eb2) }
                })?;
                blk = next;
            }
        }
        // SAFETY: allocates block list in CurrentMemoryContext.
        let out_p =
            unsafe { pg_alloc(ptr::null_mut(), blks.len().max(1) * size_of::<u32>(), false) }?
                .cast::<u32>();
        if !blks.is_empty() {
            // SAFETY: copies block numbers.
            unsafe { ptr::copy_nonoverlapping(blks.as_ptr(), out_p, blks.len()) };
        }
        // SAFETY: output pointers are writable.
        unsafe {
            *n_out = blks.len() as i32;
            *blks_out = out_p;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_lane_verify`.
pub(crate) unsafe fn sift_rs_f1_lane_verify(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    check: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `entry` is valid.
        let e = unsafe { &*entry };
        let mut hdr = CSiftWbufHeaderData::default();
        crate::guard::host_try(|eb| {
            // SAFETY: reads write buffer header under SIFT_HOST_TRY.
            unsafe { sift_f1lt_read_wbuf_hdr_try(index, e, &mut hdr, eb) }
        })?;
        if hdr.generation != e.generation {
            return Err(corrupt_index_err(
                format!("sift index \"{}\" is corrupted", rel_name(index)),
                format!(
                    "Write buffer header of segment {} carries generation {}.",
                    e.generation, hdr.generation
                ),
            ));
        }
        let mut page = [0u8; SIFT_BLCKSZ];
        let mut rel_nb = 0u32;
        crate::guard::host_try(|eb_nb| {
            // SAFETY: queries relation block count under SIFT_HOST_TRY.
            unsafe { sift_f1lt_rel_nblocks_try(index, &mut rel_nb, eb_nb) }
        })?;
        for l in 0..SIFT_LANES {
            let mut blk = hdr.lanes[l].head;
            if blk == INVALID_BLOCK_NUMBER {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!("Lane {l} of write buffer {} has no pages.", e.generation),
                ));
            }
            let mut npages = 0u32;
            while blk != INVALID_BLOCK_NUMBER {
                if npages > rel_nb {
                    return Err(corrupt_index_err(
                        format!("sift index \"{}\" is corrupted", rel_name(index)),
                        format!("Lane {l} of write buffer {} is a cycle.", e.generation),
                    ));
                }
                crate::guard::host_try(|eb2| {
                    // SAFETY: copies and validates lane data page under SIFT_HOST_TRY.
                    unsafe {
                        sift_f1lt_copy_data_page_try(
                            index,
                            blk,
                            e.generation,
                            hdrsize,
                            page.as_mut_ptr(),
                            eb2,
                        )
                    }
                })?;
                crate::guard::host_try(|eb3| {
                    // SAFETY: invokes caller's check callback under SIFT_HOST_TRY.
                    unsafe { sift_f1lt_lane_verify_cb_try(check, arg, page.as_mut_ptr(), blk, eb3) }
                })?;
                // SAFETY: `SiftLaneHead(page)->next` is at byte offset `SIFT_PAGE_DATA_OFFSET`.
                blk = unsafe {
                    ptr::read_unaligned(page.as_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<u32>())
                };
                npages += 1;
            }
            if npages < hdr.lanes[l].npages {
                return Err(corrupt_index_err(
                    format!("sift index \"{}\" is corrupted", rel_name(index)),
                    format!(
                        "Lane {l} of write buffer {} has {npages} pages, its header {}.",
                        e.generation, hdr.lanes[l].npages
                    ),
                ));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_lane_flag_sealed` / `sift_lane_flag_sealed_pages`.
pub(crate) unsafe fn sift_rs_f1_lane_flag_chains(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    whole: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flags sealed pages and counts tails under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| sift_f1lt_flag_chains_try(index, entry, whole, eb))
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_lane_seal*` / `sift_lane_rotate*`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_lane_seal_open(
    index: *mut c_void,
    rotate: bool,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: executes active-segment seal/rotate under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1lt_seal_open_try(
                index,
                rotate,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out,
                gen_out,
                eb,
            )
        })
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_lane_refresh`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_lane_refresh(
    index: *mut c_void,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: refreshes active segment handle under SIFT_HOST_TRY.
    unsafe {
        crate::guard::run_host_try(err, |eb| {
            sift_f1lt_lane_refresh_try(
                index,
                hash,
                what,
                hdrsize,
                format,
                flags,
                make_room,
                gen_out,
                hdr_blk_out,
                seg_format_out,
                tail_out,
                eb,
            )
        })
    }
}
