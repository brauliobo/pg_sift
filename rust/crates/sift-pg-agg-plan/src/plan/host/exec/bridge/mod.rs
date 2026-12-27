#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::{read_fields, set_pointers};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, struct_size,
};
use crate::plan::host::fields::*;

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

use crate::hooks::sift_store_ops_require;
use crate::hooks::zone_cover;
use crate::hooks::zone_offset_at;
use crate::plan::node::datum::sift_agg_numeric_from_words;
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::s1::exports::sift_agg_clause_make;
use crate::plan::star::host::key_filters::sift_agg_star_set_key_filters;
use crate::plan::star::run_exports::sift_agg_star_attr_pushes;

use crate::hooks::sift_agg_scaled_numeric_export as sift_agg_scaled_numeric;
use crate::hooks::sift_window_step;
use sift_pg_agg_abi::externs::DirectFunctionCall1Coll;
use sift_pg_agg_abi::externs::ExecIndexEvalRuntimeKeys;
use sift_pg_agg_abi::externs::GetActiveSnapshot;
use sift_pg_agg_abi::externs::cstring_to_text_with_len;
use sift_pg_agg_abi::externs::index_close;
use sift_pg_agg_abi::externs::index_open;
use sift_pg_agg_abi::externs::numeric_int8;
use sift_pg_agg_abi::externs::pnstrdup;
use sift_pg_agg_abi::externs::pstrdup;
use sift_pg_agg_abi::externs::table_close;
use sift_pg_agg_abi::externs::table_open;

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
    pub fn palloc_aligned(sz: usize, al: usize, fl: c_int) -> *mut c_void;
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
pub fn text_in_fn(ty: u32) -> *mut c_void {
    match ty {
        700 => float4in as *mut c_void,
        701 => float8in as *mut c_void,
        21 => int2in as *mut c_void,
        23 => int4in as *mut c_void,
        20 => int8in as *mut c_void,
        _ => boolin as *mut c_void,
    }
}

