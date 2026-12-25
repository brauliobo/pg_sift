//! C-ABI adapter for `sift_f2_scope_store::scope_open` over the primitives of
//! `src/col/f2/scope/open.c`.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::build_scope_alg::ScopeOpenMasks;
use sift_f2_scope_store::scope_open::{
    MaskInputs, NamedParts, Need, OpenRequest, Opened, ScopeOpenHost, Stale, SummaryDsets,
    open_scope,
};
use sift_host::SiftError;

use super::over_core::CSiftMeasMask;
use super::status_to_err;
use crate::ffi_guard;

const ROLLUPS_CAP: usize = 4;
const DIMS_CAP: usize = 8;

const SERVED: u8 = 0;
const REFUSED: u8 = 1;
const RETRY: u8 = 2;
const STALE_SCHEMA: u8 = 3;
const STALE_REPLACED: u8 = 4;
const STALE_NULL_FILTER: u8 = 5;

/// Exact C ABI mirror of `F2bOpenRequest`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COpenRequest {
    pub measures: CSiftMeasMask,
    pub dim_mask: u32,
    pub nkeys: u32,
    pub live: bool,
    pub distinct: bool,
    pub complete_maps: bool,
    pub dim_bins: bool,
    pub retried: bool,
}

/// Exact C ABI mirror of `F2bOpenResult`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COpenResult {
    pub why: *const c_char,
    pub missing: u64,
    pub state: u8,
}

/// Exact C ABI mirror of `F2bOpenDsets`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct COpenDsets {
    pub declared: u32,
    pub present: bool,
    pub filtered: bool,
}

/// Exact C ABI mirror of `F2bOpenMaskInputs`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COpenMaskInputs {
    pub path_meas: CSiftMeasMask,
    pub list_slots: CSiftMeasMask,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub base_bins: CSiftMeasMask,
    pub base_measures: u32,
    pub has_base_bins: u8,
    pub nrollups: u8,
    pub rollup_nd: [u8; ROLLUPS_CAP],
    pub rollup_dims: [[u8; DIMS_CAP]; ROLLUPS_CAP],
}

/// Exact C ABI mirror of `F2bOpenNeed`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COpenNeed {
    pub meas: CSiftMeasMask,
    pub map: CSiftMeasMask,
    pub path_meas: CSiftMeasMask,
    pub map_meas: CSiftMeasMask,
    pub list_meas: CSiftMeasMask,
    pub dim_mask: u32,
    pub rollup_mask: u16,
    pub dset_mask: u8,
    pub distinct: bool,
    pub dim_bins: bool,
}

const _: () = assert!(size_of::<COpenRequest>() == 32);
const _: () = assert!(size_of::<COpenResult>() == 24);
const _: () = assert!(size_of::<COpenDsets>() == 8);
const _: () = assert!(size_of::<COpenMaskInputs>() == 128);
const _: () = assert!(size_of::<COpenNeed>() == 96);

use super::open_rt::{
    sift_f2b_open_apply_masks, sift_f2b_open_configure, sift_f2b_open_dirty_keys,
    sift_f2b_open_drop_edits, sift_f2b_open_dset_meas, sift_f2b_open_finish,
    sift_f2b_open_has_reference, sift_f2b_open_incomplete_maps, sift_f2b_open_key_bins,
    sift_f2b_open_key_unmoved, sift_f2b_open_manifest_moved, sift_f2b_open_maps_match,
    sift_f2b_open_mask_inputs, sift_f2b_open_measures, sift_f2b_open_named,
    sift_f2b_open_null_filter, sift_f2b_open_object_pairs, sift_f2b_open_overlay,
    sift_f2b_open_pair_edits, sift_f2b_open_parts, sift_f2b_open_probe_pairs,
    sift_f2b_open_request_refresh, sift_f2b_open_set_dsets, sift_f2b_open_stamp,
    sift_f2b_open_summary, sift_f2b_open_summary_keys, sift_f2b_open_take_edits,
    sift_f2b_open_translate_stored, sift_f2b_open_translate_transient,
};

const fn mask(c: CSiftMeasMask) -> MeasMask {
    MeasMask::new(c.w[0], c.w[1])
}

const fn cmask(m: MeasMask) -> CSiftMeasMask {
    CSiftMeasMask { w: m.w }
}

struct Host(*mut c_void);

impl Host {
    fn call(
        &self,
        f: impl FnOnce(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    ) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let st = f(self.0, &mut eb);
        status_to_err(st, &eb)
    }

    /// A call that answers one value through an out pointer.
    fn ask<T: Default>(
        &self,
        f: unsafe fn(*mut c_void, *mut T, *mut SiftErrBuf) -> SiftStatus,
    ) -> Result<T, SiftError> {
        let mut out = T::default();
        // SAFETY: the context is a live `F2bScopeOpen` and `out` is writable.
        self.call(|o, e| unsafe { f(o, &mut out, e) })?;
        Ok(out)
    }

