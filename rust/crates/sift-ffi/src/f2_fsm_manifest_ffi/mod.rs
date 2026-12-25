//! Wave 5B-4 live C-ABI FFI bridge for Format 2 FSM (`sift-f2-fsm`),
//! Manifest / PartDir / PartList / PartTail / ScopeDir / TierDir / PackOwners /
//! ColDelta / KeyJournal (`sift-f2-manifest`), and Format 2 wire codecs (`sift-f2-wire`).

pub mod col_delta_batch_ffi;
pub mod col_delta_coalesce_ffi;
pub mod col_delta_types;
pub mod core_f2_dsm_rt;
pub mod core_f2_leaf;
pub mod core_f2_wrap_f2i;
pub mod core_f2_wrap_f2r;
pub mod core_f2_wrap_mf;
pub mod core_f2_wrap_pg;
pub mod core_io_ops;
pub mod core_walk_meta_ffi;
pub mod f2_rt_bulk;
pub mod f2_rt_inspect;
pub mod f2_rt_inspect_ops;
pub mod f2_rt_io_meta;
pub mod f2_rt_walk;
pub mod fsm_alloc_ffi;
pub mod fsm_check;
pub mod fsm_core;
pub mod fsm_ops;
pub mod fsm_ops_ext;
pub mod fsm_repack_ffi;
pub mod fsm_rt_chain;
pub mod fsm_rt_core;
pub mod fsm_rt_lists;
pub mod fsm_rt_r3;
pub mod fsm_rt_reclaim;
pub mod fsm_rt_release;
pub mod fsm_rt_slab;
pub mod fsm_rt_struct;
pub mod fsm_rt_sweep;
pub mod fsm_slab_sweep_ffi;
pub mod journal_pack_ffi;
pub mod manifest_aux;
pub mod manifest_batch_ffi;
pub mod manifest_core;
pub mod manifest_ops;
pub mod manifest_owners_batch_ffi;
pub mod mf_io;
pub mod mf_rt_aux;
pub mod mf_rt_edit;
pub mod mf_rt_owners;
pub mod mf_rt_read;
pub mod mf_rt_tail;
pub mod mf_rt_write;
pub mod mf_state;
pub mod pg_io;
pub mod prog_vm_rt;
pub mod slab_reclaim_api;
pub mod vm_xlog_rt;
pub mod wide_cache_rt;

use core::ffi::c_void;

use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_f2_fsm::FsmStats;
use sift_f2_fsm::wire::SIFT_FSM_NCLASSES;
use sift_f2_manifest::part_tail::PartTailView;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftL0Bounds};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

pub use sift_abi::ffi::CSiftExtent;
/// C-ABI mirror of `SiftFsmSlabTable` header (`src/core/f2/fsm/fsm.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmSlabTableHdr {
    pub nslabs: u32,
    pub chain: u32,
}

/// C-ABI mirror of `SiftFsmStats` (`src/core/f2/fsm/fsm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmStats {
    pub class_blocks: [u64; SIFT_FSM_NCLASSES],
    pub class_extents: [u32; SIFT_FSM_NCLASSES],
    pub meta_free: u64,
    pub meta_total: u64,
    pub struct_pending_blocks: u64,
    pub meta_idle: u64,
    pub quarantine_blocks: u64,
    pub tail_blocks: u64,
    pub quarantine_extents: u32,
    pub pages: u32,
}

impl From<FsmStats> for CSiftFsmStats {
    fn from(s: FsmStats) -> Self {
        Self {
            class_blocks: s.class_blocks,
            class_extents: s.class_extents,
            meta_free: s.meta_free,
            meta_total: s.meta_total,
            struct_pending_blocks: s.struct_pending_blocks,
            meta_idle: s.meta_idle,
            quarantine_blocks: s.quarantine_blocks,
            tail_blocks: s.tail_blocks,
            quarantine_extents: s.quarantine_extents,
            pages: s.pages,
        }
    }
}

