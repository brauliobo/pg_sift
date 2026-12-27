//! Rust migration of `src/col/f2/agg/member.c`:
//! JSONB document/map member extraction, dictionary code resolution, doc reread cache,
//! and array-layout caching for `AggScan`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_C_F64, SIFT_CELL_F8, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf};

pub(crate) use super::member_map::{fill_member_impl, member_raise_expr_impl, member_raise_impl};
use super::{CAggCol, CAggDocCacheEntry, CAggMember, CAggScan, text_view_at};
use crate::common::{err_failed, err_status, host_alloc_in, host_realloc_ptr};
use crate::scan::batch::dict_code_rust;
use crate::scan::fill::pg_scan::CF2ScanRelMeta;
use crate::scan::fill::pg_scan::mcxt_switch;
use crate::scan::fill::pg_scan::pg_exec_simple;
use crate::scan::fill::pg_scan::sift_f2e_pg_varlena_bytes;
use crate::scan::fill::pg_scan::sift_pg_mem_fetch_jsonb;
use crate::scan::fill::pg_scan::sift_pg_mem_init_info;
use crate::scan::fill::pg_scan::sift_pg_mem_jb_op;
use crate::scan::fill::pg_scan::sift_pg_scan_exec_op;
use crate::scan::fill::pg_scan::sift_pg_scan_rel_meta;
use crate::scan::fill::pg_scan::sift_pg_sf_json_op;
use crate::scan::fill::pg_scan::sift_pg_sf_stat_op;
use crate::source::pred::CColView;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_f2_storage::storage::common::pg_rs_call;

const SIFT_EL_MAP_DICT_RESOLUTIONS: c_int = 4;
const SIFT_EL_PARENT_DETOASTS: c_int = 6;
const SIFT_EL_DOC_REREADS: c_int = 7;
const SIFT_EL_DOC_REREAD_CACHE_HITS: c_int = 8;

use crate::consts::SAGG_JX_RAISES;
use sift_pg_f2_scope::scope::unnest::run::abi::UN_JX_INEXACT as SAGG_JX_INEXACT;
use sift_pg_f2_storage::consts::SAGG_JX_VALUE;
const F8_EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;

