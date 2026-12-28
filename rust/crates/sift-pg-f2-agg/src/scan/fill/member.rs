pub(crate) use super::member_map::{
    FillMemberImplArgs, fill_member_impl, member_raise_expr_impl, member_raise_impl,
};
use super::{CAggCol, CAggDocCacheEntry, CAggMember, CAggScan, text_view_at};
use crate::common::{err_failed, err_status, host_alloc_in, host_realloc_ptr};
use crate::scan::batch::dict_code_rust;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, mcxt_switch, pg_exec_simple, sift_f2e_pg_varlena_bytes,
    sift_pg_mem_fetch_jsonb, sift_pg_mem_init_info, sift_pg_mem_jb_op, sift_pg_scan_exec_op,
    sift_pg_scan_rel_meta, sift_pg_sf_json_op, sift_pg_sf_stat_op,
};
use crate::source::pred::CColView;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_F64, SIFT_CELL_F8, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::handles::SiftAggVet;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_base::pg::frame::global as pg_global;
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
    unsafe {
        let len = v.len as usize;
        if len != name.len() {
            return false;
        }
        if len <= 4 {
            &v.prefix[..len] == name
        } else if len <= 12 {
            &v.prefix == &name[..4] && &v.u.tail[..(len - 4)] == &name[4..]
        } else {
            core::slice::from_raw_parts(v.u.ptr.cast::<u8>(), len) == name
        }
    }
}
#[inline]
pub(super) fn tests_key(c: &CAggCol) -> bool {
    unsafe { (*c.member).group >= 0 && !(*c.member).key_datum.is_null() }
}
pub(crate) unsafe fn member_new_impl(
    s: *const CAggScan,
    c: *const CSiftAggCol,
    err: *mut SiftErrBuf,
) -> *mut CAggMember {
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
        if !sift_pg_mem_init_info(&*s, &*c, &mut *m, err) || err_failed(err) {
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
pub(crate) unsafe fn member_end_impl(s: *mut CAggScan, err: &mut SiftErrBuf) {
    unsafe {
        if !(*s).reread.heap.is_null() {
            pg_exec_simple(2, ptr::addr_of_mut!((*s).reread).cast(), err);
        }
    }
}
pub(crate) struct DocCacheGetImplArgs {
    pub(crate) vet: *mut c_void,
    pub(crate) stats: *mut CSiftAggScanStats,
    pub(crate) batch_cx: *mut HostMemCtx,
    pub(crate) cache: *mut *mut CAggDocCacheEntry,
    pub(crate) cache_n: *mut c_int,
    pub(crate) cache_cap: *mut c_int,
    pub(crate) has_tid: *mut bool,
    pub(crate) last_tid: *mut u64,
    pub(crate) att: i16,
    pub(crate) tid: u64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn doc_cache_get_impl(
    DocCacheGetImplArgs {
        vet,
        stats,
        batch_cx,
        cache,
        cache_n,
        cache_cap,
        has_tid,
        last_tid,
        att,
        tid,
        err,
    }: DocCacheGetImplArgs,
) -> *mut c_void {
    unsafe {
        let n = (*cache_n).max(0) as usize;
        if !(*cache).is_null() {
            for i in 0..n {
                let ent = &*(*cache).add(i);
                if ent.tid == tid && ent.att == att {
                    sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREAD_CACHE_HITS, 1, 0);
                    return if ent.isnull {
                        ptr::null_mut()
                    } else {
                        ent.jb.cast()
                    };
                }
            }
        }
        let need_fetch = !*has_tid || *last_tid != tid;
        let mut isnull = false;
        let jb =
            sift_pg_mem_fetch_jsonb(vet, batch_cx, att, tid, need_fetch, &mut isnull, &mut *err);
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
            jb: jb.cast(),
        };
        jb
    }
}
pub unsafe extern "C" fn sift_f2_agg_doc_cache_get(
    vet: *mut SiftAggVet,
    stats: *mut CSiftAggScanStats,
    batch_cx: *mut HostMemCtx,
    cache: *mut *mut CAggDocCacheEntry,
    cache_n: *mut c_int,
    cache_cap: *mut c_int,
    has_tid: *mut bool,
    last_tid: *mut u64,
    att: i16,
    tid: u64,
) -> *mut sift_abi::handles::Jsonb {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            out = doc_cache_get_impl(DocCacheGetImplArgs {
                vet: vet.cast(),
                stats,
                batch_cx,
                cache,
                cache_n,
                cache_cap,
                has_tid,
                last_tid,
                att,
                tid,
                err: eb,
            });
            err_status(eb)
        });
    }
    out.cast()
}
pub unsafe fn sift_f2_agg_dict_resolve_cached(
    cache_dict: *mut *const CSiftGranuleDict,
    cache_gen: *mut u64,
    cache_code: *mut u32,
    dict: *const CSiftGranuleDict,
    gen_id: u64,
    name: *const c_char,
    len: u32,
) -> u32 {
    unsafe {
        if *cache_dict == dict && *cache_gen == gen_id {
            return *cache_code;
        }
        *cache_dict = dict;
        *cache_gen = gen_id;
        sift_pg_sf_stat_op(0, SIFT_EL_MAP_DICT_RESOLUTIONS, 1, 0);
        let code = dict_code_rust(&*dict, name.cast::<u8>(), len);
        *cache_code = code;
        code
    }
}
unsafe fn row_doc(s: &mut CAggScan, c: &CAggCol, tid: u64, err: *mut SiftErrBuf) -> *mut c_void {
    unsafe {
        if s.reread.heap.is_null() {
            let old = mcxt_switch(s.cx);
            sift_pg_scan_exec_op(crate::leaf::ops::scan_execution::SiftPgScanExecOpArgs {
                op: 1,
                a0: ptr::addr_of_mut!(s.reread).cast(),
                b0: s.rows_rel.cast(),
                c0: s.rows_snap.cast(),
                d0: s.stats.cast(),
                e0: ptr::null_mut(),
                n: 0,
                err: &mut *err,
            });
            mcxt_switch(old);
            return_on_error!(err, ptr::null_mut());
        }
        doc_cache_get_impl(DocCacheGetImplArgs {
            vet: ptr::addr_of_mut!(s.reread).cast(),
            stats: s.stats,
            batch_cx: s.batch_cx,
            cache: ptr::addr_of_mut!(s.doc_cache),
            cache_n: ptr::addr_of_mut!(s.doc_cache_n),
            cache_cap: ptr::addr_of_mut!(s.doc_cache_cap),
            has_tid: ptr::addr_of_mut!(s.doc_cache_has_tid),
            last_tid: ptr::addr_of_mut!(s.doc_cache_last_tid),
            att: (*c.member).doc_att,
            tid,
            err,
        })
    }
}
unsafe fn jsonb_cell(
    s: &mut CAggScan,
    payload: *const c_char,
    len: u32,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> Cell {
    let (mut pay_out, mut plen_out) = (name, 0u32);
    let ok = unsafe {
        sift_pg_mem_jb_op(
            2,
            ptr::null_mut(),
            ptr::null(),
            payload,
            len,
            s.batch_cx,
            crate::leaf::ops::scan_filters::SiftPgMemJbOpArgs {
                i_out: ptr::null_mut(),
                pay_out: &mut pay_out,
                plen_out: &mut plen_out,
                expr_out: ptr::null_mut(),
                err,
            },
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
                crate::leaf::ops::scan_filters::SiftPgMemJbOpArgs {
                    i_out: ptr::null_mut(),
                    pay_out: ptr::null_mut(),
                    plen_out: ptr::null_mut(),
                    expr_out: ptr::null_mut(),
                    err,
                },
            );
            return Cell::int(i64::from(hit));
        }
        let m = &*c.member;
        if m.numeric_match.is_null() && !m.length {
            let mut iv = 0i64;
            if mem_jb_int_op(1, jb.cast(), c, &mut iv, err) {
                return Cell::int(iv);
            }
            return_on_error!(err, Cell::NULL);
        }
        let mut body_len = 0u32;
        let _ = sift_f2e_pg_varlena_bytes(jb.cast::<c_char>(), &mut body_len);
        let jb_size = body_len + 4;
        let (mut pay_out, mut plen_out) = (ptr::null(), 0u32);
        let ok = sift_pg_mem_jb_op(
            2,
            ptr::null_mut(),
            c,
            jb.cast::<c_char>(),
            jb_size,
            (*s).batch_cx,
            crate::leaf::ops::scan_filters::SiftPgMemJbOpArgs {
                i_out: ptr::null_mut(),
                pay_out: &mut pay_out,
                plen_out: &mut plen_out,
                expr_out: ptr::null_mut(),
                err,
            },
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
    err: &mut SiftErrBuf,
) -> Cell {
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
unsafe fn not_array_cell(s: &mut CAggScan, tag: u8, err: &mut SiftErrBuf) -> Cell {
    let mut is_obj = i64::from(tag == SIFT_COLTAG_OBJECT);
    let (mut pay_out, mut plen_out) = (ptr::null(), 0u32);
    let _ = unsafe {
        sift_pg_mem_jb_op(
            3,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            0,
            s.batch_cx,
            crate::leaf::ops::scan_filters::SiftPgMemJbOpArgs {
                i_out: &mut is_obj,
                pay_out: &mut pay_out,
                plen_out: &mut plen_out,
                expr_out: ptr::null_mut(),
                err,
            },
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
    err: &mut SiftErrBuf,
) -> Cell {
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
struct LeavesCellArgs<'a0, 'a1> {
    s: *mut CAggScan,
    c: &'a0 CAggCol,
    views: *const CColView,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn leaves_cell(
    LeavesCellArgs {
        s,
        c,
        views,
        r,
        first,
        n,
        tid,
        err,
    }: LeavesCellArgs<'_, '_>,
) -> Cell {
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
unsafe fn jsonb_integer(
    s: *mut CAggScan,
    op: c_int,
    cell: &Cell,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> bool {
    let none = ptr::null_mut();
    unsafe {
        let cx = (*s).batch_cx;
        sift_pg_sf_json_op(
            op,
            0,
            false,
            0,
            cell.pay,
            cell.plen,
            crate::leaf::ops::scan_filters::SiftPgSfJsonOpArgs::new(
                0.0,
                cx,
                out,
                none,
                ptr::null_mut(),
                err,
            ),
        ) != 0
    }
}
pub(super) unsafe fn finish_member_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    m: Cell,
    tid: u64,
    err: *mut SiftErrBuf,
) -> Cell {
    unsafe {
        let mem = &*c.member;
        if !mem.numeric_match.is_null() {
            let mut wanted = 0i64;
            let _ = mem_jb_int_op(6, ptr::null_mut(), c, &mut wanted, err);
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
                let ok = jsonb_integer(s, 0, &value, &mut number, &mut *err);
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
            let (mut iv, mut fv) = (0i64, 0.0f64);
            let res = sf_json_float_op(c, m.f, &mut iv, &mut fv, err);
            if res == SAGG_JX_INEXACT {
                return row_cell(s, c, tid, err);
            }
        }
        m
    }
}
pub(super) struct MemberCellArgs<'a0> {
    pub(super) s: *mut CAggScan,
    pub(super) c: &'a0 CAggCol,
    pub(super) views: *const CColView,
    pub(super) r: usize,
    pub(super) first: u32,
    pub(super) n: u32,
    pub(super) tid: u64,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn member_cell(
    MemberCellArgs {
        s,
        c,
        views,
        r,
        first,
        n,
        tid,
        err,
    }: MemberCellArgs<'_>,
) -> Cell {
    unsafe {
        let cell = leaves_cell(LeavesCellArgs {
            s,
            c,
            views,
            r,
            first,
            n,
            tid,
            err: &mut *err,
        });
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
    unsafe {
        let set_valid = |col: &mut CAggCol, idx: usize| {
            col.valid[idx >> 6] |= 1u64 << (idx & 63);
        };
        if (*c.member).length && m.kind != CellKind::Null {
            let mut nval = m.i;
            if m.kind == CellKind::Jsonb {
                let ok = jsonb_integer(s, 3, m, &mut nval, &mut *err);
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
        let (mut iv, mut fv) = (0i64, 0.0f64);
        let mut sv = CSiftStrView::empty();
        let res = if m.kind == CellKind::Float {
            sf_json_float_op(c, m.f, &mut iv, &mut fv, err)
        } else if m.kind == CellKind::Jsonb {
            sift_pg_sf_json_op(
                1,
                c.typid,
                c.jsonb_cast,
                c.cls,
                m.pay,
                m.plen,
                crate::leaf::ops::scan_filters::SiftPgSfJsonOpArgs::new(
                    0.0,
                    (*s).batch_cx,
                    &mut iv,
                    &mut fv,
                    &mut sv,
                    &mut *err,
                ),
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
unsafe fn mem_jb_int_op(
    op: i32,
    jb: *mut u8,
    c: &CAggCol,
    i_out: *mut i64,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        sift_pg_mem_jb_op(
            op,
            jb.cast(),
            c,
            ptr::null(),
            0,
            ptr::null_mut(),
            crate::leaf::ops::scan_filters::SiftPgMemJbOpArgs {
                i_out,
                pay_out: ptr::null_mut(),
                plen_out: ptr::null_mut(),
                expr_out: ptr::null_mut(),
                err,
            },
        )
    }
}
unsafe fn sf_json_float_op(
    c: &CAggCol,
    f: f64,
    iv: *mut i64,
    fv: *mut f64,
    err: *mut SiftErrBuf,
) -> i32 {
    unsafe {
        sift_pg_sf_json_op(
            2,
            c.typid,
            false,
            c.cls,
            ptr::null(),
            0,
            crate::leaf::ops::scan_filters::SiftPgSfJsonOpArgs::new(
                f,
                ptr::null_mut(),
                iv,
                fv,
                ptr::null_mut(),
                &mut *err,
            ),
        )
    }
}
