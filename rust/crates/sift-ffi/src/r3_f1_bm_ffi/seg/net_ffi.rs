//! FFI entrypoints for Format 1 net pre-aggregates sidecar (`seg/net.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::am_table_ffi::host_helpers::{host_free, si_append, si_reset};
use crate::c_host::sift_host_check_interrupts;
use crate::flip2_f1::SIFT_COL_UNIT_MAX_ROWS;
use crate::flip2_f1::pagg_read::sift_cpagg_elem_cube;
use crate::flip2_f1::pagg_types::SiftCAggC;
use crate::r3_f1_bm_ffi::abi::{
    sift_r3_mcxt_create, sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
    sift_r3_mcxt_switch, sift_r3_si_init,
};
use crate::r3_f1_bm_ffi::seg::net::{
    NET_MAGIC, NET_NONE, NET_TRAILER, NetAggC, NetHeaderC, NetUnitC, col_nwords, live_dead_impl,
    net_agg_impl, net_blob_impl, net_has_impl, net_schema_ok, net_unit, put_agg, seg_net,
};
use crate::r3_f1_bm_ffi::seg::{
    SIFT_PAGE_PAYLOAD_U64, SiftColSegmentC, payload_bytes, payload_pages, seg_corrupt,
    sift_r3_make_stringinfo,
};
use crate::r3_f1_bm_ffi::{check_host_st, zero_si};

/* ---------- FFI entrypoints for seg/net.c ---------- */