#[inline]
fn f8_exact_int(v: f64) -> bool {
    v > -F8_EXACT_LIMIT && v < F8_EXACT_LIMIT && v == (v as i64) as f64
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum CellKind {
    Null,
    JNull,
    Float,
    Int,
    Text,
    Jsonb,
}

#[derive(Copy, Clone)]
pub(super) struct Cell {
    pub kind: CellKind,
    pub f: f64,
    pub i: i64,
    pub str_view: CSiftStrView,
    pub pay: *const c_char,
    pub plen: u32,
}

impl Cell {
    pub const NULL: Self = Self {
        kind: CellKind::Null,
        f: 0.0,
        i: 0,
        str_view: CSiftStrView::empty(),
        pay: ptr::null(),
        plen: 0,
    };

    #[inline]
    pub const fn int(i: i64) -> Self {
        Self {
            kind: CellKind::Int,
            i,
            ..Self::NULL
        }
    }

    #[inline]
    const fn float(f: f64) -> Self {
        Self {
            kind: CellKind::Float,
            f,
            ..Self::NULL
        }
    }

    #[inline]
    const fn text(str_view: CSiftStrView) -> Self {
        Self {
            kind: CellKind::Text,
            str_view,
            ..Self::NULL
        }
    }

    #[inline]
    const fn jsonb(pay: *const c_char, plen: u32) -> Self {
        Self {
            kind: CellKind::Jsonb,
            pay,
            plen,
            ..Self::NULL
        }
    }
}

#[inline]
fn str_view_eq(v: &CSiftStrView, name: &[u8]) -> bool {
    let len = v.len as usize;
    if len != name.len() {
        return false;
    }
    if len <= 4 {
        &v.prefix[..len] == name
    } else if len <= 12 {
        // SAFETY: inline bytes in `u.tail` are initialized for `4 < len <= 12`.
        &v.prefix == &name[..4] && unsafe { &v.u.tail[..(len - 4)] == &name[4..] }
    } else {
        // SAFETY: `u.ptr` covers `len` bytes.
        unsafe { core::slice::from_raw_parts(v.u.ptr.cast::<u8>(), len) == name }
    }
}

#[inline]
pub(super) fn tests_key(c: &CAggCol) -> bool {
    // SAFETY: `c.member` is valid for member columns.
    unsafe { (*c.member).group >= 0 && !(*c.member).key_datum.is_null() }
}

/// Allocates and initializes an `AggMember` in `CurrentMemoryContext` (`sift_f2_agg_member_new`).
///
/// # Safety
/// `s`, `c`, and `err` must be valid pointers.
pub(crate) unsafe fn member_new_impl(
    s: *const CAggScan,
    c: *const CSiftAggCol,
    err: *mut SiftErrBuf,
) -> *mut CAggMember {
    // SAFETY: caller guarantees valid scan/col pointers.
    unsafe {
        let mut meta = CF2ScanRelMeta::default();
        if !sift_pg_scan_rel_meta((*s).host.cast(), (*s).is_table, &mut meta, err)
            || err_failed(err)
        {
            return ptr::null_mut();
        }
        let m =
            host_alloc_in(ptr::null_mut(), size_of::<CAggMember>(), 8, true).cast::<CAggMember>();
        if m.is_null() {
            return ptr::null_mut();
        }
        let sch = &*meta.schema;
        let defs = sch.cols;
        let jleaf_idx = ((*c).jleaf - 1) as usize;
        let def = &*defs.add(jleaf_idx);
        (*m).key = -1;
        if def.kind == SIFT_COLK_GROUP {
            (*m).group = (*c).jleaf - 1;
            (*m).length = true;
        } else {
            (*m).group = c_int::from(def.parent);
            (*m).length = false;
        }
        if !sift_pg_mem_init_info(s, c, m, err) || err_failed(err) {
            return ptr::null_mut();
        }
        if !(*m).length && (*m).group >= 0 {
            for l in 0..(sch.ncols.max(0) as usize) {
                let dl = &*defs.add(l);
                if c_int::from(dl.parent) == (*m).group && !dl.path.is_null() {
                    let path_bytes = CStr::from_ptr(dl.path).to_bytes();
                    if path_bytes.windows(4).any(|w| w == b"#key") {
                        (*m).key = l as c_int;
                    }
                }
            }
        }
        m
    }
}

/// Releases `s.reread` when opened (`sift_f2_agg_member_end`).
///
/// # Safety
/// `s` and `err` must be valid pointers.
pub(crate) unsafe fn member_end_impl(s: *mut CAggScan, err: *mut SiftErrBuf) {
    // SAFETY: `s.reread.heap` is checked before closing.
    unsafe {
        if !(*s).reread.heap.is_null() {
            pg_exec_simple(2, ptr::addr_of_mut!((*s).reread).cast(), err);
        }
    }
}

/// Internal error-returning implementation of `sift_f2_agg_doc_cache_get`.
///
/// # Safety
/// All pointers must match `sift_f2_agg_doc_cache_get`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn doc_cache_get_impl(
    vet: *mut c_void,
    stats: *mut CSiftAggScanStats,
    batch_cx: *mut HostMemCtx,
    cache: *mut *mut CAggDocCacheEntry,
    cache_n: *mut c_int,
    cache_cap: *mut c_int,
    has_tid: *mut bool,
    last_tid: *mut u64,
    att: i16,
    tid: u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: caller guarantees valid pointers matching `sift_f2_agg_doc_cache_get`.
    unsafe {
        let n = (*cache_n).max(0) as usize;
        if !(*cache).is_null() {
            for i in 0..n {
                let ent = &*(*cache).add(i);
                if ent.tid == tid && ent.att == att {
                    sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREAD_CACHE_HITS, 1, 0);
                    return if ent.isnull { ptr::null_mut() } else { ent.jb };
                }
            }
        }
        let need_fetch = !*has_tid || *last_tid != tid;
        let mut isnull = false;
        let jb = sift_pg_mem_fetch_jsonb(vet, batch_cx, att, tid, need_fetch, &mut isnull, err);
        return_on_error!(err, ptr::null_mut());
        if need_fetch {
            *last_tid = tid;
            *has_tid = true;
            if !stats.is_null() {
                (*stats).heap_reread_rows += 1;
            }
        }
        sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREADS, 1, 0);
        if !isnull {
            sift_pg_sf_stat_op(0, SIFT_EL_PARENT_DETOASTS, 1, 0);
        }
        if *cache_n == *cache_cap {
            let ncap = if *cache_cap == 0 { 16 } else { *cache_cap * 2 };
            let bytes = (ncap as usize) * size_of::<CAggDocCacheEntry>();
            let new_ptr = if (*cache).is_null() {
                host_alloc_in(batch_cx, bytes, 8, false)
            } else {
                host_realloc_ptr((*cache).cast(), bytes)
            }
            .cast::<CAggDocCacheEntry>();
            if new_ptr.is_null() {
                return ptr::null_mut();
            }
            *cache = new_ptr;
            *cache_cap = ncap;
        }
        let idx = *cache_n as usize;
        *cache_n += 1;
        *(*cache).add(idx) = CAggDocCacheEntry {
            tid,
            att,
            isnull,
            jb,
        };
        jb
    }
}

