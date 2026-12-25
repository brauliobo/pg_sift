//! Thin C-ABI shims bridging `src/col/f2/compact/{transform_log.c, transform_root_cache.c, compact.c}`
//! to `#![forbid(unsafe_code)]` `sift-f2-compact::xform_wire`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::xform_wire::{
    OutIdxEntry, RootParseErr, XformEvCache, compact_par_share_slices, find_output_entry,
    parse_root_bytes_layout,
};

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

thread_local! {
    static EV_CACHE: RefCell<XformEvCache> = const { RefCell::new(XformEvCache::new()) };
}

/// C-ABI mirror of `SiftTransformOutEntry` (`src/col/f2/compact/transform_log.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformOutEntry {
    pub out_gen: u64,
    pub dir_idx: u32,
    pub dst_idx: u32,
}

const _: () = assert!(size_of::<CSiftTransformOutEntry>() == 16);

/// C-ABI mirror of `SiftTransformRoot` (`src/col/f2/compact/transform_log.h`, 48 bytes).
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

/// C-ABI mirror of `SiftTransformDirHdr` (`src/col/f2/compact/transform_log.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformDirHdr {
    pub ndir: u32,
    pub nout_idx: u32,
    pub retired_seq: u64,
}

const _: () = assert!(size_of::<CSiftTransformDirHdr>() == 16);

/// C-ABI mirror of `SiftTransformRootView` (`src/col/f2/compact/transform_log.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformRootView {
    pub root: CSiftTransformRoot,
    pub dir_hdr: CSiftTransformDirHdr,
    pub dir: *const c_void,
    pub out_idx: *const CSiftTransformOutEntry,
    pub backing: *mut c_void,
    pub cache_pin: *mut c_void,
}

const _: () = assert!(size_of::<CSiftTransformRootView>() == 96);

/// C-ABI mirror of `SiftTransformDraft` (`src/col/f2/compact/transform_log.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformDraft {
    pub populated: bool,
    pub inline_ok: bool,
    pub embedded: bool,
    pub _pad0: [u8; 5],
    pub part_id: u64,
    pub flags: u16,
    pub _pad1: u16,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncol_digests: u32,
    pub ncorrections: u32,
    pub nfolded_del: u32,
    pub nfolded_upd: u32,
    pub fold_overflow: bool,
    pub _pad2: [u8; 3],
    pub srcs: *const u8,
    pub outs: *const u8,
    pub runs: *const u8,
    pub states: *const u8,
    pub dicts: *const u8,
    pub codes: *const u8,
    pub col_digests: *const u8,
    pub corrs: *const u8,
    pub corr_payload: *const u8,
    pub corr_payload_bytes: u32,
    pub _pad3: u32,
}

const _: () = assert!(size_of::<CSiftTransformDraft>() == 144);

#[inline]
fn to_out_rs(e: &CSiftTransformOutEntry) -> OutIdxEntry {
    OutIdxEntry {
        out_gen: e.out_gen,
        dir_idx: e.dir_idx,
        dst_idx: e.dst_idx,
    }
}

/// Validates and parses `SiftTransformRoot` into `out_view` (`sift_transform_parse_root_bytes`).
/// `rc_out`: 0 = ok, 1 = not root, 2 = unsupported version (`ver_out` set), 3 = truncated, 4 = invalid len.
///
/// # Safety
/// `raw` holds `len` readable bytes; `out_view`, `rc_out`, `ver_out`, `err` valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_xform_parse_root(
    raw: *mut u8,
    len: u64,
    out_view: *mut CSiftTransformRootView,
    rc_out: *mut c_int,
    ver_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `raw` holds `len` bytes.
        let bytes = unsafe { opt_slice(raw.cast_const(), len as usize) };
        let (rc, ver) = match parse_root_bytes_layout(bytes) {
            Ok(l) => {
                // SAFETY: `out_view` is writable and offsets are verified within `raw[..len]`.
                unsafe {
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
        // SAFETY: out pointers are writable.
        unsafe {
            rc_out.write(rc);
            ver_out.write(ver);
        }
        Ok(())
    })
}

/// Binary-searches `out_idx[0..n)` for `out_gen` (`sift_transform_find_output`).
///
/// # Safety
/// `out_idx` holds `n` sorted entries; `dir_out` and `err` valid; `dst_out` nullable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_xform_find_output(
    out_idx: *const CSiftTransformOutEntry,
    n: u32,
    out_gen: u64,
    dir_out: *mut c_int,
    dst_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_idx` holds `n` valid entries.
        let entries: Vec<OutIdxEntry> = unsafe { opt_slice(out_idx, n as usize) }
            .iter()
            .map(to_out_rs)
            .collect();
        match find_output_entry(&entries, out_gen) {
            Some((dir_idx, dst_idx)) => {
                // SAFETY: `dir_out` is writable; `dst_out` is nullable.
                unsafe {
                    dir_out.write(dir_idx as c_int);
                    if !dst_out.is_null() {
                        dst_out.write(dst_idx);
                    }
                }
            }
            None => {
                // SAFETY: `dir_out` is writable.
                unsafe { dir_out.write(-1) };
            }
        }
        Ok(())
    })
}

/// C-ABI descriptor for one parallel share slice (`share_of` in `par.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParShareSlice {
    pub input_idx: u32,
    pub count: u32,
    pub off: u64,
    pub lo: u32,
    pub hi: u32,
}

/// Partitions `granule_counts[0..nin)` into slices for parallel share `s` of `nshares`.
///
/// # Safety
/// `granule_counts` and `out_slices` hold `nin` elements; `n_out` and `err` valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_compact_par_share(
    granule_counts: *const u32,
    nin: c_int,
    total: u64,
    s: u32,
    nshares: u32,
    out_slices: *mut CParShareSlice,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nin.max(0) as usize;
        // SAFETY: `granule_counts` holds `n` readable elements.
        let counts = unsafe { opt_slice(granule_counts, n) };
        let slices = compact_par_share_slices(counts, total, s, nshares);
        // SAFETY: `out_slices` holds at least `n >= slices.len()` writable elements.
        let dst = unsafe { opt_slice_mut(out_slices, n) };
        for (i, sl) in slices.iter().enumerate() {
            dst[i] = CParShareSlice {
                input_idx: sl.input_idx,
                count: sl.count,
                off: sl.off,
                lo: sl.lo,
                hi: sl.hi,
            };
        }
        // SAFETY: `n_out` is writable.
        unsafe { n_out.write(slices.len() as c_int) };
        Ok(())
    })
}
