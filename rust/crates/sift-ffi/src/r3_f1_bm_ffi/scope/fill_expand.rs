//! Format 1 scope fill row expansion (`sift_rs_scope_fill_expand`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::regrow_huge_in;
use crate::r3_f1_bm_ffi::scope::SiftScopePairC;
use crate::r3_f1_bm_ffi::scope::fill::{
    ScopeFillState, SiftScopeFillHeadC, pairs_distinct, run_answer, run_trim,
    sift_r3_scope_probe_close_run, sift_r3_scope_probe_open_run, sift_r3_scope_refuse_entries,
};

/// FFI entrypoint for `sift_scope_fill_expand`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_fill_expand(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    fk: *const i64,
    nulls: *const u64,
    nrows: u32,
    row_out: *mut *mut u32,
    key_out: *mut *mut i64,
    cap_io: *mut u32,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `f` is valid and non-null per caller contract.
        let st = unsafe { &mut *(*f).state.cast::<ScopeFillState>() };
        let m = &mut st.maps[scope as usize];
        // SAFETY: reads `scope_batch_entries` limit.
        let max_entries =
            unsafe { sift_host_limit_get(c"scope_batch_entries".as_ptr(), 1i64 << 31) as u32 };
        let mut n = 0u32;
        let mut eb = SiftErrBuf::zeroed();

        let mut push_pair = |r: u32, k: i64| -> Result<(), SiftError> {
            // SAFETY: `cap_io` is valid and within bounds per caller contract.
            let mut cap = unsafe { *cap_io };
            if n == cap {
                if cap >= max_entries {
                    crate::guard::host_try(|peb| {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_scope_refuse_entries`.
                        unsafe { sift_r3_scope_refuse_entries(max_entries, peb) }
                    })?;
                }
                cap = cap.saturating_mul(2).max(1024).min(max_entries);
                let row_bytes = (cap as usize) * core::mem::size_of::<u32>();
                let key_bytes = (cap as usize) * core::mem::size_of::<i64>();
                // SAFETY: allocates or grows `row_out` and `key_out` in CurrentMemoryContext.
                unsafe {
                    *row_out =
                        regrow_huge_in(ptr::null_mut(), (*row_out).cast(), row_bytes)?.cast();
                    *key_out =
                        regrow_huge_in(ptr::null_mut(), (*key_out).cast(), key_bytes)?.cast();
                }
                // SAFETY: `cap_io` is valid and within bounds per caller contract.
                unsafe { *cap_io = cap };
            }
            // SAFETY: `row_out` is valid and non-null per caller contract.
            unsafe {
                *(*row_out).add(n as usize) = r;
                *(*key_out).add(n as usize) = k;
            }
            n += 1;
            Ok(())
        };

        if let Some(ref pairs) = m.pairs {
            for r in 0..nrows {
                let is_null = !nulls.is_null()
                    // SAFETY: `nulls.add` is valid and within bounds per caller contract.
                    && unsafe { (*nulls.add((r / 64) as usize) >> (r % 64)) & 1 } != 0;
                if is_null {
                    continue;
                }
                // SAFETY: `fk.add` is valid and within bounds per caller contract.
                let member = unsafe { *fk.add(r as usize) };
                let mut idx = pairs.partition_point(|p| p.member < member);
                while idx < pairs.len() && pairs[idx].member == member {
                    push_pair(r, pairs[idx].key)?;
                    idx += 1;
                }
            }
            // SAFETY: `out_n` is valid and within bounds per caller contract.
            unsafe { *out_n = n };
            return Ok(());
        }

        let hops = m.hops;
        let mut run_d: *mut c_void = ptr::null_mut();
        let mut run_v: *mut c_void = ptr::null_mut();
        let mut run_g: *mut c_void = ptr::null_mut();
        let Some(pd) = m.d.as_mut() else {
            return Err(SiftError::InvalidParam {
                msg: "scope direct probe missing".into(),
            });
        };
        crate::guard::host_try(|eb| {
            // SAFETY: `pd.probe` and `pd.km` are valid probe/key-map pointers.
            unsafe { sift_r3_scope_probe_open_run(pd.probe, pd.km, &mut run_d, eb) }
        })?;
        let (mut pv_opt, mut pg_opt) = if hops {
            let (Some(pv), Some(pg)) = (m.v.as_mut(), m.g.as_mut()) else {
                return Err(SiftError::InvalidParam {
                    msg: "scope hop probes missing".into(),
                });
            };
            crate::guard::host_try(|eb| {
                // SAFETY: `pv.probe` and `pv.km` are valid probe/key-map pointers.
                unsafe { sift_r3_scope_probe_open_run(pv.probe, pv.km, &mut run_v, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: `pg.probe` and `pg.km` are valid probe/key-map pointers.
                unsafe { sift_r3_scope_probe_open_run(pg.probe, pg.km, &mut run_g, eb) }
            })?;
            (Some(pv), Some(pg))
        } else {
            (None, None)
        };

        let res = (|| -> Result<(), SiftError> {
            let mut own: Vec<SiftScopePairC> = Vec::new();
            for r in 0..nrows {
                // SAFETY: `nulls` has at least `ceil(nrows / 64)` u64 words when non-null.
                let is_null = !nulls.is_null()
                    && unsafe { (*nulls.add((r / 64) as usize) >> (r % 64)) & 1 } != 0;
                if is_null {
                    continue;
                }
                // SAFETY: `fk` has `nrows` elements.
                let member = unsafe { *fk.add(r as usize) };
                // SAFETY: `pd` is a valid probe state.
                unsafe { run_trim(pd) };
                if let (Some(pv), Some(pg)) = (pv_opt.as_deref_mut(), pg_opt.as_deref_mut()) {
                    // SAFETY: `pv` and `pg` are valid probe states.
                    unsafe {
                        run_trim(pv);
                        run_trim(pg);
                    }
                    own.clear();
                    // SAFETY: `pd` and `run_d` are valid open probe state and run.
                    let (ds, dn) = unsafe { run_answer(pd, run_d, member)? };
                    for p in &pd.pool[ds..ds + dn] {
                        own.push(SiftScopePairC { member, key: p.key });
                    }
                    // SAFETY: `pv` and `run_v` are valid open probe state and run.
                    let (vs, vn) = unsafe { run_answer(pv, run_v, member)? };
                    let vias: Vec<i64> = pv.pool[vs..vs + vn].iter().map(|p| p.key).collect();
                    for via in vias {
                        // SAFETY: `pg` and `run_g` are valid open probe state and run.
                        let (gs, gn) = unsafe { run_answer(pg, run_g, via)? };
                        for p in &pg.pool[gs..gs + gn] {
                            own.push(SiftScopePairC { member, key: p.key });
                        }
                    }
                    pairs_distinct(&mut own);
                    for p in &own {
                        push_pair(r, p.key)?;
                    }
                } else {
                    // SAFETY: `pd` and `run_d` are valid open probe state and run.
                    let (ds, dn) = unsafe { run_answer(pd, run_d, member)? };
                    let keys: Vec<i64> = pd.pool[ds..ds + dn].iter().map(|p| p.key).collect();
                    for k in keys {
                        push_pair(r, k)?;
                    }
                }
            }
            Ok(())
        })();

        if let (Some(pv), Some(pg)) = (pv_opt, pg_opt) {
            // SAFETY: closes previously opened hop probe runs.
            let _ = unsafe { sift_r3_scope_probe_close_run(run_g, pg.km, &mut eb) };
            // SAFETY: closes previously opened hop probe runs.
            let _ = unsafe { sift_r3_scope_probe_close_run(run_v, pv.km, &mut eb) };
        }
        // SAFETY: closes previously opened direct probe run.
        let close_st = unsafe { sift_r3_scope_probe_close_run(run_d, pd.km, &mut eb) };
        res?;
        check_host_st(close_st, &eb)?;
        // SAFETY: `out_n` is a valid writable output pointer.
        unsafe { *out_n = n };
        Ok(())
    })
}