    fn run(
        &self,
        f: unsafe fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    ) -> Result<(), SiftError> {
        // SAFETY: the context is a live `F2bScopeOpen`.
        self.call(|o, e| unsafe { f(o, e) })
    }
}

impl ScopeOpenHost for Host {
    type Error = SiftError;

    fn has_reference(&mut self) -> bool {
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_has_reference(self.0) }
    }

    fn open_summary(&mut self) -> Result<bool, SiftError> {
        self.ask(sift_f2b_open_summary)
    }

    fn configure(&mut self) -> Result<SummaryDsets, SiftError> {
        let d: COpenDsets = self.ask(sift_f2b_open_configure)?;
        Ok(SummaryDsets {
            present: d.present,
            declared: d.declared,
            filtered: d.filtered,
        })
    }

    fn measures(&mut self) -> Result<Option<u32>, SiftError> {
        Ok(u32::try_from(self.ask::<i32>(sift_f2b_open_measures)?).ok())
    }

    fn dset_filter_meas(&mut self) -> Result<Option<u32>, SiftError> {
        Ok(u32::try_from(self.ask::<i32>(sift_f2b_open_dset_meas)?).ok())
    }

    fn set_dsets(&mut self, filter: Option<u32>, ndsets: u32) {
        let filter = filter.map_or(-1, |m| m as i32);
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_set_dsets(self.0, filter, ndsets) };
    }

    fn mask_inputs(&mut self) -> MaskInputs {
        let mut c = COpenMaskInputs {
            path_meas: CSiftMeasMask::ZERO,
            list_slots: CSiftMeasMask::ZERO,
            float_meas: CSiftMeasMask::ZERO,
            bin_meas: CSiftMeasMask::ZERO,
            base_bins: CSiftMeasMask::ZERO,
            base_measures: 0,
            has_base_bins: 0,
            nrollups: 0,
            rollup_nd: [0; ROLLUPS_CAP],
            rollup_dims: [[0; DIMS_CAP]; ROLLUPS_CAP],
        };
        // SAFETY: the context is live and `c` is writable.
        unsafe { sift_f2b_open_mask_inputs(self.0, &mut c) };
        let rollups = c.rollup_dims.iter().zip(c.rollup_nd);
        MaskInputs {
            base_measures: c.base_measures,
            path_meas: mask(c.path_meas),
            list_slots: mask(c.list_slots),
            float_meas: mask(c.float_meas),
            bin_meas: mask(c.bin_meas),
            base_bins: (c.has_base_bins != 0).then(|| mask(c.base_bins)),
            rollups: rollups
                .take(usize::from(c.nrollups))
                .map(|(dims, nd)| dims[..usize::from(nd).min(DIMS_CAP)].to_vec())
                .collect(),
        }
    }

    fn maps_match(&mut self) -> Result<bool, SiftError> {
        self.ask(sift_f2b_open_maps_match)
    }

    fn apply_masks(&mut self, m: &ScopeOpenMasks) {
        let (float, bin) = (cmask(m.cfg_float_meas), cmask(m.cfg_bin_meas));
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_apply_masks(self.0, float, bin, cmask(m.applied_base_bins)) };
    }

    fn key_bins_base(&mut self, key: u32) -> Result<Option<bool>, SiftError> {
        let (mut has, mut base) = (false, false);
        // SAFETY: the context is live; outputs are writable.
        self.call(|o, e| unsafe { sift_f2b_open_key_bins(o, key, &mut has, &mut base, e) })?;
        Ok(has.then_some(base))
    }

    fn summary_keys(&mut self) -> u32 {
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_summary_keys(self.0) }
    }

    fn incomplete_maps(&mut self) -> Option<MeasMask> {
        let mut bad = CSiftMeasMask::ZERO;
        // SAFETY: the context is live and `bad` is writable.
        unsafe { sift_f2b_open_incomplete_maps(self.0, &mut bad) }.then(|| mask(bad))
    }

    fn open_parts(&mut self, n: &Need) -> Result<(), SiftError> {
        let need = COpenNeed {
            meas: cmask(n.meas),
            map: cmask(n.map),
            path_meas: cmask(n.path_meas),
            map_meas: cmask(n.map_meas),
            list_meas: cmask(n.list_meas),
            dim_mask: n.dim_mask,
            rollup_mask: n.rollup_mask,
            dset_mask: n.dset_mask,
            distinct: n.distinct,
            dim_bins: n.dim_bins,
        };
        // SAFETY: the context is live and `need` is readable.
        self.call(|o, e| unsafe { sift_f2b_open_parts(o, &need, e) })
    }

    fn named_parts(&mut self) -> Result<NamedParts, SiftError> {
        let mut n = NamedParts::default();
        // SAFETY: the context is live; outputs are writable.
        self.call(|o, e| unsafe {
            sift_f2b_open_named(o, &mut n.missing, &mut n.skipped, &mut n.bridged, e)
        })?;
        Ok(n)
    }

    fn manifest_moved(&mut self) -> Result<bool, SiftError> {
        self.ask(sift_f2b_open_manifest_moved)
    }

    fn request_refresh(&mut self) -> Result<(), SiftError> {
        self.run(sift_f2b_open_request_refresh)
    }

    fn serves_null_filter(&mut self) -> Result<bool, SiftError> {
        self.ask(sift_f2b_open_null_filter)
    }

    fn pair_edits(&mut self) -> Result<Option<u32>, SiftError> {
        let (mut told, mut n) = (false, 0);
        // SAFETY: the context is live; outputs are writable.
        self.call(|o, e| unsafe { sift_f2b_open_pair_edits(o, &mut told, &mut n, e) })?;
        Ok(told.then_some(n))
    }

    fn stamp_generation(&mut self) {
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_stamp(self.0) };
    }

    fn take_edits(&mut self) -> bool {
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_take_edits(self.0) }
    }

    fn translate_stored(&mut self) -> Result<Option<(u32, bool)>, SiftError> {
        let (mut fits, mut all, mut n) = (false, false, 0);
        // SAFETY: the context is live; outputs are writable.
        self.call(|o, e| unsafe {
            sift_f2b_open_translate_stored(o, &mut fits, &mut all, &mut n, e)
        })?;
        Ok(fits.then_some((n, all)))
    }

    fn translate_transient(&mut self) -> Result<Option<u32>, SiftError> {
        let (mut fits, mut n) = (false, 0);
        // SAFETY: the context is live; outputs are writable.
        self.call(|o, e| unsafe { sift_f2b_open_translate_transient(o, &mut fits, &mut n, e) })?;
        Ok(fits.then_some(n))
    }

    fn object_pairs(&mut self) -> Result<(), SiftError> {
        self.run(sift_f2b_open_object_pairs)
    }

    fn probe_pairs(&mut self) -> Result<(), SiftError> {
        self.run(sift_f2b_open_probe_pairs)
    }

    fn key_unmoved(&mut self, key: u32) -> Result<bool, SiftError> {
        let mut unmoved = false;
        // SAFETY: the context is live, `key` is below its key count.
        self.call(|o, e| unsafe { sift_f2b_open_key_unmoved(o, key, &mut unmoved, e) })?;
        Ok(unmoved)
    }

    fn drop_edits(&mut self) {
        // SAFETY: the context is a live `F2bScopeOpen`.
        unsafe { sift_f2b_open_drop_edits(self.0) };
    }

    fn dirty_keys(&mut self) -> Result<(), SiftError> {
        self.run(sift_f2b_open_dirty_keys)
    }

    fn open_overlay(&mut self) -> Result<bool, SiftError> {
        self.ask(sift_f2b_open_overlay)
    }

    fn finish(&mut self) -> Result<(), SiftError> {
        self.run(sift_f2b_open_finish)
    }
}

