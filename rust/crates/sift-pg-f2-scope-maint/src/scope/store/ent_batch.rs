use super::caches::CSiftScopeSpan;
use super::host_palloc;
use super::maps_rt::{sift_f2b_hook_span_rows_decode_rest, sift_f2b_hook_span_rows_decode_time};
use crate::scope::store::over::core::span_has;
use crate::scope::store::structs::CScopeSlot;
use core::mem::size_of;
use core::ptr;
pub(crate) unsafe fn sift_rs_f2b_span_rows(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    g: u32,
    r: &mut crate::f2::cube::abi::SiftScopeRowsFullC,
    gone: &[u16],
    dead: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    let ngone = gone.len() as u32;
    unsafe {
        let mut span = CSiftScopeSpan::default();
        let mut tn = 0u32;
        let mut t_time = ptr::null();
        let t_null = {
            let mut __ho_val = ptr::null();
            let output = &mut __ho_val;
            (sift_f2b_hook_span_rows_decode_time(
                p,
                s,
                g,
                &*core::ptr::from_mut(r).cast(),
                &mut span,
                &mut tn,
                &mut t_time,
                output,
            ))
            .map(|()| __ho_val)
        }?;
        let mut at: Vec<u16> = Vec::with_capacity(tn as usize);
        for (i, &tv) in sift_pg_base::guard::opt_slice(t_time, tn as usize).iter().enumerate() {
            let nl = *t_null.add(i) != 0;
            if span_has(&span, tv, nl) {
                at.push(i as u16);
            }
        }
        if at.is_empty() {
            return sift_f2b_hook_span_rows_decode_rest(
                p,
                s,
                g,
                &mut *core::ptr::from_mut(r).cast(),
                ptr::null(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
        let n = at.len();
        let time = host_palloc(n * size_of::<i64>(), false)? as *mut i64;
        let time_null = host_palloc(n, false)? as *mut u8;
        let flags = if ngone > 0 { host_palloc(n, true)? as *mut u8 } else { ptr::null_mut() };
        let gone_slice = if ngone > 0 { gone } else { &[] };
        for (i, &row) in at.iter().enumerate() {
            *time.add(i) = *t_time.add(row as usize);
            *time_null.add(i) = *t_null.add(row as usize);
            if !flags.is_null() && gone_slice.binary_search(&row).is_ok() {
                *flags.add(i) = 1;
            }
        }
        sift_f2b_hook_span_rows_decode_rest(
            p,
            s,
            g,
            &mut *core::ptr::from_mut(r).cast(),
            at.as_ptr(),
            n as u32,
            time,
            time_null,
        )?;
        {
            *dead = flags as *const u8
        };
        Ok(())
    }
}