pub fn jb_exc_text(pl: *mut c_void, ln: u64) -> Result<*mut c_void, SiftError> {
    let scalar = pg_leaf::json_scalar(pl, ln, true)?;
    if !scalar.scalar {
        return Ok(scalar.data);
    }
    match scalar.kind {
        1 => Ok(u2p(invoke::call!(
            pnstrdup,
            ptr_ptr_u64,
            p2u(scalar.data),
            scalar.length
        )?)),
        2 => Ok(u2p(invoke::call!(
            DirectFunctionCall1Coll,
            u64_ptr_u32_u64,
            p2u(numeric_out as *mut c_void),
            0,
            p2u(scalar.data)
        )?)),
        3 => {
            let s = if scalar.boolean {
                c"true".as_ptr()
            } else {
                c"false".as_ptr()
            };
            Ok(u2p(invoke::call!(pstrdup, ptr_ptr, p2u(s.cast()))?))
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
    pub data: *mut c_void,
    pub valid: *mut c_void,
    pub mask: *mut c_void,
    pub offsets: *mut c_void,
    pub active: *mut c_void,
    pub rows: u64,
    pub micros: i64,
}
pub fn prepare_batch(
    step: *mut c_void,
    vector: *mut c_void,
    selection: *mut c_void,
    header: *mut c_void,
) -> Result<BatchSelection, SiftError> {
    let [us, zn] = fd_batch(step, [FD_SIFTAGGSTEP_US, FD_SIFTAGGSTEP_ZONE]);
    read_fields!(
        vector,
        vdata = FD_SIFTVEC_DATA,
        av = FD_SIFTVEC_ALL_VALID,
        vval = FD_SIFTVEC_VALID
    );
    let nraw = fd_get(selection, FD_SIFTBATCHSEL_N_RAW);
    let bmask = fd_addr(selection, FD_SIFTBATCHSEL_MASK).cast::<u64>();
    let hd = header;
    // Zero SiftBatchSel header (n_raw + mask + flags)
    fd_set_batch(
        hd,
        [
            (FD_SIFTBATCHSEL_N_RAW, nraw),
            (FD_SIFTBATCHSEL_N_ACTIVE, 0),
            (FD_SIFTBATCHSEL_ALL_ACTIVE, 0),
        ],
    );
    let hmask = fd_addr(hd, FD_SIFTBATCHSEL_MASK);
    unsafe { ptr::write_bytes(hmask.cast::<u8>(), 0, 256) };
    let off_p = if zn != 0 {
        let t = u2p(vdata).cast::<i64>();
        let valp = u2p(vval).cast::<u64>();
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
            invoke::call!(zone_cover, void_ptr_i64_i64, zn, lo as u64, hi as u64)?;
        }
        let ob = pg_leaf::alloc(2048 * 8)?.cast::<i64>();
        for w in 0..nw {
            let mut b = unsafe { *bmask.add(w) };
            while b != 0 {
                let r = w * 64 + b.trailing_zeros() as usize;
                b &= b - 1;
                let tv = unsafe { *t.add(r) };
                let ov = if valid_at(r) && tv != i64::MIN && tv != i64::MAX {
                    invoke::call!(zone_offset_at, i64_ptr_i64, zn, tv as u64)? as i64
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
        data: u2p(vdata),
        valid: if av != 0 { ptr::null_mut() } else { u2p(vval) },
        mask: bmask.cast(),
        offsets: off_p,
        active: hmask,
        rows: nraw,
        micros: us as i64,
    })
}
pub fn extract_json(
    payload: *mut c_void,
    output: *mut c_void,
    type_id: u64,
    flags: u64,
    length: u64,
) -> Result<u64, SiftError> {
    // SAGG_C_F64=3, SAGG_C_TEXT=5; SAGG_JX_NULL=0, SAGG_JX_VALUE=1, SAGG_JX_RAISES=2
    let ty = type_id as u32;
    let cls = (flags & 0xFF) as u32;
    let jc = (flags >> 8) != 0;
    let ln = length;
    let out = unsafe { &mut *output.cast::<SiftAggJsonValue>() };
    if jc && cls != 3 {
        let scalar = pg_leaf::json_scalar(payload, ln, false)?;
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
        let scalar = pg_leaf::json_scalar(payload, ln, false)?;
        let bad = !scalar.scalar || (scalar.kind != 2 && scalar.kind != 0);
        let sp = if scalar.scalar && scalar.kind == 2 {
            u2p(invoke::call!(
                DirectFunctionCall1Coll,
                u64_ptr_u32_u64,
                p2u(numeric_out as *mut c_void),
                0,
                p2u(scalar.data)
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
        let slen = unsafe { core::ffi::CStr::from_ptr(s.cast()).to_bytes().len() } as u32;
        *out = SiftAggJsonValue {
            text: s,
            tlen: slen,
            value: 0,
        };
    } else if res == 1 {
        let parsed = pg_leaf::parse_input(text_in_fn(ty), s)?;
        if parsed.valid == 0 {
            res = 2;
        } else {
            out.value = parsed.value;
        }
    }

    Ok(res)
}
pub fn check_json_cast(
    payload: *mut c_void,
    context: *mut c_void,
    type_id: u64,
    json_cast: u64,
    length: u64,
) -> Result<(), SiftError> {
    let old = pg_leaf::switch(context);
    let ty = type_id as u32;
    if json_cast != 0 {
        let jb = pg_leaf::alloc(length)?;
        unsafe { ptr::copy_nonoverlapping(payload.cast::<u8>(), jb.cast::<u8>(), length as usize) };
        let f = match ty {
            21 => jsonb_int2 as *mut c_void,
            23 => jsonb_int4 as *mut c_void,
            20 => jsonb_int8 as *mut c_void,
            16 => jsonb_bool as *mut c_void,
            700 => jsonb_float4 as *mut c_void,
            _ => jsonb_float8 as *mut c_void,
        };
        invoke::call!(DirectFunctionCall1Coll, u64_ptr_u32_u64, p2u(f), 0, p2u(jb))?;
    } else {
        let s = jb_exc_text(payload, length)?;
        if !s.is_null() {
            invoke::call!(
                DirectFunctionCall1Coll,
                u64_ptr_u32_u64,
                p2u(text_in_fn(ty)),
                0,
                p2u(s)
            )?;
        }
    }
    let _ = pg_leaf::switch(old);
    let _ = DirectInputFunctionCallSafe as *const c_void;

    Ok(())
}
pub fn check_numeric_cast(type_id: u64, value: f64) -> Result<(), SiftError> {
    let ty = type_id as u32;
    let num = invoke::call!(
        DirectFunctionCall1Coll,
        u64_ptr_u32_u64,
        p2u(float8_numeric as *mut c_void),
        0,
        value.to_bits()
    )?;
    let f = match ty {
        21 => numeric_int2 as *mut c_void,
        23 => numeric_int4 as *mut c_void,
        _ => numeric_int8 as *mut c_void,
    };
    invoke::call!(DirectFunctionCall1Coll, u64_ptr_u32_u64, p2u(f), 0, num)?;

    Ok(())
}
pub fn make_clause(
    context: *mut sift_abi::HostMemCtx,
    clause: *mut c_void,
    spec: *mut c_void,
) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
    let sp = pg_leaf::alloc(ssz as u64)?;
    unsafe { ptr::copy_nonoverlapping(spec.cast::<u8>(), sp.cast::<u8>(), ssz) };
    let gt = pg_leaf::alloc_zero(struct_size(SZ_SIFTCLAUSE))?;
    let result = invoke::call!(
        sift_agg_clause_make,
        bool_ptr_ptr_ptr_ptr_ptr,
        p2u(context.cast()),
        p2u(clause),
        p2u(sp),
        p2u(gt),
        0
    )?;
    Ok(result)
}
pub fn scan_keys(
    state: *mut c_void,
    context: *mut c_void,
    source: *mut c_void,
    quals: *mut sift_abi::PgList,
    count: *mut c_void,
    reuse: u64,
) -> Result<*mut c_void, SiftError> {
    let ps = state;
    let sr = source;
    let nk_p = count.cast::<c_int>();
    read_fields!(
        sr,
        ix = FD_SIFTAGGSCANSRC_INDEX,
        hp = FD_SIFTAGGSCANSRC_HEAP,
        ops = FD_SIFTAGGSCANSRC_OPS,
        sp = FD_SIFTAGGSCANSRC_SPEC,
        ks_cur = FD_SIFTAGGSCANSRC_KEYS,
        nk_cur = FD_SIFTAGGSCANSRC_NKEYS,
        sq_cur = FD_SIFTAGGSCANSRC_QUALS
    );
    let mut ks: *mut c_void = ptr::null_mut();
    if reuse != 0 {
        if ix != 0 {
            unsafe { *nk_p = nk_cur as c_int };
            ks = u2p(ks_cur);
        } else {
            let zn = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE));
            if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
                unsafe { *nk_p = 0 };
            } else if invoke::bool_ptr_ptr_ptr(
                u2p(fd_get(zn, FD_SIFTZONEOPS_QUALS_KEYS)),
                sq_cur,
                p2u((&mut ks as *mut *mut c_void).cast()),
                p2u(count),
            )? == 0
            {
                unsafe { *nk_p = -1 };
            }
        }
    } else if ix != 0 {
        let jq = fd_get(u2p(sp), FD_SIFTAGGSPEC_JSONQUAL);
        let mut rt: *mut c_void = ptr::null_mut();
        let mut nrt: c_int = 0;
        invoke::call!(
            sift_agg_qual_scankeys,
            void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
            p2u(ps),
            jq,
            ix,
            p2u(quals.cast()),
            0,
            p2u((&mut ks as *mut *mut c_void).cast()),
            p2u(count),
            p2u((&mut rt as *mut *mut c_void).cast()),
            p2u((&raw mut nrt).cast())
        )?;
        if nrt > 0 {
            let ec = fd_get(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
            invoke::call!(
                ExecIndexEvalRuntimeKeys,
                void_ptr_ptr_int,
                ec,
                p2u(rt),
                nrt as u64
            )?;
        }
    } else {
        let zn = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE));
        if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
            unsafe { *nk_p = 0 };
        } else {
            let jq = fd_get(u2p(sp), FD_SIFTAGGSPEC_JSONQUAL);
            let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                u2p(fd_get(zn, FD_SIFTZONEOPS_COMPILE_QUALS)),
                hp,
                p2u(quals.cast()),
                jq,
                p2u(context),
            )?;
            let ec = fd_get(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
            invoke::void_ptr_ptr_ptr(u2p(fd_get(zn, FD_SIFTZONEOPS_BIND_QUALS)), hp, sq, ec)?;
            if invoke::bool_ptr_ptr_ptr(
                u2p(fd_get(zn, FD_SIFTZONEOPS_QUALS_KEYS)),
                sq,
                p2u((&mut ks as *mut *mut c_void).cast()),
                p2u(count),
            )? == 0
            {
                unsafe { *nk_p = -1 };
            }
        }
    }
    let result = ks;
    Ok(result)
}
pub fn set_arm_gate(
    context: *mut c_void,
    arms: *mut c_void,
    clause: *mut c_void,
    index: i64,
) -> Result<(), SiftError> {
    let ar = u2p(p2u(arms) + (index as u64) * struct_size(SZ_SIFTAGGSCANARM));
    fd_set(ar, FD_SIFTAGGSCANARM_GATE, 0);
    if !clause.is_null() {
        let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
        let ps = pg_leaf::context_alloc(context, ssz as u64)?;
        let gt = pg_leaf::context_alloc(context, struct_size(SZ_SIFTCLAUSE))?;
        let old_sp = u2p(fd_get(ar, FD_SIFTAGGSCANARM_SPEC));
        unsafe { ptr::copy_nonoverlapping(old_sp.cast::<u8>(), ps.cast::<u8>(), ssz) };
        invoke::call!(
            sift_agg_clause_make,
            bool_ptr_ptr_ptr_ptr_ptr,
            p2u(context),
            p2u(clause),
            p2u(ps),
            p2u(gt),
            0
        )?;
        fd_set_batch(
            ar,
            [
                (FD_SIFTAGGSCANARM_SPEC, p2u(ps)),
                (FD_SIFTAGGSCANARM_GATE, p2u(gt)),
            ],
        );
    }

    Ok(())
}
pub fn finish_batch(selection: *mut c_void, active: u64, rows: u64) -> Result<(), SiftError> {
    fd_set_batch(
        selection,
        [
            (FD_SIFTBATCHSEL_N_ACTIVE, active),
            (FD_SIFTBATCHSEL_ALL_ACTIVE, u64::from(active == rows)),
        ],
    );

    Ok(())
}
pub fn init_equal_key(
    key: *mut c_void,
    attribute: i64,
    collation: u64,
    procedure: u64,
    datum: u64,
) -> Result<(), SiftError> {
    invoke::call!(
        ScanKeyEntryInitialize,
        void_ptr_int_i16_u16_u32_u32_u32_u64,
        p2u(key),
        0,
        attribute as u64,
        3,
        0,
        collation,
        procedure,
        datum
    )?;

    Ok(())
}
pub fn combine_values(
    function: *mut c_void,
    context: *mut c_void,
    left: f64,
    right: f64,
) -> Result<f64, SiftError> {
    let result = f64::from_bits(invoke::f64_f64_f64_ptr(
        function,
        left.to_bits(),
        right.to_bits(),
        p2u(context),
    )?);
    Ok(result)
}
pub fn set_frame(
    frame: *mut c_void,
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
    spec: *mut c_void,
    partitions: i64,
    orders: i64,
    functions: i64,
) -> Result<(), SiftError> {
    let s = spec;
    let (np, no, nf) = (partitions as usize, orders as usize, functions as usize);
    let pa = |n: usize| pg_leaf::alloc(n as u64);
    fd_set_batch(
        s,
        [
            (FD_SIFTAGGWINDOWSPEC_PART_SLOT, p2u(pa(np.max(1) * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_ORD_SLOT, p2u(pa(no * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_PART_COLLID, p2u(pa(np * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_ORD_COLLID, p2u(pa(no * 4)?)),
        ],
    );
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
    let funcs = invoke::call!(
        palloc_aligned,
        ptr_size_size_int,
        (nf as u64) * struct_size(SZ_SIFTWINFUNCSPEC),
        16,
        0
    )?;
    fd_set_batch(
        s,
        [
            (FD_SIFTAGGWINDOWSPEC_WIN_FUNCS, funcs),
            (FD_SIFTAGGWINDOWSPEC_ARG_SLOT, p2u(pa(nf * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_ARG2_SLOT, p2u(pa(nf * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_ARG_TYPID, p2u(pa(nf * 4)?)),
        ],
    );
    fd_set_batch(
        s,
        [
            (FD_SIFTAGGWINDOWSPEC_RES_TYPID, p2u(pa(nf * 4)?)),
            (FD_SIFTAGGWINDOWSPEC_ARG_SCALE, p2u(pa(nf * 2)?)),
        ],
    );

    Ok(())
}
pub fn scaled_numeric(low: u64, high: i64, scale: i64) -> Result<u64, SiftError> {
    let result = invoke::call!(
        sift_agg_scaled_numeric,
        u64_wide_int,
        low,
        high as u64,
        scale as u64
    )?;
    Ok(result)
}
pub fn window_step(run: *mut c_void) -> Result<u64, SiftError> {
    // SiftAggWindowRun first field is SiftWindowExec *w
    let w = unsafe { *run.cast::<*mut c_void>() };
    let result = invoke::call!(sift_window_step, bool_ptr, p2u(w))?;
    Ok(result)
}
pub fn average_numeric(average: *mut c_void) -> Result<u64, SiftError> {
    let na = unsafe { &*average.cast::<SiftNumAvg>() };
    let ws = na.mag;
    let result = invoke::call!(
        sift_agg_numeric_from_words,
        u64_ptr_int_bool_int,
        p2u(ws.as_ptr().cast()),
        2,
        u64::from(na.neg),
        na.scale as u64
    )?;
    Ok(result)
}
pub fn allocate_groups(
    spec: *mut c_void,
    counts: *mut c_void,
) -> Result<[*mut c_void; 5], SiftError> {
    let s = spec;
    let ec = counts.cast::<c_int>();
    let e = |i: usize| unsafe { *ec.add(i) as usize };

    let alloc = |i, allocate: fn(u64) -> Result<*mut c_void, SiftError>, size| {
        if e(i) == 0 {
            Ok(ptr::null_mut())
        } else {
            allocate(e(i) as u64 * struct_size(size))
        }
    };
    let p0 = alloc(0, pg_leaf::alloc, SZ_SCOPEKEYGROUP)?;
    let p1 = alloc(1, pg_leaf::alloc, SZ_SCOPETOPKDIM)?;
    let p2 = alloc(2, pg_leaf::alloc, SZ_INTERVAL)?;
    let p3 = alloc(3, pg_leaf::alloc_zero, SZ_SCOPELOOKUPJOIN)?;
    let p4 = alloc(4, pg_leaf::alloc_zero, SZ_SCOPELOOKUPGROUP)?;
    set_pointers(
        s,
        [
            (FD_SCOPESPEC_KEY_REL_GROUPS, p0),
            (FD_SCOPESPEC_TOPK_DIMS, p1),
            (FD_SCOPESPEC_PERIOD_SHIFT, p2),
            (FD_SCOPESPEC_LOOKUPS, p3),
        ],
    );
    fd_set(s, FD_SCOPESPEC_LOOKUP_GROUPS, p2u(p4));

    Ok([p0, p1, p2, p3, p4])
}
pub fn allocate_columns(
    spec: *mut c_void,
    counts: *mut c_void,
) -> Result<[*mut c_void; 3], SiftError> {
    let s = spec;
    let ec = counts.cast::<c_int>();
    let e = |i: usize| unsafe { *ec.add(i) as usize };

    let p0 = if e(0) > 0 {
        pg_leaf::alloc((e(0) * 4) as u64)?
    } else {
        ptr::null_mut()
    };
    let p1 = if e(1) > 0 {
        pg_leaf::alloc((e(1) * 4) as u64)?
    } else {
        ptr::null_mut()
    };
    let p2 = pg_leaf::alloc((e(2).max(1) as u64) * struct_size(SZ_SIFTAGGCALL))?;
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
pub fn topk_dimension(spec: *mut c_void, index: i64) -> *mut c_void {
    u2p(fd_get(spec, FD_SCOPESPEC_TOPK_DIMS) + index as u64 * struct_size(SZ_SCOPETOPKDIM))
}
