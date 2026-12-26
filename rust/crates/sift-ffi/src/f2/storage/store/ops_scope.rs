//! Format 2.0 `SiftScopeOps` callbacks (replaces `f2_store_pg_ops_scope.c` and
//! `store_ops_ffi.rs`'s scope memo shims).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_f2_part::store_ops::{
    ScopeMemoKey, ScopePlanMemo, merge_scope_time_windows, twohop_dirty_lookup_pages_cost,
};
use sift_host::SiftError;

use crate::agg2_planner_ffi::col_scope_keys::{sift_keymap_same_kind, sift_scope_word_type};

use super::pg_ops::{
    pg_close_rel, pg_errctx_pop, pg_errctx_push, pg_fresh_snap, pg_open_rel, pg_scope_l2_find,
    pg_synopsis_find_key, pg_synopsis_may_have_key, pg_unreg_snap,
};
use super::store_open_impl;
use super::types::{
    CSiftScopeMembers, CSiftScopePlanSynopsis, CSiftScopeRouter, CSiftScopeSpan, CStorePgOp,
    PG_USECS_PER_DAY, SIFT_COLT_DATE, SIFT_DERIVED_READY, SIFT_SSYN_CLUSTERED,
    SIFT_SSYN_HAS_SUMMARY, run_store, store_op,
};

const SCOPE_LAYOUT_BYTES: usize = 13216;
#[allow(unused_imports)]
use crate::f2::consts::SCOPE_META_BYTES;

thread_local! {
    static SCOPE_MEMO: RefCell<ScopePlanMemo> = RefCell::new(ScopePlanMemo::new());
}

fn scope_layout_storage(
    rel: *mut c_void,
    summary: *mut c_void,
    ord: c_int,
    out: *mut c_void,
) -> Result<bool, SiftError> {
    let mut op = CStorePgOp {
        n0: 1,
        p0: rel,
        p1: summary,
        p2: out,
        n1: ord,
        ..Default::default()
    };
    // `SiftF2ScopeLayout` and `SiftScopeLayout` have identical 13216-byte layouts.
    let _ = SCOPE_LAYOUT_BYTES;
    store_op(22, &mut op)?;
    Ok(op.b0)
}

