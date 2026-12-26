use core::{ffi::c_int, slice};
use sift_scope_plan::legs::{ScopePair, pairs_distinct};

/// C-ABI mirror of `(member, key)` pair for `sift_scope_plan::legs::pairs_distinct`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftRsScopePair {
    pub member: i64,
    pub key: i64,
}

/// Sorts and deduplicates `(member, key)` pairs in place via `sift_scope_plan::legs::pairs_distinct`.
///
/// # Safety
/// `pairs` must hold `n` writable `SiftRsScopePair`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_scope_pairs_distinct(
    pairs: *mut SiftRsScopePair,
    n: usize,
) -> usize {
    if n <= 1 || pairs.is_null() {
        return n;
    }
    // SAFETY: caller guarantees `pairs` holds `n` writable elements.
    let sl = unsafe { slice::from_raw_parts_mut(pairs, n) };
    let mut vec: Vec<ScopePair> = sl
        .iter()
        .map(|p| ScopePair {
            member: p.member,
            key: p.key,
        })
        .collect();
    let kept = pairs_distinct(&mut vec);
    for (dst, src) in sl.iter_mut().zip(vec.iter()) {
        *dst = SiftRsScopePair {
            member: src.member,
            key: src.key,
        };
    }
    kept
}

use core::cell::RefCell;
use sift_scope_plan::route_plan::{
    RouteMemoCaches, RouteMemoKey, RouteShareMemoEntry, RouteWhyCode,
};

thread_local! {
    static ROUTE_MEMO_TLS: RefCell<RouteMemoCaches> = RefCell::new(RouteMemoCaches::new());
}

#[allow(clippy::too_many_arguments)]
pub fn route_share_cache_get_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    member_col: c_int,
    keys: &[i64],
    jsbp: c_int,
) -> Option<(f64, u8, bool)> {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS
        .with(|c| {
            c.borrow_mut()
                .get_share(cache_epoch, max_entries, inval, cid, &key, jsbp)
        })
        .map(|e| (e.share, e.why as u8, e.used_join_share))
}

#[allow(clippy::too_many_arguments)]
pub fn route_share_cache_put_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    member_col: c_int,
    keys: &[i64],
    jsbp: c_int,
    share: f64,
    why_code: u8,
    used_join_share: bool,
) {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col,
        keys: keys.to_vec(),
    };
    let entry = RouteShareMemoEntry {
        inval,
        cid,
        join_share_bp: jsbp,
        used_join_share,
        share,
        why: RouteWhyCode::from_u8(why_code),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .put_share(cache_epoch, max_entries, key, entry)
    });
}

#[allow(clippy::too_many_arguments)]
pub fn route_exact_cache_get_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: &[i64],
) -> Option<f64> {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col: 0,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .get_exact(cache_epoch, max_entries, inval, cid, &key)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn route_exact_cache_put_rs(
    cache_epoch: u64,
    max_entries: usize,
    inval: u64,
    cid: u32,
    relid: u32,
    summary_oid: u32,
    ord: c_int,
    keys: &[i64],
    exact: f64,
) {
    let key = RouteMemoKey {
        relid,
        summary_oid,
        ord,
        member_col: 0,
        keys: keys.to_vec(),
    };
    ROUTE_MEMO_TLS.with(|c| {
        c.borrow_mut()
            .put_exact(cache_epoch, max_entries, key, inval, cid, exact);
    });
}
