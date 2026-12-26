//! Live C-ABI cutover for `src/table/f1/{store,wbuf,am,promote,bulk,feed,slot,funcs}.c`
//! (all 8 deleted), backed by `sift-table-f1`.

use core::ffi::c_char;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicI32};
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u64_at;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::enc::SIFT_TBL_PAGE_OVFDATA;
use sift_f1_store::wire::SiftPageType;
use sift_table_f1::wbuf::TBL_PAGE_INIT;

use crate::f1::common::corrupt_other_err;
use crate::f1::consts::SIFT_BLCKSZ;
use crate::f1::consts::SIFT_PAGE_DATA_OFFSET;
use crate::f1::consts::SIFT_PAGE_PAYLOAD;
use crate::ffi_guard;

const SIFT_TBL_MAX_WBUF_PAGES: u32 = 1024;

/* ---- Global GUCs exported to C (originally in store.c and am.c) ---- */
#[unsafe(no_mangle)]
pub static sift_tbl_write_buffer_limit: AtomicI32 = AtomicI32::new(4096);
#[unsafe(no_mangle)]
pub static sift_tbl_wide_rows: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_vblock_floor: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_max_segments: AtomicI32 = AtomicI32::new(1024);
#[unsafe(no_mangle)]
pub static sift_tbl_init_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_seal_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_inline_promote: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_hot_update: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_backpressure: AtomicI32 = AtomicI32::new(0);

/// Computes `wbuf_vcap` (aligned to `vblocks_sb`, capped at `SIFT_TBL_MAX_WBUF_PAGES`).
pub(crate) fn sift_rs_f1_tbl_wbuf_vcap(limit_kb: i32, vblocks_sb: u32) -> u32 {
    let pages = ((limit_kb.max(0) as u64) * 1024 / (SIFT_BLCKSZ as u64))
        .min(u64::from(SIFT_TBL_MAX_WBUF_PAGES)) as u32;
    let sb = vblocks_sb.max(1);
    (pages / sb).max(1) * sb
}

/// Validates and returns payload byte count of an overflow continuation page (`sift_tbl_ovf_piece`).
///
/// # Safety
/// `page` must point to a readable 8 KiB PG page; `bytes_out` and `err` must be valid.
pub(crate) unsafe fn sift_rs_f1_tbl_ovf_piece(
    page: *const u8,
    generation: u64,
    bytes_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` points to an 8 KiB PG page.
        let pg = unsafe { slice::from_raw_parts(page, SIFT_BLCKSZ) };
        let pd_lower = usize::from(u16_at(pg, 12));
        let pd_upper = usize::from(u16_at(pg, 14));
        let pd_special = usize::from(u16_at(pg, 16));
        if pd_upper == 0 || pd_special + 16 > SIFT_BLCKSZ || pd_lower < SIFT_PAGE_DATA_OFFSET {
            return Err(corrupt_other_err(
                "sift_table write buffer page is not a continuation page of an overflow row",
            ));
        }
        let op = &pg[pd_special..pd_special + 16];
        let op_type = u16_at(op, 0);
        let op_gen = u64_at(op, 8);
        let flags = u16_at(pg, SIFT_PAGE_DATA_OFFSET + 6);
        if op_type != SiftPageType::WbufData as u16
            || op_gen != generation
            || (flags & SIFT_TBL_PAGE_OVFDATA) == 0
        {
            return Err(corrupt_other_err(
                "sift_table write buffer page is not a continuation page of an overflow row",
            ));
        }
        let used = pd_lower - SIFT_PAGE_DATA_OFFSET;
        if used <= TBL_PAGE_INIT || used > SIFT_PAGE_PAYLOAD {
            return Err(corrupt_other_err(format!(
                "sift_table write buffer continuation page holds {used} bytes"
            )));
        }
        // SAFETY: `bytes_out` is writable.
        unsafe { *bytes_out = (used - TBL_PAGE_INIT) as u32 };
        Ok(())
    })
}

/// Computes directory segment hash key for `path_zones` cache (`feed.c`).
///
/// # Safety
/// When `nsegs > 0`, `gens` and `is_imm` must each hold `nsegs` readable elements.
pub(crate) unsafe fn sift_rs_f1_tbl_path_zones_key(
    gens: *const u64,
    is_imm: *const u8,
    nsegs: i32,
) -> u64 {
    let n = nsegs.max(0) as usize;
    let mut key = n as u64;
    if n > 0 && !gens.is_null() && !is_imm.is_null() {
        // SAFETY: caller guarantees arrays hold `n` elements.
        let gs = unsafe { slice::from_raw_parts(gens, n) };
        // SAFETY: caller guarantees arrays hold `n` elements.
        let im = unsafe { slice::from_raw_parts(is_imm, n) };
        for i in 0..n {
            key = key
                .wrapping_mul(1_000_003)
                .wrapping_add(gs[i].wrapping_mul(u64::from(im[i] != 0)));
        }
    }
    key
}

/// Suppress unused import warning.
const _: Option<c_char> = None;
