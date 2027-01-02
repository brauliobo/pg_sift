use super::{ErrorBuf, Handle, Status};
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_MAX_WIDE_SCALE, SIFT_COLD_NOIMAGE, SIFT_COLS_STR, SIFT_COLT_BYTEA, SIFT_COLT_INTERVAL, SIFT_COLT_NUMERIC,
    SIFT_COLT_VARLENA,
};
use sift_abi::pg::{DATEOID, INT4OID};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{PgInterval, SiftColSel, SiftColValue, SiftColVec, def_arrlen_head};
use sift_pg_sys::pg;

const COL_MAX_SCALE: c_int = 18;
const SIFT_COL_IDXPAD: usize = 16;
const SIFT_COLW_SHAPE_FIRST: i64 = 16;
const COL_ROUND_DOWN: i64 = 1;
const COL_ROUND_UP: i64 = 2;

#[repr(C)]
struct Flip7Unpin {
    cb: pg::MemoryContextCallback,
    ent_id: u64,
    unpin_cb: Option<unsafe extern "C" fn(u64)>,
}

#[repr(C)]
struct Flip7ShredKeysCleanup {
    prev: *mut Flip7ShredKeysCleanup,
    next: *mut Flip7ShredKeysCleanup,
    reset: pg::MemoryContextCallback,
    shred: *mut crate::shred::abi::CSiftShred,
}

#[repr(C)]
struct SiftCacheCounts {
    hits: u64,
    misses: u64,
}

#[repr(C)]
struct SiftCacheKind {
    name: *const c_char,
    oldest: Handle,
    evict_one: Handle,
    evict_all: Handle,
    counts: *mut SiftCacheCounts,
    bytes: Handle,
    ctx: Handle,
}

sift_pg_base::pg_backend_local! {
    static FLIP7_DC_COUNTS: Cell<*mut SiftCacheCounts> = const { Cell::new(ptr::null_mut()) };
    static FLIP7_DC_KIND: Cell<*mut SiftCacheKind> = const { Cell::new(ptr::null_mut()) };
    static FLIP7_RELCACHE_CB: Cell<Option<extern "C" fn()>> = const { Cell::new(None) };
    static SHRED_KEYS_HEAD: Cell<*mut Flip7ShredKeysCleanup> = const { Cell::new(ptr::null_mut()) };
    static SHRED_KEYS_HOOKED: Cell<bool> = const { Cell::new(false) };
    static POW10: core::cell::RefCell<[pg::Datum; SIFT_COL_MAX_WIDE_SCALE as usize + 2]> = const { core::cell::RefCell::new([0; SIFT_COL_MAX_WIDE_SCALE as usize + 2]) };
    static RANGE_TC_TYPE: Cell<pg::Oid> = const { Cell::new(0) };
    static RANGE_TC: Cell<*mut pg::TypeCacheEntry> = const { Cell::new(ptr::null_mut()) };
}

fn dc_counts_ptr() -> *mut SiftCacheCounts {
    let p = FLIP7_DC_COUNTS.with(Cell::get);
    if !p.is_null() {
        return p;
    }
    let fresh = Box::into_raw(Box::new(SiftCacheCounts { hits: 0, misses: 0 }));
    FLIP7_DC_COUNTS.with(|c| c.set(fresh));
    fresh
}

fn dc_kind_ptr() -> *mut SiftCacheKind {
    let p = FLIP7_DC_KIND.with(Cell::get);
    if !p.is_null() {
        return p;
    }
    let fresh = Box::into_raw(Box::new(SiftCacheKind {
        name: ptr::null(),
        oldest: ptr::null_mut(),
        evict_one: ptr::null_mut(),
        evict_all: ptr::null_mut(),
        counts: ptr::null_mut(),
        bytes: ptr::null_mut(),
        ctx: ptr::null_mut(),
    }));
    FLIP7_DC_KIND.with(|c| c.set(fresh));
    fresh
}