/// FFI entrypoint for `sift_cseg_live_dead`.
///
/// # Safety
/// `seg`, `live`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_live_dead(
    seg: *mut SiftColSegmentC,
    u: u32,
    live: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `live` are valid.
        let n = unsafe { live_dead_impl(seg, u, live)? };
        // SAFETY: `out` is valid.
        unsafe { *out = n };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_has`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_has(
    seg: *mut SiftColSegmentC,
    u: u32,
    ndead: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let ok = unsafe { net_has_impl(seg, u, ndead)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_blob`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_blob(
    seg: *mut SiftColSegmentC,
    u: u32,
    kind: c_int,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `len` are valid.
        let p = unsafe { net_blob_impl(seg, u, kind, &mut *len)? };
        // SAFETY: `out` is valid.
        unsafe { *out = p };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_rollup`.
///
/// # Safety
/// `seg`, `len`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_rollup(
    seg: *mut SiftColSegmentC,
    u: u32,
    list: c_int,
    len: *mut u32,
    out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut elen = 0u32;
        // SAFETY: reads net ecube blob.
        let e = unsafe { net_blob_impl(seg, u, 1, &mut elen)? };
        if e.is_null() {
            // SAFETY: `len` and `out` are valid.
            unsafe {
                *len = 0;
                *out = ptr::null();
            }
            return Ok(());
        }
        // SAFETY: `sift_cpagg_elem_cube` is a Rust FFI helper.
        let r = unsafe { sift_cpagg_elem_cube((*seg).schema, e, elen, list, len) };
        // SAFETY: `len` is valid.
        if unsafe { *len } == u32::MAX {
            return Err(seg_corrupt(format!(
                "The net rollups of unit {u} do not decode."
            )));
        }
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_agg`.
///
/// # Safety
/// `seg`, `a`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_agg(
    seg: *mut SiftColSegmentC,
    col: c_int,
    u: u32,
    a: *mut SiftCAggC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `a` are valid.
        let ok = unsafe { net_agg_impl(seg, col, u, a)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_uncovered`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_uncovered(
    seg: *mut SiftColSegmentC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let nsb = unsafe { (*seg).nsb };
        let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let mut d = 0u32;
        for u in 0..nsb {
            // SAFETY: computes dead count for unit `u`.
            let ndead = unsafe { live_dead_impl(seg, u, live.as_mut_ptr())? };
            // SAFETY: checks whether net sidecar covers unit `u`.
            if ndead > 0 && !unsafe { net_has_impl(seg, u, ndead)? } {
                d += 1;
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = d };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_due`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_due(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        if !unsafe { net_schema_ok(&*seg) } {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `seg` is valid.
        let nsb = unsafe { (*seg).nsb };
        let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let mut due = false;
        for u in 0..nsb {
            // SAFETY: checks dead count and staleness.
            let ndead = unsafe { live_dead_impl(seg, u, live.as_mut_ptr())? };
            if ndead > 0 {
                // SAFETY: loads net sidecar.
                let n = unsafe { seg_net(seg) }?;
                // SAFETY: `n` is null or `u < nsb`.
                if n.is_null() || unsafe { (*(*n).unit.add(u as usize)).ndead } != ndead {
                    due = true;
                    break;
                }
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = due };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_build`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_build(
    seg: *mut SiftColSegmentC,
    out: *mut *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `seg.schema` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        let nsb = s.nsb as usize;
        let mut units = vec![NetUnitC::default(); nsb];
        let mut aggs = vec![NetAggC::default(); ncols * nsb];
        let mut ua = vec![SiftCAggC::default(); ncols];
        let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let mut blobs: Vec<u8> = Vec::new();
        let mut cube = zero_si();
        let mut ecube = zero_si();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates scratch MemoryContext and StringInfos.
        let cur = unsafe { sift_r3_mcxt_current() };
        let mut cx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: creates scratch context.
            unsafe { sift_r3_mcxt_create(cur, c"sift_col net unit".as_ptr(), false, &mut cx, eb) }
        })?;
        // SAFETY: initializes `cube` and `ecube` in `cur`.
        let init_res = (|| -> Result<(), SiftError> {
            // SAFETY: initializes `cube`.
            crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cur, &mut cube, eb) })?;
            // SAFETY: initializes `ecube`.
            crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cur, &mut ecube, eb) })?;
            Ok(())
        })();
        if let Err(e) = init_res {
            let mut eb2 = SiftErrBuf::zeroed();
            // SAFETY: cleans up scratch context and StringInfos on failure.
            unsafe {
                let _ = sift_r3_mcxt_delete(cx, &mut eb2);
                host_free(cube.data.cast());
                host_free(ecube.data.cast());
            }
            return Err(e);
        }

        let loop_res = (|| -> Result<(), SiftError> {
            for u in 0..nsb {
                // SAFETY: counts dead rows in unit `u`.
                let ndead = unsafe { live_dead_impl(seg, u as u32, live.as_mut_ptr())? };
                units[u].ndead = if ndead == 0 { NET_NONE } else { ndead };
                for c in 0..ncols {
                    aggs[c * nsb + u].nvals = u32::MAX;
                }
                if ndead == 0 {
                    continue;
                }
                // SAFETY: resets `cube` and `ecube` and switches to scratch context `cx`.
                let old = unsafe {
                    si_reset((&mut cube as *mut StringInfoDataC).cast());
                    si_reset((&mut ecube as *mut StringInfoDataC).cast());
                    sift_r3_mcxt_switch(cx)
                };
                // SAFETY: computes net aggregates for unit `u`.
                let ok_res = unsafe {
                    net_unit(
                        seg,
                        u as u32,
                        live.as_ptr(),
                        ndead,
                        &mut cube,
                        &mut ecube,
                        &mut ua,
                    )
                };
                // SAFETY: restores context and resets `cx`.
                unsafe { sift_r3_mcxt_switch(old) };
                // SAFETY: resets `cx`.
                let reset_st = unsafe { sift_r3_mcxt_reset(cx, &mut eb) };
                let ok = ok_res?;
                check_host_st(reset_st, &eb)?;
                if !ok {
                    continue;
                }
                units[u].off = blobs.len() as u64;
                units[u].len[0] = cube.len as u32;
                units[u].len[1] = ecube.len as u32;
                if cube.len > 0 {
                    // SAFETY: `cube.data` has `cube.len` bytes.
                    blobs.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(cube.data.cast::<u8>(), cube.len as usize)
                    });
                }
                if ecube.len > 0 {
                    // SAFETY: `ecube.data` has `ecube.len` bytes.
                    blobs.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(ecube.data.cast::<u8>(), ecube.len as usize)
                    });
                }
                for (c, uac) in ua.iter().enumerate().take(ncols) {
                    aggs[c * nsb + u] = put_agg(uac);
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: checks query interrupts under `SIFT_HOST_TRY`.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
            }
            Ok(())
        })();

        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: frees scratch context and StringInfos.
        unsafe {
            let _ = sift_r3_mcxt_delete(cx, &mut eb2);
            host_free(cube.data.cast());
            host_free(ecube.data.cast());
        }
        loop_res?;

        if blobs.is_empty() {
            // SAFETY: `out` is valid.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        let units_off = size_of::<NetHeaderC>() as u64;
        let agg_off = units_off + (nsb as u64) * (size_of::<NetUnitC>() as u64);
        let blob_off = agg_off + (ncols as u64) * (nsb as u64) * (size_of::<NetAggC>() as u64);
        let h = NetHeaderC {
            magic: NET_MAGIC,
            nsb: nsb as u32,
            ncols: ncols as u32,
            pad: 0,
            units_off,
            agg_off,
            blob_off,
            len: blob_off + (blobs.len() as u64),
        };
        let mut res_si = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: creates PG `makeStringInfo()` in caller's context.
            unsafe { sift_r3_make_stringinfo(&mut res_si, eb) }
        })?;
        // SAFETY: appends POD structs and blobs to `res_si`.
        unsafe {
            let sp = res_si.cast::<c_void>();
            let _ = si_append(
                sp,
                core::slice::from_raw_parts(
                    (&h as *const NetHeaderC).cast::<u8>(),
                    size_of::<NetHeaderC>(),
                ),
            );
            let _ = si_append(
                sp,
                core::slice::from_raw_parts(
                    units.as_ptr().cast::<u8>(),
                    size_of_val(units.as_slice()),
                ),
            );
            let _ = si_append(
                sp,
                core::slice::from_raw_parts(
                    aggs.as_ptr().cast::<u8>(),
                    size_of_val(aggs.as_slice()),
                ),
            );
            let _ = si_append(sp, &blobs);
            *out = res_si;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_finish`.
///
/// # Safety
/// `net` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_finish(
    net: *mut StringInfoDataC,
    at: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `net` is valid initialized StringInfo.
        let cur_len = unsafe { (*net).len as u64 };
        let total = payload_bytes(payload_pages(cur_len + NET_TRAILER));
        let pad = (total - (cur_len + NET_TRAILER)) as usize;
        if pad > 0 {
            let zeros = vec![0u8; pad];
            // SAFETY: appends zero padding to `net`.
            unsafe {
                let _ = si_append(net.cast(), &zeros);
            }
        }
        let mut trailer = [0u8; 16];
        trailer[0..8].copy_from_slice(&u64::from(NET_MAGIC).to_ne_bytes());
        trailer[8..16].copy_from_slice(&at.to_ne_bytes());
        // SAFETY: appends 16-byte trailer to `net`.
        unsafe {
            let _ = si_append(net.cast(), &trailer);
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_pages`.
///
/// # Safety
/// `seg`, `at`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_net_pages(
    seg: *mut SiftColSegmentC,
    at: *mut u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads net sidecar if present.
        let n = unsafe { seg_net(seg) }?;
        // SAFETY: `seg` is valid.
        let npages = unsafe { (*seg).sr.npages };
        if n.is_null() {
            // SAFETY: `at` and `out` are valid.
            unsafe {
                *at = payload_bytes(npages);
                *out = 0;
            }
            return Ok(());
        }
        // SAFETY: `n`, `at`, and `out` are valid.
        unsafe {
            let nat = (*n).at;
            *at = nat;
            *out = npages - ((nat / SIFT_PAGE_PAYLOAD_U64) as u32);
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_net_verify`.
///
/// # Safety
/// `seg` and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_net_verify(
    seg: *mut SiftColSegmentC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads net sidecar if present.
        let n = unsafe { seg_net(seg) }?;
        if n.is_null() {
            return Ok(());
        }
        // SAFETY: `seg` and `seg.schema` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize };
        let mut live = vec![0u64; col_nwords(SIFT_COL_UNIT_MAX_ROWS)];
        let mut ua = vec![SiftCAggC::default(); ncols];
        let mut cube = zero_si();
        let mut ecube = zero_si();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: initializes `cube` and `ecube` in current context.
        let cur = unsafe { sift_r3_mcxt_current() };
        // SAFETY: initializes `cube`.
        crate::guard::host_try(|eb| unsafe { sift_r3_si_init(cur, &mut cube, eb) })?;
        // SAFETY: initializes `ecube`.
        let st = unsafe { sift_r3_si_init(cur, &mut ecube, &mut eb) };
        if st != SiftStatus::Ok {
            // SAFETY: frees `cube.data`.
            unsafe { host_free(cube.data.cast()) };
            check_host_st(st, &eb)?;
        }
        let res = (|| -> Result<(), SiftError> {
            for u in 0..s.nsb {
                // SAFETY: counts dead rows in unit `u`.
                let ndead = unsafe { live_dead_impl(seg, u, live.as_mut_ptr())? };
                // SAFETY: checks if sidecar has net aggregates for `ndead`.
                if !unsafe { net_has_impl(seg, u, ndead)? } {
                    continue;
                }
                // SAFETY: resets buffers and recomputes net unit.
                unsafe {
                    si_reset((&mut cube as *mut StringInfoDataC).cast());
                    si_reset((&mut ecube as *mut StringInfoDataC).cast());
                }
                // SAFETY: recomputes net aggregates.
                if !unsafe {
                    net_unit(seg, u, live.as_ptr(), ndead, &mut cube, &mut ecube, &mut ua)?
                } {
                    return Err(seg_corrupt(format!(
                        "The net pre-aggregates of unit {u} are for a unit that has none."
                    )));
                }
                let mut blen = 0u32;
                // SAFETY: reads stored net cube.
                let b = unsafe { net_blob_impl(seg, u, 0, &mut blen)? };
                let cube_same = blen == (cube.len as u32)
                    && (blen == 0
                        // SAFETY: both slices have `blen` bytes.
                        || unsafe {
                            core::slice::from_raw_parts(b, blen as usize)
                                == core::slice::from_raw_parts(cube.data.cast::<u8>(), blen as usize)
                        });
                if !cube_same {
                    return Err(seg_corrupt(format!(
                        "The net cube of unit {u} differs from its live rows."
                    )));
                }
                // SAFETY: reads stored net rollups.
                let b = unsafe { net_blob_impl(seg, u, 1, &mut blen)? };
                let ecube_same = blen == (ecube.len as u32)
                    && (blen == 0
                        // SAFETY: both slices have `blen` bytes.
                        || unsafe {
                            core::slice::from_raw_parts(b, blen as usize)
                                == core::slice::from_raw_parts(
                                    ecube.data.cast::<u8>(),
                                    blen as usize,
                                )
                        });
                if !ecube_same {
                    return Err(seg_corrupt(format!(
                        "The net rollups of unit {u} differ from its live rows."
                    )));
                }
                for (c, uac) in ua.iter().enumerate().take(ncols) {
                    let mut have = SiftCAggC::default();
                    // SAFETY: reads stored net leaf agg.
                    let got = unsafe { net_agg_impl(seg, c as c_int, u, &mut have)? };
                    if uac.nvals == u32::MAX {
                        if got {
                            return Err(seg_corrupt(format!(
                                "The net sums of leaf {c} in unit {u} are for a leaf that has none."
                            )));
                        }
                        continue;
                    }
                    if !got || put_agg(&have) != put_agg(uac) {
                        return Err(seg_corrupt(format!(
                            "The net sums of leaf {c} in unit {u} differ from its live rows."
                        )));
                    }
                }
            }
            Ok(())
        })();
        // SAFETY: frees temporary buffers.
        unsafe {
            host_free(cube.data.cast());
            host_free(ecube.data.cast());
        }
        res
    })
}
