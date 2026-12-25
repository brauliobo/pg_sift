//! Live C-ABI cutover replacing `src/core/f2/fsm/rehome.c` and
//! `src/core/f2/fsm/coalesce.c`.
//!
//! Metadata slab rehoming below a cut, list page relocation loop,
//! sliding-window free-list coalescing planner/formatter/cursor state machine,
//! and power-of-two class splitting.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::{SIFT_FSM_NCLASSES, SIFT_FSM_WINDOW_CLASSES, SiftFsmExtent};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftExtent;
use crate::f2_fsm_manifest_ffi::fsm_check::{
    sift_rs_fsm_meta_move_short_below, sift_rs_fsm_meta_short_below,
};
use crate::f2_fsm_manifest_ffi::fsm_core::{sift_fsm_class_floor, sift_rs_fsm_coalesce_and_cut};
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{alloc_below_inner, extvec_add_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_r3::{
    adopt_below, close_ctx_box, coalesce_commit, dir_take_n, format_list_page, list_head,
    list_next, read_list_page_copy, rehome_list_page, reopen_ctx_box, root_snapshot_copy,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::claim_slab_inner;
use crate::f2_fsm_manifest_ffi::pg_io::{CFsmCtx, sift_f2_pg_phase_visit};
use crate::ffi_guard;

use super::fsm_release_guard::CExtVec;
use super::{INVALID_BLOCK_NUMBER, err_from_buf, internal_err};

const SIFT_FSM_META_SLAB: u32 = 256;
const SIFT_FSM_SLAB_FIRST: u32 = 8;
const SIFT_FSM_CLASS_STRUCT_Q: c_int = (SIFT_FSM_NCLASSES as c_int) + 1;
const SIFT_FSM_WINDOW_MAX_PAGES: usize = 8;
const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;
const SIFT_FSM_PAGE_CAP: usize =
    (SIFT_PAGE_PAYLOAD - SIFT_FSM_PAGE_HDR_SIZE) / size_of::<SiftFsmExtent>();

static MOVING_META: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[derive(Copy, Clone, Default)]
struct FsmWindow {
    prev: u32,
    next: u32,
    before_last: u32,
    replacement: u32,
    replacement_before_last: u32,
    nentries: u32,
    finished: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3WindowSwap {
    pub prev: u32,
    pub replacement: u32,
    pub nentries: u32,
}

#[inline]
const fn next_power_of_two_u32(v: u32) -> u32 {
    if v <= 1 { 1 } else { v.next_power_of_two() }
}

#[inline]
const fn pages_for(n: usize) -> usize {
    n.div_ceil(SIFT_FSM_PAGE_CAP)
}

/// Direct C-ABI export replacing `sift_fsm_meta_move_set`.
///
/// # Safety
/// `rel` may be any relation pointer or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_meta_move_set(rel: *mut c_void) -> *mut c_void {
    MOVING_META.swap(rel, Ordering::Relaxed)
}

/// Direct C-ABI export replacing `sift_fsm_meta_move_active`.
///
/// # Safety
/// `rel` may be any relation pointer or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_meta_move_active(rel: *mut c_void) -> bool {
    ptr::eq(MOVING_META.load(Ordering::Relaxed), rel)
}

/// FFI entrypoint for `sift_fsm_move_meta_below`.
///
/// # Safety
/// `rel` and `out_ok` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_move_meta_below(
    rel: *mut c_void,
    cut: u32,
    pages: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let exclusive = unsafe { sift_fsm_meta_move_active(rel) };
        let hrel = rel.cast::<HostRel>();
        let mut lack = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_rs_fsm_meta_move_short_below(hrel, cut, pages, exclusive, &mut lack, eb) }
        })?;
        if lack == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = true };
            return Ok(());
        }
        if lack > SIFT_FSM_META_SLAB {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
            return Ok(());
        }
        let want = next_power_of_two_u32(lack.max(SIFT_FSM_SLAB_FIRST)).min(SIFT_FSM_META_SLAB);
        let mut ext = [CSiftExtent::default(); 16];
        let mut n = alloc_below_inner(rel, u64::from(want), cut, true, ext.as_mut_ptr(), 1)?;
        if n == 0 {
            let max_pieces = lack.min(ext.len() as u32) as c_int;
            n = alloc_below_inner(
                rel,
                u64::from(lack),
                cut,
                true,
                ext.as_mut_ptr(),
                max_pieces,
            )?;
        }
        if n == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
            return Ok(());
        }
        unsafe { adopt_below(rel, ext.as_ptr(), n)? };
        let mut rem = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_rs_fsm_meta_move_short_below(hrel, cut, pages, exclusive, &mut rem, eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ok = rem == 0 };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_slab_room_below`.
///
/// # Safety
/// `rel` and `out_ok` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_slab_room_below(
    rel: *mut c_void,
    from: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let hrel = rel.cast::<HostRel>();
        let mut needed = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_fsm_meta_short_below(hrel, from, false, &mut needed, eb) }
        })?;
        let target = if needed != 0 {
            needed
        } else {
            let mut m = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_fsm_meta_short_below(hrel, from, true, &mut m, eb) }
            })?;
            m
        };
        let aligned = ((target + SIFT_FSM_SLAB_FIRST - 1) & !(SIFT_FSM_SLAB_FIRST - 1))
            .min(SIFT_FSM_META_SLAB);
        let mut want = aligned;
        let mut ext = CSiftExtent::default();
        let mut n: c_int = 0;
        while want > 0 && n == 0 {
            n = alloc_below_inner(rel, u64::from(want), from, true, &mut ext, 1)?;
            want /= 2;
        }
        if n > 0 {
            unsafe { adopt_below(rel, &ext, n)? };
        }
        let mut rem = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_fsm_meta_short_below(hrel, from, false, &mut rem, eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ok = rem == 0 };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_rehome_list_page`.