fn scope_time_span(
    rel: *mut c_void,
    quals: *const c_void,
    nquals: c_int,
) -> Result<CSiftScopeSpan, SiftError> {
    let s = store_open_impl(rel)?;
    // SAFETY: `s` is valid.
    let leaf = unsafe { c_int::from((*s).spec.time_cols[0]) - 1 };
    if leaf < 0 {
        return Ok(CSiftScopeSpan {
            all: true,
            ..Default::default()
        });
    }
    // SAFETY: `s.schema.cols` covers `leaf`.
    let (attno, col_type) = unsafe {
        let d = &*(*(*s).schema).cols.add(leaf as usize);
        (c_int::from(d.attno), c_int::from(d.r#type))
    };
    let unit = if col_type == c_int::from(SIFT_COLT_DATE) {
        PG_USECS_PER_DAY
    } else {
        1
    };
    let cap = nquals.max(1) as usize;
    let mut los = vec![0i64; cap];
    let mut his = vec![0i64; cap];
    let mut op = CStorePgOp {
        n0: 3,
        p0: rel,
        p1: s.cast(),
        p2: quals.cast_mut(),
        p3: los.as_mut_ptr().cast(),
        p4: his.as_mut_ptr().cast(),
        n1: attno,
        n2: nquals,
        u0: leaf as u64,
        ..Default::default()
    };
    store_op(22, &mut op)?;
    if !op.b0 {
        return Ok(CSiftScopeSpan::default());
    }
    let nw = op.u1 as usize;
    let wins: Vec<(i64, i64)> = los[..nw]
        .iter()
        .copied()
        .zip(his[..nw].iter().copied())
        .collect();
    let (lo, hi, hi_open, all) = merge_scope_time_windows(&wins, unit);
    Ok(CSiftScopeSpan {
        lo,
        hi,
        hi_open,
        all,
        pad: [0; 6],
    })
}

fn with_scope_meta<F>(base_oid: u32, summary_oid: u32, ord: c_int, f: F) -> Result<bool, SiftError>
where
    F: FnOnce(*mut c_void, *const c_void) -> Result<bool, SiftError>,
{
    let base = pg_open_rel(base_oid, 1)?;
    let summary = if summary_oid != 0 {
        let mut so = CStorePgOp {
            n0: 2,
            u0: u64::from(summary_oid),
            ..Default::default()
        };
        match store_op(0, &mut so) {
            Ok(()) => so.p0,
            Err(e) => {
                if !base.is_null() {
                    pg_close_rel(base, 0);
                }
                return Err(e);
            }
        }
    } else {
        ptr::null_mut()
    };
    let owner = if !summary.is_null() { summary } else { base };
    let mut ok = false;
    let mut err_out = None;
    if !base.is_null() && (summary_oid == 0 || !summary.is_null()) {
        let mut meta = vec![0u8; SCOPE_META_BYTES];
        let mut open = CStorePgOp {
            n0: 6,
            p0: owner,
            p1: base,
            p2: meta.as_mut_ptr().cast(),
            n1: ord,
            ..Default::default()
        };
        match store_op(22, &mut open) {
            Ok(()) => {
                let opened = open.b0;
                if opened {
                    match f(owner, meta.as_ptr().cast()) {
                        Ok(v) => ok = v,
                        Err(e) => err_out = Some(e),
                    }
                }
                let mut end = CStorePgOp {
                    n0: 7,
                    p0: owner,
                    p1: meta.as_mut_ptr().cast(),
                    b0: opened,
                    ..Default::default()
                };
                let _ = store_op(22, &mut end);
            }
            Err(e) => err_out = Some(e),
        }
    }
    if !summary.is_null() {
        pg_close_rel(summary, 2);
    }
    if !base.is_null() {
        pg_close_rel(base, 0);
    }
    if let Some(e) = err_out {
        return Err(e);
    }
    Ok(ok)
}

fn load_fresh_scope_synopsis(
    summary_oid: u32,
    ord: c_int,
    syn: &mut CSiftScopePlanSynopsis,
) -> Result<bool, SiftError> {
    if summary_oid == 0 {
        return Ok(false);
    }
    let summary = pg_open_rel(summary_oid, 2)?;
    if summary.is_null() {
        return Ok(false);
    }
    let res = (|| -> Result<bool, SiftError> {
        let mut rd = CStorePgOp {
            n0: 13,
            p0: summary,
            p1: (syn as *mut CSiftScopePlanSynopsis).cast(),
            ..Default::default()
        };
        store_op(22, &mut rd)?;
        if !rd.b0
            || (syn.flags & SIFT_SSYN_HAS_SUMMARY) == 0
            || syn.derived_state != SIFT_DERIVED_READY
        {
            return Ok(false);
        }
        let snap = pg_fresh_snap()?;
        if snap.is_null() {
            return Ok(false);
        }
        let mut unch = CStorePgOp {
            n0: 11,
            p0: summary,
            p1: (syn as *mut CSiftScopePlanSynopsis).cast(),
            p2: snap,
            n1: ord,
            ..Default::default()
        };
        let r = store_op(22, &mut unch);
        pg_unreg_snap(snap);
        r?;
        Ok(unch.b0)
    })();
    pg_close_rel(summary, 2);
    res
}

fn scope_memo_stamp(nkeys: c_int) -> Result<Option<(u64, u64, u32)>, SiftError> {
    if nkeys < 0 {
        return Ok(None);
    }
    let mut mp = CStorePgOp {
        n0: 16,
        ..Default::default()
    };
    store_op(22, &mut mp)?;
    if mp.p0.is_null() {
        return Ok(None);
    }
    let mut ri = CStorePgOp::default();
    store_op(2, &mut ri)?;
    Ok(Some((mp.u0, ri.i0 as u64, ri.i1 as u32)))
}

fn memo_key(base_oid: u32, summary_oid: u32, ord: c_int, ks: &[i64]) -> ScopeMemoKey {
    ScopeMemoKey {
        base_oid,
        summary_oid,
        ord,
        keys: ks.to_vec(),
    }
}

// ---- Vtable callbacks exported to `f2_store_pg.c` ----

/// # Safety
/// `SiftScopeOps.readable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_readable(rel: *mut c_void) -> bool {
    run_store(rel, false, || {
        let mut op = CStorePgOp {
            n0: 0,
            p0: rel,
            ..Default::default()
        };
        store_op(22, &mut op)?;
        Ok(op.b0)
    })
}

/// # Safety
/// `SiftScopeOps.layout`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_layout(
    rel: *mut c_void,
    ord: c_int,
    out: *mut c_void,
) -> bool {
    run_store(rel, false, || scope_layout_storage(rel, rel, ord, out))
}

