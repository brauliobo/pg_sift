pub mod batch;
pub mod capture;
pub mod draft;
pub mod gc;
pub mod log;
pub mod ops;
pub mod resolve;
pub mod root_cache;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::xform_wire::{RootParseErr, XformEvCache, parse_root_bytes_layout};
sift_pg_base::pg_backend_local! {
    static EV_CACHE: RefCell<XformEvCache> = const { RefCell::new(XformEvCache::new()) };
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformOutEntry {
    pub out_gen: u64,
    pub dir_idx: u32,
    pub dst_idx: u32,
}
const _: () = assert!(size_of::<CSiftTransformOutEntry>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformRoot {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub next_seq: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub by_output_blk: u32,
    pub by_sequence_blk: u32,
    pub directory_gen: u64,
}
const _: () = assert!(size_of::<CSiftTransformRoot>() == 48);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformDirHdr {
    pub ndir: u32,
    pub nout_idx: u32,
    pub retired_seq: u64,
}
const _: () = assert!(size_of::<CSiftTransformDirHdr>() == 16);
/// C-ABI mirror of `SiftTransformRootView` (`src/col/f2/journal.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformRootView {
    pub root: CSiftTransformRoot,
    pub dir_hdr: CSiftTransformDirHdr,
    pub dir: *const crate::storage::compact::xform::root_cache::CSiftTransformDirEntry,
    pub out_idx: *const CSiftTransformOutEntry,
    pub backing: *mut c_void,
    pub cache_pin: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftTransformRootView);
const _: () = assert!(size_of::<CSiftTransformRootView>() == 96);
/// C-ABI mirror of `SiftTransformDraft` (`src/col/f2/journal.h`).
pub use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
const _: () = assert!(size_of::<CSiftTransformDraft>() == 144);
pub(crate) unsafe fn sift_rs_xform_parse_root(
    raw: *mut u8,
    len: u64,
) -> Result<CSiftTransformRootView, RootParseErr> {
    unsafe {
        let layout = parse_root_bytes_layout(opt_slice(raw, len as usize))?;
        Ok(CSiftTransformRootView {
            root: raw.cast::<CSiftTransformRoot>().read_unaligned(),
            dir_hdr: raw
                .add(size_of::<CSiftTransformRoot>())
                .cast::<CSiftTransformDirHdr>()
                .read_unaligned(),
            dir: if layout.ndir > 0 {
                raw.add(layout.dir_off).cast()
            } else {
                ptr::null()
            },
            out_idx: if layout.nout_idx > 0 {
                raw.add(layout.out_idx_off).cast()
            } else {
                ptr::null()
            },
            backing: raw.cast(),
            cache_pin: ptr::null_mut(),
        })
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParShareSlice {
    pub input_idx: u32,
    pub count: u32,
    pub off: u64,
    pub lo: u32,
    pub hi: u32,
}
