//! Rust replacements for `plan_agg2_shells.c` and `plan_agg2_spill_shells.c`:
//! Hybrid B-agg drivers, ASOF join stream driver, Star dim/probe/intersect shells,
//! Grace hash join shells, Star radix shells, and Unnest `jsonb_array_elements_text`
//! / array-length AST rewrites.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::SiftStatus;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_host::SiftError;

use crate::c::sift_host_free;
use crate::hooks::{pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset};
use crate::hooks::{sift_agg_elems_leaf, sift_agg_leaf_holds, sift_agg_unnest_group_of};
use crate::hooks::{sift_rs_un_resolve_length_leaf, sift_rs_un_select_elems_type};
use crate::plan::abi::star::CSiftStarRow;
use crate::plan::join::grace::{
    CSiftGraceStats, CSiftJoinPair, sift_rs_gjoin_build, sift_rs_gjoin_build_done,
    sift_rs_gjoin_create, sift_rs_gjoin_drop, sift_rs_gjoin_probe, sift_rs_gjoin_set_has_filter,
};
use crate::plan::join::grace_spill::{
    sift_rs_gjoin_next_step, sift_rs_gjoin_probe_confirm, sift_rs_gjoin_probe_step,
    sift_rs_gjoin_stats,
};
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_star_dim_add, sift_star_dim_init};
use crate::plan::star::radix::{
    CSiftStarRadix, sift_rs_star_radix_fit, sift_rs_star_radix_get, sift_rs_star_radix_load,
    sift_rs_star_radix_put, sift_rs_star_radix_spill_dim,
};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::pg::frame::pg_rs_call;

use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::err_limit;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::node_kind;
use crate::plan::bridge::support::sift_bytes_free;
use crate::plan::bridge::support::sift_rs_owned_drop;

use crate::plan::bridge::shells::*;
/* ---- Grace Hash Join shells ---- */

pub unsafe extern "C" fn sift_gjoin_create(
    cx: *mut c_void,
    jtype: u32,
    hash_mem_bytes: u64,
    est_build_bytes: u64,
) -> *mut CSiftGraceJoin {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let j = pg_alloc_in(cx.cast(), size_of::<CSiftGraceJoin>(), true)?.cast::<CSiftGraceJoin>();
        let rs = sift_rs_gjoin_create(cx.cast(), jtype, hash_mem_bytes, est_build_bytes);
        let mut a = planner::RsOwn::default();

        a.arg0 = cx;
        a.arg1 = rs.cast();
        a.arg3 = (sift_rs_gjoin_drop as unsafe extern "C" fn(*mut c_void) as usize) as *mut c_void;
        a.execute()?;
        // SAFETY: `j` is freshly allocated.
        unsafe {
            (*j).rs = rs;
            (*j).owned = a.value0 as usize as *mut c_void;
        }
        out = j;
        Ok(())
    });
    out
}

pub unsafe extern "C" fn sift_gjoin_set_filter(
    j: *mut CSiftGraceJoin,
    fn_cb: *const c_void,
    ctx: *mut c_void,
) {
    // SAFETY: `j` is valid.
    unsafe {
        (*j).match_fn = fn_cb;
        (*j).match_ctx = ctx;
        sift_rs_gjoin_set_has_filter((*j).rs, !fn_cb.is_null());
    }
}

pub unsafe extern "C" fn sift_gjoin_build(
    j: *mut CSiftGraceJoin,
    key: *const c_void,
    klen: u32,
    key_null: bool,
    payload: *const c_void,
    plen: u32,
) {
    // SAFETY: `j` is valid; `pg_rs_call` raises on error.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_gjoin_build(
                (*j).rs,
                key.cast(),
                klen,
                key_null,
                payload.cast(),
                plen,
                eb,
            )
        });
    }
}

pub unsafe extern "C" fn sift_gjoin_build_done(j: *mut CSiftGraceJoin) {
    // SAFETY: `j` is valid.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_gjoin_build_done((*j).rs, eb)) };
}

pub unsafe extern "C" fn sift_gjoin_probe(
    j: *mut CSiftGraceJoin,
    key: *const c_void,
    klen: u32,
    key_null: bool,
    payload: *const c_void,
    plen: u32,
) {
    // SAFETY: `j` is valid.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_gjoin_probe(
                (*j).rs,
                key.cast(),
                klen,
                key_null,
                payload.cast(),
                plen,
                eb,
            )
        });
    }
}

