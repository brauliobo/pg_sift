//! Live C-ABI cutover replacing `src/col/f2/build/stream_aux.c`.

pub use sift_abi::format::SIFT_F2_FMT_2_4;
mod skip_ops;
use self::skip_ops::{skip_stream_ensure_gcap, stream_skip_add_impl};

pub mod point;
#[allow(unused_imports)]
pub use point::*;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_limit_get, sift_host_realloc};
use crate::f2_storage::key_enc::sift_key_tuple_cmp;
use crate::f2_storage::key_marks::sift_key_marks_add;
use crate::f2d_storage_ffi::abi::{CColIn, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::{
    CStringInfoData, sift_f2d_gran_part_buf_pad8, sift_f2d_gran_part_buf_reset,
    sift_f2d_gran_sb_spaces,
};
use crate::f2d_storage_ffi::marks_ffi::{
    CKeyVal, sift_f2_marks_add_granule_sub, sift_f2_marks_cell_val,
};
use crate::r3_f2_gp_ffi::granule_abi::{
    CR3DictEnc, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_BOOL,
    SIFT_CHINT_NUM64, SIFT_CHINT_UUID, SIFT_CHINT_VIEW, col_in_key_leaf, col_in_promo,
    sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_r3_part_buf_append,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::sb_append_raw;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::wire::shared_dict_code_impl;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{CBuildSharedCodecs, CF2Rel};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{sift_r3_rb_alloc, sift_r3_rb_repalloc_huge};
use crate::r3_f2_gp_ffi::{
    err_from_buf, invalid_err, maxalign_u64, scope_alloc, scope_free, status_from_eb,
};
use crate::sketches::{sift_sbbf_hash_bytes, sift_sbbf_hash_i64, sift_sbbf_insert};

pub use crate::f2::storage::abi::consts::SIFT_KEY_COLS_MAX;
pub use crate::f2::storage::abi::consts::SIFT_SKIP_NKINDS;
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
pub use crate::f2::storage::abi::consts::SIFT_AUX_SKIP_COMP_PERMILLE;
pub use crate::f2::storage::abi::consts::SIFT_TRIGRAM_SATURATE;
pub const SIFT_TRIGRAM_MAX_BLOCKS: u32 = 512;
pub const SIFT_SBBF_BPK: u32 = 10;
pub const SIFT_SBBF_BPK_LEAN: u32 = 8;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_SBBF_BLOCK_BYTES;
pub use crate::f2::storage::abi::consts::SKIP_TAB_N;
pub const SIFT_POINT_MAX_COLS: usize = 8;
pub use crate::f2::storage::abi::consts::SIFT_POINT_MAX_COMP;
pub const SIFT_POINT_NO_LEAF: u16 = 65535;
pub use crate::f2::storage::abi::consts::SIFT_POINT_MIN_ROWS;
pub use crate::f2::storage::abi::consts::SIFT_POINT_ROW_BITS;
pub const SIFT_POINT_MAGIC: u32 = 1_146_375_760;
pub const SIFT_POINT_VERSION: u16 = 2;
pub use crate::f2::storage::abi::consts::SIFT_PK_INT64;
pub use crate::f2::storage::abi::consts::SIFT_PK_TEXT;
pub use crate::f2::storage::abi::consts::SIFT_PK_UUID16;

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

/// Byte-offset accessor wrapper over `SiftPartStreamWriter` (3712 bytes).
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct CStreamWriterPtr(pub *mut u8);

impl CStreamWriterPtr {
    #[inline]
    unsafe fn field<T>(&self, off: usize) -> *mut T {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.0.add(off).cast::<T>() }
    }
    #[inline]
    unsafe fn rel(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(8) }
    }
    #[inline]
    unsafe fn f(&self) -> &CF2Rel {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &**self.field::<*const CF2Rel>(16) }
    }
    #[inline]
    unsafe fn shared(&self) -> *const CBuildSharedCodecs {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(56) }
    }
    #[inline]
    unsafe fn cx(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(64) }
    }
    #[inline]
    unsafe fn gdata_bytes(&self) -> u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(416) }
    }
    #[inline]
    unsafe fn ngranules(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(472) }
    }
    #[inline]
    unsafe fn gcap(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(476) }
    }
    #[inline]
    unsafe fn total_rows(&self) -> u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(480) }
    }
    #[inline]
    unsafe fn km_spec_ptr(&self) -> *const u8 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(736) }
    }
    #[inline]
    unsafe fn km_ncols(&self) -> usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field::<u8>(736) as usize }
    }
    #[inline]
    unsafe fn has_km_spec(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(754) }
    }
    #[inline]
    unsafe fn km_builder(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(760) }
    }
    #[inline]
    unsafe fn km_broken<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(768) }
    }
    #[inline]
    unsafe fn has_prev_km<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(769) }
    }
    #[inline]
    unsafe fn prev_km(&self) -> *mut CKeyVal {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(776) }
    }
    #[inline]
    unsafe fn prev_km_buf<'a>(self) -> &'a mut CPartBuf {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1096) }
    }
    #[inline]
    unsafe fn want_skip(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1120) }
    }
    #[inline]
    unsafe fn has_explicit_skip(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1121) }
    }
    #[inline]
    unsafe fn skip_tab(&self) -> *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1128) }
    }
    #[inline]
    unsafe fn skip_tab_gen(&self) -> *mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1136) }
    }
    #[inline]
    unsafe fn skip_gen<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1144) }
    }
    #[inline]
    unsafe fn skip_tri_tab(&self) -> *mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1152) }
    }
    #[inline]
    unsafe fn skip_tris(&self) -> *mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1160) }
    }
    #[inline]
    unsafe fn skip_streams<'a>(self) -> &'a mut *mut CSkipStreamCol {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1168) }
    }
    #[inline]
    unsafe fn nskip_streams<'a>(self) -> &'a mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1176) }
    }
    #[inline]
    unsafe fn skip_cap<'a>(self) -> &'a mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1180) }
    }
    #[inline]
    unsafe fn skip_sidx(&self) -> *mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1184) }
    }
    #[inline]
    unsafe fn skip_filter_bytes<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1192) }
    }
    #[inline]
    unsafe fn skip_explicit_bytes<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1200) }
    }
    #[inline]
    unsafe fn want_point(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1208) }
    }
    #[inline]
    unsafe fn point_inited<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1209) }
    }
    #[inline]
    unsafe fn pt_cols(&self) -> *mut CPointStreamCol {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.field(1216) }
    }
    #[inline]
    unsafe fn npt_cols<'a>(self) -> &'a mut c_int {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1472) }
    }
    #[inline]
    unsafe fn pt_mem_used<'a>(self) -> &'a mut usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.field(1480) }
    }
    #[inline]
    unsafe fn pt_mem_cap(&self) -> usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.field(1488) }
    }
}