/// Direct C-ABI export of `sift_f2_agg_doc_cache_get` (called by `unnest/pg_core_bridge_ext.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_doc_cache_get` in `col/f2/agg/late_stats.h`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_doc_cache_get(
    vet: *mut c_void,
    stats: *mut CSiftAggScanStats,
    batch_cx: *mut HostMemCtx,
    cache: *mut *mut CAggDocCacheEntry,
    cache_n: *mut c_int,
    cache_cap: *mut c_int,
    has_tid: *mut bool,
    last_tid: *mut u64,
    att: i16,
    tid: u64,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors after Rust locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            out = doc_cache_get_impl(
                vet, stats, batch_cx, cache, cache_n, cache_cap, has_tid, last_tid, att, tid, eb,
            );
            err_status(eb)
        });
    }
    out
}

/// Direct C-ABI export of `sift_f2_agg_dict_resolve_cached` (also called by `unnest/pg_core_bridge_ext.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_dict_resolve_cached` in `col/f2/agg/late_stats.h`.
pub unsafe extern "C" fn sift_f2_agg_dict_resolve_cached(
    cache_dict: *mut *const CSiftGranuleDict,
    cache_gen: *mut u64,
    cache_code: *mut u32,
    dict: *const CSiftGranuleDict,
    gen_id: u64,
    name: *const c_char,
    len: u32,
) -> u32 {
    // SAFETY: caller guarantees valid cache slots and `dict`/`name`.
    unsafe {
        if *cache_dict == dict && *cache_gen == gen_id {
            return *cache_code;
        }
        *cache_dict = dict;
        *cache_gen = gen_id;
        sift_pg_sf_stat_op(0, SIFT_EL_MAP_DICT_RESOLUTIONS, 1, 0);
        let code = dict_code_rust(dict, name.cast::<u8>(), len);
        *cache_code = code;
        code
    }
}

unsafe fn row_doc(s: &mut CAggScan, c: &CAggCol, tid: u64, err: *mut SiftErrBuf) -> *mut c_void {
    // SAFETY: `s` and `c.member` are valid.
    unsafe {
        if s.reread.heap.is_null() {
            let old = mcxt_switch(s.cx);
            sift_pg_scan_exec_op(
                1,
                ptr::addr_of_mut!(s.reread).cast(),
                s.rows_rel,
                s.rows_snap,
                s.stats.cast(),
                ptr::null_mut(),
                0,
                err,
            );
            mcxt_switch(old);
            return_on_error!(err, ptr::null_mut());
        }
        doc_cache_get_impl(
            ptr::addr_of_mut!(s.reread).cast(),
            s.stats,
            s.batch_cx,
            ptr::addr_of_mut!(s.doc_cache),
            ptr::addr_of_mut!(s.doc_cache_n),
            ptr::addr_of_mut!(s.doc_cache_cap),
            ptr::addr_of_mut!(s.doc_cache_has_tid),
            ptr::addr_of_mut!(s.doc_cache_last_tid),
            (*c.member).doc_att,
            tid,
            err,
        )
    }
}