/// # Safety
/// `SiftScopeOps.derived_layout`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_derived_layout(
    base: *mut c_void,
    summary: *mut c_void,
    out: *mut c_void,
) -> bool {
    run_store(base, false, || scope_layout_storage(base, summary, 0, out))
}

/// # Safety
/// `SiftScopeOps.key_codes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_key_codes(key_type: u32, typid: u32) -> bool {
    sift_keymap_same_kind(key_type, typid) || (sift_scope_word_type(key_type) && typid == key_type)
}

/// # Safety
/// `SiftScopeOps.key_members`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_key_members(
    heap: *mut c_void,
    rel: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    key_type: u32,
    keys: *const u64,
    nkeys: c_int,
    member_type: u32,
    quals: *const c_void,
    nquals: c_int,
    cx: *mut c_void,
    by_key: bool,
    out: *mut CSiftScopeMembers,
    router: *mut *const c_void,
) {
    run_store(rel, (), || {
        let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
        pg_errctx_push(&mut errctx, rel)?;
        let res = (|| -> Result<(), SiftError> {
            let mut kc = CStorePgOp {
                n0: 2,
                p0: rel,
                p1: keys.cast_mut().cast(),
                n1: ord,
                n2: nkeys,
                u0: u64::from(key_type),
                ..Default::default()
            };
            store_op(22, &mut kc)?;
            let (km, codes, n) = (kc.p2, kc.p3.cast::<i64>(), kc.u1 as u32);
            let mut km_op = CStorePgOp {
                n0: 4,
                p0: heap,
                p1: rel,
                p2: snap,
                p3: km,
                p4: codes.cast(),
                p5: out.cast(),
                n1: ord,
                u0: u64::from(n),
                u1: u64::from(member_type),
                b0: by_key,
                ..Default::default()
            };
            store_op(22, &mut km_op)?;
            let count = if by_key { n as usize } else { 1 };
            for i in 0..count {
                // SAFETY: `router` and `out` hold `count` entries.
                unsafe { router.add(i).write(ptr::null()) };
                let (on, om) = unsafe { ((*out.add(i)).n, (*out.add(i)).member) };
                if on > 0 && !om.is_null() {
                    let span = scope_time_span(rel, quals, nquals)?;
                    let mut br = CStorePgOp {
                        n0: 5,
                        p0: rel,
                        p1: snap,
                        // SAFETY: `codes` holds `n` entries.
                        p2: unsafe { codes.add(i) }.cast(),
                        p3: km,
                        p4: (&raw const span).cast_mut().cast(),
                        n1: ord,
                        u0: if by_key { 1 } else { u64::from(n) },
                        u1: cx as usize as u64,
                        ..Default::default()
                    };
                    store_op(22, &mut br)?;
                    // SAFETY: `router` covers `i`.
                    unsafe { router.add(i).write(br.p5.cast_const()) };
                }
            }
            Ok(())
        })();
        pg_errctx_pop(&mut errctx);
        res
    });
}

/// # Safety
/// `SiftScopeOps.upper_paths`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_upper_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
) {
    run_store(ptr::null_mut(), (), || {
        let mut op = CStorePgOp {
            n0: 24,
            p0: root,
            p1: input_rel,
            p2: output_rel,
            p3: extra,
            ..Default::default()
        };
        store_op(22, &mut op)
    });
}

/// # Safety
/// `SiftScopeOps.topk_paths`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_topk_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) {
    run_store(ptr::null_mut(), (), || {
        let mut op = CStorePgOp {
            n0: 25,
            p0: root,
            p1: input_rel,
            p2: output_rel,
            ..Default::default()
        };
        store_op(22, &mut op)
    });
}