#[inline]
pub unsafe fn sift_r3_saux_meta_minor(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut m = 0u16;
    let st = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::sift_r3_pf_meta_minor_try(rel, &mut m, err)
    };
    if st == SiftStatus::Ok {
        unsafe { *out = u32::from(m) };
    }
    st
}

#[inline]
pub unsafe fn sift_r3_saux_part_buf_reserve(
    b: *mut CPartBuf,
    extra: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
                crate::f2d_storage_ffi::abi::sift_f2d_repalloc_huge(
                    buf.data.cast(),
                    new_cap as usize,
                    err,
                )
            } else {
                crate::f2d_storage_ffi::abi::sift_f2d_alloc_huge(
                    core::ptr::null_mut(),
                    new_cap as usize,
                    false,
                    err,
                )
            };
            if p.is_null() {
                return status_from_eb(&*err, SiftStatus::ErrOom);
            }
            buf.data = p.cast();
            buf.cap = new_cap;
        }
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_r3_saux_part_buf_free(b: *mut CPartBuf) {
    unsafe {
        if !(*b).data.is_null() {
            crate::c_host::sift_host_free((*b).data.cast());
        }
        *b = CPartBuf {
            data: core::ptr::null_mut(),
            len: 0,
            cap: 0,
        };
    }
}

