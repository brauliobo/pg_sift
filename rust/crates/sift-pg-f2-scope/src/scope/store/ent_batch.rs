use super::caches::CSiftScopeSpan;
use super::host_palloc;
pub(crate) use super::maps_rt::sift_f2b_hook_member_mask_run as sift_rs_f2b_member_mask;
use super::maps_rt::{
    SiftF2bHookSpanRowsDecodeRestArgs, SiftF2bHookSpanRowsDecodeTimeArgs,
    sift_f2b_hook_span_rows_decode_rest, sift_f2b_hook_span_rows_decode_time,
};
use crate::scope::store::over::core::span_has;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
pub(crate) unsafe fn sift_rs_f2b_span_rows(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    r: *mut c_void,
    gone: *const u16,
    ngone: u32,
    dead: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut span = CSiftScopeSpan::default();
        let mut tn = 0u32;
        let mut t_time = ptr::null();
        let t_null = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
            sift_f2b_hook_span_rows_decode_time(SiftF2bHookSpanRowsDecodeTimeArgs {
                p_ptr: p,
                s_ptr: s,
                g,
                r_ptr: r.cast(),
                sp_out: &mut span,
                tn: &mut tn,
                tm: &mut t_time,
                tnl: output,
                err: eb,
            })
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
            return sift_pg_base::guard::call_host(|__err| {
                sift_f2b_hook_span_rows_decode_rest(SiftF2bHookSpanRowsDecodeRestArgs {
                    p_ptr: p,
                    s_ptr: s,
                    g,
                    r_ptr: r.cast(),
                    at: ptr::null(),
                    n: 0,
                    time: ptr::null_mut(),
                    time_null: ptr::null_mut(),
                    err: __err,
                })
            });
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
        sift_pg_base::guard::call_host(|__err| {
            sift_f2b_hook_span_rows_decode_rest(SiftF2bHookSpanRowsDecodeRestArgs {
                p_ptr: p,
                s_ptr: s,
                g,
                r_ptr: r.cast(),
                at: at.as_ptr(),
                n: n as u32,
                time,
                time_null,
                err: __err,
            })
        })?;
        {
            *dead = flags as *const u8
        };
        Ok(())
    }
}
