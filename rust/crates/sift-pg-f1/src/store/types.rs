use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::ffi::CSiftExtent;
const _: () = assert!(size_of::<CSiftExtent>() == 8);
const _: () = assert!(size_of::<CRelFileLocator>() == 12);
pub use crate::dml::store_ks::CSiftFreeExtent;
pub use sift_f1_store::dirchain::{ChainRef, DirInner};
const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);
pub use sift_f1_store::store_abi_types::{CSiftF1MetaPage, CSiftF1MetaReads, CSiftF1MetaStamp};
pub use sift_pg_base::abi::engine::CSiftSegEntry;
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
    pub(crate) fn entries(&self) -> &[crate::bm25::SiftSegEntry] {
        unsafe { crate::guard::opt_slice(ptr::from_ref(self).add(1).cast(), usize::from(self.nsegs)) }
    }
    pub(crate) fn entries_mut(&mut self) -> &mut [crate::bm25::SiftSegEntry] {
        unsafe { crate::guard::opt_slice_mut(ptr::from_mut(self).add(1).cast(), usize::from(self.nsegs)) }
    }

    pub(crate) unsafe fn append(&mut self, kept: usize, new: &[crate::bm25::SiftSegEntry]) {
        let count = kept + new.len();
        unsafe {
            sift_pg_base::guard::write_slice(
                ptr::from_mut(self).add(1).cast::<crate::bm25::SiftSegEntry>().add(kept),
                new,
            )
        };
        self.nsegs = count as u16;
    }
}
/// Prefix of the internal write-target state mirroring `CSiftWriteTarget` in `sift-pg-runtime`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1WriteTarget {
    pub(super) index: Option<NonNull<sift_abi::HostRel>>,
    pub mode: c_int,
    pub(super) bulk: Option<NonNull<sift_pg_base::sys::pg::BulkWriteState>>,
    pub bulk_pages: u16,
    pub bulk_taken: u16,
    pub bulk_active: u16,
    pub next: u32,
    pub have_meta: bool,
    pub _pad_meta: [u8; 3],
    pub meta: [u8; 704],
    pub(super) spare: Option<NonNull<CSiftExtent>>,
    pub nspare: c_int,
    pub maxspare: c_int,
    pub(super) taken: Option<NonNull<CSiftExtent>>,
    pub ntaken: c_int,
}
const _: () = assert!(offset_of!(CSiftF1WriteTarget, nspare) == 752);
const _: () = assert!(offset_of!(CSiftF1WriteTarget, ntaken) == 768);
/// C-ABI `SiftDirChain` matching `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDirChain {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub _pad0: u32,
    pub(super) inner: Option<NonNull<DirInner>>,
    pub nleaves: u32,
    pub _pad1: u32,
    pub(super) leaf: Option<NonNull<ChainRef>>,
    pub(super) blocks: Option<NonNull<u32>>,
    pub nblocks: i32,
    pub maxblocks: i32,
}
pub use crate::dml::store_ks::CSiftDirPart;
const _: () = assert!(size_of::<CSiftDirPart>() == 56);
