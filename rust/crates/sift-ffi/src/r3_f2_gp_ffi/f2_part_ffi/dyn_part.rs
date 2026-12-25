//! Live C-ABI cutover replacing `src/col/f2/part/dyn_part.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::r3_f2_gp_ffi::build_ffi::sift_r3_bs_allocset_create_try;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::*;
use crate::r3_f2_gp_ffi::f2_part_ffi::{CSecDirEntry, SIFT_SEC_FLAG_INLINE};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CPartIn, CSecInput, SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULES,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::{gd_data_len, gd_nrows};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{sift_r3_rb_ctx_delete, sift_r3_rb_ctx_reset};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

fn find_sec(secs: *const CSecInput, nsec: c_int, tag: u16) -> Option<CSecInput> {
    for i in 0..nsec as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { *secs.add(i) };
        if s.tag == tag {
            return Some(s);
        }
    }
    None
}

pub(crate) fn dyn_part_build_sec_impl(
    rel: *mut c_void,
    pin: &CPartIn,
    secs: *mut CSecInput,
    nsec: &mut c_int,
    hdr_ver: u16,
) -> Result<bool, SiftError> {
    if hdr_ver < SIFT_PARTHDR_VERSION_2_1 || rel.is_null() {
        return Ok(false);
    }
    if (pin.flags & SIFT_PART_FLAG_SCOPE) != 0
        || pin.ngranules == 0
        || pin.ncols == 0
        || pin.nrows == 0
    {
        return Ok(false);
    }
    if find_sec(secs, *nsec, SEC_DYN_JSONB).is_some() {
        return Ok(false);
    }
    let Some(gdir_sec) = find_sec(secs, *nsec, SEC_GRANULE_DIR) else {
        return Ok(false);
    };
    let Some(gran_sec) = find_sec(secs, *nsec, SEC_GRANULES) else {
        return Ok(false);
    };
    if gdir_sec.fill.is_some()
        || gdir_sec.data.is_null()
        || (gran_sec.fill.is_none() && gran_sec.data.is_null())
        || gdir_sec.len != (pin.ngranules as u64) * core::mem::size_of::<CGranuleDesc>() as u64
    {
        return Ok(false);
    }
    let mut probe = CDynProbe::default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_dyn_probe_rel_try(rel, pin, secs, *nsec, &mut probe, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    if !probe.ok {
        return Ok(false);
    }
    let dicts_sec = find_sec(secs, *nsec, SEC_DICTS);
    if let Some(ds) = dicts_sec
        && (ds.fill.is_some() || ds.data.is_null() || ds.len > u32::MAX as u64)
    {
        return Ok(false);
    }

    let gdir = gdir_sec.data.cast::<CGranuleDesc>();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    let create_ctx =
        |parent: *mut c_void, name: &core::ffi::CStr| -> Result<*mut c_void, SiftError> {
            let mut out = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates allocset context under `parent`.
                unsafe { sift_r3_bs_allocset_create_try(parent, name.as_ptr(), &mut out, eb) }
            })?;
            Ok(out)
        };
    let scratch = create_ctx(old, c"sift dyn part build")?;
    let row_cx = match create_ctx(scratch, c"sift dyn part row") {
        Ok(c) => c,
        Err(e) => {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_rb_ctx_delete(scratch) };
            return Err(e);
        }
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_mcxt_switch(scratch) };

    let mut dsec;
    let mut tmp_part = ptr::null_mut();
    let mut has_dicts = false;
    if let Some(ds) = dicts_sec
        && ds.len > 0
    {
        let tp = match scope_alloc(SIZEOF_SIFT_PART, true) {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_mcxt_switch(old);
                    sift_r3_rb_ctx_delete(scratch);
                }
                return Err(e);
            }
        };
        dsec = CSecDirEntry {
            tag: SEC_DICTS,
            flags: SIFT_SEC_FLAG_INLINE,
            crc32c: 0,
            off: 0,
            len: ds.len,
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let h = &mut *part_hdr_mut(tp);
            h.part_gen = pin.part_gen;
            h.ncols = pin.ncols;
            h.nsec = 1;
            *part_secdir_mut(tp) = &mut dsec;
            *part_inline_payload_mut(tp) = ds.data.cast_mut().cast();
            *part_inline_len_mut(tp) = ds.len as u32;
        }
        tmp_part = tp;
        has_dicts = true;
    }

    let mut wire: *mut c_void = ptr::null_mut();
    let mut wire_len = 0u64;
    let res = (|| -> Result<(), SiftError> {
        let ng = pin.ngranules as usize;
        let mut gran_ends = vec![0u32; ng];
        let mut acc = 0u32;
        for (g, ge) in gran_ends.iter_mut().enumerate().take(ng) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            acc += gd_nrows(unsafe { gdir.add(g) }) as u32;
            *ge = acc;
        }
        let g0_rows = gd_nrows(gdir).max(1) as u32;
        let mut b = ptr::null_mut();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_dyn_builder_create_try(
                probe.jsonb_att as i16,
                g0_rows,
                gran_ends.as_ptr(),
                pin.ngranules,
                &mut b,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }

        let mut gbuf: Vec<u8> = Vec::new();
        let mut non_empty = 0u64;
        let mut incomplete = false;
        let loop_res = (|| -> Result<(), SiftError> {
            for g in 0..ng {
                if incomplete {
                    break;
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_host_check_interrupts(&mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let gd = unsafe { gdir.add(g) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let doff = unsafe { *gd.cast::<u64>() };
                let dlen = gd_data_len(gd);
                let rec_ptr: *const c_char = if let Some(fill) = gran_sec.fill {
                    if gbuf.len() < dlen as usize {
                        gbuf.resize(dlen as usize, 0);
                    }
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_mcxt_switch(old) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_pf_call_fill_try(
                            fill,
                            gran_sec.fill_arg,
                            doff,
                            dlen as u64,
                            gbuf.as_mut_ptr().cast(),
                            &mut eb,
                        )
                    };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_mcxt_switch(scratch) };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                    gbuf.as_ptr().cast()
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { gran_sec.data.cast::<c_char>().add(doff as usize) }
                };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_rb_ctx_reset(row_cx) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_dyn_process_granule_try(
                        rel,
                        &probe,
                        tmp_part,
                        has_dicts,
                        rec_ptr,
                        dlen,
                        gd.cast(),
                        b,
                        row_cx,
                        scratch,
                        &mut non_empty,
                        &mut incomplete,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            if non_empty > 0 && !incomplete {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_dyn_builder_finish_serialize_try(
                        b,
                        probe.is_index,
                        old,
                        &mut wire,
                        &mut wire_len,
                        &mut eb,
                    )
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            Ok(())
        })();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_dyn_builder_free(b) };
        loop_res
    })();

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_delete(scratch);
    }
    res?;
    if wire.is_null() || wire_len == 0 {
        return Ok(false);
    }
    let idx = *nsec as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *secs.add(idx) = CSecInput {
            tag: SEC_DYN_JSONB,
            flags: 0,
            _pad0: 0,
            data: wire,
            len: wire_len,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        };
    }
    *nsec += 1;
    Ok(true)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_dyn_part_build_sec(
    rel: *mut c_void,
    pin: *const CPartIn,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    hdr_ver: u16,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            dyn_part_build_sec_impl(rel, unsafe { &*pin }, secs, unsafe { &mut *nsec }, hdr_ver)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}
