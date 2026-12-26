//! Segment writer initialization (`sift_colw_begin`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_STR, SiftColSchema};
use crate::am_table_ffi::f1_dict::{SiftCDictC, sift_cdict_create};
use crate::am_table_ffi::f1_dict_ser::SiftCcPolicyC;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::c_host::sift_host_pin_heap;
use crate::f1::abi::bm::{
    SIFT_COL_CUT_MAX, SiftColSBRefC, SiftMemTrackerC, VersUnitC, sift_r3_mcxt_create,
    sift_r3_mcxt_switch, sift_r3_mem_init_sub, sift_r3_mem_rebase, sift_r3_own, sift_r3_sw_begin,
};
use crate::f1::common::err_from_buf;
use crate::f1::common::invalid_err;
use crate::f1::common::zero_si;
use crate::f1::core::SIFT_PAGEMASK_WORDS;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::batch_dead::sift_cfound_create;
use crate::f1::pagg::types::{SiftCLeafAggC, SiftCPaggSpecC};
use crate::f1::seg_write::{ColSegWriter, col_write_minor};

unsafe extern "C" fn colw_drop_cb(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was created via `Box::into_raw` and registered with `sift_r3_own`.
        drop(unsafe { Box::from_raw(ptr.cast::<ColSegWriter>()) });
    }
}