unsafe fn gjoin_drive(j: &mut CSiftGraceJoin, is_next: bool, pair: *mut CSiftJoinPair) -> bool {
    let mut got = false;
    // SAFETY: no Drop locals live across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            loop {
                let act = if is_next {
                    sift_rs_gjoin_next_step(j.rs, pair, eb)
                } else {
                    sift_rs_gjoin_probe_step(j.rs, pair, eb)
                };
                if act == -1 {
                    return SiftStatus::from_u32((*eb).status);
                }
                if act == 0 {
                    got = false;
                    return SiftStatus::Ok;
                }
                if act == 1 {
                    got = true;
                    return SiftStatus::Ok;
                }
                let mut a = planner::SiftJoinMatchFn::default();

                a.arg0 = j.match_fn.cast_mut();
                a.arg1 = j.match_ctx;
                a.arg2 = pair.cast();
                let st = a.call(eb);
                if !st.is_ok() {
                    return st;
                }
                let act2 = sift_rs_gjoin_probe_confirm(j.rs, a.value0 != 0, pair, eb);
                if act2 == -1 {
                    return SiftStatus::from_u32((*eb).status);
                }
                if act2 == 1 {
                    got = true;
                    return SiftStatus::Ok;
                }
            }
        });
    }
    got
}

pub unsafe extern "C" fn sift_gjoin_probe_next(
    j: *mut CSiftGraceJoin,
    pair: *mut CSiftJoinPair,
) -> bool {
    // SAFETY: `j` and `pair` are valid.
    unsafe { gjoin_drive(&mut *(j), false, pair) }
}

pub unsafe extern "C" fn sift_gjoin_next(j: *mut CSiftGraceJoin, pair: *mut CSiftJoinPair) -> bool {
    // SAFETY: `j` and `pair` are valid.
    unsafe { gjoin_drive(&mut *(j), true, pair) }
}

pub unsafe extern "C" fn sift_gjoin_stats(j: *const CSiftGraceJoin) -> *const CSiftGraceStats {
    // SAFETY: `j` is valid.
    unsafe { sift_rs_gjoin_stats((*j).rs) }
}

pub unsafe extern "C" fn sift_gjoin_free(j: *mut CSiftGraceJoin) {
    if j.is_null() {
        return;
    }
    // SAFETY: `j` is valid and owned by PG MemoryContext.
    unsafe {
        sift_rs_owned_drop((*j).owned);
        (*j).rs = ptr::null_mut();
        (*j).owned = ptr::null_mut();
        sift_host_free(j);
    }
}

/* ---- Star Radix Store shells ---- */

pub unsafe extern "C" fn sift_star_radix_new(cx: *mut c_void) -> *mut CSiftStarRadix {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let rx =
            pg_alloc_in(cx.cast(), size_of::<CSiftStarRadix>(), true)?.cast::<CSiftStarRadix>();
        // SAFETY: `rx` is freshly zero-allocated.
        unsafe {
            (*rx).cx = cx.cast();
            (*rx).nparts = 1;
        }
        out = rx;
        Ok(())
    });
    out
}

pub unsafe extern "C" fn sift_star_radix_free(rx: *mut CSiftStarRadix) {
    if rx.is_null() {
        return;
    }
    // SAFETY: `rx` is valid.
    unsafe {
        if !(*rx).parts.is_null() {
            spill_free((*rx).parts);
        }
        if !(*rx).nulls.is_null() {
            spill_free((*rx).nulls);
        }
        if !(*rx).scan_buf.is_null() {
            sift_host_free((*rx).scan_buf);
        }
        if !(*rx).pend_cx.is_null() {
            pg_mcxt_delete((*rx).pend_cx);
        }
        sift_bytes_free((&raw mut (*rx).rec).cast());
        sift_host_free(rx);
    }
}

pub unsafe extern "C" fn sift_star_radix_put(
    rx: *mut CSiftStarRadix,
    sh: *const CSiftStarShape,
    row: *const CSiftStarRow,
    is_null: bool,
) {
    // SAFETY: `pg_rs_call` propagates errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_star_radix_put(rx, sh, row, is_null, eb)
        })
    };
}

pub unsafe extern "C" fn sift_star_radix_spill_dim(
    rx: *mut CSiftStarRadix,
    dim: *const CSiftStarDim,
    nparts: u32,
) {
    // SAFETY: `pg_rs_call` propagates errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_star_radix_spill_dim(rx, dim, nparts, eb)
        })
    };
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_star_radix_load(
    rx: *mut CSiftStarRadix,
    part: u32,
    sh: *const CSiftStarShape,
    dim: *mut CSiftStarDim,
    chunked: bool,
    rewind: bool,
    in_keys: bool,
    chunk_more: *mut bool,
) -> bool {
    let mut fits = false;
    // SAFETY: `pg_rs_call` propagates errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_star_radix_load(
                rx, part, sh, dim, chunked, rewind, in_keys, chunk_more, &mut fits, eb,
            )
        });
    }
    fits
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_star_radix_fit(
    rx: *mut CSiftStarRadix,
    part: u32,
    sh: *const CSiftStarShape,
    dim: *mut CSiftStarDim,
    max_parts: u32,
    can_repart: bool,
    nparts_io: *mut u32,
    chunk_more: *mut bool,
) -> bool {
    let mut fits = false;
    // SAFETY: `pg_rs_call` propagates errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_star_radix_fit(
                rx, part, sh, dim, max_parts, can_repart, nparts_io, chunk_more, &mut fits, eb,
            )
        });
    }
    fits
}

