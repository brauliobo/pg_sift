pub(crate) use super::member_map::{fill_member_impl, member_raise_expr_impl, member_raise_impl};
use super::{CAggCol, CAggDocCacheEntry, CAggMember, CAggScan, text_view_at};
use crate::common::{call_eb, host_alloc_in, host_realloc_ptr, result_to_status};
use crate::scan::batch::dict_code_rust;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, mem_jb_not_array_payload, mem_jb_numeric_int, mem_jb_numeric_match_val,
    mem_jb_payload_member, mem_jb_test_key, sf_json_array_length, sf_json_exception_read,
    sf_json_float_int, sf_json_held_int, sift_f2e_pg_varlena_bytes, sift_pg_mem_fetch_jsonb,
    sift_pg_mem_init_info, sift_pg_scan_rel_meta, sift_pg_sf_stat_op,
};
use crate::source::pred::CColView;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SAGG_C_F64, SIFT_CELL_F8, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN,
};
use sift_abi::handles::SiftAggVet;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::leaf;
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
            crate::guard::opt_slice(v.u.ptr.cast::<u8>(), len) == name
        }
    }
}
#[inline]
pub(super) fn tests_key(c: &CAggCol) -> bool {
    unsafe { (*c.member).group >= 0 && !(*c.member).key_datum.is_null() }
}
pub(crate) unsafe fn member_new_impl(
    s: &CAggScan,
    c: *const CSiftAggCol,
) -> Result<*mut CAggMember, SiftError> {
    unsafe {
        let mut meta = CF2ScanRelMeta::default();
        if !call_eb(|eb| sift_pg_scan_rel_meta(s.host.cast(), s.is_table, &mut meta, eb))? {
            return Ok(ptr::null_mut());
        }
        let m =
            host_alloc_in(ptr::null_mut(), size_of::<CAggMember>(), 8, true).cast::<CAggMember>();
        if m.is_null() {
            return Ok(ptr::null_mut());
        }
        let mr = &mut *m;
        let sch = &*meta.schema;
        let defs = sch.cols;
        let jleaf_idx = ((*c).jleaf - 1) as usize;
        let def = &*defs.add(jleaf_idx);
        mr.key = -1;
        if def.kind == SIFT_COLK_GROUP {
            mr.group = (*c).jleaf - 1;
            mr.length = true;
        } else {
            mr.group = c_int::from(def.parent);
            mr.length = false;
        }
        if !call_eb(|eb| sift_pg_mem_init_info(s, &*c, mr, eb))? {
            return Ok(ptr::null_mut());
        }
        if !mr.length && mr.group >= 0 {
            for l in 0..(sch.ncols.max(0) as usize) {
                let dl = &*defs.add(l);
                if c_int::from(dl.parent) == mr.group && !dl.path.is_null() {
                    let path_bytes = CStr::from_ptr(dl.path).to_bytes();
                    if path_bytes.windows(4).any(|w| w == b"#key") {
                        mr.key = l as c_int;
                    }
                }
            }
        }
        Ok(m)
    }
}
pub(crate) unsafe fn member_end_impl(s: &mut CAggScan) -> Result<(), SiftError> {
    unsafe {
        if !s.reread.heap.is_null() {
            call_eb(|eb| leaf::preaggregate::agg_vet_end((&raw mut s.reread).cast(), eb))?;
        }
        Ok(())
    }
}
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
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let n = (*cache_n).max(0) as usize;
        if !(*cache).is_null() {
            for i in 0..n {
                let ent = &*(*cache).add(i);
                if ent.tid == tid && ent.att == att {
                    sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREAD_CACHE_HITS, 1, 0);
                    return Ok(if ent.isnull {
                        ptr::null_mut()
                    } else {
                        ent.jb.cast()
                    });
                }
            }
        }
        let need_fetch = !*has_tid || *last_tid != tid;
        let mut isnull = false;
        let jb = call_eb(|eb| {
            sift_pg_mem_fetch_jsonb(vet, batch_cx, att, tid, need_fetch, &mut isnull, &mut *eb)
        })?;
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
                return Ok(ptr::null_mut());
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
        Ok(jb)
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
            let res = doc_cache_get_impl(
                vet.cast(),
                stats,
                batch_cx,
                cache,
                cache_n,
                cache_cap,
                has_tid,
                last_tid,
                att,
                tid,
            )
            .map(|p| out = p);
            result_to_status(eb, res)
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
unsafe fn row_doc(s: &mut CAggScan, c: &CAggCol, tid: u64) -> Result<*mut c_void, SiftError> {
    unsafe {
        if s.reread.heap.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.cx);
            call_eb(|eb| {
                leaf::custom_scan::agg_vet_begin(
                    (&raw mut s.reread).cast(),
                    s.rows_rel.cast(),
                    s.rows_snap.cast(),
                    s.stats.cast(),
                    eb,
                );
            })?;
        }
        doc_cache_get_impl(
            (&raw mut s.reread).cast(),
            s.stats,
            s.batch_cx,
            &raw mut s.doc_cache,
            &raw mut s.doc_cache_n,
            &raw mut s.doc_cache_cap,
            &raw mut s.doc_cache_has_tid,
            &raw mut s.doc_cache_last_tid,
            (*c.member).doc_att,
            tid,
        )
    }
}
unsafe fn jsonb_cell(
    s: &mut CAggScan,
    payload: *const c_char,
    len: u32,
    name: *const c_char,
) -> Result<Cell, SiftError> {
    let Some((pay_out, plen_out)) = call_eb(|eb| unsafe {
        mem_jb_payload_member(ptr::null(), name, payload, len, s.batch_cx, eb)
    })?
    else {
        return Ok(Cell::NULL);
    };
    Ok(Cell::jsonb(pay_out, plen_out))
}
pub(super) unsafe fn row_cell(s: *mut CAggScan, c: &CAggCol, tid: u64) -> Result<Cell, SiftError> {
    unsafe {
        let jb = row_doc(&mut *s, c, tid)?;
        if jb.is_null() {
            return Ok(Cell::NULL);
        }
        if tests_key(c) {
            let hit = call_eb(|eb| mem_jb_test_key(jb, c, eb))?;
            return Ok(Cell::int(i64::from(hit)));
        }
        let m = &*c.member;
        if m.numeric_match.is_null() && !m.length {
            if let Some(iv) = call_eb(|eb| mem_jb_numeric_int(jb, c, eb))? {
                return Ok(Cell::int(iv));
            }
        }
        let mut body_len = 0u32;
        let _ = sift_f2e_pg_varlena_bytes(jb.cast::<c_char>(), &mut body_len);
        let jb_size = body_len + 4;
        if let Some((pay_out, plen_out)) = call_eb(|eb| {
            mem_jb_payload_member(
                c,
                ptr::null(),
                jb.cast::<c_char>(),
                jb_size,
                (*s).batch_cx,
                eb,
            )
        })? {
            Ok(Cell::jsonb(pay_out, plen_out))
        } else {
            Ok(Cell::NULL)
        }
    }
}
pub(super) unsafe fn cut_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    g: &CColView,
    r: usize,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        if g.tag.is_null() || *g.tag.add(r) != SIFT_COLTAG_OBJECT {
            return if tests_key(c) {
                row_cell(s, c, tid)
            } else {
                Ok(Cell::NULL)
            };
        }
        if g.xpay.is_null() || (*g.xpay.add(r)).is_null() {
            return row_cell(s, c, tid);
        }
        let m = jsonb_cell(&mut *s, *g.xpay.add(r), *g.xplen.add(r), (*c.member).name)?;
        Ok(if tests_key(c) {
            Cell::int(i64::from(m.kind != CellKind::Null))
        } else {
            m
        })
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
unsafe fn not_array_cell(s: &mut CAggScan, tag: u8) -> Result<Cell, SiftError> {
    let (pay_out, plen_out) = call_eb(|eb| unsafe {
        mem_jb_not_array_payload(tag == SIFT_COLTAG_OBJECT, s.batch_cx, eb)
    })?
    .unwrap_or((ptr::null(), 0));
    Ok(Cell::jsonb(pay_out, plen_out))
}
unsafe fn length_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    g: &CColView,
    r: usize,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        let tag = if g.tag.is_null() {
            SIFT_COLTAG_UNKNOWN
        } else {
            *g.tag.add(r)
        };
        if !*g.isnull.add(r) {
            return Ok(Cell::int(*g.i.add(r)));
        }
        if tag == SIFT_COLTAG_ARRAY {
            if !g.xpay.is_null() && !(*g.xpay.add(r)).is_null() {
                return Ok(Cell::jsonb(*g.xpay.add(r), *g.xplen.add(r)));
            }
            return row_cell(s, c, tid);
        }
        if (SIFT_COLTAG_STRING..=SIFT_COLTAG_OBJECT).contains(&tag) || tag == SIFT_COLTAG_JNULL {
            not_array_cell(&mut *s, tag)
        } else {
            Ok(Cell::NULL)
        }
    }
}
unsafe fn leaves_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    views: *const CColView,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        let m = &*c.member;
        let v = &*views.add(c.leaf as usize);
        if m.length {
            return length_cell(s, c, v, r, tid);
        }
        if m.group < 0 {
            return Ok(leaf_cell(&*s, v, r));
        }
        let g = &*views.add(m.group as usize);
        let k = &*views.add(m.key as usize);
        if *g.isnull.add(r) {
            return cut_cell(s, c, g, r, tid);
        }
        let name = crate::guard::opt_slice(m.name.cast::<u8>(), m.len as usize);
        let mut lost = false;
        for e in first..(first + n) {
            let eu = e as usize;
            let k_null = *k.isnull.add(eu);
            lost |= k_null;
            if !k_null {
                let key = text_view_at(k, eu, false);
                if str_view_eq(&key, name) {
                    if tests_key(c) {
                        return Ok(Cell::int(1));
                    }
                    let cell = leaf_cell(&*s, v, eu);
                    if c.typid == JSONBOID && cell.kind != CellKind::Jsonb {
                        return row_cell(s, c, tid);
                    }
                    return Ok(cell);
                }
            }
        }
        if lost {
            row_cell(s, c, tid)
        } else if tests_key(c) {
            Ok(Cell::int(0))
        } else {
            Ok(Cell::NULL)
        }
    }
}
pub(super) unsafe fn finish_member_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    m: Cell,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        let mem = &*c.member;
        if !mem.numeric_match.is_null() {
            let wanted = mem_jb_numeric_match_val(c);
            let value = if m.kind == CellKind::Float && m.f == wanted as f64 && !f8_exact_int(m.f) {
                row_cell(s, c, tid)?
            } else {
                m
            };
            if value.kind == CellKind::Null {
                return Ok(value);
            }
            let mut equal = value.kind == CellKind::Float && value.f == wanted as f64;
            if value.kind == CellKind::Jsonb {
                equal = call_eb(|eb| sf_json_held_int(value.pay, value.plen, (*s).batch_cx, eb))?
                    .is_some_and(|number| number == wanted);
            }
            return Ok(Cell::int(i64::from(equal)));
        }
        if m.kind == CellKind::Int && c.typid == TEXTOID {
            return row_cell(s, c, tid);
        }
        if m.kind == CellKind::Float && c.cls != SAGG_C_F64 {
            if !c.jsonb_cast {
                return row_cell(s, c, tid);
            }
            let (mut iv, mut fv) = (0i64, 0.0f64);
            let res = call_eb(|eb| sf_json_float_int(c.typid, c.cls, m.f, &mut iv, &mut fv, eb))?;
            if res == SAGG_JX_INEXACT {
                return row_cell(s, c, tid);
            }
        }
        Ok(m)
    }
}
pub(super) unsafe fn member_cell(
    s: *mut CAggScan,
    c: &CAggCol,
    views: *const CColView,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        let cell = leaves_cell(s, c, views, r, first, n, tid)?;
        finish_member_cell(s, c, cell, tid)
    }
}
pub(super) unsafe fn put_cell(
    s: *mut CAggScan,
    c: &mut CAggCol,
    i: usize,
    m: &Cell,
) -> Result<bool, SiftError> {
    unsafe {
        let set_valid = |col: &mut CAggCol, idx: usize| {
            col.valid[idx >> 6] |= 1u64 << (idx & 63);
        };
        if (*c.member).length && m.kind != CellKind::Null {
            let mut nval = m.i;
            if m.kind == CellKind::Jsonb {
                let Some(n) = call_eb(|eb| sf_json_array_length(m.pay, m.plen, (*s).batch_cx, eb))?
                else {
                    return Ok(false);
                };
                nval = n;
            }
            core::ptr::write_unaligned(c.vec.data.cast::<i64>().add(i), nval);
            set_valid(c, i);
            return Ok(true);
        }
        let direct = match m.kind {
            CellKind::Jsonb if c.typid == JSONBOID => {
                core::ptr::write_unaligned(c.vec.data.cast::<usize>().add(i), m.pay as usize);
                true
            }
            CellKind::Float if c.cls == SAGG_C_F64 => {
                core::ptr::write_unaligned(c.vec.data.cast::<f64>().add(i), m.f);
                true
            }
            CellKind::Text => {
                *c.vec.data.cast::<CSiftStrView>().add(i) = m.str_view;
                true
            }
            CellKind::Int => {
                core::ptr::write_unaligned(c.vec.data.cast::<i64>().add(i), m.i);
                true
            }
            _ => false,
        };
        if direct {
            set_valid(c, i);
            return Ok(true);
        }
        let (mut iv, mut fv) = (0i64, 0.0f64);
        let mut sv = CSiftStrView::empty();
        let res = if m.kind == CellKind::Float {
            call_eb(|eb| sf_json_float_int(c.typid, c.cls, m.f, &mut iv, &mut fv, eb))?
        } else if m.kind == CellKind::Jsonb {
            call_eb(|eb| {
                sf_json_exception_read(
                    c.typid,
                    c.jsonb_cast,
                    c.cls,
                    m.pay,
                    m.plen,
                    (*s).batch_cx,
                    &mut iv,
                    &mut fv,
                    &mut sv,
                    eb,
                )
            })?
        } else {
            0
        };
        if res != SAGG_JX_VALUE {
            return Ok(res != SAGG_JX_RAISES as i32);
        }
        if c.typid == TEXTOID {
            *c.vec.data.cast::<CSiftStrView>().add(i) = sv;
        } else if c.cls == SAGG_C_F64 {
            core::ptr::write_unaligned(c.vec.data.cast::<f64>().add(i), fv);
        } else {
            core::ptr::write_unaligned(c.vec.data.cast::<i64>().add(i), iv);
        }
        set_valid(c, i);
        Ok(true)
    }
}