/// C-ABI mirror of `SiftTailCoarse` (`src/core/f2/fsm/fsm.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}

/// C-ABI mirror of `SiftPartTailView` (`src/core/f2/manifest/tail.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartTailView {
    pub tail_blk: u32,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
    pub tail_backed: bool,
    pub has_col_delta: bool,
    pub cd_entries: *mut c_void,
    pub ncd_entries: i32,
    pub cd_cov: *mut c_void,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
    pub cd_mask: u32,
}

impl CSiftPartTailView {
    pub fn none(tail_backed: bool) -> Self {
        Self {
            tail_blk: sift_abi::pg::INVALID_BLOCK_NUMBER,
            tail_gen: 0,
            tail_seq: 0,
            tail_ver: 0,
            l0_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            l0_pages: 0,
            l0_rows: 0,
            pd_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            pd_pages: 0,
            pd_recs: 0,
            col_delta: SiftColDeltaAnchor::none(),
            l0_bounds: SiftL0Bounds::default(),
            tail_backed,
            has_col_delta: false,
            cd_entries: core::ptr::null_mut(),
            ncd_entries: 0,
            cd_cov: core::ptr::null_mut(),
            ncd_cov: 0,
            cd_cov_complete: false,
            cd_mask: 0,
        }
    }

    pub fn to_core(&self) -> PartTailView {
        PartTailView::from(self)
    }
}

impl From<PartTailView> for CSiftPartTailView {
    fn from(tv: PartTailView) -> Self {
        let mut out = Self::none(tv.tail_backed);
        out.tail_blk = tv.tail_blk.as_u32();
        out.tail_gen = tv.tail_gen;
        out.tail_seq = tv.tail_seq;
        out.tail_ver = tv.tail_ver;
        out.l0_head = tv.l0_head.as_u32();
        out.l0_pages = tv.l0_pages;
        out.l0_rows = tv.l0_rows;
        out.pd_head = tv.pd_head.as_u32();
        out.pd_pages = tv.pd_pages;
        out.pd_recs = tv.pd_recs;
        out.col_delta = tv.col_delta;
        out.l0_bounds = tv.l0_bounds;
        out.has_col_delta = tv.has_col_delta;
        out
    }
}

impl From<&CSiftPartTailView> for PartTailView {
    fn from(v: &CSiftPartTailView) -> Self {
        Self {
            tail_backed: v.tail_backed,
            has_col_delta: v.has_col_delta,
            tail_blk: BlockNo::new(v.tail_blk),
            l0_head: BlockNo::new(v.l0_head),
            pd_head: BlockNo::new(v.pd_head),
            tail_gen: v.tail_gen,
            tail_seq: v.tail_seq,
            tail_ver: v.tail_ver,
            l0_pages: v.l0_pages,
            l0_rows: v.l0_rows,
            pd_pages: v.pd_pages,
            pd_recs: v.pd_recs,
            col_delta: v.col_delta,
            l0_bounds: v.l0_bounds,
        }
    }
}

/// Checks PG interrupts via `CAbiHost`.
pub(crate) fn check_c_interrupts() -> Result<(), SiftError> {
    if crate::c_host::CAbiHost.interrupt_pending() {
        crate::c_host::CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}

/// Non-null immutable pointer unwrap returning `InvalidParam` on null.
///
/// # Safety
/// `p` must be null or point to a valid readable `T`.
pub(crate) unsafe fn req_ref<'a, T>(p: *const T, fn_name: &str) -> Result<&'a T, SiftError> {
    // SAFETY: caller upholds pointer validity when non-null.
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{fn_name}: null pointer"),
    })
}

/// Non-null mutable pointer unwrap returning `InvalidParam` on null.
///
/// # Safety
/// `p` must be null or point to a valid writable `T`.
pub(crate) unsafe fn req_mut<'a, T>(p: *mut T, fn_name: &str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller upholds pointer validity when non-null.
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{fn_name}: null output pointer"),
    })
}