fn mcxt_switch(cx: *mut sift_abi::HostMemCtx) -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    let mut a = planner::MemoryContextSwitchTo::default();

    a.arg0 = cx.cast();
    a.execute()?;
    Ok(a.value0 as usize as *mut sift_abi::HostMemCtx)
}

pub unsafe extern "C" fn sift_star_radix_stream_nulls(
    rx: *mut CSiftStarRadix,
    sh: *const CSiftStarShape,
    d: c_int,
    emit: *const c_void,
    ctx: *mut c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        crate::plan::bridge::support::pg_call(|| {
            let mut ca = planner::MemAllocsetCreate::default();

            ca.arg0 = (*rx).cx.cast();
            ca.arg2 = c"sift agg star NULL keys".as_ptr().cast_mut().cast();
            ca.execute()?;
            let cx = ca.value0 as usize as *mut c_void;
            let old = mcxt_switch(cx.cast())?;
            let nulls = (*rx).nulls;
            let res = (|| -> Result<(), SiftError> {
                host_result!(spill_rewind(nulls, 0))?;
                let mut batch: CSiftStarDim = core::mem::zeroed();
                let mut row: CSiftStarRow = core::mem::zeroed();
                sift_star_dim_init(&mut batch, sh);
                loop {
                    let more = sift_pg_base::guard::host_out(false, |output, e2| {
                        sift_rs_star_radix_get(rx, nulls, 0, sh, &mut row, output, e2)
                    })?;
                    if more && sift_star_dim_add(&mut batch, &row) {
                        continue;
                    }
                    host_result!(sift_rs_star_dim_finish(&mut batch))?;
                    let _ = mcxt_switch(old)?;
                    let mut ea = planner::SiftStarUnmatchedFn::default();

                    ea.number1 = i64::from(d);
                    ea.arg0 = emit.cast_mut();
                    ea.arg1 = ctx;
                    ea.arg2 = (&raw mut batch).cast();
                    ea.execute()?;
                    let _ = mcxt_switch(cx.cast())?;
                    pg_mcxt_reset(cx.cast());
                    sift_star_dim_init(&mut batch, sh);
                    if more && !sift_star_dim_add(&mut batch, &row) {
                        return Err(err_limit(
                            "a row of a dimension of the star join does not fit one allocation",
                            "Run the statement with sift.enable_agg = off.",
                        ));
                    }
                    if !more {
                        break;
                    }
                }
                Ok(())
            })();
            let _ = mcxt_switch(old);
            pg_mcxt_delete(cx.cast());
            res
        });
    }
}

/* ---- jsonb_array_elements_text & array length AST helpers ---- */

pub unsafe extern "C" fn sift_agg_elems_rte(
    rtf: *const c_void,
    v: *const c_void,
    out: *mut CSiftAggElemRte,
) -> bool {
    let mut ok = false;
    // SAFETY: no Drop locals live across `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut a = planner::AggUnnestArrayRte::default();

            a.arg0 = v.cast_mut();
            a.arg1 = out.cast();
            a.arg2 = rtf.cast_mut();
            let st = a.call(eb);
            if st.is_ok() {
                (*out).r#fn = SAGG_E_ELEMS_TEXT;
                ok = a.value0 as u32 == JSONBOID && a.number1 == 1;
            }
            st
        });
    }
    ok
}

