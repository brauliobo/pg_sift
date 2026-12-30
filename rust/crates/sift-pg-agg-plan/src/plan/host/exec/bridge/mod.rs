use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod tail;
use super::{p2u, u2p};
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, struct_size};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::set_pointers;
use crate::plan::host::{invoke, pg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct SiftWinFrameSpec {
    range: bool,
    rows_frame: bool,
    frame_start: i32,
    frame_end: i32,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeMembers {
    n: u32,
    member: *mut u64,
    nkeys: *mut u32,
}
use crate::hooks::{
    sift_agg_scaled_numeric_export as sift_agg_scaled_numeric, sift_store_ops_require,
    sift_window_step, zone_cover, zone_offset_at,
};
use crate::plan::node::datum::sift_agg_numeric_from_words;
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::s1::exports::sift_agg_clause_make;
use crate::plan::star::host::key_filters::sift_agg_star_set_key_filters;
use crate::plan::star::run_exports::sift_agg_star_attr_pushes;
use sift_pg_agg_abi::externs::{
    ActiveSnapshotSet, DirectFunctionCall1Coll, ExecIndexEvalRuntimeKeys, GetActiveSnapshot,
    cstring_to_text_with_len, index_close, index_open, numeric_int8, pnstrdup, table_close,
    table_open,
};
unsafe extern "C" {
    pub fn ScanKeyEntryInitialize(
        sk: *mut c_void,
        fl: c_int,
        att: i16,
        st: u16,
        sub: u32,
        col: u32,
        pr: u32,
        arg: u64,
    );
    pub fn get_array_type(ty: u32) -> u32;
    pub fn DirectInputFunctionCallSafe(
        func: *mut c_void,
        s: *mut c_void,
        iop: u32,
        tm: i32,
        es: *mut c_void,
        out: *mut u64,
    ) -> bool;
    pub fn float4in(fc: *mut c_void) -> u64;
    pub fn float8in(fc: *mut c_void) -> u64;
    pub fn int2in(fc: *mut c_void) -> u64;
    pub fn int4in(fc: *mut c_void) -> u64;
    pub fn int8in(fc: *mut c_void) -> u64;
    pub fn boolin(fc: *mut c_void) -> u64;
    pub fn jsonb_int2(fc: *mut c_void) -> u64;
    pub fn jsonb_int4(fc: *mut c_void) -> u64;
    pub fn jsonb_int8(fc: *mut c_void) -> u64;
    pub fn jsonb_bool(fc: *mut c_void) -> u64;
    pub fn jsonb_float4(fc: *mut c_void) -> u64;
    pub fn jsonb_float8(fc: *mut c_void) -> u64;
    pub fn numeric_int2(fc: *mut c_void) -> u64;
    pub fn numeric_int4(fc: *mut c_void) -> u64;
    pub fn float8_numeric(fc: *mut c_void) -> u64;
    pub fn numeric_out(fc: *mut c_void) -> u64;
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggJsonValue {
    text: *const c_void,
    tlen: u32,
    value: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftNumAvg {
    ok: bool,
    neg: bool,
    mag: [u64; 2],
    scale: i32,
}
#[inline]
pub fn text_in_fn(ty: u32) -> *mut sift_abi::PgNode {
    match ty {
        700 => float4in as *mut sift_abi::PgNode,
        701 => float8in as *mut sift_abi::PgNode,
        21 => int2in as *mut sift_abi::PgNode,
        23 => int4in as *mut sift_abi::PgNode,
        20 => int8in as *mut sift_abi::PgNode,
        _ => boolin as *mut sift_abi::PgNode,
    }
}
pub fn jb_exc_text(pl: *mut sift_abi::PgNode, ln: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let scalar = pg::json_scalar(pl, ln, true)?;
    if !scalar.scalar {
        return Ok(scalar.data);
    }
    match scalar.kind {
        1 => Ok(unsafe {
            pg_try_call(|| {
                (pnstrdup((scalar.data).cast(), scalar.length as usize)).cast::<sift_abi::PgNode>()
            })
        }?),
        2 => Ok(u2p(invoke::u64_ptr_u32_u64(
            DirectFunctionCall1Coll as *mut sift_abi::PgNode,
            numeric_out as *mut sift_abi::PgNode,
            0,
            scalar.data as usize as u64,
        )?)),
        3 => {
            let s = if scalar.boolean {
                c"true".as_ptr()
            } else {
                c"false".as_ptr()
            };
            Ok(unsafe {
                pg_try_call(|| {
                    sift_pg_base::pg::externs::MemoryContextStrdup(
                        sift_pg_base::pg::externs::CurrentMemoryContext,
                        s.cast_mut().cast(),
                    )
                    .cast::<sift_abi::PgNode>()
                })
            }?)
        }
        _ => Ok(ptr::null_mut()),
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarPush {
    kind: u32,
    keys: *const i64,
    rows: *const u32,
    nkeys: u32,
    lo: i64,
    hi: i64,
    nranges: c_int,
    ranges: *mut c_void,
    empty: bool,
}
#[inline]
pub fn int_key_datum(ty: u32, v: i64) -> u64 {
    match ty {
        21 => v as i16 as u16 as u64,
        23 | 1082 => v as i32 as u32 as u64,
        16 => u64::from(v != 0),
        _ => v as u64,
    }
}
#[derive(Debug)]
pub struct BatchSelection {
    pub data: *mut sift_abi::PgNode,
    pub valid: *mut sift_abi::PgNode,
    pub mask: *mut sift_abi::PgNode,
    pub offsets: *mut sift_abi::PgNode,
    pub active: *mut sift_abi::PgNode,
    pub rows: u64,
    pub micros: i64,
}
pub fn prepare_batch(
    step: *mut sift_abi::PgNode,
    vector: *mut sift_abi::PgNode,
    selection: *mut sift_abi::PgNode,
    header: *mut sift_abi::PgNode,
) -> Result<BatchSelection, SiftError> {
    let us = fd_get(step, FD_SIFTAGGSTEP_US);
    let zn = fd_ptr(step, FD_SIFTAGGSTEP_ZONE);
    let vdata = fd_ptr(vector, FD_SIFTVEC_DATA);
    let av = fd_get(vector, FD_SIFTVEC_ALL_VALID);
    let vval = fd_ptr(vector, FD_SIFTVEC_VALID);
    let nraw = fd_get(selection, FD_SIFTBATCHSEL_N_RAW);
    let bmask = fd_addr(selection, FD_SIFTBATCHSEL_MASK).cast::<u64>();
    let hd = header;
    fd_set(hd, FD_SIFTBATCHSEL_N_RAW, nraw);
    fd_set(hd, FD_SIFTBATCHSEL_N_ACTIVE, 0);
    fd_set(hd, FD_SIFTBATCHSEL_ALL_ACTIVE, 0);
    let hmask = fd_addr(hd, FD_SIFTBATCHSEL_MASK);
    unsafe { sift_pg_base::guard::opt_slice_mut(hmask.cast::<u8>(), 256).fill(0) };
    let off_p = if !zn.is_null() {
        let t = vdata.cast::<i64>();
        let valp = vval.cast::<u64>();
        let nw = (nraw as usize + 63) / 64;
        let (mut lo, mut hi) = (i64::MAX, i64::MIN);
        let valid_at = |r: usize| av != 0 || ((unsafe { *valp.add(r >> 6) } >> (r & 63)) & 1) != 0;
        for w in 0..nw {
            let mut b = unsafe { *bmask.add(w) };
            while b != 0 {
                let r = w * 64 + b.trailing_zeros() as usize;
                b &= b - 1;
                let tv = unsafe { *t.add(r) };
                if valid_at(r) && tv != i64::MIN && tv != i64::MAX {
                    if tv < lo {
                        lo = tv;
                    }
                    if tv > hi {
                        hi = tv;
                    }
                }
            }
        }
        if lo <= hi {
            unsafe {
                pg_try_call(|| {
                    zone_cover(zn.cast(), (lo as u64) as i64, (hi as u64) as i64);
                })
            }?;
        }
        let ob = pg::alloc(2048 * 8)?.cast::<i64>();
        for w in 0..nw {
            let mut b = unsafe { *bmask.add(w) };
            while b != 0 {
                let r = w * 64 + b.trailing_zeros() as usize;
                b &= b - 1;
                let tv = unsafe { *t.add(r) };
                let ov = if valid_at(r) && tv != i64::MIN && tv != i64::MAX {
                    crate::plan::host::invoke::i64_ptr_i64(
                        zone_offset_at as *mut sift_abi::PgNode,
                        zn,
                        tv as u64,
                    )? as i64
                } else {
                    0
                };
                unsafe { *ob.add(r) = ov };
            }
        }
        ob.cast::<c_void>()
    } else {
        ptr::null_mut()
    };
    Ok(BatchSelection {
        data: vdata,
        valid: if av != 0 { ptr::null_mut() } else { vval },
        mask: bmask.cast(),
        offsets: off_p.cast(),
        active: hmask,
        rows: nraw,
        micros: us as i64,
    })
}
pub fn extract_json(
    payload: *mut sift_abi::PgNode,
    output: *mut sift_abi::PgNode,
    type_id: u64,
    flags: u64,
    length: u64,
) -> Result<u64, SiftError> {
    let ty = type_id as u32;
    let cls = (flags & 0xFF) as u32;
    let jc = (flags >> 8) != 0;
    let ln = length;
    let out = unsafe { &mut *output.cast::<SiftAggJsonValue>() };
    if jc && cls != 3 {
        let scalar = pg::json_scalar(payload, ln, false)?;
        let want = if ty == 16 { 3 } else { 2 };
        if !scalar.scalar || (scalar.kind != want && scalar.kind != 0) {
            return Ok(2);
        } else if scalar.kind == 0 {
            return Ok(0);
        } else if ty == 16 {
            out.value = u64::from(scalar.boolean);
            return Ok(1);
        } else {
            let (v, err) = crate::plan::host::inlines::sift_numeric_int8(scalar.data)?;
            if err
                || (ty == 23 && (v < i64::from(i32::MIN) || v > i64::from(i32::MAX)))
                || (ty == 21 && (v < i64::from(i16::MIN) || v > i64::from(i16::MAX)))
            {
                return Ok(2);
            } else {
                out.value = match ty {
                    20 => v as u64,
                    23 => v as i32 as u32 as u64,
                    _ => v as i16 as u16 as u64,
                };
                return Ok(1);
            }
        }
    }
    let (s, rz) = if jc {
        let scalar = pg::json_scalar(payload, ln, false)?;
        let bad = !scalar.scalar || (scalar.kind != 2 && scalar.kind != 0);
        let sp = if scalar.scalar && scalar.kind == 2 {
            u2p(invoke::u64_ptr_u32_u64(
                DirectFunctionCall1Coll as *mut sift_abi::PgNode,
                numeric_out as *mut sift_abi::PgNode,
                0,
                scalar.data as usize as u64,
            )?)
        } else {
            ptr::null_mut()
        };
        (sp, bad)
    } else {
        (jb_exc_text(payload, ln)?, false)
    };
    let mut res = if rz {
        2u64
    } else if s.is_null() {
        0
    } else {
        1
    };
    if res == 1 && cls == 5 {
        let slen = unsafe { sift_pg_base::cstr::cstr_bytes(s.cast()).len() } as u32;
        *out = SiftAggJsonValue {
            text: s.cast_const().cast(),
            tlen: slen,
            value: 0,
        };
    } else if res == 1 {
        let parsed = pg::parse_input(text_in_fn(ty), s)?;
        if parsed.valid == 0 {
            res = 2;
        } else {
            out.value = parsed.value;
        }
    }
    Ok(res)
}
pub fn check_json_cast(
    payload: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    type_id: u64,
    json_cast: u64,
    length: u64,
) -> Result<(), SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
    let ty = type_id as u32;
    if json_cast != 0 {
        let jb = pg::alloc(length)?;
        unsafe {
            sift_pg_base::guard::copy_opt(payload.cast::<u8>(), jb.cast::<u8>(), length as usize)
        };
        let f = match ty {
            21 => jsonb_int2 as *mut sift_abi::PgNode,
            23 => jsonb_int4 as *mut sift_abi::PgNode,
            20 => jsonb_int8 as *mut sift_abi::PgNode,
            16 => jsonb_bool as *mut sift_abi::PgNode,
            700 => jsonb_float4 as *mut sift_abi::PgNode,
            _ => jsonb_float8 as *mut sift_abi::PgNode,
        };
        crate::plan::host::invoke::u64_ptr_u32_u64(
            DirectFunctionCall1Coll as *mut sift_abi::PgNode,
            f,
            0,
            jb as usize as u64,
        )?;
    } else {
        let s = jb_exc_text(payload, length)?;
        if !s.is_null() {
            crate::plan::host::invoke::u64_ptr_u32_u64(
                DirectFunctionCall1Coll as *mut sift_abi::PgNode,
                text_in_fn(ty),
                0,
                s as usize as u64,
            )?;
        }
    }
    let _ = DirectInputFunctionCallSafe as *const sift_abi::PgNode;
    Ok(())
}
pub fn check_numeric_cast(type_id: u64, value: f64) -> Result<(), SiftError> {
    let ty = type_id as u32;
    let num = invoke::u64_ptr_u32_u64(
        DirectFunctionCall1Coll as *mut sift_abi::PgNode,
        float8_numeric as *mut sift_abi::PgNode,
        0,
        value.to_bits(),
    )?;
    let f = match ty {
        21 => numeric_int2 as *mut sift_abi::PgNode,
        23 => numeric_int4 as *mut sift_abi::PgNode,
        _ => numeric_int8 as *mut sift_abi::PgNode,
    };
    crate::plan::host::invoke::u64_ptr_u32_u64(
        DirectFunctionCall1Coll as *mut sift_abi::PgNode,
        f,
        0,
        num,
    )?;
    Ok(())
}
pub fn make_clause(
    context: *mut sift_abi::HostMemCtx,
    clause: *mut sift_abi::PgNode,
    spec: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
    let sp = pg::alloc(ssz as u64)?;
    unsafe { sift_pg_base::guard::copy_opt(spec.cast::<u8>(), sp.cast::<u8>(), ssz) };
    let gt = pg::alloc_zero(struct_size(SZ_SIFTCLAUSE))?;
    let result = crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr_ptr(
        sift_agg_clause_make as *mut sift_abi::PgNode,
        context.cast(),
        clause,
        sp,
        gt,
        ptr::null_mut(),
    )?;
    Ok(result)
}
pub fn scan_keys(
    state: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    source: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgList,
    count: *mut sift_abi::PgNode,
    reuse: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let (ps, sr) = (state, source);
        let nk_p = count.cast::<c_int>();
        let ix = fd_ptr(sr, FD_SIFTAGGSCANSRC_INDEX);
        let hp = fd_ptr(sr, FD_SIFTAGGSCANSRC_HEAP);
        let ops = fd_ptr(sr, FD_SIFTAGGSCANSRC_OPS);
        let sp = fd_ptr(sr, FD_SIFTAGGSCANSRC_SPEC);
        let ks_cur = fd_ptr(sr, FD_SIFTAGGSCANSRC_KEYS);
        let nk_cur = fd_get(sr, FD_SIFTAGGSCANSRC_NKEYS);
        let sq_cur = fd_ptr(sr, FD_SIFTAGGSCANSRC_QUALS);
        let mut ks: *mut sift_abi::PgNode = ptr::null_mut();
        if reuse != 0 {
            if !ix.is_null() {
                *nk_p = nk_cur as i32;
                ks = ks_cur;
            } else {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
                    *nk_p = 0;
                } else if invoke::bool_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_QUALS_KEYS),
                    sq_cur,
                    (&raw mut ks).cast(),
                    count,
                )? == 0
                {
                    *nk_p = -1;
                }
            }
        } else if !ix.is_null() {
            let jq = fd_ptr(sp, FD_SIFTAGGSPEC_JSONQUAL);
            let mut rt: *mut sift_abi::PgNode = ptr::null_mut();
            let mut nrt: c_int = 0;
            pg_try_call(|| {
                sift_agg_qual_scankeys(
                    ps.cast(),
                    jq.cast(),
                    ix.cast(),
                    quals.cast(),
                    (0) as i32,
                    (&raw mut ks).cast(),
                    count.cast(),
                    (&raw mut rt).cast(),
                    (&raw mut nrt).cast(),
                );
            })?;
            if nrt > 0 {
                let ec = fd_ptr(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
                pg_try_call(|| {
                    ExecIndexEvalRuntimeKeys(ec.cast(), rt.cast(), (nrt as u64) as i32);
                })?;
            }
        } else {
            let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
            if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
                *nk_p = 0;
            } else {
                let jq = fd_ptr(sp, FD_SIFTAGGSPEC_JSONQUAL);
                let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_COMPILE_QUALS),
                    hp,
                    quals.cast(),
                    jq,
                    context,
                )?;
                let ec = fd_ptr(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
                invoke::void_ptr_ptr_ptr(field_pointer(zn, FD_SIFTZONEOPS_BIND_QUALS), hp, sq, ec)?;
                if invoke::bool_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_QUALS_KEYS),
                    sq,
                    (&raw mut ks).cast(),
                    count,
                )? == 0
                {
                    *nk_p = -1;
                }
            }
        }
        Ok(ks)
    }
}
pub fn set_arm_gate(
    context: *mut sift_abi::PgNode,
    arms: *mut sift_abi::PgNode,
    clause: *mut sift_abi::PgNode,
    index: i64,
) -> Result<(), SiftError> {
    let ar = arms.wrapping_byte_add(((index as u64) * struct_size(SZ_SIFTAGGSCANARM)) as usize);
    fd_set_ptr(
        ar,
        FD_SIFTAGGSCANARM_GATE,
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    if !clause.is_null() {
        let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
        let ps = pg::context_alloc(context, ssz as u64)?;
        let gt = pg::context_alloc(context, struct_size(SZ_SIFTCLAUSE))?;
        let old_sp = field_pointer(ar, FD_SIFTAGGSCANARM_SPEC);
        unsafe { sift_pg_base::guard::copy_opt(old_sp.cast::<u8>(), ps.cast::<u8>(), ssz) };
        crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr_ptr(
            sift_agg_clause_make as *mut sift_abi::PgNode,
            context,
            clause,
            ps,
            gt,
            ptr::null_mut(),
        )?;
        fd_set_ptr(ar, FD_SIFTAGGSCANARM_SPEC, ps);
        fd_set_ptr(ar, FD_SIFTAGGSCANARM_GATE, gt);
    }
    Ok(())
}
pub fn finish_batch(
    selection: *mut sift_abi::PgNode,
    active: u64,
    rows: u64,
) -> Result<(), SiftError> {
    fd_set(selection, FD_SIFTBATCHSEL_N_ACTIVE, active);
    fd_set(
        selection,
        FD_SIFTBATCHSEL_ALL_ACTIVE,
        u64::from(active == rows),
    );
    Ok(())
}
pub fn combine_values(
    function: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
    left: f64,
    right: f64,
) -> Result<f64, SiftError> {
    let result = f64::from_bits(invoke::f64_f64_f64_ptr(
        function,
        left.to_bits(),
        right.to_bits(),
        context,
    )?);
    Ok(result)
}
pub fn set_frame(
    frame: *mut sift_abi::PgNode,
    range: i64,
    start: i64,
    end: i64,
    rows: u64,
) -> Result<(), SiftError> {
    let wf = SiftWinFrameSpec {
        range: range != 0,
        rows_frame: rows != 0,
        frame_start: start as i32,
        frame_end: end as i32,
    };
    unsafe { *frame.cast::<SiftWinFrameSpec>() = wf };
    Ok(())
}
pub fn allocate_window(
    spec: *mut sift_abi::PgNode,
    partitions: i64,
    orders: i64,
    functions: i64,
) -> Result<(), SiftError> {
    let s = spec;
    let (np, no, nf) = (partitions as usize, orders as usize, functions as usize);
    let pa = |n: usize| pg::alloc(n as u64);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_PART_SLOT, pa(np.max(1) * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ORD_SLOT, pa(no * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_PART_COLLID, pa(np * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ORD_COLLID, pa(no * 4)?);
    if fd_get(s, FD_SIFTAGGWINDOWSPEC_PARTSORT) != 0 {
        let ord_p = pa(no * struct_size(SZ_SIFTWINPSKEY) as usize)?;
        let ps_p = pa(np * 4)?;
        set_pointers(
            s,
            [
                (FD_SIFTAGGWINDOWSPEC_PS_ORD, ord_p),
                (FD_SIFTAGGWINDOWSPEC_PS_PART_SLOT, ps_p),
            ],
        );
    }
    if fd_get(s, FD_SIFTAGGWINDOWSPEC_WINX) != 0 {
        return Ok(());
    }
    let funcs = unsafe {
        pg_try_call(|| {
            sift_pg_base::pg::server::MemoryContextAllocAligned(
                sift_pg_base::pg::mcxt_current(),
                ((nf as u64) * struct_size(SZ_SIFTWINFUNCSPEC)) as usize,
                16,
                0,
            )
            .cast::<sift_abi::PgNode>()
        })
    }?;
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_WIN_FUNCS, funcs);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ARG_SLOT, pa(nf * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ARG2_SLOT, pa(nf * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ARG_TYPID, pa(nf * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_RES_TYPID, pa(nf * 4)?);
    fd_set_ptr(s, FD_SIFTAGGWINDOWSPEC_ARG_SCALE, pa(nf * 2)?);
    Ok(())
}
pub fn scaled_numeric(low: u64, high: i64, scale: i64) -> Result<u64, SiftError> {
    let result = unsafe {
        pg_try_call(|| {
            (sift_agg_scaled_numeric(sift_abi::ffi::CSiftI128 { lo: low, hi: high }, scale as i32))
                as u64
        })
    }?;
    Ok(result)
}
pub fn window_step(run: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let w = unsafe { *run.cast::<*mut sift_abi::PgNode>() };
    Ok(crate::plan::host::invoke::bool_ptr(
        sift_window_step as *mut sift_abi::PgNode,
        w,
    )?)
}
pub fn average_numeric(average: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let na = unsafe { &*average.cast::<SiftNumAvg>() };
    let ws = na.mag;
    let result = crate::plan::host::invoke::u64_ptr_int_bool_int(
        sift_agg_numeric_from_words as *mut sift_abi::PgNode,
        ws.as_ptr().cast_mut().cast(),
        2,
        u64::from(na.neg),
        na.scale as u64,
    )?;
    Ok(result)
}
pub fn allocate_groups(
    spec: *mut sift_abi::PgNode,
    counts: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 5], SiftError> {
    let s = spec;
    let ec = counts.cast::<c_int>();
    let e = |i: usize| unsafe { *ec.add(i) as usize };
    let alloc = |i, allocate: fn(u64) -> Result<*mut sift_abi::PgNode, SiftError>, size| {
        if e(i) == 0 {
            Ok(ptr::null_mut())
        } else {
            allocate(e(i) as u64 * struct_size(size))
        }
    };
    let p0 = alloc(0, pg::alloc, SZ_SCOPEKEYGROUP)?;
    let p1 = alloc(1, pg::alloc, SZ_SCOPETOPKDIM)?;
    let p2 = alloc(2, pg::alloc, SZ_INTERVAL)?;
    let p3 = alloc(3, pg::alloc_zero, SZ_SCOPELOOKUPJOIN)?;
    let p4 = alloc(4, pg::alloc_zero, SZ_SCOPELOOKUPGROUP)?;
    set_pointers(
        s,
        [
            (FD_SCOPESPEC_KEY_REL_GROUPS, p0),
            (FD_SCOPESPEC_TOPK_DIMS, p1),
            (FD_SCOPESPEC_PERIOD_SHIFT, p2),
            (FD_SCOPESPEC_LOOKUPS, p3),
        ],
    );
    fd_set_ptr(s, FD_SCOPESPEC_LOOKUP_GROUPS, p4);
    Ok([p0, p1, p2, p3, p4])
}
pub fn allocate_columns(
    spec: *mut sift_abi::PgNode,
    counts: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 3], SiftError> {
    let s = spec;
    let ec = counts.cast::<c_int>();
    let e = |i: usize| unsafe { *ec.add(i) as usize };
    let p0 = if e(0) > 0 {
        pg::alloc((e(0) * 4) as u64)?
    } else {
        ptr::null_mut()
    };
    let p1 = if e(1) > 0 {
        pg::alloc((e(1) * 4) as u64)?
    } else {
        ptr::null_mut()
    };
    let p2 = pg::alloc((e(2).max(1) as u64) * struct_size(SZ_SIFTAGGCALL))?;
    set_pointers(
        s,
        [
            (FD_SCOPESPEC_COL, p0),
            (FD_SCOPESPEC_BOUND_STRAT, p1),
            (FD_SCOPESPEC_AGG, p2),
        ],
    );
    Ok([p0, p1, p2])
}
pub fn init_equal_key(
    key: *mut sift_abi::PgNode,
    attribute: i64,
    collation: u64,
    procedure: u64,
    datum: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            ScanKeyEntryInitialize(
                key.cast(),
                (0) as i32,
                (attribute as u64) as i16,
                (3) as u16,
                (0) as u32,
                (collation) as u32,
                (procedure) as u32,
                datum,
            );
        })
    }?;
    Ok(())
}
pub fn topk_dimension(spec: *mut sift_abi::PgNode, index: i64) -> *mut sift_abi::PgNode {
    u2p(fd_get(spec, FD_SCOPESPEC_TOPK_DIMS) + index as u64 * struct_size(SZ_SCOPETOPKDIM))
}
