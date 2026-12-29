use crate::common::corrupt_other_err;
use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use core::ffi::c_char;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicI32};
use sift_abi::bytes::{u16_at, u64_at};
use sift_f1_store::enc::SIFT_TBL_PAGE_OVFDATA;
use sift_f1_store::wire::SiftPageType;
use sift_table_f1::wbuf::TBL_PAGE_INIT;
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
pub(crate) fn sift_rs_f1_tbl_wbuf_vcap(limit_kb: i32, vblocks_sb: u32) -> u32 {
    let pages = ((limit_kb.max(0) as u64) * 1024 / (SIFT_BLCKSZ as u64))
        .min(u64::from(SIFT_TBL_MAX_WBUF_PAGES)) as u32;
    let sb = vblocks_sb.max(1);
    (pages / sb).max(1) * sb
}
pub(crate) unsafe fn sift_rs_f1_tbl_ovf_piece(
    page: *const u8,
    generation: u64,
    bytes_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pg = crate::guard::opt_slice(page, SIFT_BLCKSZ);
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
        *bytes_out = (used - TBL_PAGE_INIT) as u32;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_tbl_path_zones_key(
    gens: *const u64,
    is_imm: *const u8,
    nsegs: i32,
) -> u64 {
    let n = nsegs.max(0) as usize;
    let mut key = n as u64;
    if n > 0 && !gens.is_null() && !is_imm.is_null() {
        let (gs, im) = unsafe {
            (
                slice::from_raw_parts(gens, n),
                slice::from_raw_parts(is_imm, n),
            )
        };
        for i in 0..n {
            key = key
                .wrapping_mul(1_000_003)
                .wrapping_add(gs[i].wrapping_mul(u64::from(im[i] != 0)));
        }
    }
    key
}
const _: Option<c_char> = None;
