use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::ffi::CSiftExtent;
const _: () = assert!(size_of::<CSiftExtent>() == 8);
const _: () = assert!(size_of::<CRelFileLocator>() == 12);
pub use crate::dml::store_ks::{CSiftChainRef, CSiftFreeExtent};
const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);
pub use sift_pg_base::abi::engine::CSiftSegEntry;
/// C-ABI `SiftMetaStamp` matching `include/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}
const _: () = assert!(size_of::<CSiftF1MetaStamp>() == 16);
/// C-ABI `SiftMetaReads` matching `include/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaReads {
    pub seg_gen: u64,
    pub paid: u64,
}
const _: () = assert!(size_of::<CSiftF1MetaReads>() == 16);
/// C-ABI `SiftMetaPageData` matching `include/core/f1/page.h` (704 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaPage {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub k1: f32,
    pub b: f32,
    pub analyzer_hash: u32,
    pub flags: u32,
    pub next_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub freelist_head: u32,
    pub high_water: u32,
    pub maint_requested_at: i64,
    pub maint_failed_at: i64,
    pub maint_errcode: u32,
    pub maint_errmsg: [u8; 192],
    pub analyzer_config: [u8; 128],
    pub _pad_scope: u32,
    pub scope_floor: [CSiftF1MetaStamp; 12],
    pub scope_paid: [u64; 4],
    pub reads: [CSiftF1MetaReads; 3],
    pub maint_ok_at: i64,
    pub last_shrink: i64,
    pub failures_total: u32,
    pub maint_ok_ms: u32,
    pub maint_ok_job: u16,
    pub shrink_blocked: u16,
    pub inserted: u32,
}
const _: () = assert!(size_of::<CSiftF1MetaPage>() == 704);
const _: () = assert!(offset_of!(CSiftF1MetaPage, format_minor) == 6);
const _: () = assert!(offset_of!(CSiftF1MetaPage, analyzer_hash) == 16);
const _: () = assert!(offset_of!(CSiftF1MetaPage, flags) == 20);
const _: () = assert!(offset_of!(CSiftF1MetaPage, scope_paid) == 592);
const _: () = assert!(offset_of!(CSiftF1MetaPage, last_shrink) == 680);
const _: () = assert!(offset_of!(CSiftF1MetaPage, shrink_blocked) == 698);
const _: () = assert!(offset_of!(CSiftF1MetaPage, inserted) == 700);
/// Fixed header of `SiftDirectoryData` (`include/core/f1/page.h`, 8 bytes; flexible `segs[]` follows).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1DirHeader {
    pub version: u32,
    pub nsegs: u16,
    pub reserved: u16,
}
const _: () = assert!(size_of::<CSiftF1DirHeader>() == 8);
const _: () = assert!(offset_of!(CSiftF1DirHeader, nsegs) == 4);
impl CSiftF1DirHeader {
    /// Returns the number of segment entries in `dir`.
    ///
    /// # Safety
    /// `dir` must point to a valid `SiftDirectoryData` page payload.
    #[inline]
    pub unsafe fn nsegs(dir: *const Self) -> u16 {
        // SAFETY: caller guarantees `dir` points to a valid directory header.
        unsafe { ptr::read_unaligned(&raw const (*dir).nsegs) }
    }
    /// Sets the number of segment entries in `dir`.
    ///
    /// # Safety
    /// `dir` must point to a valid, writable `SiftDirectoryData` page payload.
    #[inline]
    pub unsafe fn set_nsegs(dir: *mut Self, n: u16) {
        // SAFETY: caller guarantees `dir` points to a writable directory header.
        unsafe { ptr::write_unaligned(&raw mut (*dir).nsegs, n) };
    }
    /// Returns a mutable pointer to the flexible `segs[]` array following the directory header.
    ///
    /// # Safety
    /// `dir` must point to a valid `SiftDirectoryData` allocation.
    #[inline]
    pub unsafe fn segs_mut_ptr<T>(dir: *mut Self) -> *mut T {
        // SAFETY: `segs[]` begins immediately after the 8-byte header.
        unsafe { dir.add(1).cast::<T>() }
    }
}
/// Prefix of the internal write-target state mirroring `CSiftWriteTarget` in `sift-pg-runtime`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1WriteTarget {
    pub index: *mut sift_abi::HostRel,
    pub mode: c_int,
    pub bulk: *mut sift_abi::handles::BulkWriteState,
    pub bulk_pages: u16,
    pub bulk_taken: u16,
    pub bulk_active: u16,
    pub next: u32,
    pub have_meta: bool,
    pub _pad_meta: [u8; 3],
    pub meta: [u8; 704],
    pub spare: *mut CSiftExtent,
    pub nspare: c_int,
    pub maxspare: c_int,
    pub taken: *mut CSiftExtent,
    pub ntaken: c_int,
}
const _: () = assert!(offset_of!(CSiftF1WriteTarget, nspare) == 752);
const _: () = assert!(offset_of!(CSiftF1WriteTarget, ntaken) == 768);
/// C-ABI `SiftDirInner` matching `src/core/f1/dirchain/dirchain.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirInner {
    pub r: CSiftChainRef,
    pub leaf0: u32,
    pub _pad: u32,
}
const _: () = assert!(size_of::<CSiftDirInner>() == 72);
/// C-ABI `SiftDirChain` matching `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDirChain {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub _pad0: u32,
    pub inner: *mut CSiftDirInner,
    pub nleaves: u32,
    pub _pad1: u32,
    pub leaf: *mut CSiftChainRef,
    pub blocks: *mut u32,
    pub nblocks: i32,
    pub maxblocks: i32,
}
pub use crate::dml::store_ks::CSiftDirPart;
const _: () = assert!(size_of::<CSiftDirPart>() == 56);
