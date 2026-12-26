//! Live C-ABI cutover replacing `src/col/f2/l0/href_fetch.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{FROZEN_XID, xid_is_normal, xid_precedes};
use crate::r3_f2_gp_ffi::l0_ffi::href::href_chain_read_impl;
use crate::r3_f2_gp_ffi::l0_ffi::{
    INVALID_BLOCK_NUMBER, SIFT_L0_DIR_HEAPREF, SIFT_L0_SLAB_HEAPREF, sift_r3_l0_dir_rows,
    sift_r3_l0_hot_is_dir_try,
};
use crate::r3_f2_gp_ffi::uniq_ffi::CL0HeapRef;
use crate::r3_f2_gp_ffi::{corrupt_err, err_from_buf, scope_free};

const SIFT_XSTAT_NOT_SEEN: c_int = 2;
use crate::f2::storage::abi::consts::SIFT_XSTAT_ABORTED;

/// C-ABI mirror of `SiftHrefVis` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHrefVis {
    pub ctx: *mut c_void,
    pub xid_status: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    pub pend_deleted: Option<unsafe extern "C" fn(*mut c_void, *const CL0HeapRef) -> bool>,
}

/// C-ABI mirror of `SiftHrefTuple` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CHrefTuple {
    pub frozen: bool,
    pub _pad: [u8; 3],
    pub cmin: u32,
}

/// C-ABI mirror of `SiftHrefHeap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHrefHeap {
    pub ctx: *mut c_void,
    pub fetch: unsafe extern "C" fn(*mut c_void, *const CL0HeapRef, *mut CHrefTuple) -> bool,
    pub is_current: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub hit: unsafe extern "C" fn(*mut c_void, *const CL0HeapRef, u32, u32),
}

use super::href::{sift_r3_l0h_request_flush_try, sift_r3_l0h_slab_is_href_try};

