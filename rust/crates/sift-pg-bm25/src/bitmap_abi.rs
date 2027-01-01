/// C-ABI mirror of `SiftTermInfo` in `src/bm25/dict/dict.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTermInfo {
    pub df: u32,
    pub ldf: u32,
    pub post_off: u64,
    pub post_len: u64,
    pub codec_len: u64,
    pub nnib: u32,
    pub pos_len: u64,
    pub inline_pos: *const u8,
    pub inline_keys: [u64; 2],
    pub inline_tf: [u8; 2],
    pub flags: u8,
    pub max_bound: u8,
    pub slot: i32,
}
sift_pg_base::from_zeros!(SiftTermInfo);
impl SiftTermInfo {
    pub(crate) fn range_bytes(&self) -> [u8; size_of::<Self>()] {
        let mut data = [0u8; size_of::<Self>()];
        macro_rules! field {
            ($name:ident) => {{
                let start = core::mem::offset_of!(Self, $name);
                let bytes = self.$name.to_ne_bytes();
                data[start..start + bytes.len()].copy_from_slice(&bytes);
            }};
        }
        field!(df);
        field!(ldf);
        field!(post_off);
        field!(post_len);
        field!(codec_len);
        field!(nnib);
        field!(pos_len);
        let keys = core::mem::offset_of!(Self, inline_keys);
        for (i, key) in self.inline_keys.iter().enumerate() {
            data[keys + i * 8..keys + (i + 1) * 8].copy_from_slice(&key.to_ne_bytes());
        }
        let tf = core::mem::offset_of!(Self, inline_tf);
        data[tf..tf + 2].copy_from_slice(&self.inline_tf);
        field!(flags);
        field!(max_bound);
        field!(slot);
        data
    }
    pub(crate) fn from_range_bytes(bytes: [u8; size_of::<Self>()]) -> Self {
        // SAFETY: the range record contains native integers and a null position pointer.
        unsafe { core::ptr::read_unaligned(bytes.as_ptr().cast()) }
    }
}

use core::ffi::{c_char, c_int};
use core::ptr;
pub use sift_bm25::bitmap_abi_types::{
    PACKED_TYPE, SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUPED, SIFT_LIST,
    SIFT_LIST_OB_MAX, SIFT_LIST_SLICE, SIFT_MAX_W, SIFT_OR_HEAP_MIN, SiftBm25, SiftEncOpts,
};
use sift_codec::kernels::bits_of;
pub use sift_pg_base::abi::consts::SIFT_GROUP_SHIFT;
pub use sift_pg_base::abi::consts::SIFT_LIST_BLOCK;
pub use sift_pg_base::abi::shared_types::SiftSegEntry;
pub use sift_pg_core::bm25::simd::SIFT_GROUP_PAGES;
use sift_pg_core::bm25::simd::{SiftGrp, SiftKernels};
pub const SIFT_GRP_BYTES: usize = (SIFT_GROUP_PAGES as usize) * (SIFT_MAX_W as usize);
pub const PACKED_W: [u8; 11] = [1, 2, 4, 8, 16, 24, 32, 40, 48, 56, 64];
/// C-ABI mirror of `ef_blk` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct EfBlk {
    pub x0: u64,
    pub u: u64,
    pub cnt: u32,
    pub l: u32,
    pub lows: *const u8,
    pub highs: *const u8,
    pub end: *const u8,
}
/// C-ABI mirror of `sift_cur.gr` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurGr {
    pub payload: *const u8,
    pub poff64: *const u8,
    pub key: *const u32,
    pub poff: *const u32,
    pub base: *const u32,
    pub plen: u64,
    pub ng: u32,
    pub i: u32,
    pub pi: u32,
    pub first: u32,
    pub total: u32,
    pub poff_is_64: u8,
    pub locate: Option<unsafe extern "C" fn(*mut SiftCur, u32, u32) -> u32>,
}
/// C-ABI mirror of `sift_cur.ls` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurLs {
    pub t: *const u64,
    pub p: *const u8,
    pub end: *const u8,
    pub prev: u64,
    pub lim: u64,
    pub n: u32,
    pub i: u32,
    pub bi: u32,
    pub bn: u32,
    pub w: u32,
    pub ob: u32,
    pub cb: EfBlk,
    pub cstart: u32,
    pub ck: u32,
    pub cw: u32,
    pub cpos: u64,
    pub blk: [u64; SIFT_LIST_BLOCK],
}
/// C-ABI mirror of `sift_cur.op` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurOp {
    pub kid: *mut *mut SiftCur,
    pub k: c_int,
    pub hp: *mut *mut SiftCur,
    pub hlen: c_int,
    pub heapified: u8,
    pub est: u64,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub union SiftCurPayload {
    pub gr: SiftCurGr,
    pub ls: SiftCurLs,
    pub op: SiftCurOp,
}
impl core::fmt::Debug for SiftCurPayload {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SiftCurPayload { .. }")
    }
}
/// C-ABI mirror of `struct sift_cur` in `src/bm25/query/query.h`.
#[repr(C)]
pub struct SiftCur {
    pub seek: Option<unsafe extern "C" fn(*mut SiftCur, u32) -> *const SiftGrp>,
    pub g: SiftGrp,
    pub state: c_int,
    pub cur_kind: u8,
    pub buf: *mut u8,
    pub tf: *const u8,
    pub ub: *const u8,
    pub blk: *const u8,
    pub group_read: Option<unsafe extern "C" fn(*mut SiftCur, u64, u32) -> *const u8>,
    pub group_peek: Option<unsafe extern "C" fn(*const SiftCur, u64, *mut u8)>,
    pub ub1: u32,
    pub u: SiftCurPayload,
}
impl core::fmt::Debug for SiftCur {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftCur")
            .field("state", &self.state)
            .field("cur_kind", &self.cur_kind)
            .field("g", &self.g)
            .finish()
    }
}
#[unsafe(no_mangle)]
pub static sift_k: core::sync::atomic::AtomicPtr<SiftKernels> =
    core::sync::atomic::AtomicPtr::new((&raw const sift_pg_core::bm25::simd::sift_kern_scalar).cast_mut());
