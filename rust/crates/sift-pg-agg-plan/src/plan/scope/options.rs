use core::cell::RefCell;
use core::ffi::c_int;
use sift_scope_plan::route_plan::{
    RouteMemoCaches, RouteMemoKey, RouteShareMemoEntry, RouteWhyCode,
};
sift_pg_base::pg_backend_local! {
    static ROUTE_MEMO_TLS: RefCell<RouteMemoCaches> = RefCell::new(RouteMemoCaches::new());
}
#[derive(Debug)]
pub struct RouteShareCacheGetRsArgs<'a0> {
    pub cache_epoch: u64,
    pub max_entries: usize,
    pub inval: u64,
    pub cid: u32,
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: c_int,
    pub member_col: c_int,
    pub keys: &'a0 [i64],
    pub jsbp: c_int,
}
pub fn route_share_cache_get_rs(
    RouteShareCacheGetRsArgs {
        cache_epoch,
        max_entries,
        inval,
        cid,
        relid,
        summary_oid,
        ord,
        member_col,
        keys,
        jsbp,
    }: RouteShareCacheGetRsArgs<'_>,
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
#[derive(Debug)]
pub struct RouteShareCachePutRsArgs<'a0> {
    pub cache_epoch: u64,
    pub max_entries: usize,
    pub inval: u64,
    pub cid: u32,
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: c_int,
    pub member_col: c_int,
    pub keys: &'a0 [i64],
    pub jsbp: c_int,
    pub share: f64,
    pub why_code: u8,
    pub used_join_share: bool,
}
pub fn route_share_cache_put_rs(
    RouteShareCachePutRsArgs {
        cache_epoch,
        max_entries,
        inval,
        cid,
        relid,
        summary_oid,
        ord,
        member_col,
        keys,
        jsbp,
        share,
        why_code,
        used_join_share,
    }: RouteShareCachePutRsArgs<'_>,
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
#[derive(Debug)]
pub struct RouteExactCacheGetRsArgs<'a0> {
    pub cache_epoch: u64,
    pub max_entries: usize,
    pub inval: u64,
    pub cid: u32,
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: c_int,
    pub keys: &'a0 [i64],
}
pub fn route_exact_cache_get_rs(
    RouteExactCacheGetRsArgs {
        cache_epoch,
        max_entries,
        inval,
        cid,
        relid,
        summary_oid,
        ord,
        keys,
    }: RouteExactCacheGetRsArgs<'_>,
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
#[derive(Debug)]
pub struct RouteExactCachePutRsArgs<'a0> {
    pub cache_epoch: u64,
    pub max_entries: usize,
    pub inval: u64,
    pub cid: u32,
    pub relid: u32,
    pub summary_oid: u32,
    pub ord: c_int,
    pub keys: &'a0 [i64],
    pub exact: f64,
}
pub fn route_exact_cache_put_rs(
    RouteExactCachePutRsArgs {
        cache_epoch,
        max_entries,
        inval,
        cid,
        relid,
        summary_oid,
        ord,
        keys,
        exact,
    }: RouteExactCachePutRsArgs<'_>,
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
