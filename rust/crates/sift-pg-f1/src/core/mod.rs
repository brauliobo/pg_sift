use core::ffi::{CStr, c_char, c_int};
#[inline]
pub(crate) fn f1_limit(name: &CStr, def: i64) -> i64 {
    #[cfg(feature = "host-pg")]
    {
        crate::root::pg_callbacks::f1_limit_get(name, def)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = name;
        def
    }
}
#[inline]
pub(crate) unsafe fn f1_log_string_overflow(id: c_int, attno: c_int, path: *const c_char, budget: i64) {
    #[cfg(feature = "host-pg")]
    {
        let path = (!path.is_null()).then(|| unsafe { CStr::from_ptr(path) });
        crate::root::pg_callbacks::f1_log_string_overflow_rs(id, attno, path, budget);
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (id, attno, path, budget);
    }
}
pub mod batch;
pub mod batch_copy;
pub mod batch_dead;
pub mod batch_unit;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub(crate) mod chunk_test;
pub mod ctest;
#[cfg(feature = "host-pg")]
pub mod ctest_run;
pub mod dirpart;
pub mod enc;
pub mod freelist_profile;
pub mod misc_state;
pub mod order_bound;
#[cfg(feature = "host-pg")]
pub(crate) mod rowpack;
#[cfg(feature = "host-pg")]
pub(crate) mod rows;
pub mod spool;
pub mod src_zone;
pub mod store_card;
pub mod tbl_cost;
pub mod unit;
pub mod unit_find;
pub mod unit_read;
pub mod ver;
pub mod wide;
pub mod xstamp;
pub(crate) use crate::abi::consts::{MAX_BLOCK_NUMBER, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
pub(crate) use crate::consts::{COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC};
pub(crate) use crate::consts::{MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_UNIT_MAX_ROWS};
pub(crate) use crate::consts::{SIFT_COLC_KINDS, SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS};
pub(crate) use crate::consts::{
    SIFT_COLENC_CC, SIFT_COLENC_CONST, SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_PACK, SIFT_COLENC_STRS,
};
#[cfg(feature = "host-pg")]
pub(crate) use crate::consts::{SIFT_COLZ_CONST, SIFT_COLZ_JNULL, SIFT_COLZ_NOSUM};
pub(crate) use crate::consts::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW};
pub use sift_pg_col::host::types::{SiftCUnitViewC, SiftCValsC, SiftCZoneC, SiftColBatchC, SiftColImageC};
/// C-ABI mirror of `SiftCKeyedWalk` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCKeyedWalkC {
    pub dp: *const u8,
    pub cp: *const u8,
    pub op: *const u8,
    pub dleft: u64,
    pub cleft: u64,
    pub oleft: u64,
    pub bwd: u32,
    pub bwc: u32,
    pub bwo: u32,
    pub dbit: u64,
    pub cbit: u64,
    pub q: u32,
    pub np: u32,
    pub nrows: u32,
    pub row: u32,
    pub blk: u32,
    pub last: u32,
}
sift_pg_base::from_zeros!(SiftCKeyedWalkC);
/// C-ABI mirror of `SiftAddrIdx` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAddrIdxC {
    pub keys: *const u64,
    pub n: u32,
    pub blk0: u32,
    pub blk1: u32,
    pub first: *const u32,
}
#[inline]
pub(crate) const fn words_of(n: u32) -> usize {
    (n as usize).div_ceil(64)
}
pub(crate) use crate::common::bit_test;
#[inline]
pub(crate) fn str_prefix(s: &[u8]) -> i64 {
    let mut b = 0u64;
    for i in 0..8 {
        b = (b << 8) | u64::from(if i < s.len() { s[i] } else { 0 });
    }
    (b ^ 0x8000_0000_0000_0000) as i64
}
#[inline]
pub(crate) fn swar_popcount64(mut x: u64) -> u32 {
    x -= (x >> 1) & 0x5555_5555_5555_5555;
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    x = (x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    (x.wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32
}
#[inline]
pub(crate) fn reset_cvals_bitmaps(v: &mut SiftCValsC, count: u32, clear_eoff: bool, clear_noted: bool) {
    unsafe {
        if !v.nulls.is_null() {
            sift_pg_base::zero::zero_slice(v.nulls, words_of(count));
        }
        if !v.ovf.is_null() {
            sift_pg_base::zero::zero_slice(v.ovf, words_of(count));
        }
        if !v.otag.is_null() {
            sift_pg_base::zero::zero_slice(v.otag, count as usize);
        }
        v.n = 0;
        v.str_bytes = 0;
        v.str_long = false;
        if clear_noted {
            v.noted = false;
        }
        if clear_eoff && !v.eoff.is_null() {
            *v.eoff = 0;
        }
        if !v.voff.is_null() {
            *v.voff = 0;
        }
    }
}
/// The code of `text` in the dictionary, which takes it in when it has none.
///
/// # Safety
/// The dictionary is alive and nothing else refers to it.
pub(crate) unsafe fn intern_text(
    dict: *mut crate::table::col::dict::SiftCDictC,
    text: &[u8],
) -> Result<u32, sift_host::SiftError> {
    let mut error = sift_abi::SiftErrBuf::default();
    // SAFETY: as for this function, and the pointer and the length are those of `text`.
    let code = unsafe {
        crate::table::col::dict::sift_rs_cdict_intern(dict, text.as_ptr().cast(), text.len() as u32, &mut error)
    };
    match sift_abi::SiftStatus::from_u32(error.status) {
        status if code == u32::MAX && !status.is_ok() => Err(sift_pg_base::guard::err_from_buf(status, &error)),
        _ => Ok(code),
    }
}