#[allow(clippy::too_many_arguments)]
fn scope_route_op(
    n0: c_int,
    root: *mut c_void,
    fact: *mut c_void,
    other: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    p5: *mut c_void,
    u0: u64,
) -> bool {
    run_store(ptr::null_mut(), false, || {
        let mut op = CStorePgOp {
            n0,
            p0: root,
            p1: fact,
            p2: other,
            p3: ix,
            p4: ord.cast(),
            p5,
            n1: c_int::from(fact_att),
            n2: c_int::from(pairs_att),
            u0,
            ..Default::default()
        };
        store_op(22, &mut op)?;
        Ok(op.b0)
    })
}

/// # Safety
/// `SiftScopeOps.route_key`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_route_key(
    root: *mut c_void,
    fact: *mut c_void,
    pairs: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    keys: *mut *mut c_void,
    summary: *mut u32,
) -> bool {
    scope_route_op(
        26,
        root,
        fact,
        pairs,
        ix,
        fact_att,
        pairs_att,
        ord,
        keys.cast(),
        summary as usize as u64,
    )
}

/// # Safety
/// `SiftScopeOps.route_member`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_route_member(
    root: *mut c_void,
    fact: *mut c_void,
    dim: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    ord: *mut c_int,
    summary: *mut u32,
) -> bool {
    scope_route_op(27, root, fact, dim, ix, fact_att, 0, ord, summary.cast(), 0)
}

/// # Safety
/// `SiftScopeOps.key_rows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_key_rows(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows: *mut u64,
) -> bool {
    run_store(ptr::null_mut(), false, || {
        // SAFETY: `rows` is writable; `keys` holds `nkeys` elements.
        unsafe { rows.write(0) };
        if summary_oid == 0 {
            return Ok(false);
        }
        let ks = unsafe { crate::guard::opt_slice(keys, nkeys.max(0) as usize) };
        let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
        // SAFETY: zero-initialized POD struct.
        let syn_ref = unsafe { syn.assume_init_mut() };
        if load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
            let mut total = 0u64;
            for &k in ks {
                let fk_p = pg_synopsis_find_key(syn_ref, k)?;
                if !fk_p.is_null() {
                    // SAFETY: `fk.p2` is a valid `CSiftScopePlanSynopsisKey`.
                    total += unsafe { (*fk_p).row_count };
                } else {
                    if pg_synopsis_may_have_key(syn_ref, k)? {
                        total += syn_ref.median_key_rows;
                    }
                }
            }
            // SAFETY: `rows` is writable.
            unsafe { rows.write(total) };
            return Ok(true);
        }
        let stamp = scope_memo_stamp(nkeys)?;
        if let Some((epoch, inval, cid)) = stamp {
            let mk = memo_key(base_oid, summary_oid, ord, ks);
            if let Some((ok, r)) =
                SCOPE_MEMO.with(|m| m.borrow_mut().lookup_rows(epoch, &mk, inval, cid))
            {
                // SAFETY: `rows` is writable.
                unsafe { rows.write(r) };
                return Ok(ok);
            }
        }
        let mut total = 0u64;
        let ok = with_scope_meta(base_oid, summary_oid, ord, |owner, meta| {
            let snap = pg_fresh_snap()?;
            if snap.is_null() {
                return Ok(false);
            }
            let res = (|| -> Result<bool, SiftError> {
                let mut unch = CStorePgOp {
                    n0: 10,
                    p0: owner,
                    p1: meta.cast_mut(),
                    p2: snap,
                    n1: ord,
                    ..Default::default()
                };
                store_op(22, &mut unch)?;
                if !unch.b0 {
                    return Ok(false);
                }
                for &k in ks {
                    if let Some(rc) = pg_scope_l2_find(meta, k)? {
                        total += rc;
                    }
                }
                Ok(true)
            })();
            pg_unreg_snap(snap);
            res
        })?;
        // SAFETY: `rows` is writable.
        unsafe { rows.write(total) };
        if let Some((epoch, inval, cid)) = stamp {
            let mk = memo_key(base_oid, summary_oid, ord, ks);
            SCOPE_MEMO.with(|m| m.borrow_mut().store_rows(epoch, mk, inval, cid, ok, total));
        }
        Ok(ok)
    })
}