pub unsafe extern "C" fn sift_agg_elems_seed(
    r: *const CSiftAggLeaves,
    e: *mut CSiftAggXElem,
    key: *const c_char,
    att: c_int,
    names: *mut *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            if !*(*r).json.add(att as usize) {
                return Ok(());
            }
            let gl = sift_agg_unnest_group_of(r, att, key);
            (*e).group_leaf = gl;
            if gl < 0 {
                return Ok(());
            }
            let cl = sift_agg_elems_leaf(r, att, gl);
            (*e).col_leaf[0] = cl;
            if cl < 0 {
                return Ok(());
            }
            // Wait: `sift_agg_leaf_holds` takes `const SiftColDef *`; use `size_of` of `SiftColDef` from f2_part_l0_ffi!
            let col_ptr = (*(*r).schema)
                .cols
                .cast::<sift_pg_base::abi::SiftColDef>()
                .add(cl as usize);
            let typ = sift_rs_un_select_elems_type(
                (*e).r#fn,
                sift_agg_leaf_holds(TEXTOID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT2OID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT4OID, -1, col_ptr.cast()),
                sift_agg_leaf_holds(INT8OID, -1, col_ptr.cast()),
            );
            (*e).col_type[0] = typ;
            if typ == 0 {
                return Ok(());
            }
            let mut a = planner::ListMake1::default();

            a.arg0 = c"value".as_ptr().cast_mut().cast();
            a.execute()?;

            (*e).ncols = 1;
            *names = a.value0 as usize as *mut c_void;

            ok = true;
            Ok(())
        });
        ok
    }
}

fn length_lane(funcid: u32, args: *const c_void) -> c_int {
    if funcid == F_CARDINALITY {
        return 1;
    }
    if funcid == F_ARRAY_LENGTH && list_len(args) >= 2 {
        let dim = list_nth(args, 1);
        if node_kind(dim) == 2 {
            let mut c = [0u64; 4];
            let _ = leaf_q(2, dim, c.as_mut_ptr().cast(), 0);
            if c[0] == 0 && (c[3] as i64) == 1 {
                return 2;
            }
        }
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_length_vars_node(
    n: *mut c_void,
    p: *mut c_void,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            if !n.is_null() && node_kind(n) == 3 {
                let mut fi = [0u64; 5];
                let _ = leaf_q(2, n, fi.as_mut_ptr().cast(), 1);
                let args = fi[4] as usize as *const sift_abi::PgList;
                let lane = length_lane(fi[0] as u32, args.cast());
                if lane != 0 && list_len(args.cast()) >= 1 {
                    let arg = list_nth(args.cast(), 0);
                    let mut pi = [0u64; 11];
                    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 1);
                    let relid = pi[4] as u32;
                    if node_kind(arg) == 1 {
                        let mut vi = [0u64; 6];
                        let _ = leaf_q(2, arg, vi.as_mut_ptr().cast(), 3);
                        let varno = vi[0] as u32;
                        let varattno = vi[1] as i64 as i16;
                        let levelsup = vi[2] as u32;
                        if varno == relid && levelsup == 0 && varattno > 0 {
                            let nc = (pi[5] as usize).min(INDEX_MAX_KEYS);
                            let ikeys = pi[6] as usize as *const c_int;
                            let first_p = pi[8] as usize as *const c_int;
                            let schema_p = pi[9] as usize as *const c_void;
                            let mut first = [0; INDEX_MAX_KEYS];
                            let mut arrlen = [false; INDEX_MAX_KEYS];
                            for a_i in 0..nc {
                                let f = *first_p.add(a_i + 1);
                                first[a_i] = f;
                                arrlen[a_i] =
                                    leaf_q(1, schema_p, f as usize as *const c_void, 12) != 0;
                            }
                            let leaf = sift_rs_un_resolve_length_leaf(
                                ikeys.is_null(),
                                varattno,
                                pi[3] as c_int,
                                pi[2] as c_int,
                                lane,
                                ikeys,
                                first.as_ptr(),
                                arrlen.as_ptr(),
                                nc as c_int,
                            );
                            if (0..SIFT_AGG_JVIRT_SPAN).contains(&leaf) {
                                let mut a = planner::MakeVar::default();

                                a.value0 = u64::from(relid);
                                a.number1 = i64::from(SIFT_AGG_JHELD_VATT + leaf);
                                a.value1 = u64::from(INT4OID);
                                a.execute()?;
                                out = a.value0 as usize as *mut c_void;
                                return Ok(());
                            }
                        }
                    }
                }
            }
            let mut a = planner::ExpressionTreeMutator::default();

            a.arg0 = n;
            a.arg2 = p;
            a.execute()?;
            out = a.value0 as usize as *mut c_void;
            Ok(())
        });
        out
    }
}

pub unsafe extern "C" fn sift_agg_unnest_length_vars(
    p: *mut c_void,
    qual: *mut c_void,
) -> *mut c_void {
    let mut pi = [0u64; 11];
    let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 1);
    if pi[0] == 0 || (pi[1] as u32) != SAGG_E_UNNEST || (pi[2] as i64) < 0 {
        return qual;
    }
    // SAFETY: `p` and `qual` are valid.
    unsafe { sift_rs_plan_length_vars_node(qual, p) }
}
