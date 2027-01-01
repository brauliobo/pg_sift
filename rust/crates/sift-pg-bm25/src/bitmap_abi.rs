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
sift_pg_base::from_zeros!(SiftTermInfo, SiftCurLs);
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

use core::ffi::{CStr, c_int};
use core::ptr;
pub use sift_bm25::bitmap::blob::EfBlock;
pub use sift_bm25::bitmap_abi_types::{
    PACKED_TYPE, SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUPED, SIFT_LIST,
    SIFT_LIST_OB_MAX, SIFT_LIST_SLICE, SIFT_MAX_W, SIFT_OR_HEAP_MIN, SiftBm25, SiftEncOpts,
};
pub use sift_pg_base::abi::consts::SIFT_GROUP_SHIFT;
pub use sift_pg_base::abi::consts::SIFT_LIST_BLOCK;
pub use sift_pg_base::abi::shared_types::SiftSegEntry;
pub use sift_pg_core::bm25::simd::SIFT_GROUP_PAGES;
use sift_pg_core::bm25::simd::{SiftGrp, SiftKernels};
pub const SIFT_GRP_BYTES: usize = (SIFT_GROUP_PAGES as usize) * (SIFT_MAX_W as usize);
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GroupEntry {
    pub lo: u64,
    pub hi: u64,
    pub key: u32,
    pub base: u32,
    pub next: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCurGr {
    pub(super) blob: crate::posting::PostingSlice<u8>,
    pub(super) current: GroupEntry,
    pub(super) peek: GroupEntry,
    pub plen: u64,
    pub ng: u32,
    pub i: u32,
    pub total: u32,
    pub wide: bool,
}
/// C-ABI mirror of `sift_cur.ls` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCurLs {
    pub(super) tids: crate::posting::PostingSlice<u64>,
    pub(super) data: crate::posting::PostingSlice<u8>,
    pub(super) restarts: crate::posting::PostingSlice<[u8; 24]>,
    pub(super) post_off: u64,
    pub prev: u64,
    pub lim: u64,
    pub n: u32,
    pub i: u32,
    pub bi: u32,
    pub bn: u32,
    pub w: u32,
    pub ob: u32,
    pub cb: EfBlock,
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
    pub(super) kids: crate::cursor_ops::CursorSlots,
    pub(super) heap: crate::cursor_ops::CursorSlots,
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
    pub(super) buf: crate::cursor_ops::CursorScratch,
    pub(super) tf: crate::posting::PostingSlice<u8>,
    pub(super) ub: crate::posting::PostingSlice<u8>,
    pub(super) stream: crate::post_stream::StreamSlot,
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
pub(crate) unsafe fn ld32(p: *const u8) -> u32 {
    u32::from_le_bytes(unsafe { ptr::read_unaligned(p.cast::<[u8; 4]>()) })
}
#[inline]
pub(crate) unsafe fn get_varint_padded(mut p: *const u8) -> Result<(u64, *const u8), &'static CStr> {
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
        Err(c"varint longer than 56 bits")
    }
}
