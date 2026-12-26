//! Types the table code shares with the f2 layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use crate::types::CPartHeaderData;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Bound` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2F2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

#[cfg(feature = "host-pg")]
impl crate::types::CSiftF2F2Bound {
    #[inline]
    pub const fn to_frontier(self) -> sift_f2_agg::scan::FrontierBound {
        sift_f2_agg::scan::FrontierBound {
            active: self.active,
            desc: self.desc,
            nulls_first: self.nulls_first,
            ties: self.ties,
            worst_null: self.worst_null,
            value: self.value,
        }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColView {
    pub kind: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const sift_pg_base::abi::sift_types::SiftGranuleDict,
}

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftLikeNeedle;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPredSet` (`src/col/f2/pred/pred.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPredSet {
    pub cx: *mut HostMemCtx,
    pub remaining: *mut usize,
    pub sorted: bool,
    pub built: bool,
    pub has_nan: bool,
    pub needle_built: bool,
    pub mask: u32,
    pub ivals: *mut i64,
    pub nivals: u32,
    pub slots: *mut u32,
    pub iin: *mut crate::types::SiftIinSet,
    pub needle: crate::types::CSiftLikeNeedle,
}

#[cfg(feature = "host-pg")]
/// Opaque C struct `SiftIinSet` (`src/col/f2/pred/ext.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftIinSet {
    pub has_high: bool,
    pub n: u32,
    pub ptr: *mut *const u8,
    pub len: *mut u32,
    pub min_len: u32,
    pub max_len: u32,
    pub len_mask: u64,
    pub has_long: bool,
    pub nslots: u32,
    pub slots: *mut u32,
}

pub const SIFT_PARTENTRY_TAIL_BACKED: u32 = 0x100;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPart` (`src/col/f2/part/format.h`, 264 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPart {
    pub hdr: CPartHeaderData,
    pub _mid0: [u8; 16],
    pub extents: *mut c_void,
    pub _mid1: [u8; 8],
    pub header_blk: u32,
    pub _pad0: u32,
    pub extlist_pages: *mut u32,
    pub nextlist_pages: c_int,
    pub _mid2: [u8; 16],
    pub is_packed: bool,
    pub _pad1: [u8; 3],
    pub remote: *mut c_void,
    pub _tail: [u8; 80],
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPart>() == 264);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, extents) == 120);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, header_blk) == 136);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, extlist_pages) == 144);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, nextlist_pages) == 152);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, is_packed) == 172);

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::offset_of!(crate::types::CPart, remote) == 176);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::SIFT_PREAGG_MAX_RLEAVES;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::SiftPreaggDecl;