static SHAPE_FN: [pg::Oid; 26] = [
    pg::F_RANGE_CONTAINS,
    pg::F_RANGE_CONTAINED_BY,
    pg::F_RANGE_OVERLAPS,
    pg::F_RANGE_BEFORE,
    pg::F_RANGE_AFTER,
    pg::F_RANGE_OVERLEFT,
    pg::F_RANGE_OVERRIGHT,
    pg::F_RANGE_ADJACENT,
    pg::F_RANGE_CONTAINS_ELEM,
    pg::F_NETWORK_SUB,
    pg::F_NETWORK_SUBEQ,
    pg::F_NETWORK_SUP,
    pg::F_NETWORK_SUPEQ,
    pg::F_NETWORK_OVERLAP,
    pg::F_RANGE_EQ,
    pg::F_NETWORK_EQ,
    pg::F_ISEMPTY_ANYRANGE,
    pg::F_ISEMPTY_ANYRANGE,
    pg::F_LOWER_INF_ANYRANGE,
    pg::F_LOWER_INF_ANYRANGE,
    pg::F_UPPER_INF_ANYRANGE,
    pg::F_UPPER_INF_ANYRANGE,
    pg::F_LOWER_INC_ANYRANGE,
    pg::F_LOWER_INC_ANYRANGE,
    pg::F_UPPER_INC_ANYRANGE,
    pg::F_UPPER_INC_ANYRANGE,
];

#[repr(C)]
struct SiftScanCacheStats {
    hits: [u64; 4],
    misses: [u64; 4],
}

unsafe extern "C" {
    fn sift_shm_register_before_exit(cb: unsafe extern "C-unwind" fn(c_int, pg::Datum), arg: pg::Datum);
    #[link_name = "sift_cache_create_context"]
    pub(crate) fn cache_create_context(name: *const c_char) -> Handle;
    #[link_name = "sift_cache_register"]
    fn cache_register(kind: *const SiftCacheKind);
    pub(crate) fn sift_syscache_register(cacheid: c_int, cb: extern "C" fn(pg::Datum, c_int, u32), arg: pg::Datum);
    fn sift_col_numeric_exception(xp: *const c_char, xplen: u32) -> usize;
    static sift_vtbl_f1_leaf: [*const core::ffi::c_void; 8];
    static sift_vtbl_runtime_root_col: [*const core::ffi::c_void; 32];
    static sift_active_cache_stats: *mut SiftScanCacheStats;
    pub(crate) static sift_backend_cache_kb: c_int;
}

extern "C" fn flip7_relcache_tramp(_a: pg::Datum, _c: c_int, _h: u32) {
    if let Some(cb) = FLIP7_RELCACHE_CB.with(Cell::get) {
        cb();
    }
}

macro_rules! unwind_cbs {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr;)*) => {
        $(
            unsafe extern "C-unwind" fn $name($($arg: $ty),*) {
                unsafe { $body }
            }
        )*
    };
}

unwind_cbs! {
    flip7_unpin_tramp(a: Handle) => {
        let u = &*a.cast::<Flip7Unpin>();
        if let Some(cb) = u.unpin_cb { cb(u.ent_id); }
    };
    flip7_shred_keys_unlink(a: Handle) => {
        let node = a.cast::<Flip7ShredKeysCleanup>();
        let (prev, next) = ((*node).prev, (*node).next);
        if !prev.is_null() {
            (*prev).next = next;
        } else if SHRED_KEYS_HEAD.with(Cell::get) == node {
            SHRED_KEYS_HEAD.with(|h| h.set(next));
        }
        if !next.is_null() { (*next).prev = prev; }
    };
    flip7_shred_keys_at_exit(_c: c_int, _a: pg::Datum) => {
        let mut cur = SHRED_KEYS_HEAD.with(Cell::get);
        while !cur.is_null() {
            let next = (*cur).next;
            crate::shred::exports::sift_shred_reset_keys((*cur).shred);
            cur = next;
        }
    };
}

#[inline]
fn shape_ekey(sub: pg::Oid, d: pg::Datum) -> i64 {
    if sub == INT4OID || sub == DATEOID { i64::from(d as i32) } else { d as i64 }
}

