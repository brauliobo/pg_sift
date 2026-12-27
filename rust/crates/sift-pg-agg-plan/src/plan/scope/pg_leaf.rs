use crate::guard::run_ffi;
use crate::plan::scope::pg as scope_pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_vec::scope_plan::ScopeHost;
pub const PG_LOCK_NO_LOCK: u64 = 0;
pub const PG_LOCK_ACCESS_SHARE: u64 = 1;
unsafe extern "C" {
    pub static sift_agg_scope_path_methods: c_void;
    pub static sift_agg_scope_scan_methods: c_void;
    pub static sift_agg_scope_union_path_methods: c_void;
    pub static sift_agg_scope_union_semi_probe_methods: c_void;
}
#[inline]
pub unsafe fn scope_pg_call<R: Copy>(default: R, f: impl FnOnce() -> Result<R, SiftError>) -> R {
    let mut ret = default;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                ret = f()?;
                Ok(())
            })
        });
    }
    ret
}

#[inline]
pub fn cat(op: u32, a: u64, b: u64, c: i32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut buf = [0u64; 9];
    let n = args.len().min(buf.len());
    buf[..n].copy_from_slice(&args[..n]);
    crate::plan::scope::pg::cat::cat_ap(op, a, b, c, &buf)
}
#[inline]
pub fn exec(op: u32, a: u64, b: u64, c: i32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let mut buf = [0u64; 16];
    let n = args.len().min(buf.len());
    buf[..n].copy_from_slice(&args[..n]);
    crate::plan::scope::pg::exec::exec_ap(op, a, b, c, &buf)
}
pub type PgScopeExtFn<'a> =
    &'a dyn Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>;