/// Decides how a scope summary serves a query (`sift_f2s_scope_open`).
///
/// # Safety
/// `open` is a live `F2bScopeOpen`, `req` is readable and `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_scope_open(
    open: *mut c_void,
    req: *const COpenRequest,
    out: *mut COpenResult,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes a live request.
        let r = unsafe { &*req };
        let request = OpenRequest {
            live: r.live,
            distinct: r.distinct,
            complete_maps: r.complete_maps,
            dim_bins: r.dim_bins,
            measures: mask(r.measures),
            dim_mask: r.dim_mask,
            nkeys: r.nkeys,
            retried: r.retried,
        };
        let mut result = COpenResult {
            why: ptr::null(),
            missing: 0,
            state: SERVED,
        };
        match open_scope(&mut Host(open), &request)? {
            Opened::Served => {}
            Opened::Refused(why) => {
                result.why = CStr::as_ptr(why);
                result.state = REFUSED;
            }
            Opened::Retry => result.state = RETRY,
            Opened::Stale(Stale::Schema) => result.state = STALE_SCHEMA,
            Opened::Stale(Stale::Replaced(missing)) => {
                result.missing = missing;
                result.state = STALE_REPLACED;
            }
            Opened::Stale(Stale::NullFilter) => result.state = STALE_NULL_FILTER,
        }
        // SAFETY: `out` is writable.
        unsafe { ptr::write(out, result) };
        Ok(())
    })
}