/// # Safety
/// `SiftScopeOps.topk_window_in_reach`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_topk_window_in_reach(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool {
    run_store(ptr::null_mut(), true, || {
        let mut in_reach = true;
        let _ = with_scope_meta(base_oid, summary_oid, ord, |_owner, meta| {
            let mut op = CStorePgOp {
                n0: 17,
                p0: meta.cast_mut(),
                p1: keys.cast_mut().cast(),
                n1: nkeys,
                i0: hi,
                n2: want,
                ..Default::default()
            };
            store_op(22, &mut op)?;
            in_reach = op.b0;
            Ok(true)
        })?;
        Ok(in_reach)
    })
}

/// # Safety
/// `SiftScopeOps.key_summary_state`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_key_summary_state(
    base_oid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    published: *mut bool,
    dirty_members: *mut c_int,
    dirty_lookup_pages: *mut f64,
) -> bool {
    run_store(ptr::null_mut(), false, || {
        let ks = unsafe { crate::guard::opt_slice(keys, nkeys.max(0) as usize) };
        let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
        // SAFETY: zero-initialized POD struct.
        let syn_ref = unsafe { syn.assume_init_mut() };
        if load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
            let mut pub_v = false;
            for &k in ks {
                if pg_synopsis_may_have_key(syn_ref, k)? {
                    pub_v = true;
                    break;
                }
            }
            // SAFETY: out pointers are writable.
            unsafe {
                published.write(pub_v);
                dirty_members.write(0);
                if !dirty_lookup_pages.is_null() {
                    dirty_lookup_pages.write(0.0);
                }
            }
            return Ok(true);
        }
        let stamp = scope_memo_stamp(nkeys)?;
        if let Some((epoch, inval, cid)) = stamp {
            let mk = memo_key(base_oid, summary_oid, ord, ks);
            if let Some(v) =
                SCOPE_MEMO.with(|m| m.borrow_mut().lookup_state(epoch, &mk, inval, cid))
            {
                // SAFETY: out pointers are writable.
                unsafe {
                    published.write(v.published);
                    dirty_members.write(v.dirty_members);
                    if !dirty_lookup_pages.is_null() {
                        dirty_lookup_pages.write(v.dirty_lookup_pages);
                    }
                }
                return Ok(v.ok);
            }
        }
        let mut pub_v = false;
        let mut dm_v: c_int = 0;
        let mut pages_v = 0.0f64;
        let ok = with_scope_meta(base_oid, summary_oid, ord, |owner, meta| {
            let snap = pg_fresh_snap()?;
            pub_v = false;
            dm_v = 0;
            pages_v = 0.0;
            let res = (|| -> Result<bool, SiftError> {
                for &k in ks {
                    if pg_scope_l2_find(meta, k)?.is_some() {
                        pub_v = true;
                        break;
                    }
                }
                if !snap.is_null() {
                    let mut ed = CStorePgOp {
                        n0: 18,
                        p0: owner,
                        p1: meta.cast_mut(),
                        p2: snap,
                        p3: keys.cast_mut().cast(),
                        n1: ord,
                        n2: nkeys,
                        ..Default::default()
                    };
                    store_op(22, &mut ed)?;
                    if !ed.b0 {
                        dm_v = -1;
                    } else {
                        dm_v = ed.u0 as c_int;
                        if dm_v > 0 && !dirty_lookup_pages.is_null() {
                            let mut th = CStorePgOp {
                                n0: 19,
                                p0: owner,
                                n1: ord,
                                ..Default::default()
                            };
                            store_op(22, &mut th)?;
                            if th.b0 {
                                let mut ri = CStorePgOp {
                                    p0: owner,
                                    ..Default::default()
                                };
                                store_op(2, &mut ri)?;
                                pages_v = twohop_dirty_lookup_pages_cost(
                                    ri.u2 as f64,
                                    th.d0,
                                    th.d1,
                                    th.i0 as f64,
                                    dm_v,
                                );
                            }
                        }
                    }
                }
                Ok(true)
            })();
            if !snap.is_null() {
                pg_unreg_snap(snap);
            }
            res
        })?;
        // SAFETY: out pointers are writable.
        unsafe {
            published.write(pub_v);
            dirty_members.write(dm_v);
            if !dirty_lookup_pages.is_null() {
                dirty_lookup_pages.write(pages_v);
            }
        }
        if let Some((epoch, inval, cid)) = stamp {
            let mk = memo_key(base_oid, summary_oid, ord, ks);
            SCOPE_MEMO.with(|m| {
                m.borrow_mut()
                    .store_state(epoch, mk, inval, cid, ok, pub_v, dm_v, pages_v);
            });
        }
        Ok(ok)
    })
}

