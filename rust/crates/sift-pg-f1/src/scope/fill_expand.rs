use crate::c::sift_host_limit_get;
use crate::common::regrow_huge_in;
use crate::scope::SiftScopePairC;
use crate::scope::fill::{
    ScopeFillState, pairs_distinct, run_answer, run_trim, sift_r3_scope_probe_close_run, sift_r3_scope_probe_open_run,
    sift_r3_scope_refuse_entries,
};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
#[derive(Debug)]
pub struct SiftRsScopeFillExpandArgs<'a> {
    pub st: &'a mut ScopeFillState,
    pub scope: c_int,
    pub fk: *const i64,
    pub nulls: *const u64,
    pub nrows: u32,
    pub row_out: *mut *mut u32,
    pub key_out: *mut *mut i64,
    pub cap_io: *mut u32,
    pub out_n: *mut u32,
}
#[inline]
fn bit_is_set(words: &[u64], i: usize) -> bool {
    let w = i >> 6;
    w < words.len() && ((words[w] >> (i & 63)) & 1) != 0
}
pub(super) fn expand_scope_pairs(
    st: &mut ScopeFillState,
    scope: usize,
    fk: &[i64],
    nulls: Option<&[u64]>,
    mut push_pair: impl FnMut(u32, i64) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let m = &mut st.maps[scope];
    if let Some(ref pairs) = m.pairs {
        for (r, &member) in fk.iter().enumerate() {
            if nulls.is_some_and(|w| bit_is_set(w, r)) {
                continue;
            }
            let idx = pairs.partition_point(|p| p.member < member);
            for p in pairs[idx..].iter().take_while(|p| p.member == member) {
                push_pair(r as u32, p.key)?;
            }
        }
        return Ok(());
    }
    let hops = m.hops;
    let Some(pd) = m.d.as_mut() else {
        return Err(SiftError::invalid("scope direct probe missing"));
    };
    // SAFETY: `pd.probe` and `pd.km` were created in `probe_begin` and live as long as `st`.
    let mut run_d = unsafe { sift_r3_scope_probe_open_run(&*pd.probe, PgRef::from_raw(pd.km))? };
    let mut via = if hops {
        let (Some(pv), Some(pg)) = (m.v.as_mut(), m.g.as_mut()) else {
            return Err(SiftError::invalid("scope hop probes missing"));
        };
        unsafe {
            let run_v = sift_r3_scope_probe_open_run(&*pv.probe, PgRef::from_raw(pv.km))?;
            let run_g = sift_r3_scope_probe_open_run(&*pg.probe, PgRef::from_raw(pg.km))?;
            Some((pv, pg, run_v, run_g))
        }
    } else {
        None
    };
    let res = (|| -> Result<(), SiftError> {
        let mut own: Vec<SiftScopePairC> = Vec::new();
        for (r, &member) in fk.iter().enumerate() {
            if nulls.is_some_and(|w| bit_is_set(w, r)) {
                continue;
            }
            run_trim(pd);
            if let Some((pv, pg, run_v, run_g)) = via.as_mut() {
                run_trim(pv);
                run_trim(pg);
                own.clear();
                // SAFETY: `run_d` was opened on `pd.probe`.
                let (ds, dn) = unsafe { run_answer(pd, &mut run_d, member)? };
                for p in &pd.pool[ds..ds + dn] {
                    own.push(SiftScopePairC { member, key: p.key });
                }
                // SAFETY: `run_v` was opened on `pv.probe`.
                let (vs, vn) = unsafe { run_answer(pv, run_v, member)? };
                let vias: Vec<i64> = pv.pool[vs..vs + vn].iter().map(|p| p.key).collect();
                for via in vias {
                    // SAFETY: `run_g` was opened on `pg.probe`.
                    let (gs, gn) = unsafe { run_answer(pg, run_g, via)? };
                    for p in &pg.pool[gs..gs + gn] {
                        own.push(SiftScopePairC { member, key: p.key });
                    }
                }
                pairs_distinct(&mut own);
                for p in &own {
                    push_pair(r as u32, p.key)?;
                }
            } else {
                // SAFETY: `run_d` was opened on `pd.probe`.
                let (ds, dn) = unsafe { run_answer(pd, &mut run_d, member)? };
                let keys: Vec<i64> = pd.pool[ds..ds + dn].iter().map(|p| p.key).collect();
                for k in keys {
                    push_pair(r as u32, k)?;
                }
            }
        }
        Ok(())
    })();
    if let Some((pv, pg, run_v, run_g)) = via {
        // SAFETY: matches `sift_r3_scope_probe_open_run` above.
        unsafe {
            let _ = sift_r3_scope_probe_close_run(run_g, PgRef::from_raw(pg.km));
            let _ = sift_r3_scope_probe_close_run(run_v, PgRef::from_raw(pv.km));
        }
    }
    // SAFETY: matches `sift_r3_scope_probe_open_run` above.
    let close_res = unsafe { sift_r3_scope_probe_close_run(run_d, PgRef::from_raw(pd.km)) };
    res?;
    close_res
}
pub(super) fn expand_scope_count(
    st: &mut ScopeFillState,
    scope: usize,
    fk: &[i64],
    nulls: Option<&[u64]>,
) -> Result<u32, SiftError> {
    // SAFETY: C string literal.
    let max_entries = unsafe { sift_host_limit_get(c"scope_batch_entries".as_ptr(), 1i64 << 31) } as u32;
    let mut n = 0u32;
    expand_scope_pairs(st, scope, fk, nulls, |_, _| {
        if n >= max_entries {
            sift_r3_scope_refuse_entries(max_entries)?;
        }
        n += 1;
        Ok(())
    })?;
    Ok(n)
}
pub unsafe fn sift_rs_scope_fill_expand(
    SiftRsScopeFillExpandArgs { st, scope, fk, nulls, nrows, row_out, key_out, cap_io, out_n }: SiftRsScopeFillExpandArgs<'_>,
) -> Result<(), SiftError> {
    // SAFETY: caller passes a live `SiftScopeFillHeadC`, `nrows` keys (and optional null bitmap), and valid out params.
    unsafe {
        let nr = nrows as usize;
        let fk_sl = opt_slice(fk, nr);
        let null_sl = (!nulls.is_null()).then(|| opt_slice(nulls, nr.div_ceil(64)));
        let max_entries = sift_host_limit_get(c"scope_batch_entries".as_ptr(), 1i64 << 31) as u32;
        let mut n = 0u32;
        expand_scope_pairs(st, scope as usize, fk_sl, null_sl, |r, k| {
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
            opt_slice_mut(*row_out, cap as usize)[n as usize] = r;
            opt_slice_mut(*key_out, cap as usize)[n as usize] = k;
            n += 1;
            Ok(())
        })?;
        *out_n = n;
        Ok(())
    }
}