#[inline]
pub(crate) fn active_kernels() -> &'static SiftKernels {
    unsafe { &*sift_k.load(core::sync::atomic::Ordering::Relaxed) }
}
#[inline]
pub(crate) const fn swar_pc64(mut x: u64) -> u32 {
    x -= (x >> 1) & 0x5555_5555_5555_5555;
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    (((x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F).wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32
}
#[inline]
pub(crate) const fn tid_blk(t: u64) -> u32 {
    (t >> 16) as u32
}
#[inline]
pub(crate) const fn tid_off(t: u64) -> u32 {
    (t & 0xffff) as u32
}
#[inline]
pub(crate) const fn tid_gid(t: u64) -> u32 {
    (t >> (16 + SIFT_GROUP_SHIFT)) as u32
}
#[inline]
pub(crate) const fn sift_tid(blk: u32, off: u32) -> u64 {
    ((blk as u64) << 16) | (off as u64)
}
#[inline]
pub(crate) const fn packed_w_of(ctype: u32) -> u32 {
    let idx = (ctype & 0x1f) as usize;
    if idx < PACKED_W.len() { PACKED_W[idx] as u32 } else { 0 }
}
#[inline]
pub(crate) const fn packed_bytes(n: u32, ob: u32) -> usize {
    33 + ((n as usize) * (ob as usize)).div_ceil(8) + (n as usize).div_ceil(8)
}
#[inline]
pub(crate) const fn ef_l(u: u64, cnt: u32) -> u32 {
    if u > cnt as u64 { bits_of(u / cnt as u64) - 1 } else { 0 }
}
#[inline]
pub(crate) const fn ef_lows(cnt: u32, l: u32) -> usize {
    ((cnt as usize) * (l as usize)).div_ceil(8)
}
#[inline]
pub(crate) const fn ef_highs(u: u64, cnt: u32, l: u32) -> usize {
    (cnt as u64 + ((u - 1) >> l)).div_ceil(8) as usize
}
#[inline]
pub(crate) const fn blk_cnt(n: u32, i: u32) -> u32 {
    let rem = n - i;
    if rem < SIFT_LIST_BLOCK as u32 { rem } else { SIFT_LIST_BLOCK as u32 }
}
#[inline]
pub(crate) const fn group_width_ok(w: u32) -> bool {
    w != 0 && ((w <= 8 && (w & (w - 1)) == 0) || (w <= SIFT_MAX_W && (w & 7) == 0))
}
#[inline]
pub(crate) unsafe fn ld32(p: *const u8) -> u32 {
    u32::from_le_bytes(unsafe { ptr::read_unaligned(p.cast::<[u8; 4]>()) })
}
#[inline]
pub(crate) unsafe fn ld64u(p: *const u8) -> u64 {
    u64::from_le_bytes(unsafe { ptr::read_unaligned(p.cast::<[u8; 8]>()) })
}
#[inline]
pub(crate) unsafe fn ld_upto8(p: *const u8, end: *const u8) -> u64 {
    unsafe {
        let rem = end.offset_from(p) as usize;
        if rem >= 8 {
            return ld64u(p);
        }
        let mut buf = [0u8; 8];
        if rem > 0 {
            sift_pg_base::guard::copy_opt(p, buf.as_mut_ptr(), rem);
        }
        u64::from_le_bytes(buf)
    }
}
#[inline]
pub(crate) unsafe fn sift_stn(p: *mut u8, w: u32, v: u64) {
    unsafe {
        match w {
            1 => *p = v as u8,
            2 => ptr::write_unaligned(p.cast::<[u8; 2]>(), (v as u16).to_le_bytes()),
            4 => ptr::write_unaligned(p.cast::<[u8; 4]>(), (v as u32).to_le_bytes()),
            _ => ptr::write_unaligned(p.cast::<[u8; 8]>(), v.to_le_bytes()),
        }
    }
}
#[inline]
pub(crate) unsafe fn get_varint_n(mut p: *const u8, end: *const u8) -> Option<(u64, *const u8)> {
    unsafe {
        let mut x = 0u64;
        for s in (0..56u32).step_by(7) {
            if p >= end {
                return None;
            }
            let b = *p;
            p = p.add(1);
            x |= u64::from(b & 0x7f) << s;
            if (b & 0x80) == 0 {
                return Some((x, p));
            }
        }
        None
    }
}
#[inline]
pub(crate) unsafe fn get_varint_padded(mut p: *const u8) -> Result<(u64, *const u8), *const c_char> {
    unsafe {
        let mut x = 0u64;
        for s in (0..56u32).step_by(7) {
            let b = *p;
            p = p.add(1);
            x |= u64::from(b & 0x7f) << s;
            if (b & 0x80) == 0 {
                return Ok((x, p));
            }
        }
        Err(c"varint longer than 56 bits".as_ptr())
    }
}