sift_pg_base::pg_plain_fns! {
    pow10(scale: c_int) -> pg::Datum => {
        let idx = scale as usize;
        let cached = POW10.with(|p| p.borrow()[idx]);
        if cached != 0 {
            return cached;
        }
        let d = McxtRef::from_raw(sift_pg_base::pg::externs::TopMemoryContext).switch(|| {
            let mut txt = [0u8; SIFT_COL_MAX_WIDE_SCALE as usize + 3];
            txt[0] = b'1';
            txt[1..=idx].fill(b'0');
            pg::DirectFunctionCall3Coll(Some(pg::numeric_in), 0, pg::PointerGetDatum(txt.as_ptr()), 0, (-1i32) as usize)
        });
        POW10.with(|p| p.borrow_mut()[idx] = d);
        d
    };
    num_past_keys(val: pg::Datum) -> bool => {
        let abs = pg::DirectFunctionCall1Coll(Some(pg::numeric_abs), 0, val);
        let lim = pow10(c_int::from(SIFT_COL_MAX_WIDE_SCALE) + 1);
        (pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, abs, lim) as i32) >= 0
    };
    num_scaled(scale: c_int, val: pg::Datum, round: i64) -> pg::Datum => {
        let sc = pg::DirectFunctionCall2Coll(Some(pg::numeric_mul), 0, val, pow10(scale));
        if round == COL_ROUND_DOWN {
            pg::DirectFunctionCall1Coll(Some(pg::numeric_floor), 0, sc)
        } else if round == COL_ROUND_UP {
            pg::DirectFunctionCall1Coll(Some(pg::numeric_ceil), 0, sc)
        } else {
            pg::DirectFunctionCall2Coll(Some(pg::numeric_round), 0, sc, 0)
        }
    };
    pub(crate) cache_stats_note_dict(hit: bool) -> () => {
        if let Some(st) = sift_active_cache_stats.as_mut() {
            if hit { st.hits[3] += 1; } else { st.misses[3] += 1; }
        }
    };
    pub(crate) dc_note_hit(hit: bool) -> () => {
        let c = &mut *dc_counts_ptr();
        if hit { c.hits += 1; } else { c.misses += 1; }
        cache_stats_note_dict(hit);
    };
    pub sift_cm_dc_dict_set_built(p0: Handle, cb: Handle, p2: Handle) -> () => {
        let d = &mut *p0.cast::<crate::host::types::SiftCDictC>();
        d.built = if cb.is_null() { None } else { Some(*(&raw const cb).cast()) };
        d.built_arg = p2;
    };
    pub sift_cm_jsonb_desc_attr_info(typid: u64) -> bool =>
        crate::shred::pg::sift_shred_array_elem_ok(pg::get_element_type(typid as u32));
    pub sift_cm_jsonb_present_mask(info: u64, col: i64, out: *mut bool) -> () => {
        let tp = pg::SearchSysCache2(pg::SysCacheIdentifier::ATTNUM, pg::ObjectIdGetDatum(info as u32), pg::Int16GetDatum(col as i16));
        *out = tp.is_null() || {
            let hoff = usize::from((*(*tp).t_data).t_hoff);
            let bytes = sift_pg_base::view::slice_i32((*tp).t_data.cast::<u8>(), (hoff + core::mem::size_of::<pg::FormData_pg_attribute>()) as i32);
            !(*bytes[hoff..].as_ptr().cast::<pg::FormData_pg_attribute>()).attnotnull
        };
        if !tp.is_null() { pg::ReleaseSysCache(tp); }
    };
    pub sift_cm_recheck_numeric_int8(p0: Handle, out_i0: *mut i64, out_b0: *mut bool) -> () => {
        let (v, err) = sift_pg_sys::version::numeric_int8(p0.cast());
        (*out_i0, *out_b0) = (v, err);
    };
    pub sift_cm_types_att_info(p0: Handle, out_u0: *mut u64, out_i0: *mut i64, out_p1: *mut Handle) -> () => {
        let a = &*p0.cast::<pg::FormData_pg_attribute>();
        let mut tm = a.atttypmod;
        *out_u0 = u64::from(pg::getBaseTypeAndTypmod(a.atttypid, &mut tm));
        *out_i0 = i64::from(tm);
        *out_p1 = a.attname.data.as_ptr().cast_mut().cast();
    };
    pub sift_cm_col_image_numeric(len: u64, eb: ErrorBuf) -> Status => {
        let msg = std::format!("sift_col: a numeric image of {} bytes is damaged", len as u32);
        crate::guard::write_to(&mut *eb, &sift_host::SiftError::corrupt_data(msg))
    };
}

