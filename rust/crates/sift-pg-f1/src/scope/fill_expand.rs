//! Format 1 scope fill row expansion (`sift_rs_scope_fill_expand`).

use core::ffi::c_int;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::c_host::sift_host_limit_get;
use crate::common::{check_host_st, regrow_huge_in};
use crate::scope::SiftScopePairC;
use crate::scope::fill::{
    ScopeFillState, SiftScopeFillHeadC, pairs_distinct, run_answer, run_trim,
    sift_r3_scope_probe_close_run, sift_r3_scope_probe_open_run, sift_r3_scope_refuse_entries,
};

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_scope_fill_expand(
    f: *mut SiftScopeFillHeadC,
    scope: c_int,
    fk: *const i64,
    nulls: *const u64,
    nrows: u32,
    row_out: *mut *mut u32,
    key_out: *mut *mut i64,
    cap_io: *mut u32,
    out_n: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = &mut *(*f).state.cast::<ScopeFillState>();
        let m = &mut st.maps[scope as usize];
        let max_entries = sift_host_limit_get(c"scope_batch_entries".as_ptr(), 1i64 << 31) as u32;
        let mut n = 0u32;
        let mut eb = SiftErrBuf::zeroed();

        let mut push_pair = |r: u32, k: i64| -> Result<(), SiftError> {
            let mut cap = *cap_io;
            if n == cap {
                if cap >= max_entries {
                    sift_r3_scope_refuse_entries(max_entries)?;
                }
                cap = cap.saturating_mul(2).max(1024).min(max_entries);
                let row_bytes = (cap as usize) * core::mem::size_of::<u32>();
                let key_bytes = (cap as usize) * core::mem::size_of::<i64>();

                *row_out = regrow_huge_in(ptr::null_mut(), (*row_out).cast(), row_bytes)?.cast();
                *key_out = regrow_huge_in(ptr::null_mut(), (*key_out).cast(), key_bytes)?.cast();

                *cap_io = cap;
            }

            *(*row_out).add(n as usize) = r;
            *(*key_out).add(n as usize) = k;

            n += 1;
            Ok(())
        };

        if let Some(ref pairs) = m.pairs {
            for r in 0..nrows {
                let is_null =
                    !nulls.is_null() && (*nulls.add((r / 64) as usize) >> (r % 64)) & 1 != 0;
                if is_null {
                    continue;
                }
                let member = *fk.add(r as usize);
                let mut idx = pairs.partition_point(|p| p.member < member);
                while idx < pairs.len() && pairs[idx].member == member {
                    push_pair(r, pairs[idx].key)?;
                    idx += 1;
                }
            }
            *out_n = n;
            return Ok(());
        }

        let hops = m.hops;

        let mut run_v = ptr::null_mut();
        let mut run_g = ptr::null_mut();
        let Some(pd) = m.d.as_mut() else {
            return Err(SiftError::InvalidParam {
                msg: "scope direct probe missing".into(),
            });
        };
        let run_d = sift_pg_base::guard::host_out(ptr::null_mut(), |run_d, eb| {
            sift_r3_scope_probe_open_run(pd.probe, pd.km, run_d, eb)
        })?;
        let (mut pv_opt, mut pg_opt) = if hops {
            let (Some(pv), Some(pg)) = (m.v.as_mut(), m.g.as_mut()) else {
                return Err(SiftError::InvalidParam {
                    msg: "scope hop probes missing".into(),
                });
            };
            host_result!(sift_r3_scope_probe_open_run(pv.probe, pv.km, &mut run_v))?;
            host_result!(sift_r3_scope_probe_open_run(pg.probe, pg.km, &mut run_g))?;
            (Some(pv), Some(pg))
        } else {
            (None, None)
        };

        let res = (|| -> Result<(), SiftError> {
            let mut own: Vec<SiftScopePairC> = Vec::new();
            for r in 0..nrows {
                let is_null =
                    !nulls.is_null() && (*nulls.add((r / 64) as usize) >> (r % 64)) & 1 != 0;
                if is_null {
                    continue;
                }
                let member = *fk.add(r as usize);
                run_trim(pd);
                if let (Some(pv), Some(pg)) = (pv_opt.as_deref_mut(), pg_opt.as_deref_mut()) {
                    run_trim(pv);
                    run_trim(pg);

                    own.clear();
                    let (ds, dn) = run_answer(pd, run_d, member)?;
                    for p in &pd.pool[ds..ds + dn] {
                        own.push(SiftScopePairC { member, key: p.key });
                    }
                    let (vs, vn) = run_answer(pv, run_v, member)?;
                    let vias: Vec<i64> = pv.pool[vs..vs + vn].iter().map(|p| p.key).collect();
                    for via in vias {
                        let (gs, gn) = run_answer(pg, run_g, via)?;
                        for p in &pg.pool[gs..gs + gn] {
                            own.push(SiftScopePairC { member, key: p.key });
                        }
                    }
                    pairs_distinct(&mut own);
                    for p in &own {
                        push_pair(r, p.key)?;
                    }
                } else {
                    let (ds, dn) = run_answer(pd, run_d, member)?;
                    let keys: Vec<i64> = pd.pool[ds..ds + dn].iter().map(|p| p.key).collect();
                    for k in keys {
                        push_pair(r, k)?;
                    }
                }
            }
            Ok(())
        })();

        if let (Some(pv), Some(pg)) = (pv_opt, pg_opt) {
            let _ = sift_r3_scope_probe_close_run(run_g, pg.km, &mut eb);
            let _ = sift_r3_scope_probe_close_run(run_v, pv.km, &mut eb);
        }
        let close_st = sift_r3_scope_probe_close_run(run_d, pd.km, &mut eb);
        res?;
        check_host_st(close_st, &eb)?;
        *out_n = n;
        Ok(())
    }
}
