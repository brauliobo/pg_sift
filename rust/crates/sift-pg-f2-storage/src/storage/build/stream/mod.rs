use crate::f2::storage::abi::base::{sift_f2d_alloc_huge, sift_f2d_repalloc_huge};
pub use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_pg_base::zero::FromZeros;
mod skip;
pub(crate) use crate::storage::build::stream::skip::sift_r3_stream_skip_add;
pub mod point;
use crate::c::{limit_of, sift_host_realloc};
use crate::f2::storage::abi::base::{CColIn, CPartBuf};
pub use crate::f2::storage::abi::consts::{SIFT_KEY_COLS_MAX, SIFT_SKIP_NKINDS};
use crate::f2::storage::abi::granule::{CStringInfoData, sift_f2d_gran_part_buf_reset, sift_f2d_gran_sb_spaces};
use crate::f2::storage::abi::granule_gp::{
    CR3DictEnc, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_BOOL, SIFT_CHINT_NUM64,
    SIFT_CHINT_UUID, SIFT_CHINT_VIEW, col_in_key_leaf, col_in_promo, sift_r3_part_buf_append,
};
use crate::f2::storage::build::hooks::sift_f2d_key_marks_add;
use crate::f2::storage::codec::p1::wire::shared_dict_code_impl;
use crate::f2::storage::common::{err_from_buf, invalid_err, maxalign_u64, scope_alloc, scope_free, status_from_eb};
use crate::f2::storage::granule::enc::sb_append_raw;
use crate::f2::storage::meta::key_enc::sift_key_tuple_cmp;
use crate::f2::storage::part::marks::{CKeyVal, sift_f2_marks_add_granule_sub, sift_f2_marks_cell_val};
use crate::sketches::{sift_sbbf_hash_bytes, sift_sbbf_hash_i64, sift_sbbf_insert};
pub(crate) use crate::storage::build::stream::point::*;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub const SIFT_SKIP_GRAN_NONE: u8 = 2;
pub const SIFT_SKIP_GRAN_PRESENT: u8 = 0;
pub const SIFT_SKIP_EXACT_MAX: usize = 16;
pub const SIFT_SKIP_SPAN: u64 = 64;
pub const SIFT_SKIP_DICT_MAX: u32 = 512;
pub const SIFT_SKIP_SATURATED_PCT: u64 = 85;
pub const SIFT_SKIP_FILTER_MIN_ROWS: c_int = 2048;
pub const SIFT_SKIP_MAGIC: u32 = 1_397_444_658;
pub const SIFT_SKIP_VERSION: u16 = 1;
pub const SIFT_SKIP_DESC_EXPLICIT: u8 = 1;
pub const SIFT_SKIP_DECL_BLOOM: u8 = 1;
pub use crate::f2::storage::abi::consts::SIFT_SKIP_DECL_TRIGRAM;
pub const SIFT_SKIP_DICT_BITSET: u8 = 1;
pub const SIFT_SKIP_INT_BITSET64: u8 = 2;
pub const SIFT_SKIP_EXACT_SET: u8 = 3;
pub const SIFT_SKIP_BLOOM_SB: u8 = 4;
pub const SIFT_SKIP_TRIGRAM_SB: u8 = 5;
pub const SIFT_SKIP_EXACT_HASHES: u16 = 1;
pub use crate::f2::storage::abi::consts::SIFT_AUX_SKIP_AGG_CAP;
pub const SIFT_AUX_EXPLICIT_SKIP_CAP: u64 = 67_108_864;
pub use crate::f2::storage::abi::consts::{SIFT_AUX_SKIP_COMP_PERMILLE, SIFT_TRIGRAM_SATURATE};
pub const SIFT_TRIGRAM_MAX_BLOCKS: u32 = 512;
pub const SIFT_SBBF_BPK: u32 = 10;
pub const SIFT_SBBF_BPK_LEAN: u32 = 8;
pub use crate::abi::consts::SIFT_SBBF_BLOCK_BYTES;
pub use crate::f2::storage::abi::consts::SKIP_TAB_N;
pub const SIFT_POINT_MAX_COLS: usize = 8;
pub use crate::f2::storage::abi::consts::SIFT_POINT_MAX_COMP;
pub const SIFT_POINT_NO_LEAF: u16 = 65535;
pub use crate::f2::storage::abi::consts::{SIFT_POINT_MIN_ROWS, SIFT_POINT_ROW_BITS};
pub const SIFT_POINT_MAGIC: u32 = 1_146_375_760;
pub const SIFT_POINT_VERSION: u16 = 2;
pub use crate::f2::storage::abi::consts::{SIFT_PK_INT64, SIFT_PK_TEXT, SIFT_PK_UUID16};
/// C-ABI mirror of `SkipStreamCol` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSkipStreamCol {
    pub col: u16,
    pub kind: u8,
    pub is_explicit: bool,
    pub param: u16,
    pub _pad0: u16,
    pub data: CPartBuf,
    pub plen: *mut u32,
    pub flags: *mut u8,
    pub gcap: u32,
    pub _pad1: u32,
}
/// C-ABI mirror of `PointStreamCol` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointStreamCol {
    pub col: u16,
    pub key_kind: u8,
    pub dropped: bool,
    pub _pad0: u32,
    pub hashes: *mut u64,
    pub refs: *mut u32,
    pub n: u32,
    pub cap: u32,
}
/// C-ABI mirror of `SiftSkipIntBitset64` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSkipIntBitset64 {
    pub base: i64,
    pub bits: u64,
}
/// C-ABI mirror of `SiftSkipColDesc` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSkipColDesc {
    pub col: u16,
    pub kind: u8,
    pub flags: u8,
    pub param: u16,
    pub _pad: u16,
    pub meta_off: u32,
    pub data_off: u32,
}
/// C-ABI mirror of `SiftSkipIndexHeader` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSkipIndexHeader {
    pub magic: u32,
    pub version: u16,
    pub _pad0: u16,
    pub nentries: u32,
    pub ngranules: u32,
    pub _rest: [u32; 4],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointCol {
    pub leaves: [u16; SIFT_POINT_MAX_COMP],
    pub key_kind: u8,
    pub nleaves: u8,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nentries: u32,
    pub off_buckets: u32,
    pub off_entries: u32,
    pub pad: u32,
}
const _: () = assert!(core::mem::size_of::<CSkipStreamCol>() == 56);
const _: () = assert!(core::mem::size_of::<CPointStreamCol>() == 32);
const _: () = assert!(core::mem::size_of::<CSkipIntBitset64>() == 16);
const _: () = assert!(core::mem::size_of::<CSkipColDesc>() == 16);
const _: () = assert!(core::mem::size_of::<CSkipIndexHeader>() == 32);
const _: () = assert!(core::mem::size_of::<CPointHdr>() == 8);
const _: () = assert!(core::mem::size_of::<CPointCol>() == 32);
use crate::storage::build::core::StreamWriter;
#[inline]
pub unsafe fn sift_r3_saux_meta_minor(rel: &HostRel) -> Result<u32, SiftError> {
    let m = unsafe { crate::f2::storage::part::base::format_abi::sift_r3_pf_meta_minor_try(rel)? };
    Ok(u32::from(m))
}
pub unsafe fn sift_r3_saux_part_buf_reserve(b: *mut CPartBuf, extra: u64) -> Result<(), SiftError> {
    unsafe {
        let buf = &mut *b;
        let need = buf.len.saturating_add(extra);
        if need > buf.cap {
            let grown = if buf.cap <= (1u64 << 20) {
                (buf.cap.saturating_mul(2)).max(1024)
            } else {
                buf.cap.saturating_add(buf.cap / 2)
            };
            let new_cap = grown.max(need);
            let p = if !buf.data.is_null() {
                crate::f2::storage::abi::base::sift_f2d_repalloc_huge(
                    sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                        buf.data.cast(),
                        buf.cap as usize,
                    ))
                    .ok_or_else(crate::storage::common::oom_err)?,
                    new_cap as usize,
                )?
                .into_raw()
                .cast::<core::ffi::c_void>()
            } else {
                crate::f2::storage::abi::base::sift_f2d_alloc_huge(None, new_cap as usize, false)?
                    .into_raw()
                    .cast::<core::ffi::c_void>()
            };
            buf.data = p.cast();
            buf.cap = new_cap;
        }
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_r3_saux_part_buf_free(b: *mut CPartBuf) {
    unsafe {
        if !(*b).data.is_null() {
            crate::c::sift_host_free((*b).data);
        }
        *b = CPartBuf { data: core::ptr::null_mut(), len: 0, cap: 0 };
    }
}
pub use crate::f2::storage::build::hooks::sift_f2d_aux_skip_budget as sift_r3_saux_skip_budget;
#[inline]
pub fn sift_r3_saux_skip_caps(budget: u64, off_max: u64, auto_cap: &mut u64, exp_cap: &mut u64) {
    let agg_cap = off_max.min(SIFT_AUX_SKIP_AGG_CAP);
    let ac = budget.min(agg_cap);
    let ec = budget.max(SIFT_AUX_EXPLICIT_SKIP_CAP).min(agg_cap).max(ac);
    *auto_cap = ac;
    *exp_cap = ec;
}
pub use crate::f2::storage::part::point_dir::sift_point_col_bytes as sift_r3_saux_point_col_bytes;
pub use crate::f2::storage::part::point_dir::sift_point_dir_fits as sift_r3_saux_point_dir_fits;
#[inline]
pub unsafe fn sift_r3_saux_point_col_put(
    hashes: *mut u64,
    refs: *mut u32,
    n: u32,
    out: *mut CStringInfoData,
    col: *mut CPointCol,
) -> Result<(), SiftError> {
    unsafe {
        let n = n as usize;
        let hashes = sift_pg_base::guard::opt_slice(hashes, n);
        let refs = sift_pg_base::guard::opt_slice(refs, n);
        crate::f2::storage::part::point_dir::sift_rs_point_col_put(hashes, refs, &mut *out.cast(), &mut *col)?;
    }
    Ok(())
}
const _: () = assert!(core::mem::size_of::<CKeyVal>() == 40);
#[inline]
fn sbbf_nblocks(nd: u32, bpk: u32) -> u32 {
    let bits = (nd as u64).max(1) * (bpk as u64);
    let nb = bits.div_ceil(256);
    (nb as u32).max(1)
}
static EMPTY_BYTE: u8 = 0;
fn km_save_prev(w: &mut StreamWriter<'_>, last: &[CKeyVal; SIFT_KEY_COLS_MAX]) -> Result<(), SiftError> {
    unsafe {
        let ncols = w.km_spec.ncols as usize;
        let mut off = [0u64; SIFT_KEY_COLS_MAX];
        let mut total = 0u64;
        for k in 0..ncols {
            if !last[k].isnull && !last[k].p.is_null() && last[k].len > 0 {
                off[k] = total;
                total += last[k].len as u64;
            }
        }
        if total > 0 {
            let cx = w.cx;
            let _mcxt = (!cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx));
            let pbuf = &mut w.prev_km_buf;
            sift_f2d_gran_part_buf_reset(Some(pbuf));
            let res: Result<(), SiftError> = (|| {
                sift_r3_saux_part_buf_reserve(pbuf, total)?;
                for item in last.iter().take(ncols) {
                    if !item.isnull && !item.p.is_null() && item.len > 0 {
                        crate::f2::storage::build::hooks::sift_f2d_part_buf_append_try(
                            pbuf,
                            item.p.cast(),
                            item.len as u64,
                        )?;
                    }
                }
                Ok(())
            })();
            drop(_mcxt);
            res?;
        }
        let prev_km = &mut w.prev_km;
        let pbuf_data = w.prev_km_buf.data;
        for k in 0..ncols {
            let mut kv = last[k];
            if !kv.isnull && !kv.p.is_null() {
                kv.p = if kv.len > 0 { pbuf_data.add(off[k] as usize) } else { &EMPTY_BYTE };
            }
            prev_km[k] = kv;
        }
        w.has_prev_km = true;
        Ok(())
    }
}
pub(crate) fn sift_r3_stream_km_add(w: &mut StreamWriter<'_>, gcols: &[CColIn], cnt: c_int) -> Result<(), SiftError> {
    unsafe {
        if !w.has_km_spec || w.km_broken {
            return Ok(());
        }
        let ncols = w.km_spec.ncols as usize;
        let f = &*w.rel_info.cast::<sift_pg_table::types::CSiftF2Rel>();
        let key_cols = f.key_cols();
        let mut first = [<CKeyVal as FromZeros>::new_zeroed(); SIFT_KEY_COLS_MAX];
        let mut last = [<CKeyVal as FromZeros>::new_zeroed(); SIFT_KEY_COLS_MAX];
        for k in 0..ncols {
            let kc = usize::from(key_cols[k]);
            let c = &gcols[kc];
            for r in 0..cnt as usize {
                let has_tag = !c.tag.is_null() && *c.tag.add(r) != 0;
                let has_nan = c.kind == SIFT_CELL_F8 as i32
                    && (c.isnull.is_null() || !*c.isnull.add(r))
                    && (*c.f.add(r)).is_nan();
                if has_tag || has_nan {
                    w.km_broken = true;
                    return Ok(());
                }
            }
            first[k] = sift_f2_marks_cell_val(c, 0);
            last[k] = sift_f2_marks_cell_val(c, cnt - 1);
        }
        let spec_p = ptr::from_ref(&w.km_spec).cast();
        if sift_key_tuple_cmp(
            &*spec_p,
            sift_pg_base::guard::opt_slice(first.as_ptr().cast(), usize::from((*spec_p).ncols).min(SIFT_KEY_COLS_MAX)),
            sift_pg_base::guard::opt_slice(last.as_ptr().cast(), usize::from((*spec_p).ncols).min(SIFT_KEY_COLS_MAX)),
        ) > 0
            || (w.has_prev_km
                && sift_key_tuple_cmp(
                    &*spec_p,
                    sift_pg_base::guard::opt_slice(
                        w.prev_km.as_ptr().cast(),
                        usize::from((*spec_p).ncols).min(SIFT_KEY_COLS_MAX),
                    ),
                    sift_pg_base::guard::opt_slice(
                        first.as_ptr().cast(),
                        usize::from((*spec_p).ncols).min(SIFT_KEY_COLS_MAX),
                    ),
                ) > 0)
        {
            w.km_broken = true;
            return Ok(());
        }
        km_save_prev(w, &last)?;
        let rel = w.rel;
        if !rel.is_null() {
            let minor = sift_r3_saux_meta_minor(sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()))?;
            if minor >= u32::from(SIFT_F2_FMT_2_4) {
                let tcol = f.spec.time_cols[0] - 1;
                let kslice = &key_cols[..ncols];
                let width = kslice.iter().map(|&c| usize::from(c) + 1).max().unwrap_or(0).max(if tcol >= 0 {
                    tcol as usize + 1
                } else {
                    0
                });
                sift_f2_marks_add_granule_sub(
                    w.km_builder.as_mut(),
                    &*spec_p.cast(),
                    kslice,
                    tcol,
                    sift_pg_base::guard::opt_slice(gcols.as_ptr().cast(), width),
                    cnt,
                );
            }
        }
        sift_f2d_key_marks_add(w.km_builder.as_mut(), &first[..ncols], &last[..ncols]);
        Ok(())
    }
}