sift_pg_base::pg_try_status_fns! {
    pub sift_cm_dc_pin_register(mcxt: Handle, ent_id: u64, unpin_cb: Handle) => {
        let u = pg::MemoryContextAlloc(mcxt.cast(), size_of::<Flip7Unpin>()).cast::<Flip7Unpin>();
        u.write(Flip7Unpin {
            cb: pg::MemoryContextCallback { func: Some(flip7_unpin_tramp), arg: u.cast(), next: ptr::null_mut() },
            ent_id,
            unpin_cb: if unpin_cb.is_null() { None } else { Some(*(&raw const unpin_cb).cast()) },
        });
        pg::MemoryContextRegisterResetCallback(mcxt.cast(), &raw mut (*u).cb);
    };
    pub sift_cm_dc_register(p0: Handle, p1: Handle, p2: Handle, p3: Handle, p4: Handle, out: *mut Handle) => {
        *out = cache_create_context(c"sift cache dictionaries".as_ptr());
        let kind = dc_kind_ptr();
        *kind = SiftCacheKind {
            name: c"col_dictcache".as_ptr(),
            oldest: p0,
            evict_one: p1,
            evict_all: p2,
            counts: dc_counts_ptr(),
            bytes: p3,
            ctx: ptr::null_mut(),
        };
        FLIP7_RELCACHE_CB.with(|c| c.set(if p4.is_null() { None } else { Some(*(&raw const p4).cast()) }));
        cache_register(kind);
        sift_syscache_register(pg::SysCacheIdentifier::RELOID.0 as c_int, flip7_relcache_tramp, 0);
    };
    pub sift_cm_dc_rel_exists(spc_oid: u64, rel_number: u64, out: *mut bool) => {
        let spc = if spc_oid as u32 == pg::MyDatabaseTableSpace { 0 } else { spc_oid as u32 };
        *out = pg::RelidByRelfilenumber(spc, rel_number as u32) != 0;
    };
    pub sift_cm_jsonb_shred_ensure(p1: Handle, p0: Handle) => {
        let e = pg::MemoryContextAlloc(p1.cast(), size_of::<Flip7ShredKeysCleanup>()).cast::<Flip7ShredKeysCleanup>();
        if !SHRED_KEYS_HOOKED.with(Cell::get) {
            SHRED_KEYS_HOOKED.with(|h| h.set(true));
            sift_shm_register_before_exit(flip7_shred_keys_at_exit, 0);
        }
        let head = SHRED_KEYS_HEAD.with(Cell::get);
        e.write(Flip7ShredKeysCleanup {
            prev: ptr::null_mut(),
            next: head,
            reset: pg::MemoryContextCallback { func: Some(flip7_shred_keys_unlink), arg: e.cast(), next: ptr::null_mut() },
            shred: p0.cast(),
        });
        if !head.is_null() {
            (*head).prev = e;
        }
        SHRED_KEYS_HEAD.with(|h| h.set(e));
        pg::MemoryContextRegisterResetCallback(p1.cast(), &raw mut (*e).reset);
    };
    pub sift_cm_jsonb_shred_row_fill(_b0: bool, u0: u64, out: *mut Handle) => *out = pg::pg_detoast_datum(pg::DatumGetPointer(u0 as usize)).cast();
    pub sift_cm_numeric_scale(p0: Handle, out: *mut i64) => *out = i64::from(pg::DirectFunctionCall1Coll(Some(pg::numeric_scale), 0, pg::PointerGetDatum(p0)) as i32);
    pub sift_cm_recheck_value_text(p0: Handle, out: *mut Handle) => {
        let v = &*p0.cast::<crate::shred::pg::CR3JsonbVal>();
        *out = match v.ty {
            crate::shred::pg::JBV_STRING => pg::pnstrdup(v.ptr.cast(), v.len as usize).cast(),
            crate::shred::pg::JBV_NUMERIC => pg::DatumGetPointer::<core::ffi::c_void>(pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, pg::PointerGetDatum(v.ptr))),
            crate::shred::pg::JBV_BOOL => pg::pstrdup(if v.boolean { c"true".as_ptr() } else { c"false".as_ptr() }).cast(),
            crate::shred::pg::JBV_BINARY => pg::JsonbToCString(ptr::null_mut(), v.ptr.cast_mut().cast(), v.len).cast(),
            _ => ptr::null_mut(),
        };
    };
    pub sift_cm_shape_decide(p2: Handle, p0: Handle, i1: i64, unary: bool, fn_info: Handle, operand: u64, negate: bool) => {
        let rows = &mut *p2.cast::<SiftColSel>();
        let mut v = SiftColVec {
            store: 0, n: 0, i: ptr::null(), f: ptr::null(), codes: ptr::null(), dict: ptr::null(),
            voff: ptr::null(), vbytes: ptr::null(), nulls: ptr::null(), ovf: ptr::null(), offsets: ptr::null(), nrows: 0,
        };
        let idx = pg::palloc((rows.count as usize + SIFT_COL_IDXPAD) * size_of::<u32>()).cast::<u32>();
        let col_read: extern "C" fn(Handle, c_int, *const SiftColSel, *mut SiftColVec) = *sift_vtbl_f1_leaf.as_ptr().cast();
        col_read(p0, i1 as c_int, rows, &mut v);
        crate::host::f1::sift_col_sel_idx(ptr::from_ref(rows).cast(), idx);
        let dict = &*v.dict.cast::<crate::host::types::SiftCDictC>();
        let count = rows.count as usize;
        let (codes, idxs, bits) = (
            opt_slice(v.codes, count),
            opt_slice(idx, count),
            opt_slice_mut(rows.bits, rows.nwords as usize),
        );
        let (offs, dbytes) = (opt_slice(dict.off, dict.n as usize + 1), opt_slice(dict.bytes, dict.nbytes));
        for (&code_raw, &pos) in codes.iter().zip(idxs) {
            let code = code_raw as usize;
            let (off, end) = (offs[code] as usize, offs[code + 1] as usize);
            let len = end - off;
            let img = pg::palloc(len).cast::<u8>();
            opt_slice_mut(img, len).copy_from_slice(&dbytes[off..end]);
            let matched = if unary {
                pg::FunctionCall1Coll(fn_info.cast(), 0, pg::PointerGetDatum(img)) != 0
            } else {
                pg::FunctionCall2Coll(fn_info.cast(), 0, pg::PointerGetDatum(img), operand as usize) != 0
            };
            if matched == negate {
                bits[(pos >> 6) as usize] &= !(1u64 << (pos & 63));
            }
            pg::pfree(img.cast());
        }
        pg::pfree(idx.cast());
        crate::host::f1::sift_col_sel_count(ptr::from_mut(rows).cast());
    };
    pub sift_cm_shape_elem_key(typid: u64, operand: u64, out: *mut i64) => {
        let tc = pg::lookup_type_cache(typid as u32, pg::TYPECACHE_RANGE_INFO as c_int);
        *out = shape_ekey((*(*tc).rngelemtype).type_id, operand as usize);
    };
    pub sift_cm_shape_fmgr_init(mcxt: Handle, shape: i64, out: *mut Handle) => {
        let f = pg::MemoryContextAllocZero(mcxt.cast(), size_of::<pg::FmgrInfo>()).cast::<pg::FmgrInfo>();
        pg::fmgr_info_cxt(SHAPE_FN[(shape - SIFT_COLW_SHAPE_FIRST) as usize], f, mcxt.cast());
        *out = f.cast();
    };
    pub sift_cm_shape_inet_info(u0: u64, out_b0: *mut bool, out_i1: *mut i64, out_u1: *mut u64) => {
        let ip = pg::pg_detoast_datum_packed(pg::DatumGetPointer(u0 as usize));
        let data = opt_slice(pg::VARDATA_ANY(ip.cast()).cast::<u8>(), pg::VARSIZE_ANY_EXHDR(ip.cast()));
        let is_v4 = u32::from(data[0]) == pg::PGSQL_AF_INET as u32;
        *out_b0 = is_v4;
        *out_i1 = i64::from(data[1]);
        let mut raw = [0u8; 8];
        let n = if is_v4 { 4 } else { 8 };
        raw[..n].copy_from_slice(&data[2..2 + n]);
        *out_u1 = u64::from_ne_bytes(raw);
    };
    pub sift_cm_shape_range_deser(
        u0: u64,
        out_b0: *mut bool,
        out_b1: *mut bool,
        out_b2: *mut bool,
        out_b3: *mut bool,
        out_i3: *mut i64,
        out_i1: *mut i64,
        out_i2: *mut i64,
    ) => {
        let r = pg::pg_detoast_datum(pg::DatumGetPointer(u0 as usize)).cast::<pg::RangeType>();
        let rty = (*r).rangetypid;
        if RANGE_TC_TYPE.with(Cell::get) != rty {
            RANGE_TC.with(|c| c.set(pg::lookup_type_cache(rty, pg::TYPECACHE_RANGE_INFO as c_int)));
            RANGE_TC_TYPE.with(|c| c.set(rty));
        }
        let tc = RANGE_TC.with(Cell::get);
        let mut lo = pg::RangeBound { val: 0, infinite: false, inclusive: false, lower: true };
        let mut hi = pg::RangeBound { val: 0, infinite: false, inclusive: false, lower: false };
        pg::range_deserialize(tc, r, &mut lo, &mut hi, out_b0);
        let elem = (*(*tc).rngelemtype).type_id;
        *out_b1 = lo.infinite;
        *out_b2 = lo.inclusive;
        *out_b3 = hi.infinite;
        *out_i3 = i64::from(hi.inclusive);
        *out_i1 = if !*out_b0 && !lo.infinite { shape_ekey(elem, lo.val) } else { 0 };
        *out_i2 = if !*out_b0 && !hi.infinite { shape_ekey(elem, hi.val) } else { 0 };
    };
    pub sift_cm_shape_range_elem_oid(typid: u64, out: *mut u64) => {
        let tc = if pg::type_is_range(typid as u32) {
            pg::lookup_type_cache(typid as u32, pg::TYPECACHE_RANGE_INFO as c_int)
        } else {
            ptr::null_mut()
        };
        *out = if !tc.is_null() && !(*tc).rngelemtype.is_null() {
            let elem = (*(*tc).rngelemtype).type_id;
            if (*pg::lookup_type_cache(elem, pg::TYPECACHE_CMP_PROC as c_int)).cmp_proc == (*tc).rng_cmp_proc_finfo.fn_oid {
                u64::from(elem)
            } else {
                0
            }
        } else {
            0
        };
    };
    pub sift_cm_shred_ctx_create(small: bool, parent: Handle, cached: bool, out: *mut Handle) => {
        let p = if parent.is_null() { sift_pg_base::pg::externs::CurrentMemoryContext } else { parent.cast() };
        *out = if small {
            pg::AllocSetContextCreateInternal(
                p.cast(),
                c"sift shred keys".as_ptr(),
                pg::ALLOCSET_SMALL_MINSIZE as usize,
                pg::ALLOCSET_SMALL_INITSIZE as usize,
                pg::ALLOCSET_SMALL_MAXSIZE as usize,
            )
            .cast()
        } else {
            crate::pg_prim::sift_mem_allocset_create(p, if cached { c"sift cache shred".as_ptr() } else { c"sift shred".as_ptr() }).cast()
        };
    };
    pub sift_cm_types_datum_to_values(def: &SiftColDef, p1: Handle, u0: u64, attlen: i64, attbyval: bool) => {
        let vs = opt_slice_mut(p1.cast::<SiftColValue>(), 3);
        let d = u0 as usize;
        let al = attlen as i16;
        if def.col_type == SIFT_COLT_BYTEA
            || def.col_type == SIFT_COLT_VARLENA
            || (def.col_type != SIFT_COLT_INTERVAL && !attbyval && al == -1)
        {
            let img = pg::pg_detoast_datum(pg::DatumGetPointer(d));
            vs[0].v.s = img.cast();
            vs[0].len = pg::VARSIZE(img.cast()) as u32;
            if (def.col_type == SIFT_COLT_BYTEA || def.col_type == SIFT_COLT_VARLENA) && def_arrlen_head(def) {
                let a = img.cast::<pg::ArrayType>();
                let ndim = (*a).ndim;
                let nd = ndim.max(0) as usize;
                let hdr_sz = size_of::<pg::ArrayType>();
                let arr_b = opt_slice(img.cast::<u8>(), hdr_sz + nd * 2 * size_of::<c_int>());
                let dims = arr_b[hdr_sz..].as_ptr().cast::<c_int>();
                let lbound = arr_b[hdr_sz + nd * size_of::<c_int>()..].as_ptr().cast::<c_int>();
                vs[1].v.i = i64::from(pg::ArrayGetNItems(ndim, dims.cast_mut()));
                vs[2].v.i = if ndim > 0 && vs[1].v.i > 0 { i64::from(*dims) } else { 0 };
                vs[2].isnull = vs[2].v.i == 0;
                vs[0].isnull |= (def.flags & SIFT_COLD_NOIMAGE) != 0 && (ndim == 0 || (ndim == 1 && *lbound == 1));
            }
        } else if def.col_type == SIFT_COLT_INTERVAL {
            let lanes = crate::types::sift_flip7_types_interval_to_lanes(&*pg::DatumGetPointer::<PgInterval>(d));
            (vs[0].v.i, vs[1].v.i, vs[2].v.i) = (lanes[0], lanes[1], lanes[2]);
        } else if attbyval {
            let buf = pg::palloc(al as usize).cast::<u8>();
            let bytes = (d as u64).to_ne_bytes();
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), buf, (al as usize).min(8));
            vs[0].v.s = buf.cast();
            vs[0].len = al as u32;
        } else {
            let s = pg::DatumGetPointer::<c_char>(d);
            vs[0].v.s = s;
            vs[0].len = if al > 0 { al as u32 } else { (sift_pg_base::cstr::cstr_bytes(s).len() + 1) as u32 };
        }
    };
    pub sift_cm_types_format_type(typid: u64, out: *mut Handle) => *out = pg::format_type_be(typid as u32).cast();
    pub sift_cm_types_key_numeric(key: i64, scale: i64, out: *mut u64) => *out = pg::PointerGetDatum(pg::int64_div_fast_to_numeric(key, scale as c_int)) as u64;
    pub sift_cm_types_numeric_datum_detoast(u0: u64, out_p0: *mut Handle, out_u1: *mut u64, out_u2: *mut u64) => {
        let n = pg::pg_detoast_datum(pg::DatumGetPointer(u0 as usize));
        (*out_p0, *out_u1, *out_u2) = (n.cast(), pg::VARSIZE(n.cast()) as u64, pg::PointerGetDatum(n) as u64);
    };
    pub sift_cm_types_numeric_fits(value: u64, scale: i64, out: *mut bool) => {
        let val = value as usize;
        *out = !num_past_keys(val) && {
            let prod = pg::DirectFunctionCall2Coll(Some(pg::numeric_mul), 0, val, pow10(scale as c_int));
            let abs = pg::DirectFunctionCall1Coll(Some(pg::numeric_abs), 0, prod);
            (pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, abs, pow10(COL_MAX_SCALE)) as i32) < 0
        };
    };
    pub sift_cm_types_numeric_image(value: u64, out_p0: *mut Handle) => *out_p0 = pg::DatumGetPointer::<u8>(pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, value as usize)).cast();
    pub sift_cm_types_numeric_is_nan(value: u64, out: *mut bool) => *out = pg::numeric_is_nan(pg::pg_detoast_datum(pg::DatumGetPointer(value as usize)).cast());
    pub sift_cm_types_numeric_is_special_or_scale(value: u64, expected_scale: i64, out: *mut bool) => {
        let n = pg::pg_detoast_datum(pg::DatumGetPointer(value as usize)).cast();
        *out = pg::numeric_is_nan(n) || pg::numeric_is_inf(n) || (pg::DirectFunctionCall1Coll(Some(pg::numeric_scale), 0, pg::PointerGetDatum(n)) as c_int) != expected_scale as c_int;
    };
    pub sift_cm_types_numeric_key_slow(value: u64, i1: i64, round: i64, out: *mut i64) => {
        *out = pg::DirectFunctionCall1Coll(Some(pg::numeric_int8), 0, num_scaled(i1 as c_int, value as usize, round)) as i64;
    };
    pub sift_cm_types_numeric_wide_key(value: u64, i1: i64, round: i64, out: *mut Handle) => {
        let val = value as usize;
        let scaled = if num_past_keys(val) { val } else { num_scaled(i1 as c_int, val, round) };
        *out = pg::DatumGetPointer::<core::ffi::c_void>(pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, scaled));
    };
    pub sift_cm_types_values_to_datum(p0: *const SiftColDef, p1: *const SiftColValue, cx: Handle, typlen: i64, out: *mut u64) => {
        let def = &*p0;
        let vs = opt_slice(p1, 3);
        *out = McxtRef::from_raw(cx.cast()).switch(|| {
            if def.col_type == SIFT_COLT_NUMERIC || def.col_type == SIFT_COLT_INTERVAL {
                if def.col_type == SIFT_COLT_INTERVAL {
                    let iv = pg::palloc(size_of::<PgInterval>()).cast::<PgInterval>();
                    iv.write(crate::types::sift_flip7_types_lanes_to_interval([vs[0].v.i, vs[1].v.i, vs[2].v.i]));
                    pg::PointerGetDatum(iv) as u64
                } else if vs[0].isnull {
                    sift_col_numeric_exception(vs[0].xp, vs[0].xplen) as u64
                } else if def.store == SIFT_COLS_STR {
                    crate::types::sift_col_image_numeric(vs[0].v.s.cast(), vs[0].len, vs[1].v.i as i32) as u64
                } else if def.lanes == 2 {
                    let w128_num: extern "C" fn(crate::host::types::SiftW128C, c_int) -> usize =
                        *(&raw const sift_vtbl_runtime_root_col[24]).cast();
                    w128_num(crate::host::types::SiftW128C { lo: (vs[1].v.i as u64) ^ (1u64 << 63), hi: vs[0].v.i }, c_int::from(def.scale)) as u64
                } else {
                    pg::PointerGetDatum(pg::int64_div_fast_to_numeric(vs[0].v.i, c_int::from(def.scale))) as u64
                }
            } else {
                let mut word = 0u64;
                let len = typlen as i16;
                sift_pg_base::guard::copy_opt(vs[0].v.s.cast::<u8>(), (&raw mut word).cast::<u8>(), len as usize);
                match len {
                    1 => u64::from(word as u8 as i8 as i64 as u64),
                    2 => word as u16 as i16 as i64 as u64,
                    4 => word as u32 as i32 as i64 as u64,
                    _ => word,
                }
            }
        });
    };
    pub sift_cm_types_w128_numeric(txt: Handle, out: *mut u64) => *out = pg::DirectFunctionCall3Coll(Some(pg::numeric_in), 0, pg::PointerGetDatum(txt), 0, (-1i32) as usize) as u64;
}
