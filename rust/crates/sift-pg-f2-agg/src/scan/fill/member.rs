pub(crate) use super::member_map::{fill_member_impl, member_raise_expr_impl, member_raise_impl};
use super::{CAggCol, CAggDocCacheEntry, CAggMember, CAggScan, text_view_at};
use crate::common::call_eb;
use crate::scan::batch::dict_code_rust;
use crate::scan::fill::pg_scan::{
    mem_jb_not_array_payload, mem_jb_numeric_int, mem_jb_numeric_match_val, mem_jb_payload_member, mem_jb_test_key,
    sf_json_array_length, sf_json_exception_read, sf_json_float_int, sift_f2e_pg_varlena_bytes,
    sift_pg_mem_fetch_jsonb, sift_pg_mem_init_info, sift_pg_scan_rel_meta, sift_pg_sf_stat_op,
};
use crate::source::pred::CColView;
use crate::views::ColumnViews;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_abi::agg::{SAGG_C_F64, SIFT_CELL_F8, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLTAG_ARRAY, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_STRING, SIFT_COLTAG_UNKNOWN,
};
use sift_abi::handles::SiftAggVet;
use sift_abi::pg::{JSONBOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftStrView};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::{alloc_typed, palloc_aligned_in_checked};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::shred::exports::{kept_jsonb_int, kept_jsonb_len};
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
#[repr(C)]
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
    pub const NULL: Self =
        Self { kind: CellKind::Null, f: 0.0, i: 0, str_view: CSiftStrView::empty(), pay: ptr::null(), plen: 0 };
    #[inline]
    pub const fn int(i: i64) -> Self {
        Self { kind: CellKind::Int, i, ..Self::NULL }
    }
    #[inline]
    const fn float(f: f64) -> Self {
        Self { kind: CellKind::Float, f, ..Self::NULL }
    }
    #[inline]
    const fn text(str_view: CSiftStrView) -> Self {
        Self { kind: CellKind::Text, str_view, ..Self::NULL }
    }
    #[inline]
    fn jsonb(bytes: &[c_char]) -> Self {
        Self { kind: CellKind::Jsonb, pay: bytes.as_ptr(), plen: bytes.len() as u32, ..Self::NULL }
    }
}
crate::scan::pg_safe_fns! {
    str_view_eq(v: &CSiftStrView, name: &[u8]) -> bool => {
    {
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
    };
}
crate::scan::pg_safe_fns! {
    pub(super) tests_key(c: &CAggCol) -> bool => {
    { (*c.member).group >= 0 && !(*c.member).key_datum.is_null() }
    };
}
pub(crate) fn member_new_impl(s: &CAggScan<'_>, c: &CSiftAggCol) -> Result<NonNull<CAggMember>, SiftError> {
    unsafe {
        let meta = sift_pg_scan_rel_meta(s.host.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(), s.is_table)?;
        let m = alloc_typed::<CAggMember>(1, true)?;

        let mr = &mut *m;
        let sch = &*meta.schema;
        let defs = sch.cols_ptr();
        let jleaf_idx = (c.jleaf - 1) as usize;
        let def = &*defs.add(jleaf_idx);
        mr.key = -1;
        if def.kind == SIFT_COLK_GROUP {
            mr.group = c.jleaf - 1;
            mr.length = true;
        } else {
            mr.group = c_int::from(def.parent);
            mr.length = false;
        }
        sift_pg_mem_init_info(s, c, mr)?;
        if !mr.length && mr.group >= 0 {
            for l in 0..(sch.ncols()) {
                let dl = &*defs.add(l);
                if c_int::from(dl.parent) == mr.group {
                    let path_bytes = dl.path_bytes();
                    if !path_bytes.is_empty() && path_bytes.windows(4).any(|w| w == b"#key") {
                        mr.key = l as c_int;
                    }
                }
            }
        }
        Ok(NonNull::from(mr))
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) member_end_impl(s: &mut CAggScan<'_>) -> Result<(), SiftError> => {
    {
        if !s.reread.heap.is_null() {
            call_eb(|eb| leaf::preaggregate::agg_vet_end((&raw mut s.reread).cast(), eb))?;
        }
        Ok(())
    }
    };
}
impl super::DocCache {
    fn get(
        &mut self,
        vet: NonNull<SiftAggVet>,
        stats: Option<NonNull<CSiftAggScanStats>>,
        batch_cx: &HostMemCtx,
        att: i16,
        tid: u64,
    ) -> Result<Option<NonNull<sift_pg_sys::pg::Jsonb>>, SiftError> {
        unsafe {
            if let Some(entries) = self.entries {
                for i in 0..self.len as usize {
                    let ent = &*entries.as_ptr().add(i);
                    if ent.tid == tid && ent.att == att {
                        sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREAD_CACHE_HITS, 1, 0);
                        return Ok(NonNull::new(ent.jb));
                    }
                }
            }
            let need_fetch = self.last_tid != Some(tid);
            let (jb, isnull) = sift_pg_mem_fetch_jsonb(vet.as_ptr().cast(), batch_cx.as_ptr(), att, tid, need_fetch)?;
            if need_fetch {
                self.last_tid = Some(tid);
                if let Some(mut stats) = stats {
                    stats.as_mut().heap_reread_rows += 1;
                }
            }
            sift_pg_sf_stat_op(0, SIFT_EL_DOC_REREADS, 1, 0);
            if !isnull {
                sift_pg_sf_stat_op(0, SIFT_EL_PARENT_DETOASTS, 1, 0);
            }
            if self.len == self.capacity {
                let capacity = self
                    .capacity
                    .checked_mul(2)
                    .ok_or_else(|| SiftError::invariant("aggregate document cache overflow"))?
                    .max(16);
                let bytes = capacity as usize * size_of::<CAggDocCacheEntry>();
                let entries = match self.entries {
                    None => palloc_aligned_in_checked(batch_cx.as_ptr(), bytes, 8, false)?,
                    Some(old) => repalloc_checked(old.as_ptr().cast(), bytes)?,
                };
                self.entries = NonNull::new(entries.cast());
                self.capacity = capacity;
            }
            let entries = self.entries.ok_or_else(|| SiftError::invariant("missing aggregate document cache"))?;
            let jb = if isnull { ptr::null_mut() } else { jb.cast() };
            entries.as_ptr().add(self.len as usize).write(CAggDocCacheEntry { tid, att, isnull, jb });
            self.len += 1;
            Ok(NonNull::new(jb))
        }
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
) -> *mut sift_pg_sys::pg::Jsonb {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let mut docs = super::DocCache {
                entries: NonNull::new(*cache),
                len: *cache_n,
                capacity: *cache_cap,
                last_tid: (*has_tid).then(|| *last_tid),
            };
            let vet = NonNull::new(vet).ok_or_else(|| SiftError::invariant("missing row verification state"))?;
            *out = docs
                .get(vet, NonNull::new(stats), McxtRef::from_raw(batch_cx), att, tid)?
                .map_or(ptr::null_mut(), NonNull::as_ptr);
            *cache = docs.entries.map_or(ptr::null_mut(), NonNull::as_ptr);
            *cache_n = docs.len;
            *cache_cap = docs.capacity;
            if let Some(last) = docs.last_tid {
                *last_tid = last;
                *has_tid = true;
            }
            Ok(())
        })
    }
}
pub fn sift_f2_agg_dict_resolve_cached(
    cache_dict: &mut usize,
    cache_gen: &mut u64,
    cache_code: &mut u32,
    dict: &CSiftGranuleDict,
    gen_id: u64,
    name: &[u8],
) -> u32 {
    {
        let addr = ptr::from_ref(dict).addr();
        if *cache_dict == addr && *cache_gen == gen_id {
            return *cache_code;
        }
        *cache_dict = addr;
        *cache_gen = gen_id;
        sift_pg_sf_stat_op(0, SIFT_EL_MAP_DICT_RESOLUTIONS, 1, 0);
        let code = dict_code_rust(dict, name);
        *cache_code = code;
        code
    }
}
crate::scan::pg_safe_fns! {
    row_doc(s: &mut CAggScan<'_>, doc_att: i16, tid: u64) -> Result<Option<NonNull<sift_pg_sys::pg::Jsonb>>, SiftError> => {
    {
        if s.reread.heap.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(
                s.cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
            );
            call_eb(|eb| {
                leaf::custom_scan::agg_vet_begin(
                    (&raw mut s.reread).cast(),
                    s.rows_rel.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    s.rows_snap.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                    s.stats.as_ptr().cast(),
                    eb,
                );
            })?;
        }
        let cx = McxtRef::from_raw(s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()));
        s.doc_cache.get(NonNull::from(&mut s.reread).cast(), Some(s.stats), cx, doc_att, tid)
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) row_cell(s: &mut CAggScan<'_>, col_idx: usize, tid: u64) -> Result<Cell, SiftError> => {
    {
        let doc_att = (*s.cols[col_idx].member).doc_att;
        let Some(doc) = row_doc(s, doc_att, tid)? else { return Ok(Cell::NULL) };
        let jb = doc.as_ptr().cast::<c_void>();
        let c = &s.cols[col_idx];
        if tests_key(c) {
            let hit = mem_jb_test_key(jb, c)?;
            return Ok(Cell::int(i64::from(hit)));
        }
        let m = &*c.member;
        if m.numeric_match.is_null() && !m.length {
            if let Some(iv) = mem_jb_numeric_int(jb, c)? {
                return Ok(Cell::int(iv));
            }
        }
        let mut body_len = 0u32;
        let _ = sift_f2e_pg_varlena_bytes(jb.cast::<c_char>(), &mut body_len);
        let jb_size = body_len + 4;
        if let Some((pay_out, plen_out)) = mem_jb_payload_member(
            c,
            ptr::null(),
            jb.cast::<c_char>(),
            jb_size,
            s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr()),
        )? {
            Ok(Cell::jsonb(crate::guard::opt_slice(pay_out, plen_out as usize)))
        } else {
            Ok(Cell::NULL)
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) cut_cell(s: &mut CAggScan<'_>, col_idx: usize, g: &CColView, r: usize, tid: u64,) -> Result<Cell, SiftError> => {
    {
        let tk = tests_key(&s.cols[col_idx]);
        if g.tag.is_null() || *g.tag.add(r) != SIFT_COLTAG_OBJECT {
            return if tk { row_cell(s, col_idx, tid) } else { Ok(Cell::NULL) };
        }
        if g.xpay.is_null() || (*g.xpay.add(r)).is_null() {
            return row_cell(s, col_idx, tid);
        }
        let name = (*s.cols[col_idx].member).name;
        let cx = s.batch_cx.as_ref().map_or(ptr::null_mut(), |c| c.mcxt().as_ptr());
        let m = match mem_jb_payload_member(ptr::null(), name, *g.xpay.add(r), *g.xplen.add(r), cx)? {
            Some((pay, len)) => Cell::jsonb(crate::guard::opt_slice(pay, len as usize)),
            None => Cell::NULL,
        };
        Ok(if tk { Cell::int(i64::from(m.kind != CellKind::Null)) } else { m })
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) leaf_cell(s: &CAggScan<'_>, v: &CColView, i: usize) -> Cell => {
    {
        if !*v.isnull.add(i) && v.kind == SIFT_CELL_STR {
            return Cell::text(text_view_at(v, i, s.is_table));
        }
        if !*v.isnull.add(i) {
            return if v.kind == SIFT_CELL_F8 { Cell::float(*v.f.add(i)) } else { Cell::int(*v.i.add(i)) };
        }
        if !v.xpay.is_null() && !(*v.xpay.add(i)).is_null() {
            return Cell::jsonb(crate::guard::opt_slice(*v.xpay.add(i), *v.xplen.add(i) as usize));
        }
        if !v.tag.is_null() && *v.tag.add(i) == SIFT_COLTAG_JNULL {
            Cell { kind: CellKind::JNull, ..Cell::NULL }
        } else {
            Cell::NULL
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    not_array_cell(batch_cx: &HostMemCtx, tag: u8) -> Result<Cell, SiftError> => {
    // SAFETY: `mem_jb_not_array_payload` allocates `plen_out` bytes in `batch_cx`.
    {
        let (pay_out, plen_out) = mem_jb_not_array_payload(tag == SIFT_COLTAG_OBJECT, batch_cx.as_ptr())?;
        Ok(Cell::jsonb(crate::guard::opt_slice(pay_out, plen_out as usize)))
    }
    };
}
crate::scan::pg_safe_fns! {
    length_cell(s: &mut CAggScan<'_>, col_idx: usize, g: &CColView, r: usize, tid: u64) -> Result<Cell, SiftError> => {
    {
        let tag = if g.tag.is_null() { SIFT_COLTAG_UNKNOWN } else { *g.tag.add(r) };
        if !*g.isnull.add(r) {
            return Ok(Cell::int(*g.i.add(r)));
        }
        if tag == SIFT_COLTAG_ARRAY {
            if !g.xpay.is_null() && !(*g.xpay.add(r)).is_null() {
                return Ok(Cell::jsonb(crate::guard::opt_slice(*g.xpay.add(r), *g.xplen.add(r) as usize)));
            }
            return row_cell(s, col_idx, tid);
        }
        if (SIFT_COLTAG_STRING..=SIFT_COLTAG_OBJECT).contains(&tag) || tag == SIFT_COLTAG_JNULL {
            not_array_cell(
                McxtRef::from_raw(s.batch_cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr())),
                tag,
            )
        } else {
            Ok(Cell::NULL)
        }
    }
    };
}
fn leaves_cell(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
) -> Result<Cell, SiftError> {
    unsafe {
        let (leaf, typid, tk, m_len_flag, m_group, m_key, m_name, m_len) = {
            let c = &s.cols[col_idx];
            let m = &*c.member;
            (c.leaf, c.typid, tests_key(c), m.length, m.group, m.key, m.name, m.len)
        };
        let v = &views[leaf as usize].get();
        if m_len_flag {
            return length_cell(s, col_idx, v, r, tid);
        }
        if m_group < 0 {
            return Ok(leaf_cell(s, v, r));
        }
        let g = &views[m_group as usize].get();
        let k = &views[m_key as usize].get();
        if *g.isnull.add(r) {
            return cut_cell(s, col_idx, g, r, tid);
        }
        let name = crate::guard::opt_slice(m_name.cast::<u8>(), m_len as usize);
        let mut lost = false;
        for e in first..(first + n) {
            let eu = e as usize;
            let k_null = *k.isnull.add(eu);
            lost |= k_null;
            if !k_null {
                let key = text_view_at(k, eu, false);
                if str_view_eq(&key, name) {
                    if tk {
                        return Ok(Cell::int(1));
                    }
                    let cell = leaf_cell(s, v, eu);
                    if typid == JSONBOID && cell.kind != CellKind::Jsonb {
                        return row_cell(s, col_idx, tid);
                    }
                    return Ok(cell);
                }
            }
        }
        if lost {
            row_cell(s, col_idx, tid)
        } else if tk {
            Ok(Cell::int(0))
        } else {
            Ok(Cell::NULL)
        }
    }
}
pub(super) fn finish_member_cell(s: &mut CAggScan<'_>, col_idx: usize, m: Cell, tid: u64) -> Result<Cell, SiftError> {
    unsafe {
        let (has_num_match, typid, cls, jsonb_cast) = {
            let c = &s.cols[col_idx];
            (!(*c.member).numeric_match.is_null(), c.typid, c.cls, c.jsonb_cast)
        };
        if has_num_match {
            let wanted = mem_jb_numeric_match_val(&s.cols[col_idx]);
            let value = if m.kind == CellKind::Float && m.f == wanted as f64 && !f8_exact_int(m.f) {
                row_cell(s, col_idx, tid)?
            } else {
                m
            };
            if value.kind == CellKind::Null {
                return Ok(value);
            }
            let mut equal = value.kind == CellKind::Float && value.f == wanted as f64;
            if value.kind == CellKind::Jsonb {
                equal = !value.pay.is_null()
                    && kept_jsonb_int(Some(crate::guard::opt_slice(value.pay.cast(), kept_jsonb_len(value.plen)?)))?
                        == Some(wanted);
            }
            return Ok(Cell::int(i64::from(equal)));
        }
        if m.kind == CellKind::Int && typid == TEXTOID {
            return row_cell(s, col_idx, tid);
        }
        if m.kind == CellKind::Float && cls != SAGG_C_F64 {
            if !jsonb_cast {
                return row_cell(s, col_idx, tid);
            }
            let (mut iv, mut fv) = (0i64, 0.0f64);
            let res = sf_json_float_int(typid, cls, m.f, &mut iv, &mut fv)?;
            if res == SAGG_JX_INEXACT {
                return row_cell(s, col_idx, tid);
            }
        }
        Ok(m)
    }
}
pub(super) fn member_cell(
    s: &mut CAggScan<'_>,
    col_idx: usize,
    views: ColumnViews<'_>,
    r: usize,
    first: u32,
    n: u32,
    tid: u64,
) -> Result<Cell, SiftError> {
    {
        let cell = leaves_cell(s, col_idx, views, r, first, n, tid)?;
        finish_member_cell(s, col_idx, cell, tid)
    }
}
pub(super) fn put_cell(cx: &HostMemCtx, c: &mut CAggCol, i: usize, m: &Cell) -> Result<bool, SiftError> {
    unsafe {
        let set_valid = |col: &mut CAggCol, idx: usize| {
            col.valid[idx >> 6] |= 1u64 << (idx & 63);
        };
        if (*c.member).length && m.kind != CellKind::Null {
            let mut nval = m.i;
            if m.kind == CellKind::Jsonb {
                let Some(n) = sf_json_array_length(m.pay, m.plen, cx.as_ptr())? else {
                    return Ok(false);
                };
                nval = n;
            }
            core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<i64>().add(i), nval);
            set_valid(c, i);
            return Ok(true);
        }
        let direct = match m.kind {
            CellKind::Jsonb if c.typid == JSONBOID => {
                core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<usize>().add(i), m.pay as usize);
                true
            }
            CellKind::Float if c.cls == SAGG_C_F64 => {
                core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<f64>().add(i), m.f);
                true
            }
            CellKind::Text => {
                *c.vec.data_mut_ptr().cast::<CSiftStrView>().add(i) = m.str_view;
                true
            }
            CellKind::Int => {
                core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<i64>().add(i), m.i);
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
            sf_json_float_int(c.typid, c.cls, m.f, &mut iv, &mut fv)?
        } else if m.kind == CellKind::Jsonb {
            sf_json_exception_read(c.typid, c.jsonb_cast, c.cls, m.pay, m.plen, cx.as_ptr(), &mut iv, &mut fv, &mut sv)?
        } else {
            0
        };
        if res != SAGG_JX_VALUE {
            return Ok(res != SAGG_JX_RAISES as i32);
        }
        if c.typid == TEXTOID {
            *c.vec.data_mut_ptr().cast::<CSiftStrView>().add(i) = sv;
        } else if c.cls == SAGG_C_F64 {
            core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<f64>().add(i), fv);
        } else {
            core::ptr::write_unaligned(c.vec.data_mut_ptr().cast::<i64>().add(i), iv);
        }
        set_valid(c, i);
        Ok(true)
    }
}