///
/// # Safety
/// `ctx` and `out_blk` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_rehome_list_page(
    ctx: *mut c_void,
    cls: c_int,
    prev: u32,
    blk: u32,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let res = unsafe { rehome_list_page(&mut *ctx.cast::<CFsmCtx>(), cls, prev, blk)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = res };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_rehome_lists`.
///
/// # Safety
/// `rel` and `out_moved` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_rehome_lists(
    rel: *mut c_void,
    from: u32,
    out_moved: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ctx = reopen_ctx_box(rel)?;
        let mut moved = 0u32;
        let res = (|| -> Result<(), SiftError> {
            for cls in 0..=SIFT_FSM_CLASS_STRUCT_Q {
                let mut prev = INVALID_BLOCK_NUMBER;
                let mut blk = list_head(rel, cls)?;
                while blk != INVALID_BLOCK_NUMBER {
                    let next = list_next(rel, cls, blk)?;
                    let at = if blk >= from {
                        unsafe { rehome_list_page(&mut ctx, cls, prev, blk)? }
                    } else {
                        blk
                    };
                    if at != blk {
                        moved += 1;
                    }
                    prev = at;
                    blk = next;
                }
            }
            Ok(())
        })();
        close_ctx_box(ctx);
        res?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_moved = moved };
        Ok(())
    })
}

fn coalesce_into_classes(
    data: &[SiftFsmExtent],
) -> Result<[Vec<SiftFsmExtent>; SIFT_FSM_NCLASSES], SiftError> {
    let mut byclass: [Vec<SiftFsmExtent>; SIFT_FSM_NCLASSES] = core::array::from_fn(|_| Vec::new());
    if data.is_empty() {
        return Ok(byclass);
    }
    let mut cap = (data.len() * 4).max(64);
    let mut pieces = vec![
        SiftFsmExtent {
            start: 0,
            nblocks: 0,
            fence: 0,
        };
        cap
    ];
    let mut out_n = 0usize;
    let mut eb = SiftErrBuf::default();
    loop {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_rs_fsm_coalesce_and_cut(
                data.as_ptr(),
                data.len(),
                pieces.as_mut_ptr(),
                cap,
                &mut out_n,
                &mut eb,
            )
        };
        if st == SiftStatus::Ok {
            break;
        }
        if st == SiftStatus::ErrRange && out_n > cap {
            cap = out_n;
            pieces.resize(
                cap,
                SiftFsmExtent {
                    start: 0,
                    nblocks: 0,
                    fence: 0,
                },
            );
            continue;
        }
        return Err(err_from_buf(st, &eb));
    }
    for p in &pieces[..out_n] {
        let cls = sift_fsm_class_floor(u64::from(p.nblocks)) as usize;
        byclass[cls].push(SiftFsmExtent {
            start: p.start,
            nblocks: p.nblocks,
            fence: 0,
        });
    }
    Ok(byclass)
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// FFI entrypoint for `sift_fsm_coalesce_window`.
///
/// # Safety
/// `ctx` and `out_merged` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_coalesce_window(
    ctx: *mut c_void,
    target: c_int,
    out_merged: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let c = unsafe { &mut *ctx.cast::<CFsmCtx>() };
        let rel = c.rel;
        let t = target as usize;
        let mut root_img = [0u8; BLCKSZ];
        let mut page_img = [0u8; BLCKSZ];

        let (windows, byclass, pagelist, newpages, mut heads, first, merge) = loop {
            root_snapshot_copy(rel, &mut root_img)?;
            let m_off = SIFT_PAGE_DATA_OFFSET;
            let win_first = root_img[m_off + 6] as usize;
            let win_target = root_img[m_off + 7] as usize;
            let mut heads = [INVALID_BLOCK_NUMBER; SIFT_FSM_NCLASSES];
            for (k, head) in heads.iter_mut().enumerate() {
                *head = read_u32_le(&root_img, m_off + 16 + k * 4);
            }
            let meta_free_count = read_u32_le(&root_img, m_off + 108);
            let v2_off = SIFT_PAGE_DATA_OFFSET + sift_f2_fsm::wire::SIFT_FSM_ROOT_V2_OFF;
            let mut win_prev = [INVALID_BLOCK_NUMBER; SIFT_FSM_WINDOW_CLASSES];
            for (i, wp) in win_prev.iter_mut().enumerate() {
                *wp = read_u32_le(&root_img, v2_off + 12 + i * 4);
            }
            let resume = win_target == t;
            let first = if resume {
                win_first
            } else {
                t.saturating_sub(SIFT_FSM_WINDOW_CLASSES)
            };
            let mut windows = [FsmWindow::default(); SIFT_FSM_NCLASSES];
            let mut pagelist: Vec<u32> = Vec::new();
            let mut data: Vec<SiftFsmExtent> = Vec::new();
            let page_cap = SIFT_FSM_WINDOW_CLASSES * SIFT_FSM_WINDOW_MAX_PAGES + SIFT_FSM_NCLASSES;

            for k in 0..t {
                let active = k >= first && k - first < SIFT_FSM_WINDOW_CLASSES;
                let cursor = if resume && active {
                    win_prev[k - first]
                } else {
                    INVALID_BLOCK_NUMBER
                };
                let limit = if active && cursor != 0 {
                    SIFT_FSM_WINDOW_MAX_PAGES
                } else {
                    1
                };
                let w = &mut windows[k];
                w.finished = cursor == 0;
                w.prev = if w.finished {
                    INVALID_BLOCK_NUMBER
                } else {
                    cursor
                };
                let mut prev = w.prev;
                w.before_last = prev;
                w.replacement_before_last = prev;
                let mut blk = heads[k];
                if w.prev != INVALID_BLOCK_NUMBER {
                    read_list_page_copy(rel, w.prev, k as c_int, &mut page_img)?;
                    blk = read_u32_le(&page_img, SIFT_PAGE_DATA_OFFSET + 16);
                }
                for _ in 0..limit {
                    if blk == INVALID_BLOCK_NUMBER {
                        break;
                    }
                    read_list_page_copy(rel, blk, k as c_int, &mut page_img)?;
                    if pagelist.len() >= page_cap {
                        return Err(internal_err("a coalescing pass exceeded its page budget"));
                    }
                    pagelist.push(blk);
                    w.before_last = prev;
                    prev = blk;
                    let nentries = read_u32_le(&page_img, SIFT_PAGE_DATA_OFFSET + 12);
                    w.nentries += nentries;
                    for j in 0..nentries as usize {
                        let eoff = SIFT_PAGE_DATA_OFFSET
                            + SIFT_FSM_PAGE_HDR_SIZE
                            + j * size_of::<SiftFsmExtent>();
                        data.push(SiftFsmExtent {
                            start: read_u32_le(&page_img, eoff),
                            nblocks: read_u32_le(&page_img, eoff + 4),
                            fence: 0,
                        });
                    }
                    blk = read_u32_le(&page_img, SIFT_PAGE_DATA_OFFSET + 16);
                }
                w.replacement = blk;
                w.next = blk;
            }

            let entries = data.len();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2_pg_phase_visit(if data.is_empty() { 20 } else { 21 }) };
            let byclass = coalesce_into_classes(&data)?;
            let mut merged_cnt = 0usize;
            let mut nnew = 0usize;
            for cls in &byclass {
                merged_cnt += cls.len();
                nnew += pages_for(cls.len());
            }
            let merge = merged_cnt < entries;
            if !merge || nnew <= meta_free_count as usize {
                let mut newpages = vec![INVALID_BLOCK_NUMBER; nnew];
                if merge && nnew > 0 {
                    unsafe { dir_take_n(rel, root_img.as_mut_ptr(), &mut newpages)? };
                }
                break (windows, byclass, pagelist, newpages, heads, first, merge);
            }
            claim_slab_inner(c)?;
        };

        let mut windows = windows;
        let mut new_imgs: Vec<u8> = if merge && !newpages.is_empty() {
            vec![0u8; newpages.len() * BLCKSZ]
        } else {
            Vec::new()
        };
        if merge {
            let mut at = 0usize;
            for k in 0..SIFT_FSM_NCLASSES {
                let ext = &byclass[k];
                let mut next = if k < t { windows[k].next } else { heads[k] };
                let np = pages_for(ext.len());
                let mut i = np;
                while i > 0 {
                    i -= 1;
                    let start_idx = i * SIFT_FSM_PAGE_CAP;
                    let cnt = SIFT_FSM_PAGE_CAP.min(ext.len() - start_idx);
                    let blk = newpages[at];
                    if k < t && i + 1 == np - 1 {
                        windows[k].replacement_before_last = blk;
                    }
                    let mut rev = Vec::with_capacity(cnt);
                    for j in 0..cnt {
                        rev.push(ext[start_idx + cnt - 1 - j]);
                    }
                    unsafe {
                        format_list_page(
                            new_imgs.as_mut_ptr().add(at * BLCKSZ),
                            k as c_int,
                            next,
                            &rev,
                        );
                    }
                    next = blk;
                    at += 1;
                }
                if k < t {
                    windows[k].replacement = next;
                } else {
                    heads[k] = next;
                }
            }
        }

        let mut next_prev = [0u32; SIFT_FSM_WINDOW_CLASSES];
        let mut finished = true;
        let mut next_first = first;
        for (i, np) in next_prev.iter_mut().enumerate() {
            let k = first + i;
            *np = if k >= t || windows[k].finished || windows[k].next == INVALID_BLOCK_NUMBER {
                0
            } else if merge {
                windows[k].replacement_before_last
            } else {
                windows[k].before_last
            };
            finished &= *np == 0;
        }
        if finished {
            next_first = if first == 0 {
                t.saturating_sub(SIFT_FSM_WINDOW_CLASSES)
            } else {
                first.saturating_sub(SIFT_FSM_WINDOW_CLASSES)
            };
            next_prev = [INVALID_BLOCK_NUMBER; SIFT_FSM_WINDOW_CLASSES];
        }
        let mut swaps = [CR3WindowSwap::default(); SIFT_FSM_NCLASSES];
        let mut added_counts = [0u32; SIFT_FSM_NCLASSES];
        for k in 0..SIFT_FSM_NCLASSES {
            swaps[k] = CR3WindowSwap {
                prev: windows[k].prev,
                replacement: windows[k].replacement,
                nentries: windows[k].nentries,
            };
            added_counts[k] = byclass[k].len() as u32;
        }

        unsafe {
            coalesce_commit(
                c,
                merge,
                target,
                next_first as c_int,
                &next_prev,
                &swaps,
                &heads,
                &added_counts,
                &newpages,
                &new_imgs,
                &pagelist,
            )?;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_merged = merge };
        Ok(())
    })
}

/// FFI entrypoint for `sift_fsm_coalesce_classes`.
///
/// # Safety
/// `data` and `byclass` (array of `SIFT_FSM_NCLASSES` `CExtVec`s) must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_coalesce_classes(
    data: *mut CExtVec,
    byclass: *mut CExtVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let d = unsafe { &*data };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2_pg_phase_visit(if d.n > 0 { 21 } else { 20 }) };
        if d.n == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        let slice = unsafe { core::slice::from_raw_parts(d.v, d.n) };
        let grouped = coalesce_into_classes(slice)?;
        for (cls, vec) in grouped.iter().enumerate() {
            for e in vec {
                unsafe { extvec_add_inner(byclass.add(cls), e.start, e.nblocks, 0)? };
            }
        }
        Ok(())
    })
}
