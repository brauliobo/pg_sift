pub mod batch;
pub mod capture;
pub mod draft;
pub mod gc;
pub mod log;
pub mod ops;
pub mod resolve;
pub mod root_cache;
use crate::guard::{opt_slice, opt_slice_mut};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::xform_wire::{
    RootParseErr, XformEvCache, compact_par_share_slices, parse_root_bytes_layout,
};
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
    out_view: *mut CSiftTransformRootView,
    rc_out: *mut c_int,
    ver_out: *mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let bytes = opt_slice(raw.cast_const(), len as usize);
            let (rc, ver) = match parse_root_bytes_layout(bytes) {
                Ok(l) => {
                    {
                        let v = &mut *out_view;
                        ptr::copy_nonoverlapping(
                            raw.cast::<CSiftTransformRoot>(),
                            &mut v.root as *mut CSiftTransformRoot,
                            1,
                        );
                        ptr::copy_nonoverlapping(
                            raw.add(size_of::<CSiftTransformRoot>())
                                .cast::<CSiftTransformDirHdr>(),
                            &mut v.dir_hdr as *mut CSiftTransformDirHdr,
                            1,
                        );
                        v.dir = if l.ndir > 0 {
                            raw.add(l.dir_off).cast()
                        } else {
                            ptr::null()
                        };
                        v.out_idx = if l.nout_idx > 0 {
                            raw.add(l.out_idx_off).cast()
                        } else {
                            ptr::null()
                        };
                        v.backing = raw.cast();
                        v.cache_pin = ptr::null_mut();
                    }
                    (0, 0)
                }
                Err(RootParseErr::NotRoot) => (1, 0),
                Err(RootParseErr::UnsupportedVersion(v)) => (2, v),
                Err(RootParseErr::Truncated) => (3, 0),
                Err(RootParseErr::InvalidLength) => (4, 0),
            };
            rc_out.write(rc);
            ver_out.write(ver);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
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
pub(crate) struct SiftRsCompactParShareArgs<'a0> {
    pub(crate) granule_counts: *const u32,
    pub(crate) nin: c_int,
    pub(crate) total: u64,
    pub(crate) s: u32,
    pub(crate) nshares: u32,
    pub(crate) out_slices: *mut CParShareSlice,
    pub(crate) n_out: *mut c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_compact_par_share(
    SiftRsCompactParShareArgs {
        granule_counts,
        nin,
        total,
        s,
        nshares,
        out_slices,
        n_out,
        err,
    }: SiftRsCompactParShareArgs<'_>,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let n = nin.max(0) as usize;
            let counts = opt_slice(granule_counts, n);
            let slices = compact_par_share_slices(counts, total, s, nshares);
            let dst = opt_slice_mut(out_slices, n);
            for (i, sl) in slices.iter().enumerate() {
                dst[i] = CParShareSlice {
                    input_idx: sl.input_idx,
                    count: sl.count,
                    off: sl.off,
                    lo: sl.lo,
                    hi: sl.hi,
                };
            }
            n_out.write(slices.len() as i32);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