#[inline]
pub unsafe fn sift_r3_saux_skip_budget(aux: *const c_void) -> u64 {
    unsafe { crate::f2_storage::aux_budget::sift_aux_skip_budget(aux.cast()) }
}

#[inline]
pub unsafe fn sift_r3_saux_skip_caps(
    budget: u64,
    off_max: u64,
    auto_cap: *mut u64,
    exp_cap: *mut u64,
) {
    let agg_cap = off_max.min(SIFT_AUX_SKIP_AGG_CAP);
    let ac = budget.min(agg_cap);
    let ec = budget.max(SIFT_AUX_EXPLICIT_SKIP_CAP).min(agg_cap).max(ac);
    unsafe {
        *auto_cap = ac;
        *exp_cap = ec;
    }
}

#[inline]
pub unsafe fn sift_r3_saux_skip_write_section(
    out: *mut CPartBuf,
    h: *const CSkipIndexHeader,
    desc: *const CSkipColDesc,
    nslots: c_int,
    kept: c_int,
    body: *mut CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let shift = ((nslots - kept) as u32) * (core::mem::size_of::<CSkipColDesc>() as u32);
    unsafe {
        let dmut = desc.cast_mut();
        for i in 0..kept.max(0) as usize {
            (*dmut.add(i)).meta_off -= shift;
            (*dmut.add(i)).data_off -= shift;
        }
        let hmut = h.cast_mut();
        (*hmut).nentries = kept as u32;
        let append = |src: *const u8, n: u64| -> SiftStatus {
            if n == 0 {
                return SiftStatus::Ok;
            }
            let st = sift_r3_saux_part_buf_reserve(out, n, err);
            if st != SiftStatus::Ok {
                return st;
            }
            core::ptr::copy_nonoverlapping(src, (*out).data.add((*out).len as usize), n as usize);
            (*out).len += n;
            SiftStatus::Ok
        };
        let st = append(h.cast(), core::mem::size_of::<CSkipIndexHeader>() as u64);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = append(
            desc.cast(),
            (kept.max(0) as u64) * (core::mem::size_of::<CSkipColDesc>() as u64),
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let st = append((*body).data.cast(), (*body).len);
        sift_r3_saux_part_buf_free(body);
        st
    }
}

#[inline]
pub unsafe fn sift_r3_saux_point_col_bytes(n: u32) -> u64 {
    crate::f2d_storage_ffi::point_dir_ffi::sift_point_col_bytes(n)
}

#[inline]
pub unsafe fn sift_r3_saux_point_dir_fits(
    spent: u64,
    cost: u64,
    part_bytes: u64,
    out_len: c_int,
) -> bool {
    crate::f2d_storage_ffi::point_dir_ffi::sift_point_dir_fits(spent, cost, part_bytes, out_len)
}

#[inline]
pub unsafe fn sift_r3_saux_point_col_put(
    hashes: *mut u64,
    refs: *mut u32,
    n: u32,
    out: *mut CStringInfoData,
    col: *mut CPointCol,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::point_dir_ffi::sift_point_col_put(
            hashes,
            refs,
            n,
            out.cast(),
            col.cast(),
        );
    }
    SiftStatus::Ok
}

const _: () = assert!(core::mem::size_of::<CKeyVal>() == 40);

#[inline]
fn f2rel_key_cols(f: &CF2Rel) -> *const u16 {
    // `key_cols` is an inline `uint16[8]` array at offset 32 inside `SiftF2Rel`.
    // SAFETY: `f` points to a valid `SiftF2Rel` (312 bytes) with `key_cols` at offset 32.
    unsafe { (f as *const CF2Rel).cast::<u8>().add(32).cast::<u16>() }
}

#[inline]
fn sbbf_nblocks(nd: u32, bpk: u32) -> u32 {
    let bits = (nd as u64).max(1) * (bpk as u64);
    let nb = bits.div_ceil(256);
    (nb as u32).max(1)
}

#[inline]
fn skip_hash_trigram(t: u32) -> u64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_sbbf_hash_i64(t as i64) }
}

static EMPTY_BYTE: u8 = 0;

