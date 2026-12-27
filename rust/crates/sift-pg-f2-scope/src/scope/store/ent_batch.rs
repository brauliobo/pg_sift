//! Live Rust FFI implementation replacing `src/col/f2/scope/ent_batch.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_pg_base::host_result;

use super::caches::CSiftScopeSpan;
use super::host_palloc;
use crate::scope::store::over::core::span_has;

use super::maps_rt::{sift_f2b_hook_span_rows_decode_rest, sift_f2b_hook_span_rows_decode_time};

pub(crate) use super::maps_rt::sift_f2b_hook_member_mask_run as sift_rs_f2b_member_mask;

/// Replaces `sift_f2s_span_rows` (`src/col/f2/scope/ent_batch.c`).
///
/// # Safety
/// All pointers must be valid (`gone` may be null when `ngone == 0`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_span_rows(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    r: *mut c_void,
    gone: *const u16,
    ngone: u32,
    dead: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut span = CSiftScopeSpan::default();
        let mut tn = 0u32;
        let mut t_time = ptr::null();
        let t_null = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            sift_f2b_hook_span_rows_decode_time(
                p,
                s,
                g,
                r.cast(),
                &mut span,
                &mut tn,
                &mut t_time,
                output,
                eb,
            )
        })?;
        let mut at: Vec<u16> = Vec::with_capacity(tn as usize);
        for (i, &tv) in sift_pg_base::guard::opt_slice(t_time, tn as usize)
            .iter()
            .enumerate()
        {
            let nl = *t_null.add(i) != 0;
            if span_has(&span, tv, nl) {
                at.push(i as u16);
            }
        }
        if at.is_empty() {
            return sift_pg_base::host_result!(sift_f2b_hook_span_rows_decode_rest(
                p,
                s,
                g,
                r,
                ptr::null(),
                0,
                ptr::null_mut(),
                ptr::null_mut()
            ));
        }
        let n = at.len();
        let time = host_palloc(n * size_of::<i64>(), false)? as *mut i64;
        let time_null = host_palloc(n, false)? as *mut u8;
        let flags = if ngone > 0 {
            host_palloc(n, true)? as *mut u8
        } else {
            ptr::null_mut()
        };
        let gone_slice = if ngone > 0 && !gone.is_null() {
            slice::from_raw_parts(gone, ngone as usize)
        } else {
            &[]
        };
        for (i, &row) in at.iter().enumerate() {
            *time.add(i) = *t_time.add(row as usize);
            *time_null.add(i) = *t_null.add(row as usize);

            if !flags.is_null() && gone_slice.binary_search(&row).is_ok() {
                *flags.add(i) = 1;
            }
        }

        host_result!(sift_f2b_hook_span_rows_decode_rest(
            p,
            s,
            g,
            r,
            at.as_ptr(),
            n as u32,
            time,
            time_null
        ))?;
        {
            *dead = flags as *const u8
        };
        Ok(())
    }
}