pub struct PgScopeHost<'a> {
    ext_fn: PgScopeExtFn<'a>,
}
impl core::fmt::Debug for PgScopeHost<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PgScopeHost").finish_non_exhaustive()
    }
}
impl<'a> PgScopeHost<'a> {
    #[inline]
    pub fn new(ext_fn: PgScopeExtFn<'a>) -> Self {
        Self { ext_fn }
    }
    #[inline]
    pub fn bind<F>(f: F) -> F
    where
        F: Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>,
    {
        f
    }
}
macro_rules! scope_access {
    () => {
        #[inline]
        fn node_tag(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
            scope_pg::node_tag(a, b)
        }
        #[inline]
        fn slist_len(&self, l: u64) -> Result<i32, Self::Error> {
            scope_pg::list_len(l)
        }
        #[inline]
        fn slist_nth(&self, l: u64, i: i32) -> Result<u64, Self::Error> {
            scope_pg::list_nth(l, i)
        }
        #[inline]
        fn slist_nth_int(&self, l: u64, i: i32) -> Result<i32, Self::Error> {
            scope_pg::list_nth_int(l, i)
        }
        #[inline]
        fn slist_append(&self, l: u64, p: u64) -> Result<u64, Self::Error> {
            scope_pg::lappend(l, p)
        }
        #[inline]
        fn slist_concat(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
            scope_pg::list_concat(a, b)
        }
        #[inline]
        fn slist_concat_copy(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
            scope_pg::list_concat_copy(a, b)
        }
        #[inline]
        fn slist_make1(&self, p: u64) -> Result<u64, Self::Error> {
            scope_pg::list_make1(p)
        }
        #[inline]
        fn slist_member(&self, l: u64, p: u64) -> Result<bool, Self::Error> {
            scope_pg::list_member(l, p)
        }
        #[inline]
        fn slist_member_int(&self, l: u64, x: i32) -> Result<bool, Self::Error> {
            scope_pg::list_member_int(l, x)
        }
        #[inline]
        fn slist_free(&self, l: u64) -> Result<(), Self::Error> {
            scope_pg::list_free(l)
        }
        #[inline]
        fn slist_make1_int(&self, x: i32) -> Result<u64, Self::Error> {
            scope_pg::list_make1_int(x)
        }
        #[inline]
        fn sbms_next(&self, b: u64, prev: i32) -> Result<i32, Self::Error> {
            scope_pg::bms_next(b, prev)
        }
        #[inline]
        fn sbms_has(&self, b: u64, x: i32) -> Result<bool, Self::Error> {
            scope_pg::bms_is_member(x, b)
        }
        #[inline]
        fn sbms_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
            scope_pg::bms_overlap(a, b)
        }
        #[inline]
        fn sbms_subset(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
            scope_pg::bms_is_subset(a, b)
        }
        #[inline]
        fn sbms_free(&self, b: u64) -> Result<(), Self::Error> {
            scope_pg::bms_free(b)
        }
        #[inline]
        fn sbms_count(&self, b: u64) -> Result<i32, Self::Error> {
            scope_pg::bms_count(b)
        }
        #[inline]
        fn sbms_del(&self, b: u64, x: i32) -> Result<u64, Self::Error> {
            scope_pg::bms_del(b, x)
        }
        #[inline]
        fn sbms_copy(&self, b: u64) -> Result<u64, Self::Error> {
            scope_pg::bms_copy(b)
        }
        #[inline]
        fn sbms_union(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
            scope_pg::bms_union(a, b)
        }
        #[inline]
        fn sbms_empty(&self, b: u64) -> Result<bool, Self::Error> {
            scope_pg::bms_is_empty(b)
        }
        #[inline]
        fn variable(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::variable(a, c)
        }
        #[inline]
        fn constant(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::constant(a, c)
        }
        #[inline]
        fn expression(&self, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::expression(a, b, c)
        }
        #[inline]
        fn node_fields(&self, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::node_fields(a, b, c)
        }
        #[inline]
        fn query_fields(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::query_fields(a, c)
        }
        #[inline]
        fn range_table(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::range_table(a, c)
        }
        #[inline]
        fn relation(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::relation(a, c)
        }
        #[inline]
        fn equivalence(&self, a: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::equivalence(a, c)
        }
        #[inline]
        fn plan_fields(&self, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            scope_pg::plan_fields(a, b, c)
        }
    };
}
impl ScopeHost for PgScopeHost<'_> {
    type Error = SiftError;
    scope_access!();
    #[inline]
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, in_u64, in_i32, io_u8)
    }
}
#[derive(Debug)]
pub struct PgOnlyHost;
impl ScopeHost for PgOnlyHost {
    type Error = SiftError;
    scope_access!();
    #[inline]
    fn ext(
        &self,
        _: u32,
        _: u64,
        _: u64,
        _: i32,
        _: &[u64],
        _: &[i32],
        _: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        Ok([0; 4])
    }
}
#[inline]
pub const fn pg_only_host() -> PgOnlyHost {
    PgOnlyHost
}
pub use crate::pg::p2u;
#[inline]
pub fn u2p<T>(u: u64) -> *mut T {
    u as usize as *mut T
}
/* ---- Frequently used PG AST / List / BMS / Expr / Catalog leaf helpers ---- */
#[inline]
pub fn tag(n: u64) -> Result<u64, SiftError> {
    Ok(if n == 0 {
        0
    } else {
        scope_pg::node_tag(n, 0)?[0]
    })
}
#[inline]
pub fn strip_relabel(n: u64) -> Result<(u64, u64), SiftError> {
    if n == 0 {
        return Ok((0, 0));
    }
    let r = scope_pg::node_tag(n, 1)?;
    Ok((r[0], r[1]))
}
pub use scope_pg::{
    bms_add, bms_add_range, bms_copy, bms_count, bms_del, bms_equal, bms_free, bms_intersect,
    bms_is_empty, bms_is_member, bms_is_subset, bms_next, bms_overlap, bms_singleton,
    bms_singleton_member, bms_union, lappend, lappend_int, lappend_oid, lcons, linitial_set,
    list_append_unique_oid, list_concat, list_copy, list_copy_tail, list_delete_ptr, list_free,
    list_len, list_make1, list_member, list_member_oid, list_member_ptr, list_nth, list_nth_int,
    list_nth_oid,
};
#[inline]
pub fn expr_eq(a: u64, b: u64) -> Result<bool, SiftError> {
    Ok(scope_pg::expression(a, b, 1)?[0] != 0)
}
#[inline]
pub fn copy_obj(a: u64) -> Result<u64, SiftError> {
    Ok(scope_pg::expression(a, 0, 2)?[0])
}
#[inline]
pub fn expr_type_mod_coll(n: u64) -> Result<(u32, i32, u32), SiftError> {
    let r = scope_pg::expression(n, 0, 0)?;
    Ok((r[0] as u32, r[1] as i64 as i32, r[2] as u32))
}
#[inline]
pub fn rte_fetch(root: u64, rti: u32) -> Result<u64, SiftError> {
    Ok(crate::plan::host::pg::planner_rte(root as *mut _, u64::from(rti))? as u64)
}
#[inline]
pub fn rel_at(root: u64, rti: i32) -> Result<u64, SiftError> {
    Ok(scope_pg::relation(root, 100 + rti)?[0])
}
#[inline]
pub fn guc_snapshot() -> Result<(u64, i32, i32, usize), SiftError> {
    let r = exec(1, 0, 0, 0, &[])?;
    Ok((r[0], r[1] as i64 as i32, r[2] as i64 as i32, r[3] as usize))
}
#[inline]
pub fn cost_snapshot() -> Result<(f64, f64, f64, f64, f64, f64), SiftError> {
    let a = exec(1, 0, 1, 0, &[])?;
    let b = exec(1, 0, 2, 0, &[])?;
    Ok((
        f64::from_bits(a[0]),
        f64::from_bits(a[1]),
        f64::from_bits(a[2]),
        f64::from_bits(a[3]),
        f64::from_bits(b[0]),
        f64::from_bits(b[1]),
    ))
}
#[inline]
pub fn cstr_to_pg(s: &str) -> Result<*mut c_char, SiftError> {
    let mut bytes = Vec::with_capacity(s.len() + 1);
    bytes.extend_from_slice(s.as_bytes());
    bytes.push(0);
    Ok(u2p(cat(1, p2u(bytes.as_ptr()), 9, 0, &[])?[0]))
}
#[inline]
pub fn collect_rtis(bms: u64) -> Result<Vec<i32>, SiftError> {
    let mut out = Vec::with_capacity(bms_count(bms)?.max(0) as usize);
    let mut r = bms_next(bms, -1)?;
    while r >= 0 {
        out.push(r);
        r = bms_next(bms, r)?;
    }
    Ok(out)
}
#[inline]
pub fn pg_alloc_typed<T>(n: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = n.max(1) * core::mem::size_of::<T>();
    let cur = exec(1, 0, 0, 1, &[])?[0];
    let p = exec(1, cur, if zero { 5 } else { 4 }, 1, &[bytes as u64])?[0];
    Ok(u2p(p))
}
#[inline]
pub fn pg_free(ptr: u64) -> Result<(), SiftError> {
    if ptr != 0 {
        let _ = cat(1, ptr, 12, 0, &[])?;
    }
    Ok(())
}
pub fn make_time_const(ty: u32, v: i64) -> Result<u64, SiftError> {
    let is_date = ty == 1082;
    let len = if is_date { 4u64 } else { 8u64 };
    let datum = if is_date {
        (v as i32) as i64 as u64
    } else {
        v as u64
    };
    Ok(cat(1, u64::from(ty), 1, 0, &[0, len, datum, 0, 1, u64::MAX])?[0])
}
pub fn text_datum_to_string(d: u64) -> Result<String, SiftError> {
    let ptr = cat(4, d, 0, 0, &[])?[0];
    let s = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(ptr)) }.to_owned();
    pg_free(ptr)?;
    Ok(s)
}
#[inline]
pub fn table_open(oid: u32, lock: u64) -> Result<*mut sift_abi::HostRel, SiftError> {
    Ok(u2p(cat(3, u64::from(oid), 0, 0, &[lock])?[0]))
}
#[inline]
pub fn table_close(rel: *mut c_void, lock: u64) -> Result<(), SiftError> {
    if !rel.is_null() {
        let _ = cat(3, p2u(rel), 6, 0, &[lock])?;
    }
    Ok(())
}
#[inline]
pub fn index_open(oid: u32, lock: u64) -> Result<*mut sift_abi::HostRel, SiftError> {
    Ok(u2p(cat(3, u64::from(oid), 1, 0, &[lock])?[0]))
}
#[inline]
pub fn index_close(rel: *mut c_void, lock: u64) -> Result<(), SiftError> {
    if !rel.is_null() {
        let _ = cat(3, p2u(rel), 7, 0, &[lock])?;
    }
    Ok(())
}
#[inline]
pub fn get_atttype(relid: u32, attno: i16) -> Result<u32, SiftError> {
    Ok(cat(3, u64::from(relid), 2, 1, &[attno as i64 as u64])?[0] as u32)
}
pub fn extract_plain_var_op2(
    op_node: u64,
) -> Result<Option<([u64; 4], u64, u64, [u64; 4], [u64; 4])>, SiftError> {
    let op = scope_pg::node_fields(op_node, 0, 1)?;
    if list_len(op[0])? != 2 {
        return Ok(None);
    }
    let (at, a) = strip_relabel(list_nth(op[0], 0)?)?;
    let (bt, b) = strip_relabel(list_nth(op[0], 1)?)?;
    if at != 1 || bt != 1 {
        return Ok(None);
    }
    let a0 = scope_pg::variable(a, 0)?;
    let b0 = scope_pg::variable(b, 0)?;
    if a0[2] != 0 || b0[2] != 0 || !bms_is_empty(a0[3])? || !bms_is_empty(b0[3])? {
        return Ok(None);
    }
    Ok(Some((op, a, b, a0, b0)))
}
#[derive(Debug)]
pub struct TryAuxCtx {
    pub scope: *const c_void,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub input_rel: *mut sift_abi::HostRelOptInfo,
    pub out: *mut c_void,
    pub extra: *mut sift_abi::PgGroupPathExtra,
    pub semi: *const crate::plan::abi::scope::CSiftScopeSemi,
}
pub fn init_aux_scope_plan(
    tc: &TryAuxCtx,
    fact_rti: i32,
    pairs_rti: i32,
    is_outer: bool,
) -> Result<crate::plan::abi::scope::CScopePlan, SiftError> {
    unsafe {
        let semi = &*tc.semi;
        let mut p: crate::plan::abi::scope::CScopePlan =
            core::mem::MaybeUninit::zeroed().assume_init();
        p.scope = tc.scope;
        p.root = tc.root;
        p.fact = u2p(rel_at(p2u(tc.root), fact_rti)?);
        p.pairs = u2p(rel_at(p2u(tc.root), pairs_rti)?);
        p.outer = is_outer;
        p.folded = semi.folded;
        p.folded_member_att = semi.folded_att;
        Ok(p)
    }
}
pub fn make_text_const_cstr(key_ptr: *const c_char, coll: u64) -> Result<u64, SiftError> {
    let kd = cat(4, p2u(key_ptr), 1, 0, &[])?[0];
    Ok(cat(1, 25, 1, 0, &[coll, u64::MAX, kd, 0, 0, u64::MAX])?[0])
}
pub unsafe fn walk_plan_outs(
    p: *mut crate::plan::abi::scope::CScopePlan,
    out: *mut c_void,
    extra: *mut sift_abi::PgGroupPathExtra,
    count: impl FnOnce(&crate::plan::abi::scope::CScopePlan) -> c_int,
    walk: impl FnOnce(
        *mut crate::plan::abi::scope::CScopePlan,
        *mut c_void,
        *mut sift_abi::PgGroupPathExtra,
    ) -> Result<bool, SiftError>,
) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        ok = if count(plan) == 0 {
            true
        } else {
            walk(p, out, extra)?
        };
        Ok(())
    })();
    ok
}