/// Optional writable page buffer unwrap.
///
/// # Safety
/// When non-null, `page` must point to `SIFT_RS_BLCKSZ` writable bytes.
pub(crate) unsafe fn opt_page_mut<'a>(
    page: *mut u8,
    label: &str,
) -> Result<Option<&'a mut [u8; SIFT_RS_BLCKSZ]>, SiftError> {
    if page.is_null() {
        Ok(None)
    } else {
        // SAFETY: caller guarantees `page` holds `SIFT_RS_BLCKSZ` writable bytes.
        Ok(Some(unsafe { page_mut(page, label) }?))
    }
}

/// Reads a `BLCKSZ` page and unwraps one writable output pointer.
///
/// # Safety
/// `page` must point to `SIFT_RS_BLCKSZ` readable bytes and `out` to a writable `T`.
pub(crate) unsafe fn page_ref_and_out<'a, T>(
    page: *const u8,
    out: *mut T,
    fn_name: &str,
) -> Result<(&'a [u8; SIFT_RS_BLCKSZ], &'a mut T), SiftError> {
    // SAFETY: caller guarantees valid `page` and `out`.
    unsafe { Ok((page_ref(page, fn_name)?, req_mut(out, fn_name)?)) }
}

pub(crate) fn require_rel(rel: *mut HostRel, fn_name: &str) -> Result<RelHandle, SiftError> {
    if rel.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: relation handle must not be null"),
        });
    }
    Ok(RelHandle::from_raw(rel))
}

/// # Safety
/// `page` must be non-null and point to `SIFT_RS_BLCKSZ` readable bytes.
pub(crate) unsafe fn page_ref<'a>(
    page: *const u8,
    fn_name: &str,
) -> Result<&'a [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: page pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `page` points to `SIFT_RS_BLCKSZ` readable bytes.
    Ok(unsafe { &*page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}

/// # Safety
/// `page` must be non-null and point to `SIFT_RS_BLCKSZ` writable bytes.
pub(crate) unsafe fn page_mut<'a>(
    page: *mut u8,
    fn_name: &str,
) -> Result<&'a mut [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: page pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `page` points to `SIFT_RS_BLCKSZ` writable bytes.
    Ok(unsafe { &mut *page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}

/// Null-safe input slice helper returning `&[]` when `n == 0` and an error if `n > 0` with null `ptr`.
///
/// # Safety
/// When `n > 0`, `ptr` must point to `n` valid readable `T` values.
pub(crate) unsafe fn in_slice<'a, T>(
    ptr: *const T,
    n: usize,
    label: &str,
) -> Result<&'a [T], SiftError> {
    if n == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{label}: pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `ptr` holds `n` readable `T` values.
    Ok(unsafe { core::slice::from_raw_parts(ptr, n) })
}

/// Writes `items` into a caller-provided output buffer `out[0..out_cap]` and stores
/// `items.len()` into `out_n`, enforcing capacity and null checks.
///
/// # Safety
/// `out` must have room for `out_cap` writable `T` values when `items` is non-empty;
/// `out_n` must be writable.
pub(crate) unsafe fn write_out_slice<T: Copy>(
    items: &[T],
    out: *mut T,
    out_cap: usize,
    out_n: *mut u32,
    fn_name: &str,
) -> Result<(), SiftError> {
    // SAFETY: caller passes a valid writable `out_n`.
    let Some(n_dst) = (unsafe { out_n.as_mut() }) else {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: out_n must not be null"),
        });
    };
    if items.len() > out_cap {
        return Err(SiftError::Range {
            msg: format!(
                "{fn_name}: {} items exceed output capacity {out_cap}",
                items.len()
            ),
        });
    }
    if !items.is_empty() {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: format!("{fn_name}: out must not be null"),
            });
        }
        // SAFETY: `out` has capacity `out_cap >= items.len()`.
        unsafe { core::ptr::copy_nonoverlapping(items.as_ptr(), out, items.len()) };
    }
    *n_dst = items.len() as u32;
    Ok(())
}
