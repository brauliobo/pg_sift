//! Rust handlers for slimmed `agg_plan_pg_e.c` op `409` (`ap_e_pb_exec`).
#![cfg(feature = "host-pg")]

mod tail;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_q, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, list_op,
    make_node_op, mem_op, struct_size, tfn,
};

#[repr(C)]
pub(super) struct SiftWinFrameSpec {
    range: bool,
    rows_frame: bool,
    frame_start: i32,
    frame_end: i32,
}

#[repr(C)]
pub(super) struct SiftScopeMembers {
    n: u32,
    member: *mut u64,
    nkeys: *mut u32,
}

use crate::agg_core::plan::qual_exports::sift_agg_qual_scankeys;
use crate::agg_core::plan::star_run_exports::sift_agg_star_attr_pushes;
use crate::flip7_core_root::zoneoff::zone_cover;
use crate::flip7_core_root::zoneoff::zone_offset_at;
use crate::r3_ajsp_ffi::s1_star_host::sift_agg_star_set_key_filters;
use crate::r3_apv_ffi::core_a::datum::sift_agg_numeric_from_words;
use crate::r3_apv_ffi::core_a::datum::sift_agg_type_native;
use crate::r3_apv_ffi::s1_exports::sift_agg_clause_make;
use crate::sys::crt::host::store_host::sift_store_ops_require;

use crate::agg_plan_ffi::ap_pg_externs::ExecIndexEvalRuntimeKeys;
use crate::agg_plan_ffi::ap_pg_externs::GetActiveSnapshot;
use crate::agg_plan_ffi::ap_pg_externs::pnstrdup;
use crate::agg_pwt_ffi::pg_sys::DirectFunctionCall1Coll;
use crate::agg_pwt_ffi::pg_sys::cstring_to_text_with_len;
use crate::agg_pwt_ffi::pg_sys::index_close;
use crate::agg_pwt_ffi::pg_sys::index_open;
use crate::agg_pwt_ffi::pg_sys::numeric_int8;
use crate::agg_pwt_ffi::pg_sys::pstrdup;
use crate::agg_pwt_ffi::pg_sys::table_close;
use crate::agg_pwt_ffi::pg_sys::table_open;
use crate::agg_pwt_ffi::sift_externs::sift_agg_scaled_numeric;
use crate::agg_pwt_ffi::sift_externs::sift_window_step;