/// # Safety
/// `SiftScopeOps.route_share_est`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_route_share_est(
    summary_oid: u32,
    ord: c_int,
    keys: *const i64,
    nkeys: c_int,
    share_out: *mut f64,
) -> bool {
    if nkeys <= 0 {
        return false;
    }
    run_store(ptr::null_mut(), false, || {
        let mut syn = MaybeUninit::<CSiftScopePlanSynopsis>::zeroed();
        // SAFETY: zero-initialized POD struct.
        let syn_ref = unsafe { syn.assume_init_mut() };
        if !load_fresh_scope_synopsis(summary_oid, ord, syn_ref)? {
            return Ok(false);
        }
        if (syn_ref.flags & SIFT_SSYN_CLUSTERED) == 0 || syn_ref.total_granules == 0 {
            return Ok(false);
        }
        let ks = unsafe { crate::guard::opt_slice(keys, nkeys as usize) };
        let mut grans = 0u64;
        for &k in ks {
            let fk_p = pg_synopsis_find_key(syn_ref, k)?;
            if !fk_p.is_null() {
                // SAFETY: `fk.p2` points to `CSiftScopePlanSynopsisKey`.
                grans += u64::from(unsafe { (*fk_p).granule_count });
            } else {
                if pg_synopsis_may_have_key(syn_ref, k)? {
                    return Ok(false);
                }
            }
        }
        let share = ((grans as f64) / (syn_ref.total_granules as f64)).min(1.0);
        // SAFETY: `share_out` is writable.
        unsafe { share_out.write(share) };
        Ok(true)
    })
}

fn build_router_common(
    index: *mut c_void,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    cx: *mut c_void,
    member: bool,
) -> Result<*const c_void, SiftError> {
    let mut errctx = [0u8; super::types::SIFT_ERRCTX_BYTES];
    pg_errctx_push(&mut errctx, index)?;
    let mut op = CStorePgOp {
        n0: 20,
        p0: index,
        p1: summary,
        p2: snap,
        p3: keys.cast_mut().cast(),
        n1: ord,
        n2: nkeys,
        u0: cx as usize as u64,
        b0: member,
        ..Default::default()
    };
    let r = store_op(22, &mut op);
    pg_errctx_pop(&mut errctx);
    r?;
    Ok(op.p4.cast_const())
}

/// # Safety
/// `SiftScopeOps.build_router`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_build_router(
    index: *mut c_void,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    cx: *mut c_void,
) -> *const c_void {
    run_store(index, ptr::null(), || {
        build_router_common(index, summary, ord, snap, keys, nkeys, cx, false)
    })
}

/// # Safety
/// `SiftScopeOps.build_member_router`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_build_member_router(
    index: *mut c_void,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    members: *const i64,
    nmembers: c_int,
    cx: *mut c_void,
) -> *const c_void {
    run_store(index, ptr::null(), || {
        build_router_common(index, summary, ord, snap, members, nmembers, cx, true)
    })
}

/// # Safety
/// `SiftScopeOps.probe_members`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_probe_members(
    index: *mut c_void,
    summary: *mut c_void,
    ord: c_int,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: c_int,
    members: *const i64,
    nmembers: c_int,
    keep: *mut bool,
) -> bool {
    run_store(index, false, || {
        let mut op = CStorePgOp {
            n0: 21,
            p0: index,
            p1: summary,
            p2: snap,
            p3: keys.cast_mut().cast(),
            p4: members.cast_mut().cast(),
            p5: keep.cast(),
            n1: ord,
            u0: nkeys.max(0) as u64,
            u1: nmembers.max(0) as u64,
            ..Default::default()
        };
        store_op(22, &mut op)?;
        Ok(op.b0)
    })
}

/// # Safety
/// `SiftScopeOps.router_counts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_router_counts(
    r: *const CSiftScopeRouter,
    kept: *mut i64,
    total: *mut i64,
) {
    // SAFETY: `r`, `kept`, `total` are valid pointers.
    unsafe {
        kept.write((*r).kept as i64);
        total.write(i64::from((*r).n));
    }
}