fn km_save_prev(
    w: &CStreamWriterPtr,
    last: &[CKeyVal; SIFT_KEY_COLS_MAX],
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ncols = unsafe { w.km_ncols() };
    let mut off = [0u64; SIFT_KEY_COLS_MAX];
    let mut total = 0u64;
    for k in 0..ncols {
        if !last[k].isnull && !last[k].p.is_null() && last[k].len > 0 {
            off[k] = total;
            total += last[k].len as u64;
        }
    }
    if total > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cx = unsafe { w.cx() };
        let old = if !cx.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_switch(cx) }
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_mcxt_current() }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pbuf = unsafe { w.prev_km_buf() };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2d_gran_part_buf_reset(pbuf) };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_saux_part_buf_reserve(pbuf, total, &mut eb) };
        let res: Result<(), SiftError> = if st != SiftStatus::Ok {
            Err(err_from_buf(st, &eb))
        } else {
            let mut r = Ok(());
            for item in last.iter().take(ncols) {
                if !item.isnull && !item.p.is_null() && item.len > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let st2 = unsafe {
                        sift_r3_part_buf_append(pbuf, item.p.cast(), item.len as u64, &mut eb)
                    };
                    if st2 != SiftStatus::Ok {
                        r = Err(err_from_buf(st2, &eb));
                        break;
                    }
                }
            }
            r
        };
        if !cx.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let _ = sift_r3_mcxt_switch(old);
            }
        }
        res?;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prev_km = unsafe { w.prev_km() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pbuf_data = unsafe { w.prev_km_buf().data };
    for k in 0..ncols {
        let mut kv = last[k];
        if !kv.isnull && !kv.p.is_null() {
            kv.p = if kv.len > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { pbuf_data.add(off[k] as usize) }
            } else {
                &EMPTY_BYTE
            };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *prev_km.add(k) = kv };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *w.has_prev_km() = true };
    Ok(())
}

fn stream_km_add_impl(
    w: &CStreamWriterPtr,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.has_km_spec() } || unsafe { *w.km_broken() } {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ncols = unsafe { w.km_ncols() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let f = unsafe { w.f() };
    let key_cols = f2rel_key_cols(f);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut first = [unsafe { core::mem::zeroed::<CKeyVal>() }; SIFT_KEY_COLS_MAX];
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut last = [unsafe { core::mem::zeroed::<CKeyVal>() }; SIFT_KEY_COLS_MAX];
    for k in 0..ncols {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let kc = unsafe { *key_cols.add(k) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { &*gcols.add(kc) };
        for r in 0..cnt as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let has_tag = !c.tag.is_null() && unsafe { *c.tag.add(r) } != 0;
            let has_nan = c.kind == SIFT_CELL_F8 as i32
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && (c.isnull.is_null() || !unsafe { *c.isnull.add(r) })
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && unsafe { *c.f.add(r) }.is_nan();
            if has_tag || has_nan {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *w.km_broken() = true };
                return Ok(());
            }
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        first[k] = unsafe { sift_f2_marks_cell_val((c as *const CColIn).cast(), 0) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        last[k] = unsafe { sift_f2_marks_cell_val((c as *const CColIn).cast(), cnt - 1) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let spec_p = unsafe { w.km_spec_ptr().cast() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_key_tuple_cmp(spec_p, first.as_ptr().cast(), last.as_ptr().cast()) } > 0
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        || (unsafe { *w.has_prev_km() }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_key_tuple_cmp(spec_p, w.prev_km().cast(), first.as_ptr().cast()) } > 0)
    {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *w.km_broken() = true };
        return Ok(());
    }
    km_save_prev(w, &last)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rel = unsafe { w.rel() };
    if !rel.is_null() {
        let mut minor = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_saux_meta_minor(rel, &mut minor, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if minor >= u32::from(SIFT_F2_FMT_2_4) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_f2_marks_add_granule_sub(
                    w.km_builder(),
                    spec_p.cast(),
                    key_cols,
                    f.spec.time_cols[0] - 1,
                    gcols.cast(),
                    cnt,
                );
            }
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_key_marks_add(
            w.km_builder().cast(),
            first.as_ptr().cast(),
            last.as_ptr().cast(),
        )
    };
    Ok(())
}