/// FFI entrypoint for `sift_colw_begin`.
///
/// # Safety
/// `wt`, `schema`, `pol` (if non-null), `parent`, `out`, and `err` must be valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    schema: *const SiftColSchema,
    pol: *const SiftCcPolicyC,
    format: c_int,
    parent: *mut HostMemCtx,
    budget: usize,
    out: *mut *mut ColSegWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if schema.is_null() || out.is_null() {
            return Err(invalid_err("sift_colw_begin: null argument"));
        }
        let mut eb = SiftErrBuf::zeroed();
        let mut mcxt = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: creates writer MemoryContext under `parent`.
            unsafe {
                sift_r3_mcxt_create(
                    parent,
                    c"sift col segment writer".as_ptr(),
                    true,
                    &mut mcxt,
                    eb,
                )
            }
        })?;

        // SAFETY: switches into `mcxt`, always restored before returning.
        let old = unsafe { sift_r3_mcxt_switch(mcxt) };
        let res = (|| -> Result<*mut ColSegWriter, SiftError> {
            // SAFETY: pins heap allocator.
            unsafe { sift_host_pin_heap() };
            // SAFETY: `schema` is valid.
            let s = unsafe { &*schema };
            let ncols = s.ncols as usize;

            let mut tracker = SiftMemTrackerC::default();
            crate::guard::host_try(|eb| {
                // SAFETY: initializes memory tracker over `mcxt`.
                unsafe {
                    sift_r3_mem_init_sub(&mut tracker, c"col_writer".as_ptr(), mcxt, budget, eb)
                }
            })?;

            let mut scxt = ptr::null_mut();
            let mut dcxt = ptr::null_mut();
            let mut pcxt = ptr::null_mut();
            for (name, dst) in [
                (c"sift col order spool", &mut scxt),
                (c"sift col writer dict", &mut dcxt),
                (c"sift col writer points", &mut pcxt),
            ] {
                crate::guard::host_try(|eb| {
                    // SAFETY: creates child MemoryContext under `mcxt`.
                    unsafe { sift_r3_mcxt_create(mcxt, name.as_ptr(), true, dst, eb) }
                })?;
            }

            let mut sw = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: starts stream writer.
                unsafe { sift_r3_sw_begin(wt, seg_gen, &mut sw, eb) }
            })?;

            // SAFETY: allocates found view and per-column/unit buffers inside `mcxt` / `dcxt`.
            let (
                found,
                dict,
                dictmap,
                inl,
                capsb,
                vunit,
                zones,
                lagg,
                cubeoff,
                ecubeoff,
                xcubeoff,
                xecubeoff,
                pmask,
                sbdir,
            ) = unsafe {
                let found = sift_cfound_create(mcxt, schema);
                let dict: *mut *mut SiftCDictC =
                    host_alloc(mcxt, ncols.max(1) * size_of::<*mut SiftCDictC>(), 8, true).cast();
                let dictmap: *mut *mut u32 =
                    host_alloc(mcxt, ncols.max(1) * size_of::<*mut u32>(), 8, true).cast();
                let inl: *mut bool =
                    host_alloc(mcxt, ncols.max(1) * size_of::<bool>(), 1, true).cast();
                for c in 0..ncols {
                    if (*s.cols.add(c)).store == SIFT_COLS_STR {
                        *dict.add(c) = sift_cdict_create(dcxt);
                    }
                }
                let capsb = 64u32;
                let cap = capsb as usize;
                let vunit: *mut VersUnitC =
                    host_alloc(mcxt, cap * size_of::<VersUnitC>(), 8, true).cast();
                let zones: *mut SiftCZoneC =
                    host_alloc(mcxt, cap * ncols.max(1) * size_of::<SiftCZoneC>(), 8, false).cast();
                let lagg: *mut SiftCLeafAggC = host_alloc(
                    mcxt,
                    cap * ncols.max(1) * size_of::<SiftCLeafAggC>(),
                    8,
                    false,
                )
                .cast();
                let cubeoff: *mut u64 =
                    host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let ecubeoff: *mut u64 =
                    host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let xcubeoff: *mut u64 =
                    host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let xecubeoff: *mut u64 =
                    host_alloc(mcxt, (cap + 1) * size_of::<u64>(), 8, false).cast();
                let pmask: *mut u64 =
                    host_alloc(mcxt, cap * SIFT_PAGEMASK_WORDS * size_of::<u64>(), 8, false).cast();
                let sbdir: *mut SiftColSBRefC =
                    host_alloc(mcxt, cap * size_of::<SiftColSBRefC>(), 8, false).cast();
                (
                    found, dict, dictmap, inl, capsb, vunit, zones, lagg, cubeoff, ecubeoff,
                    xcubeoff, xecubeoff, pmask, sbdir,
                )
            };

            let mut sis = [zero_si(); 6];
            // SAFETY: initializes StringInfos in `mcxt`.
            unsafe { super::init_si_array(mcxt, &mut sis)? };
            let [vblob, cube, ecube, xcube, xecube, buf] = sis;

            crate::guard::host_try(|eb| {
                // SAFETY: rebases memory tracker after baseline allocation.
                unsafe { sift_r3_mem_rebase(&mut tracker, eb) }
            })?;

            // SAFETY: zero-initialized `SiftCPaggSpecC` matches `palloc0(sizeof(SiftColSegWriter))`.
            let pagg: SiftCPaggSpecC = unsafe { core::mem::zeroed() };
            let writer = Box::new(ColSegWriter {
                tracker,
                kg: None,
                kg_known: false,
                wt,
                fill: ptr::null_mut(),
                found,
                index_rows: 0,
                seg_gen,
                schema,
                pol,
                mcxt,
                scxt,
                dcxt,
                pcxt,
                sw,
                dict,
                dictmap,
                inl,
                zones,
                mirror: Vec::new(),
                mirror_bytes: Vec::new(),
                lst: ptr::null_mut(),
                lstlen: 0,
                pagg,
                lagg,
                cubeoff,
                cube,
                ecubeoff,
                ecube,
                xcubeoff,
                xcube,
                xecubeoff,
                xecube,
                excepts: false,
                anyexc: false,
                anymeaslen: false,
                pmask,
                sbdir,
                nsb: 0,
                capsb,
                rows: 0,
                sb_lo: 0,
                sb_hi: 0,
                keycol: 0,
                arrival: false,
                ncut: 0,
                cut: [0; SIFT_COL_CUT_MAX],
                aim_rows: 0,
                keyed: false,
                first_fn: None,
                first_arg: ptr::null_mut(),
                format: col_write_minor(s, format as u8, true),
                setting: format as u8,
                set: ptr::null_mut(),
                anysets: false,
                anypres: false,
                anyrunl: false,
                run: ptr::null_mut(),
                anyruns: false,
                anyheads: false,
                hll: ptr::null_mut(),
                anyhll: false,
                kt: ptr::null_mut(),
                ktab: zero_si(),
                cnt: ptr::null_mut(),
                pt: ptr::null_mut(),
                anypoints: false,
                anyord: false,
                anydual: false,
                anydense: false,
                anytextord: false,
                anytextperm: false,
                wantord: false,
                wantends: false,
                anyends: false,
                anycompact: false,
                anyseek: false,
                anypacked: false,
                anytids: false,
                inexact: false,
                dform: ptr::null_mut(),
                buf,
                vunit,
                vblob,
                anyver: false,
                vmin: 0,
                vmax: 0,
            });
            let raw = Box::into_raw(writer);
            // SAFETY: registers cleanup callback on `mcxt` so `Box<ColSegWriter>` never leaks.
            let st = unsafe { sift_r3_own(mcxt, raw.cast(), colw_drop_cb, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: callback was not registered; reclaim `raw`.
                drop(unsafe { Box::from_raw(raw) });
                return Err(err_from_buf(st, &eb));
            }
            Ok(raw)
        })();
        // SAFETY: restores previous MemoryContext.
        unsafe { sift_r3_mcxt_switch(old) };
        let raw = res?;
        // SAFETY: `out` is valid writable pointer.
        unsafe { *out = raw };
        Ok(())
    })
}