unsafe fn jsonb_cell(
    s: &mut CAggScan,
    payload: *const c_char,
    len: u32,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> Cell {
    let mut pay_out = name;
    let mut plen_out = 0u32;
    // SAFETY: guarded PG helper.
    let ok = unsafe {
        sift_pg_mem_jb_op(
            2,
            ptr::null_mut(),
            ptr::null(),
            payload,
            len,
            s.batch_cx,
            ptr::null_mut(),
            &mut pay_out,
            &mut plen_out,
            ptr::null_mut(),
            err,
        )
    };
    if ok {
        Cell::jsonb(pay_out, plen_out)
    } else {
        Cell::NULL
    }
}

pub(super) unsafe fn row_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: `s` and `c.member` are valid.
    unsafe {
        let jb = row_doc(&mut *(s), c, tid, err);
        if err_failed(err) || jb.is_null() {
            return Cell::NULL;
        }
        if tests_key(c) {
            let hit = sift_pg_mem_jb_op(
                0,
                jb,
                c,
                ptr::null(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            return Cell::int(i64::from(hit));
        }
        let m = &*c.member;
        if m.numeric_match.is_null() && !m.length {
            let mut iv = 0i64;
            if sift_pg_mem_jb_op(
                1,
                jb,
                c,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut iv,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            ) {
                return Cell::int(iv);
            }
            return_on_error!(err, Cell::NULL);
        }
        let mut body_len = 0u32;
        let _ = sift_f2e_pg_varlena_bytes(jb.cast::<c_char>(), &mut body_len);
        // `VARSIZE(jb)` = header (4 bytes for 4B-header detoasted jsonb) + `VARSIZE_ANY_EXHDR(jb)`
        // Note: `DatumGetJsonbP` always returns a 4-byte-header detoasted `Jsonb*`, so `VARSIZE == body_len + 4`.
        let jb_size = body_len + 4;
        let mut pay_out = ptr::null();
        let mut plen_out = 0u32;
        let ok = sift_pg_mem_jb_op(
            2,
            ptr::null_mut(),
            c,
            jb.cast::<c_char>(),
            jb_size,
            (*s).batch_cx,
            ptr::null_mut(),
            &mut pay_out,
            &mut plen_out,
            ptr::null_mut(),
            err,
        );
        if ok {
            Cell::jsonb(pay_out, plen_out)
        } else {
            Cell::NULL
        }
    }
}

pub(super) unsafe fn cut_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    g: &CColView,
    r: usize,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: `g` covers `r`.
    unsafe {
        if g.tag.is_null() || *g.tag.add(r) != SIFT_COLTAG_OBJECT {
            return if tests_key(c) {
                row_cell(s, c, tid, err)
            } else {
                Cell::NULL
            };
        }
        if g.xpay.is_null() || (*g.xpay.add(r)).is_null() {
            return row_cell(s, c, tid, err);
        }
        let m = jsonb_cell(
            &mut *(s),
            *g.xpay.add(r),
            *g.xplen.add(r),
            (*c.member).name,
            err,
        );
        if tests_key(c) {
            Cell::int(i64::from(m.kind != CellKind::Null))
        } else {
            m
        }
    }
}

pub(super) fn leaf_cell(s: &CAggScan, v: &CColView, i: usize) -> Cell {
    // SAFETY: `v` covers `i`.
    unsafe {
        if !*v.isnull.add(i) && v.kind == SIFT_CELL_STR {
            return Cell::text(text_view_at(v, i, s.is_table));
        }
        if !*v.isnull.add(i) {
            return if v.kind == SIFT_CELL_F8 {
                Cell::float(*v.f.add(i))
            } else {
                Cell::int(*v.i.add(i))
            };
        }
        if !v.xpay.is_null() && !(*v.xpay.add(i)).is_null() {
            return Cell::jsonb(*v.xpay.add(i), *v.xplen.add(i));
        }
        if !v.tag.is_null() && *v.tag.add(i) == SIFT_COLTAG_JNULL {
            Cell {
                kind: CellKind::JNull,
                ..Cell::NULL
            }
        } else {
            Cell::NULL
        }
    }
}

unsafe fn not_array_cell(s: &mut CAggScan, tag: u8, err: *mut SiftErrBuf) -> Cell {
    let mut is_obj = i64::from(tag == SIFT_COLTAG_OBJECT);
    let mut pay_out = ptr::null();
    let mut plen_out = 0u32;
    // SAFETY: guarded PG helper builds `{}` or `null` jsonb in `batch_cx`.
    let _ = unsafe {
        sift_pg_mem_jb_op(
            3,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            0,
            s.batch_cx,
            &mut is_obj,
            &mut pay_out,
            &mut plen_out,
            ptr::null_mut(),
            err,
        )
    };
    Cell::jsonb(pay_out, plen_out)
}

unsafe fn length_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    g: &CColView,
    r: usize,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: `g` covers `r`.
    unsafe {
        let tag = if g.tag.is_null() {
            SIFT_COLTAG_UNKNOWN
        } else {
            *g.tag.add(r)
        };
        if !*g.isnull.add(r) {
            return Cell::int(*g.i.add(r));
        }
        if tag == SIFT_COLTAG_ARRAY {
            if !g.xpay.is_null() && !(*g.xpay.add(r)).is_null() {
                return Cell::jsonb(*g.xpay.add(r), *g.xplen.add(r));
            }
            return row_cell(s, c, tid, err);
        }
        if (SIFT_COLTAG_STRING..=SIFT_COLTAG_OBJECT).contains(&tag) || tag == SIFT_COLTAG_JNULL {
            not_array_cell(&mut *(s), tag, err)
        } else {
            Cell::NULL
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn leaves_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    views: *const CColView,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: `views` and `c.member` are valid.
    unsafe {
        let m = &*c.member;
        let v = &*views.add(c.leaf as usize);
        if m.length {
            return length_cell(s, c, v, r, tid, err);
        }
        if m.group < 0 {
            return leaf_cell(&*s, v, r);
        }
        let g = &*views.add(m.group as usize);
        let k = &*views.add(m.key as usize);
        if *g.isnull.add(r) {
            return cut_cell(s, c, g, r, tid, err);
        }
        let name = core::slice::from_raw_parts(m.name.cast::<u8>(), m.len as usize);
        let mut lost = false;
        for e in first..(first + n) {
            let eu = e as usize;
            let k_null = *k.isnull.add(eu);
            lost |= k_null;
            if !k_null {
                let key = text_view_at(k, eu, false);
                if str_view_eq(&key, name) {
                    if tests_key(c) {
                        return Cell::int(1);
                    }
                    let cell = leaf_cell(&*s, v, eu);
                    if c.typid == JSONBOID && cell.kind != CellKind::Jsonb {
                        return row_cell(s, c, tid, err);
                    }
                    return cell;
                }
            }
        }
        if lost {
            row_cell(s, c, tid, err)
        } else if tests_key(c) {
            Cell::int(0)
        } else {
            Cell::NULL
        }
    }
}

pub(super) unsafe fn finish_member_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    m: Cell,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: `s` and `c.member` are valid.
    unsafe {
        let mem = &*c.member;
        if !mem.numeric_match.is_null() {
            let mut wanted = 0i64;
            let _ = sift_pg_mem_jb_op(
                6,
                ptr::null_mut(),
                c,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut wanted,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            return_on_error!(err, Cell::NULL);
            let value = if m.kind == CellKind::Float && m.f == wanted as f64 && !f8_exact_int(m.f) {
                row_cell(s, c, tid, err)
            } else {
                m
            };
            if err_failed(err) || value.kind == CellKind::Null {
                return value;
            }
            let mut equal = value.kind == CellKind::Float && value.f == wanted as f64;
            if value.kind == CellKind::Jsonb {
                let mut number = 0i64;
                let ok = sift_pg_sf_json_op(
                    0,
                    0,
                    false,
                    0,
                    value.pay,
                    value.plen,
                    0.0,
                    (*s).batch_cx,
                    &mut number,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                ) != 0;
                equal = ok && number == wanted;
            }
            return Cell::int(i64::from(equal));
        }
        if m.kind == CellKind::Int && c.typid == TEXTOID {
            return row_cell(s, c, tid, err);
        }
        if m.kind == CellKind::Float && c.cls != SAGG_C_F64 {
            if !c.jsonb_cast {
                return row_cell(s, c, tid, err);
            }
            let mut iv = 0i64;
            let mut fv = 0.0f64;
            let res = sift_pg_sf_json_op(
                2,
                c.typid,
                false,
                c.cls,
                ptr::null(),
                0,
                m.f,
                ptr::null_mut(),
                &mut iv,
                &mut fv,
                ptr::null_mut(),
                err,
            );
            if res == SAGG_JX_INEXACT {
                return row_cell(s, c, tid, err);
            }
        }
        m
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn member_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    views: *const CColView,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    // SAFETY: forwards validated scan/view pointers.
    unsafe {
        let cell = leaves_cell(s, c, views, r, first, n, tid, err);
        return_on_error!(err, Cell::NULL);
        finish_member_cell(s, c, cell, tid, err)
    }
}

pub(super) unsafe fn put_cell(
    s: *mut CAggScan,
    c: &mut CAggCol,
    i: usize,
    m: &Cell,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `c.vec.data` is allocated for `i < VEC_LEN`.
    unsafe {
        let set_valid = |col: &mut CAggCol, idx: usize| {
            col.valid[idx >> 6] |= 1u64 << (idx & 63);
        };
        if (*c.member).length && m.kind != CellKind::Null {
            let mut nval = m.i;
            if m.kind == CellKind::Jsonb {
                let ok = sift_pg_sf_json_op(
                    3,
                    0,
                    false,
                    0,
                    m.pay,
                    m.plen,
                    0.0,
                    (*s).batch_cx,
                    &mut nval,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                ) != 0;
                if err_failed(err) || !ok {
                    return false;
                }
            }
            *c.vec.data.cast::<i64>().add(i) = nval;
            set_valid(c, i);
            return true;
        }
        let direct = match m.kind {
            CellKind::Jsonb if c.typid == JSONBOID => {
                *c.vec.data.cast::<usize>().add(i) = m.pay as usize;
                true
            }
            CellKind::Float if c.cls == SAGG_C_F64 => {
                *c.vec.data.cast::<f64>().add(i) = m.f;
                true
            }
            CellKind::Text => {
                *c.vec.data.cast::<CSiftStrView>().add(i) = m.str_view;
                true
            }
            CellKind::Int => {
                *c.vec.data.cast::<i64>().add(i) = m.i;
                true
            }
            _ => false,
        };
        if direct {
            set_valid(c, i);
            return true;
        }
        let mut iv = 0i64;
        let mut fv = 0.0f64;
        let mut sv = CSiftStrView::empty();
        let res = if m.kind == CellKind::Float {
            sift_pg_sf_json_op(
                2,
                c.typid,
                false,
                c.cls,
                ptr::null(),
                0,
                m.f,
                ptr::null_mut(),
                &mut iv,
                &mut fv,
                ptr::null_mut(),
                err,
            )
        } else if m.kind == CellKind::Jsonb {
            sift_pg_sf_json_op(
                1,
                c.typid,
                c.jsonb_cast,
                c.cls,
                m.pay,
                m.plen,
                0.0,
                (*s).batch_cx,
                &mut iv,
                &mut fv,
                &mut sv,
                err,
            )
        } else {
            0
        };
        return_on_error!(err, false);
        if res != SAGG_JX_VALUE {
            return res != SAGG_JX_RAISES as i32;
        }
        if c.typid == TEXTOID {
            *c.vec.data.cast::<CSiftStrView>().add(i) = sv;
        } else if c.cls == SAGG_C_F64 {
            *c.vec.data.cast::<f64>().add(i) = fv;
        } else {
            *c.vec.data.cast::<i64>().add(i) = iv;
        }
        set_valid(c, i);
        true
    }
}