unsafe extern "C" {
    pub(super) fn ScanKeyEntryInitialize(
        sk: *mut c_void,
        fl: c_int,
        att: i16,
        st: u16,
        sub: u32,
        col: u32,
        pr: u32,
        arg: u64,
    );
    pub(super) fn palloc_aligned(sz: usize, al: usize, fl: c_int) -> *mut c_void;
    pub(super) fn get_array_type(ty: u32) -> u32;
    pub(super) fn DirectInputFunctionCallSafe(
        func: *mut c_void,
        s: *mut c_void,
        iop: u32,
        tm: i32,
        es: *mut c_void,
        out: *mut u64,
    ) -> bool;
    pub(super) fn float4in(fc: *mut c_void) -> u64;
    pub(super) fn float8in(fc: *mut c_void) -> u64;
    pub(super) fn int2in(fc: *mut c_void) -> u64;
    pub(super) fn int4in(fc: *mut c_void) -> u64;
    pub(super) fn int8in(fc: *mut c_void) -> u64;
    pub(super) fn boolin(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_int2(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_int4(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_int8(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_bool(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_float4(fc: *mut c_void) -> u64;
    pub(super) fn jsonb_float8(fc: *mut c_void) -> u64;
    pub(super) fn numeric_int2(fc: *mut c_void) -> u64;
    pub(super) fn numeric_int4(fc: *mut c_void) -> u64;
    pub(super) fn float8_numeric(fc: *mut c_void) -> u64;
    pub(super) fn numeric_out(fc: *mut c_void) -> u64;
}

#[repr(C)]
pub(super) struct SiftAggJsonValue {
    text: *const c_void,
    tlen: u32,
    value: u64,
}

#[repr(C)]
pub(super) struct SiftNumAvg {
    ok: bool,
    neg: bool,
    mag: [u64; 2],
    scale: i32,
}

#[inline]
pub(super) fn text_in_fn(ty: u32) -> *mut c_void {
    match ty {
        700 => float4in as *mut c_void,
        701 => float8in as *mut c_void,
        21 => int2in as *mut c_void,
        23 => int4in as *mut c_void,
        20 => int8in as *mut c_void,
        _ => boolin as *mut c_void,
    }
}

pub(super) fn jb_exc_text(pl: *mut c_void, ln: u64) -> Result<*mut c_void, SiftError> {
    let mut ea = SiftApArgs::default();
    ea.u[0] = 0;
    ea.u[1] = 98;
    ea.u[2] = 1;
    ea.u[4] = ln;
    ea.p[0] = pl;
    crate::agg_plan_ffi::ap_host::ap_op_raw(409, &mut ea)?;
    if ea.u[0] == 0 {
        return Ok(ea.p[0]);
    }
    match ea.u[1] {
        1 => Ok(u2p(tfn(
            245,
            pnstrdup as *mut c_void,
            &[p2u(ea.p[0]), ea.u[2]],
        )?)),
        2 => Ok(u2p(tfn(
            266,
            DirectFunctionCall1Coll as *mut c_void,
            &[p2u(numeric_out as *mut c_void), 0, p2u(ea.p[0])],
        )?)),
        3 => {
            let s = if ea.u[2] != 0 {
                c"true".as_ptr()
            } else {
                c"false".as_ptr()
            };
            Ok(u2p(tfn(21, pstrdup as *mut c_void, &[p2u(s.cast())])?))
        }
        _ => Ok(ptr::null_mut()),
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftStarPush {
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
pub(super) fn int_key_datum(ty: u32, v: i64) -> u64 {
    match ty {
        21 => v as i16 as u16 as u64,
        23 | 1082 => v as i32 as u32 as u64,
        16 => u64::from(v != 0),
        _ => v as u64,
    }
}

pub(super) fn handle(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, k) = (a.u[0], a.u[1]);
    if sub == 0 {
        match k {
            0 => {
                let [us, zn] = fd_batch(a.p[0], [FD_SIFTAGGSTEP_US, FD_SIFTAGGSTEP_ZONE]);
                let [vdata, av, vval] = fd_batch(
                    a.p[1],
                    [FD_SIFTVEC_DATA, FD_SIFTVEC_ALL_VALID, FD_SIFTVEC_VALID],
                );
                let nraw = fd_get(a.p[2], FD_SIFTBATCHSEL_N_RAW);
                let bmask = fd_addr(a.p[2], FD_SIFTBATCHSEL_MASK).cast::<u64>();
                let hd = a.p[3];
                // Zero SiftBatchSel header (n_raw + mask + flags)
                fd_set_batch(
                    hd,
                    [
                        (FD_SIFTBATCHSEL_N_RAW, nraw),
                        (FD_SIFTBATCHSEL_N_ACTIVE, 0),
                        (FD_SIFTBATCHSEL_ALL_ACTIVE, 0),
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
                    let valid_at =
                        |r: usize| av != 0 || ((unsafe { *valp.add(r >> 6) } >> (r & 63)) & 1) != 0;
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
                        tfn(373, zone_cover as *mut c_void, &[zn, lo as u64, hi as u64])?;
                    }
                    let ob = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        2048 * 8,
                        0,
                        0,
                    )?
                    .cast::<i64>();
                    for w in 0..nw {
                        let mut b = unsafe { *bmask.add(w) };
                        while b != 0 {
                            let r = w * 64 + b.trailing_zeros() as usize;
                            b &= b - 1;
                            let tv = unsafe { *t.add(r) };
                            let ov = if valid_at(r) && tv != i64::MIN && tv != i64::MAX {
                                tfn(374, zone_offset_at as *mut c_void, &[zn, tv as u64])? as i64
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
                *a = SiftApArgs {
                    p: [
                        u2p(vdata),
                        if av != 0 { ptr::null_mut() } else { u2p(vval) },
                        bmask.cast(),
                        off_p,
                        hmask,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [nraw, 0, 0, 0, 0, 0, 0, 0],
                    i: [us as i64, 0, 0, 0],
                    ..Default::default()
                };
            }
            1 => {
                // SAGG_C_F64=3, SAGG_C_TEXT=5; SAGG_JX_NULL=0, SAGG_JX_VALUE=1, SAGG_JX_RAISES=2
                let ty = a.u[2] as u32;
                let cls = (a.u[3] & 0xFF) as u32;
                let jc = (a.u[3] >> 8) != 0;
                let ln = a.u[4];
                let out = unsafe { &mut *a.p[1].cast::<SiftAggJsonValue>() };
                if jc && cls != 3 {
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 0;
                    ea.u[1] = 98;
                    ea.u[4] = ln;
                    ea.p[0] = a.p[0];
                    crate::agg_plan_ffi::ap_host::ap_op_raw(409, &mut ea)?;
                    let want = if ty == 16 { 3 } else { 2 };
                    if ea.u[0] == 0 || (ea.u[1] != want && ea.u[1] != 0) {
                        a.u[0] = 2;
                    } else if ea.u[1] == 0 {
                        a.u[0] = 0;
                    } else if ty == 16 {
                        out.value = u64::from(ea.u[2] != 0);
                        a.u[0] = 1;
                    } else {
                        let (v, err) = crate::agg_plan_ffi::ap_inlines::sift_numeric_int8(ea.p[0])?;
                        if err
                            || (ty == 23 && (v < i64::from(i32::MIN) || v > i64::from(i32::MAX)))
                            || (ty == 21 && (v < i64::from(i16::MIN) || v > i64::from(i16::MAX)))
                        {
                            a.u[0] = 2;
                        } else {
                            out.value = match ty {
                                20 => v as u64,
                                23 => v as i32 as u32 as u64,
                                _ => v as i16 as u16 as u64,
                            };
                            a.u[0] = 1;
                        }
                    }
                    return Ok(true);
                }
                let (s, rz) = if jc {
                    let mut ea = SiftApArgs::default();
                    ea.u[0] = 0;
                    ea.u[1] = 98;
                    ea.u[4] = ln;
                    ea.p[0] = a.p[0];
                    crate::agg_plan_ffi::ap_host::ap_op_raw(409, &mut ea)?;
                    let bad = ea.u[0] == 0 || (ea.u[1] != 2 && ea.u[1] != 0);
                    let sp = if ea.u[0] != 0 && ea.u[1] == 2 {
                        u2p(tfn(
                            266,
                            DirectFunctionCall1Coll as *mut c_void,
                            &[p2u(numeric_out as *mut c_void), 0, p2u(ea.p[0])],
                        )?)
                    } else {
                        ptr::null_mut()
                    };
                    (sp, bad)
                } else {
                    (jb_exc_text(a.p[0], ln)?, false)
                };
                let mut res = if rz {
                    2u64
                } else if s.is_null() {
                    0
                } else {
                    1
                };
                if res == 1 && cls == 5 {
                    let slen =
                        unsafe { core::ffi::CStr::from_ptr(s.cast()).to_bytes().len() } as u32;
                    *out = SiftAggJsonValue {
                        text: s,
                        tlen: slen,
                        value: 0,
                    };
                } else if res == 1 {
                    let mut ia = SiftApArgs::default();
                    ia.u[0] = 0;
                    ia.u[1] = 97;
                    ia.p[0] = text_in_fn(ty);
                    ia.p[1] = s;
                    crate::agg_plan_ffi::ap_host::ap_op_raw(409, &mut ia)?;
                    if ia.u[0] == 0 {
                        res = 2;
                    } else {
                        out.value = ia.u[1];
                    }
                }
                a.u[0] = res;
            }
            2 => {
                let old = mem_op(6, a.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let ty = a.u[2] as u32;
                if a.u[3] != 0 {
                    let jb = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        a.u[4],
                        0,
                        0,
                    )?;
                    unsafe {
                        ptr::copy_nonoverlapping(
                            a.p[0].cast::<u8>(),
                            jb.cast::<u8>(),
                            a.u[4] as usize,
                        )
                    };
                    let f = match ty {
                        21 => jsonb_int2 as *mut c_void,
                        23 => jsonb_int4 as *mut c_void,
                        20 => jsonb_int8 as *mut c_void,
                        16 => jsonb_bool as *mut c_void,
                        700 => jsonb_float4 as *mut c_void,
                        _ => jsonb_float8 as *mut c_void,
                    };
                    tfn(
                        266,
                        DirectFunctionCall1Coll as *mut c_void,
                        &[p2u(f), 0, p2u(jb)],
                    )?;
                } else {
                    let s = jb_exc_text(a.p[0], a.u[4])?;
                    if !s.is_null() {
                        tfn(
                            266,
                            DirectFunctionCall1Coll as *mut c_void,
                            &[p2u(text_in_fn(ty)), 0, p2u(s)],
                        )?;
                    }
                }
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let _ = DirectInputFunctionCallSafe as *const c_void;
            }
            3 => {
                let ty = a.u[2] as u32;
                let num = tfn(
                    266,
                    DirectFunctionCall1Coll as *mut c_void,
                    &[p2u(float8_numeric as *mut c_void), 0, a.d[0].to_bits()],
                )?;
                let f = match ty {
                    21 => numeric_int2 as *mut c_void,
                    23 => numeric_int4 as *mut c_void,
                    _ => numeric_int8 as *mut c_void,
                };
                tfn(
                    266,
                    DirectFunctionCall1Coll as *mut c_void,
                    &[p2u(f), 0, num],
                )?;
            }
            4 => {
                let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
                let sp = mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ssz as u64,
                    0,
                    0,
                )?;
                unsafe { ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), sp.cast::<u8>(), ssz) };
                let gt = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_SIFTCLAUSE),
                    0,
                    0,
                )?;
                a.u[0] = tfn(
                    151,
                    sift_agg_clause_make as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1]), p2u(sp), p2u(gt), 0],
                )?;
            }
            5 => {
                let ps = a.p[0];
                let sr = a.p[2];
                let nk_p = a.p[4].cast::<c_int>();
                let [ix, hp, ops, sp, ks_cur, nk_cur, sq_cur] = fd_batch(
                    sr,
                    [
                        FD_SIFTAGGSCANSRC_INDEX,
                        FD_SIFTAGGSCANSRC_HEAP,
                        FD_SIFTAGGSCANSRC_OPS,
                        FD_SIFTAGGSCANSRC_SPEC,
                        FD_SIFTAGGSCANSRC_KEYS,
                        FD_SIFTAGGSCANSRC_NKEYS,
                        FD_SIFTAGGSCANSRC_QUALS,
                    ],
                );
                let mut ks: *mut c_void = ptr::null_mut();
                if a.u[2] != 0 {
                    if ix != 0 {
                        unsafe { *nk_p = nk_cur as c_int };
                        ks = u2p(ks_cur);
                    } else {
                        let zn = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE));
                        if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
                            unsafe { *nk_p = 0 };
                        } else if tfn(
                            3,
                            u2p(fd_get(zn, FD_SIFTZONEOPS_QUALS_KEYS)),
                            &[
                                sq_cur,
                                p2u((&mut ks as *mut *mut c_void).cast()),
                                p2u(a.p[4]),
                            ],
                        )? == 0
                        {
                            unsafe { *nk_p = -1 };
                        }
                    }
                } else if ix != 0 {
                    let jq = fd_get(u2p(sp), FD_SIFTAGGSPEC_JSONQUAL);
                    let mut rt: *mut c_void = ptr::null_mut();
                    let mut nrt: c_int = 0;
                    tfn(
                        320,
                        sift_agg_qual_scankeys as *mut c_void,
                        &[
                            p2u(ps),
                            jq,
                            ix,
                            p2u(a.p[3]),
                            0,
                            p2u((&mut ks as *mut *mut c_void).cast()),
                            p2u(a.p[4]),
                            p2u((&mut rt as *mut *mut c_void).cast()),
                            p2u((&mut nrt as *mut c_int).cast()),
                        ],
                    )?;
                    if nrt > 0 {
                        let ec = fd_get(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
                        tfn(
                            309,
                            ExecIndexEvalRuntimeKeys as *mut c_void,
                            &[ec, p2u(rt), nrt as u64],
                        )?;
                    }
                } else {
                    let zn = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE));
                    if fd_get(zn, FD_SIFTZONEOPS_TABLE_JSON) == 0 {
                        unsafe { *nk_p = 0 };
                    } else {
                        let jq = fd_get(u2p(sp), FD_SIFTAGGSPEC_JSONQUAL);
                        let sq = tfn(
                            29,
                            u2p(fd_get(zn, FD_SIFTZONEOPS_COMPILE_QUALS)),
                            &[hp, p2u(a.p[3]), jq, p2u(a.p[1])],
                        )?;
                        let ec = fd_get(ps, FD_PLANSTATE_PS_EXPRCONTEXT);
                        tfn(
                            33,
                            u2p(fd_get(zn, FD_SIFTZONEOPS_BIND_QUALS)),
                            &[hp, sq, ec],
                        )?;
                        if tfn(
                            3,
                            u2p(fd_get(zn, FD_SIFTZONEOPS_QUALS_KEYS)),
                            &[sq, p2u((&mut ks as *mut *mut c_void).cast()), p2u(a.p[4])],
                        )? == 0
                        {
                            unsafe { *nk_p = -1 };
                        }
                    }
                }
                a.p[0] = ks;
            }
            6 => {
                let ar = u2p(p2u(a.p[1]) + (a.i[0] as u64) * struct_size(SZ_SIFTAGGSCANARM));
                fd_set(ar, FD_SIFTAGGSCANARM_GATE, 0);
                if !a.p[2].is_null() {
                    let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
                    let ps = mem_op(
                        7,
                        a.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ssz as u64,
                        0,
                        0,
                    )?;
                    let gt = mem_op(
                        7,
                        a.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        struct_size(SZ_SIFTCLAUSE),
                        0,
                        0,
                    )?;
                    let old_sp = u2p(fd_get(ar, FD_SIFTAGGSCANARM_SPEC));
                    unsafe { ptr::copy_nonoverlapping(old_sp.cast::<u8>(), ps.cast::<u8>(), ssz) };
                    tfn(
                        151,
                        sift_agg_clause_make as *mut c_void,
                        &[p2u(a.p[0]), p2u(a.p[2]), p2u(ps), p2u(gt), 0],
                    )?;
                    fd_set_batch(
                        ar,
                        [
                            (FD_SIFTAGGSCANARM_SPEC, p2u(ps)),
                            (FD_SIFTAGGSCANARM_GATE, p2u(gt)),
                            (FD_SIFTAGGSCANARM_GATE, p2u(gt)),
                            (FD_SIFTAGGSCANARM_GATE, p2u(gt)),
                        ],
                    );
                }
            }
            8 => {
                fd_set_batch(
                    a.p[0],
                    [
                        (FD_SIFTBATCHSEL_N_ACTIVE, a.u[2]),
                        (FD_SIFTBATCHSEL_ALL_ACTIVE, u64::from(a.u[2] == a.u[3])),
                        (FD_SIFTBATCHSEL_ALL_ACTIVE, u64::from(a.u[2] == a.u[3])),
                        (FD_SIFTBATCHSEL_ALL_ACTIVE, u64::from(a.u[2] == a.u[3])),
                    ],
                );
            }
            9 => {
                tfn(
                    367,
                    ScanKeyEntryInitialize as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        a.u[2],
                        a.i[0] as u64,
                        a.i[1] as u64,
                        a.u[3],
                        a.u[4],
                        a.u[5],
                        a.u[6],
                    ],
                )?;
            }
            _ => return Ok(false),
        }
        return Ok(true);
    }
    match k {
        0 => {
            a.d[0] = f64::from_bits(tfn(
                368,
                a.p[0],
                &[a.d[0].to_bits(), a.d[1].to_bits(), p2u(a.p[1])],
            )?)
        }
        1 => {
            let wf = SiftWinFrameSpec {
                range: a.i[0] != 0,
                rows_frame: a.u[2] != 0,
                frame_start: a.i[1] as i32,
                frame_end: a.i[2] as i32,
            };
            unsafe { *a.p[0].cast::<SiftWinFrameSpec>() = wf };
        }
        2 => {
            let s = a.p[0];
            let (np, no, nf) = (a.i[0] as usize, a.i[1] as usize, a.i[2] as usize);
            let pa = |n: usize| {
                mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    n as u64,
                    0,
                    0,
                )
            };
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
                fd_set_batch(
                    s,
                    [
                        (FD_SIFTAGGWINDOWSPEC_PS_ORD, p2u(ord_p)),
                        (FD_SIFTAGGWINDOWSPEC_PS_PART_SLOT, p2u(ps_p)),
                        (FD_SIFTAGGWINDOWSPEC_PS_PART_SLOT, p2u(ps_p)),
                        (FD_SIFTAGGWINDOWSPEC_PS_PART_SLOT, p2u(ps_p)),
                    ],
                );
            }
            if fd_get(s, FD_SIFTAGGWINDOWSPEC_WINX) != 0 {
                return Ok(true);
            }
            let funcs = tfn(
                369,
                palloc_aligned as *mut c_void,
                &[(nf as u64) * struct_size(SZ_SIFTWINFUNCSPEC), 16, 0],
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
                    (FD_SIFTAGGWINDOWSPEC_ARG_SCALE, p2u(pa(nf * 2)?)),
                    (FD_SIFTAGGWINDOWSPEC_ARG_SCALE, p2u(pa(nf * 2)?)),
                ],
            );
        }
        3 => {
            a.u[0] = tfn(
                392,
                sift_agg_scaled_numeric as *mut c_void,
                &[a.u[2], a.i[0] as u64, a.i[1] as u64],
            )?
        }
        5 => {
            // SiftAggWindowRun first field is SiftWindowExec *w
            let w = unsafe { *a.p[0].cast::<*mut c_void>() };
            a.u[0] = tfn(0, sift_window_step as *mut c_void, &[p2u(w)])?;
        }
        7 => {
            let na = unsafe { &*a.p[0].cast::<SiftNumAvg>() };
            let ws = na.mag;
            a.u[0] = tfn(
                395,
                sift_agg_numeric_from_words as *mut c_void,
                &[
                    p2u(ws.as_ptr().cast()),
                    2,
                    u64::from(na.neg),
                    na.scale as u64,
                ],
            )?;
        }
        8 => {
            let s = a.p[0];
            let ec = a.p[1].cast::<c_int>();
            let e = |i: usize| unsafe { *ec.add(i) as usize };
            if a.u[2] == 0 {
                let p0 = if e(0) > 0 {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(0) as u64) * struct_size(SZ_SCOPEKEYGROUP),
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p1 = if e(1) > 0 {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(1) as u64) * struct_size(SZ_SCOPETOPKDIM),
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p2 = if e(2) > 0 {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(2) as u64) * struct_size(SZ_INTERVAL),
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p3 = if e(3) > 0 {
                    mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(3) as u64) * struct_size(SZ_SCOPELOOKUPJOIN),
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p4 = if e(4) > 0 {
                    mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(4) as u64) * struct_size(SZ_SCOPELOOKUPGROUP),
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                fd_set_batch(
                    s,
                    [
                        (FD_SCOPESPEC_KEY_REL_GROUPS, p2u(p0)),
                        (FD_SCOPESPEC_TOPK_DIMS, p2u(p1)),
                        (FD_SCOPESPEC_PERIOD_SHIFT, p2u(p2)),
                        (FD_SCOPESPEC_LOOKUPS, p2u(p3)),
                    ],
                );
                fd_set(s, FD_SCOPESPEC_LOOKUP_GROUPS, p2u(p4));
                *a = SiftApArgs {
                    p: [
                        p0,
                        p1,
                        p2,
                        p3,
                        p4,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            } else if a.u[2] == 1 {
                let p0 = if e(0) > 0 {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(0) * 4) as u64,
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p1 = if e(1) > 0 {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (e(1) * 4) as u64,
                        0,
                        0,
                    )?
                } else {
                    ptr::null_mut()
                };
                let p2 = mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    (e(2).max(1) as u64) * struct_size(SZ_SIFTAGGCALL),
                    0,
                    0,
                )?;
                fd_set_batch(
                    s,
                    [
                        (FD_SCOPESPEC_COL, p2u(p0)),
                        (FD_SCOPESPEC_BOUND_STRAT, p2u(p1)),
                        (FD_SCOPESPEC_AGG, p2u(p2)),
                        (FD_SCOPESPEC_AGG, p2u(p2)),
                    ],
                );
                *a = SiftApArgs {
                    p: [
                        p0,
                        p1,
                        p2,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            } else {
                let td = u2p(fd_get(s, FD_SCOPESPEC_TOPK_DIMS)
                    + (a.i[0] as u64) * struct_size(SZ_SCOPETOPKDIM));
                if a.u[2] == 2 {
                    a.p[0] = u2p(fd_get(td, FD_SCOPETOPKDIM_QUALS));
                } else {
                    fd_set(td, FD_SCOPETOPKDIM_QUALS, p2u(a.p[1]));
                }
            }
        }
        _ => return tail::handle_part(a),
    }
    let _ = (
        SiftScopeMembers {
            n: 0,
            member: ptr::null_mut(),
            nkeys: ptr::null_mut(),
        }
        .n,
        sift_store_ops_require as *const c_void,
        index_open as *const c_void,
        table_open as *const c_void,
        index_close as *const c_void,
        table_close as *const c_void,
        get_array_type as *const c_void,
        ap_op as *const c_void,
        ap_q as *const c_void,
        arr_rw as *const c_void,
        list_op as *const c_void,
        make_node_op as *const c_void,
    );
    Ok(true)
}