pub(crate) unsafe fn sift_r3_l0h_chain_rows_try(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = sift_abi::HostBuf::INVALID;
    // SAFETY: reads `tail` under `SIFT_HOST_TRY` and releases before returning.
    let st = unsafe {
        crate::c_host::sift_host_buf_read(
            rel.cast::<sift_abi::HostRel>(),
            tail,
            sift_abi::SIFT_BUF_LOCK_SHARE,
            &mut buf,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: validates page header and extracts `chain_rows` from pinned 8 KiB page.
    let st_exp = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_page_expect_try(
            rel,
            buf.page.cast(),
            tail,
            crate::r3_f2_gp_ffi::l0_ffi::SIFT_PT_L0_SLAB,
            0,
            part_id as u32,
            err,
        )
    };
    if st_exp == SiftStatus::Ok {
        // SAFETY: `buf.page` is a valid pinned 8 KiB page; `out` is writable.
        unsafe {
            let page = &*buf.page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
            let hdr =
                sift_f2_l0::l0_wire::L0SlabPageHeader::decode(&page[24..]).unwrap_or_default();
            *out = hdr.chain_rows;
        }
    }
    // SAFETY: releases pinned buffer acquired by `sift_host_buf_read`.
    unsafe { crate::c_host::sift_host_buf_release(&mut buf) };
    st_exp
}

pub use crate::r3_f2_gp_ffi::l0_ffi::pg_slab::{
    sift_r3_l0h_heap_fetch_try, sift_r3_l0h_heap_hit_try, sift_r3_l0h_href_io_init,
    sift_r3_l0h_href_rows_try, sift_r3_l0h_href_stage_values_try, sift_r3_l0h_rel_has_index,
    sift_r3_l0h_vis_pend_del_try, sift_r3_l0h_vis_xid_status_try,
};

#[inline]
fn ref_addr(r: &CL0HeapRef) -> u64 {
    r.ctid.to_u64()
}

#[inline]
fn ref_blk(r: &CL0HeapRef) -> u32 {
    ((r.ctid.bi_hi as u32) << 16) | (r.ctid.bi_lo as u32)
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_sort_dedup(refs: *mut CL0HeapRef, n: u32) -> u32 {
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let slice = unsafe { core::slice::from_raw_parts_mut(refs, n as usize) };
    slice.sort_unstable_by(|a, b| {
        let ax = ref_addr(a);
        let ay = ref_addr(b);
        if ax != ay {
            ax.cmp(&ay)
        } else if a.xmin == b.xmin {
            core::cmp::Ordering::Equal
        } else if xid_precedes(a.xmin, b.xmin) {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    });
    let mut k = 0usize;
    for i in 0..slice.len() {
        if k == 0 || ref_addr(&slice[k - 1]) != ref_addr(&slice[i]) {
            slice[k] = slice[i];
            k += 1;
        }
    }
    k as u32
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_unique_blocks(
    refs: *const CL0HeapRef,
    n: u32,
    out: *mut u32,
) -> u32 {
    let mut k = 0usize;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let b = ref_blk(unsafe { &*refs.add(i) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if k == 0 || unsafe { *out.add(k - 1) } != b {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out.add(k) = b };
            k += 1;
        }
    }
    k as u32
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_href_prefilter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_href_prefilter(
    p_0: *mut CL0HeapRef,
    p_1: u32,
    p_2: *const CHrefVis,
    p_3: bool,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_href_prefilter(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_href_prefilter(
    refs: *mut CL0HeapRef,
    n: u32,
    vis: *const CHrefVis,
    drop_unseen: bool,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let v = unsafe { &*vis };
        let mut k = 0usize;
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let r = unsafe { *refs.add(i) };
            let mut keep = true;
            if xid_is_normal(r.xmin) {
                let mut st = 0;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_l0h_vis_xid_status_try(vis, r.xmin, &mut st, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                keep = st != SIFT_XSTAT_ABORTED && !(drop_unseen && st == SIFT_XSTAT_NOT_SEEN);
            }
            if keep && v.pend_deleted.is_some() {
                let mut del = false;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_l0h_vis_pend_del_try(vis, &r, &mut del, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if del {
                    keep = false;
                }
            }
            if keep {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *refs.add(k) = r };
                k += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = k as u32 };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_href_resolve(
    refs: *const CL0HeapRef,
    n: u32,
    heap: *const CHrefHeap,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &*heap };
        let mut hits = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let r = unsafe { refs.add(i) };
            let mut t = CHrefTuple::default();
            let mut ok = false;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0h_heap_fetch_try(heap, r, &mut t, &mut ok, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !ok {
                continue;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let xmin = unsafe { (*r).xmin };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cmin = if unsafe { (h.is_current)(h.ctx, xmin) } {
                t.cmin
            } else {
                0
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rc = unsafe {
                sift_r3_l0h_heap_hit_try(
                    heap,
                    r,
                    if t.frozen { FROZEN_XID } else { xmin },
                    cmin,
                    &mut eb,
                )
            };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            hits += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = hits };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_href_stage_values(
    index: *mut c_void,
    rb: *mut c_void,
    staged: *const c_void,
    next: *mut c_int,
    budget: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_href_stage_values_try(index, rb, staged, next, budget, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_href_rows(
    index: *mut c_void,
    snap: *mut c_void,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n: u32,
    rb: *mut c_void,
    want_cols: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_href_rows_try(index, snap, px, refs, n, rb, want_cols, eb) }
        })
    })
}

fn read_chain_impl(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    n: *mut u32,
    pages: *mut *mut u32,
    npages: *mut u32,
) -> Result<*mut CL0HeapRef, SiftError> {
    let mut hbuf = [0u64; 80]; // sizeof(SiftHrefIo) == 632 <= 640
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let io_ptr = unsafe { hbuf.as_ptr().cast::<u8>().add(552).cast() };
    let mut why: *const c_char = ptr::null();
    let mut bad = INVALID_BLOCK_NUMBER;
    let refs = href_chain_read_impl(io_ptr, tail, n, pages, npages, &mut why, &mut bad)?;
    if refs.is_null() {
        let msg = if !why.is_null() {
            // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
            unsafe { CStr::from_ptr(why) }.to_string_lossy()
        } else {
            "unknown".into()
        };
        return Err(corrupt_err(format!(
            "Block {bad}: the slab of partition {} is damaged: {msg}.",
            part_id as u32
        )));
    }
    Ok(refs)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_href_refs(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    n: *mut u32,
    out: *mut *mut CL0HeapRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = read_chain_impl(rel, part_id, tail, n, ptr::null_mut(), ptr::null_mut())? };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_is_href(
    rel: *mut c_void,
    _part_id: u64,
    blk: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_slab_is_href_try(rel, blk, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let _ = (SIFT_L0_DIR_HEAPREF, SIFT_L0_SLAB_HEAPREF);
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_href_chain_rows(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut is_dir = false;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_hot_is_dir_try(rel, tail, &mut is_dir, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if is_dir {
            let mut rows = 0u64;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_dir_rows(rel, part_id, tail, &mut rows, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = rows as u32 };
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0h_chain_rows_try(rel, part_id, tail, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_href_read(
    rel: *mut c_void,
    part_id: u64,
    tail: u32,
    rb: *mut c_void,
    snap: *mut c_void,
    want_cols: *const bool,
    pages: *mut *mut u32,
    npages: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_l0h_rel_has_index(rel) } {
            return Err(corrupt_err(format!(
                "Block {tail}: the slab of partition {} is marked as references to a heap, which a table does not have.",
                part_id as u32
            )));
        }
        let mut n = 0u32;
        let mut np = 0u32;
        let refs = read_chain_impl(rel, part_id, tail, &mut n, pages, &mut np)?;
        if !npages.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *npages = np as c_int };
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0h_href_rows_try(rel, snap, ptr::null(), refs, n, rb, want_cols, &mut eb)
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(refs.cast()) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_slab_request_flush_ex(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, wake_backoff, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}
