use crate::hooks::{
    SiftRsUnRecfnLayoutArgs, agg_class_of_oid, make_strview, sift_agg_elem_fn_oid, sift_agg_elem_late,
    sift_col_numeric_key_exact, sift_gather_width, sift_rs_un_numeric_f8_needs_tiebreak,
    sift_rs_un_numeric_f8_tiebreak, sift_rs_un_recfn_cast_fn, sift_rs_un_recfn_col_type, sift_rs_un_recfn_layout,
};
use crate::pg::NodeOpt;
use crate::plan::unnest::PlanResult;
use crate::plan::unnest::host::{
    alloc_if, check_stack_and_interrupts, get_typlenbyvalalign, jb_iter_next, list_ptrs, mcxt_alloc,
    mcxt_alloc_aligned, mcxt_pfree, node_inspect, pg_globals, text_datum_to_cstr,
};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};

use crate::plan::abi::unnest::{
    F_JSONB_ARRAY_ELEMENTS, JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING, MCXT_ALLOC_ZERO, SAGG_E_MEMBERS,
    SAGG_JX_RAISES, SAGG_JX_VALUE, SAGG_V_CAST, SAGG_V_NONE, SAGG_V_NUMBER, SAGG_V_NUMERIC, SAGG_V_RAW, SAGG_V_TEXT,
    SIFT_ELEM_KIND_JNULL, SIFT_ELEM_KIND_VALUE, SIFT_VEC_ALIGN, SIFT_VEC_PAD, WJB_ELEM, elem_ord_slot,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::{DEFAULT_COLLATION_OID, F_JSONB_EXTRACT_PATH_TEXT, SAGG_E_EACH};
use crate::plan::host::client::{fd_addr, fd_get, fd_ptr, fd_set, fd_set_ptr, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::inlines;
use crate::plan::host::pg;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{MAX_ELEMENT_COLUMNS, SAGG_C_TEXT, SVEC_DATUM};
use sift_abi::handles::SiftAggRecFn;
use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggXElem;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as sys;

#[derive(Clone, Copy)]
pub(super) struct Record<'pg>(PgRef<'pg, SiftAggRecFn>);
impl<'pg> Record<'pg> {
    pub(super) fn new(f: Option<PgRef<'pg, SiftAggRecFn>>) -> PlanResult<Self> {
        f.map(Self).ok_or_else(|| SiftError::invariant("missing record function"))
    }

    pub(super) fn desc(self) -> Option<PgRef<'pg, PgNode>> {
        unsafe { PgRef::from_raw(fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_DESC)) }
    }
    fn kind(self) -> u32 {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_FN) as u32
    }
    fn remaining(self) -> u32 {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_JREM) as u32
    }
    fn reset_json(self) {
        fd_set_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_JB, ptr::null_mut::<PgNode>());
        fd_set_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_JIT, ptr::null_mut::<PgNode>());
        fd_set(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_JREM, 0);
    }
    fn advance(self) -> u64 {
        let ord = fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_ORD) + 1;
        fd_set(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_ORD, ord);
        ord
    }
    fn count(self) -> PlanResult<Option<u64>> {
        let store = fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_RSINFO_SETRESULT);
        if store.is_null() {
            return Ok(None);
        }
        unsafe { pg_try_call(|| sys::tuplestore_tuple_count(store.cast()) as u64).map(Some) }
    }
    pub(super) unsafe fn row(self, i: usize) -> (Option<u64>, u64, bool) {
        unsafe {
            let key = (self.kind() >= SAGG_E_EACH).then(|| *self.key().as_ptr().add(i));
            (key, *self.val().as_ptr().add(i), *self.val_null().as_ptr().add(i))
        }
    }
    fn val(self) -> Option<PgRef<'pg, u64>> {
        unsafe { PgRef::from_raw(fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_VAL).cast()) }
    }
    fn val_null(self) -> Option<PgRef<'pg, bool>> {
        unsafe { PgRef::from_raw(fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_VAL_NULL).cast()) }
    }
    fn key(self) -> Option<PgRef<'pg, u64>> {
        unsafe { PgRef::from_raw(fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_KEY).cast()) }
    }
    fn elem(self) -> Option<PgRef<'pg, PgNode>> {
        unsafe { PgRef::from_raw(fd_ptr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_ELEM_JBV)) }
    }
    fn types(self) -> &'pg [u32] {
        unsafe { crate::guard::opt_slice(fd_addr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_TYPE).cast(), self.ncols()) }
    }
    pub(super) fn ncols(self) -> usize {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_NCOLS) as usize
    }
    fn ord_slot(self) -> i32 {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_ORD_SLOT) as i32
    }
    fn vread(self) -> u32 {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_VREAD) as u32
    }
    fn need_val(self) -> bool {
        fd_get(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_NEED_VAL) != 0
    }
    unsafe fn member(self, cont: NodeOpt<'_>, c: usize) -> PlanResult<pg::ApJsonKey> {
        unsafe {
            let len =
                (*fd_addr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_MKEYLEN).cast::<[i32; MAX_ELEMENT_COLUMNS]>())[c];
            let key = (*fd_addr(self.0.as_ptr().cast(), FD_SIFTAGGRECFN_MKEY)
                .cast::<[*const c_char; MAX_ELEMENT_COLUMNS]>())[c];
            pg::json_key(cont.as_ptr(), key.cast_mut().cast(), len.into())
        }
    }
    unsafe fn json_cast_error(self, d: u64, cx: McxtRef<'_>) -> PlanResult<NodeOpt<'pg>> {
        unsafe {
            Ok(PgRef::from_raw(pg::record_check(
                PgRef::from_raw(self.0.as_ptr().cast()),
                d,
                PgRef::from_raw(cx.as_ptr().cast()),
            )?))
        }
    }
}
unsafe fn td_init_entry(
    desc: sys::TupleDesc,
    attno: i32,
    name: Option<&core::ffi::CStr>,
    typid: u32,
    coll: u32,
) -> PlanResult<()> {
    unsafe {
        let name = name.map_or(ptr::null(), |n| n.as_ptr());
        pg_try_call(|| sys::TupleDescInitEntry(desc, attno as i16, name, typid, -1, 0))?;
        if coll != 0 {
            pg_try_call(|| sys::TupleDescInitEntryCollation(desc, attno as i16, coll))?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_agg_recfn_new(
    cx: *mut sift_abi::HostMemCtx,
    e_ptr: *const CSiftAggXElem,
    names: *const sift_abi::PgList,
) -> *mut SiftAggRecFn {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let e = &*e_ptr;
        McxtRef::from_raw(cx)
            .switch(|| -> PlanResult<*mut PgNode> {
                let ord_slot = elem_ord_slot(e);
                let mut kind_slot: c_int = -1;
                let mut desc_natts: c_int = 0;
                let mut has_late = false;
                sift_rs_un_recfn_layout(SiftRsUnRecfnLayoutArgs {
                    fn_kind: e.r#fn,
                    ncols: e.ncols,
                    ord_slot,
                    col_types: &e.col_type[..e.ncols as usize],
                    col_kinds: &e.col_kind[..e.ncols as usize],
                    kind_slot_out: &mut kind_slot,
                    desc_natts_out: &mut desc_natts,
                    has_late_out: &mut has_late,
                });
                let f = pg::alloc_zero(struct_size(SZ_SIFTAGGRECFN))?;
                let desc = pg_try_call(|| sys::CreateTemplateTupleDesc(desc_natts))?;
                fd_set_ptr(f, FD_SIFTAGGRECFN_DESC, desc);
                fd_set(f, FD_SIFTAGGRECFN_NCOLS, e.ncols as u64);
                fd_set(f, FD_SIFTAGGRECFN_ORD_SLOT, ord_slot as u64);
                fd_set(f, FD_SIFTAGGRECFN_KIND_SLOT, kind_slot as u64);
                fd_set(f, FD_SIFTAGGRECFN_FN, e.r#fn.into());
                fd_set(f, FD_SIFTAGGRECFN_VREAD, e.vread.into());
                fd_set(f, FD_SIFTAGGRECFN_HAS_LATE, has_late.into());
                if e.r#fn >= SAGG_E_EACH {
                    td_init_entry(desc, 1, Some(c"key"), TEXTOID, 0)?;
                    td_init_entry(desc, 2, Some(c"value"), if e.r#fn == SAGG_E_EACH { JSONBOID } else { TEXTOID }, 0)?;
                }
                if e.r#fn == SAGG_E_MEMBERS {
                    td_init_entry(desc, 1, Some(c"value"), JSONBOID, 0)?;
                }
                let (mut c, mut dc) = (0, 0);
                for item in list_ptrs(names.cast()) {
                    let s = node_inspect(PgRef::from_raw(item))?.cstr;
                    if c == ord_slot {
                        c += 1;
                        continue;
                    }
                    if e.r#fn == SAGG_E_MEMBERS {
                        let slen = sift_pg_base::cstr::cstr_bytes(s).len() as i32;
                        let txt = pg::text_with_len(s as *mut PgNode, slen.into())?;
                        (*fd_addr(f, FD_SIFTAGGRECFN_MEMBER).cast::<[*mut PgNode; MAX_ELEMENT_COLUMNS]>())
                            [c as usize] = txt;
                        let det = pg::packed_bytes(txt as usize as u64)?;
                        (*fd_addr(f, FD_SIFTAGGRECFN_MKEY).cast::<[*const c_char; MAX_ELEMENT_COLUMNS]>())
                            [c as usize] = det.data.cast();
                        (*fd_addr(f, FD_SIFTAGGRECFN_MKEYLEN).cast::<[i32; MAX_ELEMENT_COLUMNS]>())[c as usize] =
                            det.len as u32 as c_int;
                    } else {
                        let typ = if e.col_kind[c as usize] { JSONBOID } else { e.col_type[c as usize] };
                        let coll = if agg_class_of_oid(e.col_type[c as usize]) == SAGG_C_TEXT {
                            DEFAULT_COLLATION_OID
                        } else {
                            0
                        };
                        td_init_entry(desc, dc + 1, (!s.is_null()).then(|| core::ffi::CStr::from_ptr(s)), typ, coll)?;
                        dc += 1;
                    }
                    c += 1;
                }
                for ci in 0..e.ncols as usize {
                    let t = e.col_type[ci];
                    (*fd_addr(f, FD_SIFTAGGRECFN_TYPE).cast::<[u32; MAX_ELEMENT_COLUMNS]>())[ci] = t;
                    if t != 0 {
                        let (len, bv, _) = get_typlenbyvalalign(t)?;
                        (*fd_addr(f, FD_SIFTAGGRECFN_TYPLEN).cast::<[i16; MAX_ELEMENT_COLUMNS]>())[ci] = len;
                        (*fd_addr(f, FD_SIFTAGGRECFN_TYPBYVAL).cast::<[bool; MAX_ELEMENT_COLUMNS]>())[ci] = bv;
                    }
                    (*fd_addr(f, FD_SIFTAGGRECFN_PRESENT).cast::<[bool; MAX_ELEMENT_COLUMNS]>())[ci] = e.col_kind[ci];
                    if sift_agg_elem_late(e, ci as c_int) {
                        let mut input = 0;
                        let vio = fd_addr(f, FD_SIFTAGGRECFN_VIO).cast::<u32>().add(ci);
                        let vin = fd_addr(f, FD_SIFTAGGRECFN_VIN).cast::<sys::FmgrInfo>().add(ci);
                        pg_try_call(|| sys::getTypeInputInfo(t, &raw mut input, vio))?;
                        pg_try_call(|| sys::fmgr_info(input, vin))?;
                    }
                }
                inlines::sift_tupdesc_finalize(desc.cast())?;
                pg_try_call(|| sys::BlessTupleDesc(desc))?;
                if e.r#fn >= SAGG_E_EACH {
                    let cast = if e.vread >= SAGG_V_CAST {
                        sift_rs_un_recfn_cast_fn(e.vread, e.col_type[1])
                    } else {
                        F_JSONB_EXTRACT_PATH_TEXT
                    };
                    if cast != 0 {
                        pg_try_call(|| sys::fmgr_info(cast, fd_addr(f, FD_SIFTAGGRECFN_VFN).cast()))?;
                        let ty = pg_try_call(|| sys::get_func_rettype(cast))?;
                        fd_set(f, FD_SIFTAGGRECFN_VTYPE, ty.into());
                    }
                    if e.r#fn == SAGG_E_EACH && e.vread == SAGG_V_TEXT {
                        let empty = pg_try_call(|| sys::construct_empty_array(TEXTOID))?;
                        fd_set_ptr(f, FD_SIFTAGGRECFN_EMPTY_PATH, empty);
                    }
                }
                let oid = if e.r#fn == SAGG_E_MEMBERS { F_JSONB_ARRAY_ELEMENTS } else { sift_agg_elem_fn_oid(e.r#fn) };
                pg_try_call(|| sys::fmgr_info(oid, fd_addr(f, FD_SIFTAGGRECFN_FLINFO).cast()))?;
                let ec = pg_try_call(|| sys::CreateStandaloneExprContext())?;
                let slot = pg::single_slot(desc.cast(), 1)?;
                fd_set_ptr(f, FD_SIFTAGGRECFN_ECONTEXT, ec);
                fd_set_ptr(f, FD_SIFTAGGRECFN_SLOT, slot);
                Ok(f)
            })
            .map(|p| p.cast())
    })
}
unsafe fn put_cell(cx: McxtRef<'_>, v: &mut CSiftVec, typid: u32, k: u32, d: u64, isnull: bool) -> PlanResult<()> {
    if isnull {
        return Ok(());
    }
    let ku = k as usize;
    unsafe {
        crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] |= 1u64 << (ku & 63);
        match typid {
            TEXTOID | VARCHAROID => {
                let det = pg::packed_bytes(d)?;
                let len = det.len as u32 as usize;
                let copy = mcxt_alloc(Some(cx), len.max(1), false)?.as_ptr().cast::<u8>();
                if len > 0 {
                    sift_pg_base::guard::copy_opt(det.data.cast::<u8>(), copy, len);
                }
                crate::guard::opt_slice_mut::<CSiftStrView>(v.data_mut_ptr().cast(), ku + 1)[ku] =
                    make_strview(crate::guard::opt_slice(copy, len));
            }
            NUMERICOID => ptr::write_unaligned(v.data_mut_ptr().cast::<u64>().add(ku), d),
            FLOAT8OID => ptr::write_unaligned(v.data_mut_ptr().cast::<f64>().add(ku), f64::from_bits(d)),
            FLOAT4OID => {
                ptr::write_unaligned(v.data_mut_ptr().cast::<f64>().add(ku), pg::widen(d)?);
            }
            BOOLOID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from((d & 0xff) != 0)),
            INT2OID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from(d as i16)),
            INT4OID => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), i64::from(d as i32)),
            _ => ptr::write_unaligned(v.data_mut_ptr().cast::<i64>().add(ku), d as i64),
        }
        Ok(())
    }
}
pub fn json_type_inner(d: u64) -> PlanResult<i32> {
    Ok(pg::json_root(d, None)?.kind as i32)
}
unsafe fn recfn_open_inner(rv: Record<'_>, doc: u64, cx: McxtRef<'_>, err: Option<&mut NodeOpt<'_>>) -> PlanResult<()> {
    unsafe {
        fd_set(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_ORD, 0);
        rv.reset_json();
        pg::record_open(
            PgRef::from_raw(rv.0.as_ptr().cast()),
            doc,
            PgRef::from_raw(cx.as_ptr().cast()),
            i64::from(rv.kind() == SAGG_E_MEMBERS),
            PgRef::from_raw(err.map_or(core::ptr::null_mut(), core::ptr::from_mut).cast()),
        )
    }
}
pub unsafe extern "C" fn sift_agg_recfn_open(
    f: *mut SiftAggRecFn,
    doc: u64,
    cx: *mut sift_abi::HostMemCtx,
    err: *mut *mut sift_abi::PgErrorData,
) {
    pg_call(|| unsafe {
        recfn_open_inner(
            Record::new(PgRef::from_raw(f))?,
            doc,
            McxtRef::from_raw(cx),
            err.cast::<NodeOpt<'_>>().as_mut(),
        )
    });
}
unsafe fn recfn_next_inner(rv: Record<'_>, cx: McxtRef<'_>, ev: &mut [CSiftVec], max: u32) -> PlanResult<u32> {
    check_stack_and_interrupts()?;
    unsafe {
        let f = rv.0.as_ptr().cast();
        let fn_kind = rv.kind();
        let (ncols, ord_slot, kind_slot) = (rv.ncols(), rv.ord_slot(), fd_get(f, FD_SIFTAGGRECFN_KIND_SLOT) as i32);

        let types = rv.types();
        let store = fd_ptr(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
        let room = if fn_kind == SAGG_E_MEMBERS {
            rv.remaining().min(max)
        } else {
            rv.count()?.unwrap_or(0).min(u64::from(max)) as u32
        };
        cx.switch(|| -> PlanResult<u32> {
            for c in 0..ncols {
                let ct = types[c];
                let vtype = sift_rs_un_recfn_col_type(ct);
                let e = &mut ev[c];
                let w = sift_gather_width(vtype);
                let data = (mcxt_alloc_aligned(
                    Some(cx),
                    (room.max(1) as usize) * w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    MCXT_ALLOC_ZERO,
                )?
                .as_ptr())
                .cast();
                let valid =
                    mcxt_alloc(Some(cx), (room.div_ceil(64) as usize + 1) * size_of::<u64>(), true)?.as_ptr().cast();
                *e = CSiftVec::from_parts(CSiftVecParts {
                    data,
                    valid,
                    r#type: vtype,
                    all_valid: false,
                    typid: if vtype == SVEC_DATUM { ct } else { 0 },
                    typlen: if vtype == SVEC_DATUM {
                        (*fd_addr(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_TYPLEN).cast::<[i16; MAX_ELEMENT_COLUMNS]>())[c]
                    } else {
                        0
                    },
                    typbyval: vtype == SVEC_DATUM
                        && (*fd_addr(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_TYPBYVAL)
                            .cast::<[bool; MAX_ELEMENT_COLUMNS]>())[c],
                    ..e.parts()
                })?;
            }
            let jbv_sz = { pg::json_sizes()?.value as usize };
            if fn_kind >= SAGG_E_MEMBERS {
                let needs_element = fd_get(f, FD_SIFTAGGRECFN_HAS_LATE) != 0 || rv.need_val();
                let need_vals = fn_kind != SAGG_E_MEMBERS || needs_element;
                let n = room.max(1) as usize;
                fd_set_ptr(f, FD_SIFTAGGRECFN_VAL, alloc_if::<u64>(cx, need_vals, n, true)?.as_ptr());
                fd_set_ptr(f, FD_SIFTAGGRECFN_VAL_NULL, alloc_if::<bool>(cx, need_vals, n, true)?.as_ptr());
                fd_set_ptr(f, FD_SIFTAGGRECFN_KEY, alloc_if::<u64>(cx, fn_kind >= SAGG_E_EACH, n, false)?.as_ptr());
                let elements = if fn_kind == SAGG_E_MEMBERS && needs_element {
                    mcxt_alloc(Some(cx), (room.max(1) as usize) * jbv_sz, false)?.as_ptr()
                } else {
                    ptr::null_mut()
                };
                fd_set_ptr(f, FD_SIFTAGGRECFN_ELEM_JBV, elements);
            }
            let mut k = 0u32;
            if fn_kind == SAGG_E_MEMBERS {
                let ejbv_base = rv.elem().as_ptr().cast::<u8>();
                for idx in 0..room {
                    let dst = if !ejbv_base.is_null() {
                        ejbv_base.add((idx as usize) * jbv_sz).cast()
                    } else {
                        ptr::null_mut()
                    };
                    let nout =
                        jb_iter_next(PgRef::from_raw(fd_ptr(f, FD_SIFTAGGRECFN_JIT)), PgRef::from_raw(dst), true)?;
                    fd_set_ptr(f, FD_SIFTAGGRECFN_JIT, nout.iterator);
                    if nout.token != WJB_ELEM {
                        return Err(SiftError::invariant(
                            "direct jsonb_array_elements iterator yields an element".to_owned(),
                        ));
                    }
                    let ord = rv.advance();
                    if ord_slot >= 0 {
                        put_cell(cx, &mut ev[ord_slot as usize], INT8OID, idx, ord, false)?;
                    }
                    if nout.kind == JBV_BINARY && (nout.flags & 1) != 0 {
                        let cont = nout.data;
                        for c in 0..ncols {
                            if c as c_int != ord_slot && types[c] == TEXTOID {
                                let kout = rv.member({ PgRef::from_raw(cont) }, c)?;
                                let ftype = kout.kind as i32;
                                if ftype >= 0 && ftype != JBV_NULL {
                                    let v = &mut ev[c];
                                    let ku = idx as usize;
                                    crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] |=
                                        1u64 << (ku & 63);
                                    match ftype {
                                        JBV_STRING => {
                                            let sl = sift_pg_base::guard::opt_slice(
                                                kout.data.cast::<u8>(),
                                                (kout.len as i32).max(0) as usize,
                                            );
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(sl);
                                        }
                                        JBV_BOOL => {
                                            let b = if kout.len as i32 != 0 {
                                                b"true".as_slice()
                                            } else {
                                                b"false".as_slice()
                                            };
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(b);
                                        }
                                        JBV_NUMERIC | JBV_BINARY => {
                                            let sptr = kout.data.cast::<c_char>();
                                            let sl = sift_pg_base::cstr::cstr_bytes(sptr);
                                            crate::guard::opt_slice_mut::<CSiftStrView>(
                                                v.data_mut_ptr().cast(),
                                                ku + 1,
                                            )[ku] = make_strview(sl);
                                            if sl.len() <= 12 {
                                                mcxt_pfree(PgRef::from_raw(kout.data.cast()))?;
                                            }
                                        }
                                        _ => {
                                            crate::guard::opt_slice_mut(v.valid_mut_ptr(), (ku >> 6) + 1)[ku >> 6] &=
                                                !(1u64 << (ku & 63));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                k = room;
                let remaining = rv.remaining() - k;
                if remaining == 0 {
                    rv.reset_json();
                } else {
                    fd_set(f, FD_SIFTAGGRECFN_JREM, remaining.into());
                }
            } else if !store.is_null() {
                let slot = fd_ptr(f, FD_SIFTAGGRECFN_SLOT);
                for idx in 0..max {
                    if !pg_try_call(|| sys::tuplestore_gettupleslot(store.cast(), true, false, slot.cast()))? {
                        break;
                    }
                    let gout = pg::slot_info(slot, 1)?;
                    k = idx + 1;
                    let width = if fn_kind >= SAGG_E_EACH { 2 } else { ncols - usize::from(ord_slot >= 0) };
                    let vals = crate::guard::opt_slice::<u64>(gout.values.cast(), width);
                    let nulls = crate::guard::opt_slice(gout.nulls.cast::<bool>(), width);
                    let ord = rv.advance();
                    if ord_slot >= 0 {
                        put_cell(cx, &mut ev[ord_slot as usize], INT8OID, idx, ord, false)?;
                    }
                    if fn_kind >= SAGG_E_EACH {
                        put_cell(cx, &mut ev[0], TEXTOID, idx, vals[0], nulls[0])?;
                        let key = pg::copy_datum(vals[0], 0, -1)?;
                        crate::guard::opt_slice_mut(rv.key().as_ptr(), room as usize)[idx as usize] = key;
                        let vn = nulls[1];
                        crate::guard::opt_slice_mut(rv.val_null().as_ptr(), room as usize)[idx as usize] = vn;
                        let val = if vn { 0 } else { pg::copy_datum(vals[1], 0, -1)? };
                        crate::guard::opt_slice_mut(rv.val().as_ptr(), room as usize)[idx as usize] = val;
                        if kind_slot >= 0 {
                            let jt = json_type_inner(val)?;
                            let kd = if jt == JBV_NULL { SIFT_ELEM_KIND_JNULL } else { SIFT_ELEM_KIND_VALUE };
                            put_cell(cx, &mut ev[kind_slot as usize], INT8OID, idx, kd as u64, false)?;
                        }
                        continue;
                    }
                    let mut dc = 0usize;
                    for c in 0..ncols {
                        if c as c_int == ord_slot {
                            continue;
                        }
                        let is_pres = (*fd_addr(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_PRESENT)
                            .cast::<[bool; MAX_ELEMENT_COLUMNS]>())[c];
                        let val_d = if is_pres { 1u64 } else { vals[dc] };
                        let val_n = if is_pres { false } else { nulls[dc] };
                        put_cell(cx, &mut ev[c], types[c], idx, val_d, val_n)?;
                        dc += 1;
                    }
                }
            }
            let col_len = k.min(u32::from(u16::MAX)) as u16;
            for col in ev {
                *col = CSiftVec::from_parts(CSiftVecParts { len: col_len, ..col.parts() })?;
            }
            if k < max {
                if !store.is_null() {
                    pg_try_call(|| sys::tuplestore_end(store.cast()))?;
                }
                fd_set_ptr(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT, ptr::null_mut::<PgNode>());
                inlines::reset_expr_context(fd_ptr(f, FD_SIFTAGGRECFN_ECONTEXT))?;
            }
            Ok(k)
        })
    }
}
pub unsafe extern "C" fn sift_agg_recfn_next(
    f: *mut SiftAggRecFn,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    max: u32,
) -> u32 {
    pg_call_ret(0, || unsafe {
        let rv = Record::new(PgRef::from_raw(f))?;
        recfn_next_inner(rv, McxtRef::from_raw(cx), crate::guard::opt_slice_mut(ev, rv.ncols()), max)
    })
}
pub unsafe extern "C" fn sift_agg_recfn_call(
    f: *mut SiftAggRecFn,
    doc: u64,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    err: *mut *mut sift_abi::PgErrorData,
) -> u32 {
    pg_call_ret(0, || unsafe {
        let rv = Record::new(PgRef::from_raw(f))?;
        let cx = McxtRef::from_raw(cx);
        recfn_open_inner(rv, doc, cx, err.cast::<NodeOpt<'_>>().as_mut())?;
        let max =
            if rv.kind() == SAGG_E_MEMBERS { rv.remaining() } else { rv.count()?.map_or(0, |count| count as u32 + 1) };
        recfn_next_inner(rv, cx, crate::guard::opt_slice_mut(ev, rv.ncols()), max)
    })
}
pub unsafe extern "C" fn sift_agg_recfn_free(f: *mut SiftAggRecFn) {
    pg_call(|| unsafe {
        let rv = Record::new(PgRef::from_raw(f))?;
        rv.reset_json();
        let ec = fd_ptr(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_ECONTEXT);
        let slot = fd_ptr(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_SLOT);
        pg_try_call(|| sys::FreeExprContext(ec.cast(), true))?;
        pg_try_call(|| sys::ExecDropSingleTupleTableSlot(slot.cast()))
    });
}

unsafe fn put_cstr_cast<'un>(
    rv: Record<'_>,
    c: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    cstr: &core::ffi::CStr,
    error: &mut NodeOpt<'un>,
) -> PlanResult<()> {
    let out = unsafe {
        pg::record_input(PgRef::from_raw(rv.0.as_ptr().cast()), PgRef::from_raw(cstr.as_ptr().cast()), c as i64)?
    };
    if out.ok != 0 {
        unsafe {
            let typ = rv.types()[c];
            put_cell(cx, &mut ev[c], typ, k, out.value, false)?
        };
    } else if (*error).is_none() {
        *error = unsafe { PgRef::from_raw(out.error) };
    }
    Ok(())
}
unsafe fn member_casts<'un>(
    rv: Record<'_>,
    jbv_sz: usize,
    n: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    error: &mut NodeOpt<'un>,
) -> PlanResult<()> {
    unsafe {
        let ev_jbv: *mut u8 = if !rv.elem().as_ptr().is_null() {
            rv.elem().as_ptr().byte_add((k as usize) * jbv_sz).cast()
        } else {
            ptr::null_mut()
        };
        if !ev_jbv.is_null() {
            let jb_datum = pg::json_datum(ev_jbv.cast())?;
            let info = pg::json_root(jb_datum, None)?;
            if (info.flags & 2) != 0 {
                let (cont, ncols, ord_slot) = (info.root, rv.ncols(), rv.ord_slot());
                for c in 0..ncols {
                    if c as c_int == ord_slot || rv.types()[c] == TEXTOID {
                        continue;
                    }
                    let kout = rv.member({ PgRef::from_raw(cont) }, c)?;
                    let ftype = kout.kind as i32;
                    if ftype < 0 || ftype == JBV_NULL {
                        continue;
                    }
                    let mut need_free = false;
                    let mut stack = [0u8; 256];
                    let cstr: *const c_char = match ftype {
                        JBV_STRING => {
                            let slen = kout.len as i32 as usize;
                            if slen < stack.len() {
                                if slen > 0 {
                                    sift_pg_base::guard::copy_opt(kout.data.cast::<u8>(), stack.as_mut_ptr(), slen);
                                }
                                stack[slen] = 0;
                                stack.as_ptr().cast()
                            } else {
                                need_free = true;
                                pg::duplicate_n(kout.data, slen as i32 as u64)?.cast()
                            }
                        }
                        JBV_BOOL => {
                            if kout.len as i32 != 0 {
                                c"true".as_ptr()
                            } else {
                                c"false".as_ptr()
                            }
                        }
                        JBV_NUMERIC | JBV_BINARY => {
                            need_free = true;
                            kout.data.cast()
                        }
                        _ => ptr::null(),
                    };
                    if !cstr.is_null() {
                        put_cstr_cast(rv, c, k, cx, ev, core::ffi::CStr::from_ptr(cstr), error)?;
                        if need_free {
                            mcxt_pfree(PgRef::from_raw(cstr as *mut PgNode))?;
                        }
                    }
                }
            }
            if (rv.need_val() || !(*error).is_none()) && !rv.val().as_ptr().is_null() {
                crate::guard::opt_slice_mut(rv.val().as_ptr(), n)[k as usize] = jb_datum;
                crate::guard::opt_slice_mut(rv.val_null().as_ptr(), n)[k as usize] = false;
            }
        }
        Ok(())
    }
}
unsafe fn each_value<'un>(
    rv: Record<'un>,
    null_cast_raises: bool,
    n: usize,
    k: u32,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    error: &mut NodeOpt<'un>,
) -> PlanResult<()> {
    unsafe {
        let typ = rv.types()[1];
        let mut d = crate::guard::opt_slice(rv.val().as_ptr(), n)[k as usize];
        let vread = rv.vread();
        if crate::guard::opt_slice(rv.val_null().as_ptr(), n)[k as usize]
            || (vread == SAGG_V_NUMBER && json_type_inner(d)? != JBV_NUMERIC)
        {
            return Ok(());
        }
        if vread == SAGG_V_RAW {
            put_cell(cx, &mut ev[1], typ, k, d, false)?;
        } else if vread == SAGG_V_NUMERIC {
            let info = pg::json_root(d, None)?;
            let jt = info.kind as i32;
            let is_scalar = (info.flags & 4) != 0;
            if !is_scalar || (jt != JBV_NUMERIC && jt != JBV_NULL) {
                *error = rv.json_cast_error(d, cx)?;
            } else if jt == JBV_NULL {
                if null_cast_raises {
                    *error = rv.json_cast_error(d, cx)?;
                }
            } else {
                let num_ptr = info.numeric;
                let num_datum = (num_ptr) as usize as u64;
                let mut fv = pg::finite_double(num_ptr)?.value;
                if sift_rs_un_numeric_f8_needs_tiebreak(fv)
                    && sift_col_numeric_key_exact(0, num_datum as usize).is_none()
                {
                    let cmp = pg::numeric_compare(num_datum, 0, fv as i64)? as i32;
                    fv = sift_rs_un_numeric_f8_tiebreak(fv, cmp);
                }
                put_cell(cx, &mut ev[1], typ, k, fv.to_bits(), false)?;
            }
        } else if vread >= SAGG_V_CAST {
            let doc = pg_try_call(|| sys::pg_detoast_datum(crate::pg::node_ptr(d).cast()))?;
            let payload = crate::guard::opt_slice(doc.cast::<u8>(), sys::VARSIZE(doc.cast()));
            let ty = fd_get(rv.0.as_ptr().cast(), FD_SIFTAGGRECFN_VTYPE) as u32;
            let (status, value) = cx.switch(|| crate::plan::host::exec::bridge::extract_json(payload, ty, true))?;
            if status == SAGG_JX_VALUE {
                put_cell(cx, &mut ev[1], typ, k, value.value, false)?;
            } else if status == SAGG_JX_RAISES || null_cast_raises {
                *error = rv.json_cast_error(d, cx)?;
            }
        } else {
            if rv.kind() == SAGG_E_EACH {
                let eout = pg::record_value(PgRef::from_raw(rv.0.as_ptr().cast()), d)?;
                if eout.valid == 0 {
                    return Ok(());
                }
                d = eout.value;
            }
            let cstr = text_datum_to_cstr(d)?.as_ptr();
            if cstr.is_null() {
                return Err(SiftError::invariant("missing text output"));
            }
            put_cstr_cast(rv, 1, k, cx, ev, core::ffi::CStr::from_ptr(cstr), error)?;
        }
        Ok(())
    }
}
pub(super) unsafe fn recfn_values_inner<'un>(
    rv: Record<'un>,
    keep: Option<&[u64]>,
    cx: McxtRef<'_>,
    ev: &mut [CSiftVec],
    errors: &mut [NodeOpt<'un>],
) -> PlanResult<()> {
    unsafe {
        let fn_kind = rv.kind();
        if fn_kind < SAGG_E_MEMBERS || (fn_kind >= SAGG_E_EACH && rv.vread() == SAGG_V_NONE) {
            return Ok(());
        }
        let (_, _, _, _, null_cast_raises) = pg_globals()?;
        let jbv_sz = if fn_kind == SAGG_E_MEMBERS { pg::json_sizes()?.value as usize } else { 0 };
        cx.switch(|| -> PlanResult<()> {
            let n = errors.len() as u32;
            for k in 0..n {
                if let Some(words) = keep
                    && ((words[(k >> 6) as usize] >> (k & 63)) & 1) == 0
                {
                    continue;
                }
                let err_slot = &mut errors[k as usize];
                if fn_kind == SAGG_E_MEMBERS {
                    member_casts(rv, jbv_sz, n as usize, k, cx, ev, err_slot)?;
                } else {
                    each_value(rv, null_cast_raises, n as usize, k, cx, ev, err_slot)?;
                }
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_agg_recfn_values(
    f: *mut SiftAggRecFn,
    keep: *const u64,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    n: u32,
    late: *mut *mut sift_abi::PgErrorData,
) {
    pg_call(|| unsafe {
        let rv = Record::new(PgRef::from_raw(f))?;
        recfn_values_inner(
            rv,
            (!keep.is_null()).then(|| crate::guard::opt_slice(keep, n.div_ceil(64) as usize)),
            McxtRef::from_raw(cx),
            crate::guard::opt_slice_mut(ev, rv.ncols()),
            crate::guard::opt_slice_mut(late.cast(), n as usize),
        )
    });
}
