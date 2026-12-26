//! Split submodule of `types_host`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip2_f1::wide::{
    SiftW128C, sift_col_decimal_to_w128, sift_col_numimg_from_text, sift_col_numimg_to_text,
    sift_col_w128_to_decimal,
};
use crate::flip7_core_root::col_abi::{SiftColDef, SiftColSel, SiftColValue};
use crate::flip7_core_root::col_cluster::SiftLeafClust;
use crate::flip7_core_root::col_dictcache::DictKey;
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_dict_peek, sift_rs_cseg_dict_keep};
use crate::flip7_core_root::col_types::sift_col_numeric_key_exact;
use crate::r3_col_ffi::am_host_a::{
    cm_op, cm_q, cm_rel_info, sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_palloc, sift_cpg_srf_put,
};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_f8_datum, sift_cpg_mcxt_create, sift_cpg_mcxt_mem_alloc_rec, sift_cpg_pfree,
};
use crate::r3_f1_bm_ffi::seg::{BisectSlotC, SiftCBisectC, SiftCBisectSlotsC};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

use super::types_host::{RETIRE_RING_CUR, SiftCLensC, ty_op_quiet, ty_q};
use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_INTERVAL,
    SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLT_TEXT, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_TIMETZ,
    SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::pg::{NAMEDATALEN, NAMEOID, USECS_PER_DAY as USECS_PER_DAY_I64};

pub(crate) unsafe fn sift_flip7_types_values_to_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const SiftColValue,
    cx: *mut HostMemCtx,
) -> usize {
    let ty = unsafe { (*def).col_type };
    let val = unsafe { &*v };
    match ty {
        SIFT_COLT_BOOL => return (unsafe { val.v.i } != 0) as usize,
        SIFT_COLT_INT2 => return unsafe { val.v.i } as i16 as usize,
        SIFT_COLT_INT4 | SIFT_COLT_DATE => return unsafe { val.v.i } as i32 as usize,
        SIFT_COLT_FLOAT4 => return (unsafe { val.v.f } as f32).to_bits() as usize,
        SIFT_COLT_FLOAT8 => return unsafe { val.v.f }.to_bits() as usize,
        SIFT_COLT_INT8
        | SIFT_COLT_TIMESTAMP
        | SIFT_COLT_TIMESTAMPTZ
        | SIFT_COLT_MONEY
        | SIFT_COLT_TIME => return unsafe { val.v.i } as usize,
        SIFT_COLT_ENUM => return unsafe { val.v.i } as u32 as usize,
        SIFT_COLT_UUID | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ => {
            let asz = match ty {
                SIFT_COLT_UUID => 16,
                SIFT_COLT_MACADDR => 6,
                SIFT_COLT_MACADDR8 => 8,
                _ => 16, // sizeof(TimeTzADT) = 16
            };
            let csz = if ty == SIFT_COLT_TIMETZ { 12 } else { asz };
            let mut p = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            if unsafe { sift_cpg_palloc(cx.cast(), asz, true, &mut p, &mut eb) } == SiftStatus::Ok {
                unsafe { ptr::copy_nonoverlapping(val.v.s.cast::<u8>(), p.cast::<u8>(), csz) };
                return p as usize;
            }
            return 0;
        }
        SIFT_COLT_BYTEA | SIFT_COLT_VARLENA => {
            let mut p = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            if unsafe { sift_cpg_palloc(cx.cast(), val.len as usize, true, &mut p, &mut eb) }
                == SiftStatus::Ok
            {
                unsafe {
                    ptr::copy_nonoverlapping(val.v.s.cast::<u8>(), p.cast::<u8>(), val.len as usize)
                };
                return p as usize;
            }
            return 0;
        }
        SIFT_COLT_OTHER if !typbyval => {
            let mut p = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            if unsafe { sift_cpg_palloc(cx.cast(), val.len as usize, true, &mut p, &mut eb) }
                == SiftStatus::Ok
            {
                unsafe {
                    ptr::copy_nonoverlapping(val.v.s.cast::<u8>(), p.cast::<u8>(), val.len as usize)
                };
                return p as usize;
            }
            return 0;
        }
        SIFT_COLT_NUMERIC | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER => {}
        _ => {
            let mut bc = CpgCall::default();
            bc.i[0] = 11;
            bc.u[0] = typid as u64;
            let mut eb = SiftErrBuf::default();
            let _ = unsafe { cm_op(14, &mut bc, &mut eb) };
            let old = unsafe { sift_cpg_mcxt_switch(cx.cast()) };
            let mut res = 0usize;
            if bc.u[1] as u32 != NAMEOID {
                let _ =
                    unsafe { sift_cpg_cstr_to_text(val.v.s, val.len as c_int, &mut res, &mut eb) };
            } else {
                let mut p = ptr::null_mut();
                if unsafe { sift_cpg_palloc(cx.cast(), NAMEDATALEN, true, &mut p, &mut eb) }
                    == SiftStatus::Ok
                {
                    let n = (val.len as usize).min(NAMEDATALEN - 1);
                    unsafe { ptr::copy_nonoverlapping(val.v.s.cast::<u8>(), p.cast::<u8>(), n) };
                    res = p as usize;
                }
            }
            unsafe { sift_cpg_mcxt_switch(old) };
            return res;
        }
    }
    let mut c = CpgCall::default();
    c.p[0] = def as *mut c_void;
    c.u[0] = typid as u64;
    c.i[0] = typlen as i64;
    c.b[0] = typbyval;
    c.p[1] = v as *mut c_void;
    c.p[2] = cx.cast();
    if unsafe { ty_op_quiet(4, &mut c) } {
        c.u[1] as usize
    } else {
        0
    }
}

// ---- col_dictcache.rs + col_dictcache_api.rs host wrappers ----

pub(crate) unsafe fn sift_flip7_dc_register(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    relcache_cb: unsafe extern "C" fn(),
) -> *mut HostMemCtx {
    let mut c = CpgCall::default();
    c.p[0] = oldest as *mut c_void;
    c.p[1] = evict_one as *mut c_void;
    c.p[2] = evict_all as *mut c_void;
    c.p[3] = bytes as *mut c_void;
    c.p[4] = relcache_cb as *mut c_void;
    if unsafe { ty_op_quiet(5, &mut c) } {
        c.p[5].cast()
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn sift_flip7_dc_backend_cache_kb() -> c_int {
    let mut c = CpgCall::default();
    unsafe { ty_q(5, &mut c) };
    c.i[0] as c_int
}

pub(crate) unsafe fn sift_flip7_dc_mem_allocated(cx: *mut HostMemCtx) -> usize {
    unsafe { sift_cpg_mcxt_mem_alloc_rec(cx.cast(), true) }
}

pub(crate) unsafe fn sift_flip7_dc_note_hit(hit: bool) {
    let mut c = CpgCall::default();
    c.b[0] = hit;
    unsafe { ty_q(6, &mut c) };
}

pub(crate) unsafe fn sift_flip7_dc_pin_register(
    mcxt: *mut HostMemCtx,
    ent_id: u64,
    unpin_cb: unsafe extern "C" fn(u64),
) {
    let mut c = CpgCall::default();
    c.p[0] = mcxt.cast();
    c.u[0] = ent_id;
    c.p[1] = unpin_cb as *mut c_void;
    let _ = unsafe { ty_op_quiet(6, &mut c) };
}

pub(crate) unsafe fn sift_flip7_dc_rel_exists(spc_oid: u32, rel_number: u32) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = spc_oid as u64;
    c.u[1] = rel_number as u64;
    if unsafe { ty_op_quiet(7, &mut c) } {
        c.b[0]
    } else {
        true
    }
}

pub(crate) unsafe fn sift_flip7_dc_index_loc(
    index: *const c_void,
    spc: *mut u32,
    db: *mut u32,
    rel: *mut u32,
) {
    let mut c = CpgCall::default();
    c.p[0] = index as *mut c_void;
    unsafe { ty_q(7, &mut c) };
    unsafe {
        *spc = c.u[0] as u32;
        *db = c.u[1] as u32;
        *rel = c.u[2] as u32;
    }
}

pub(crate) unsafe fn sift_flip7_dc_entry_key(
    index: *const c_void,
    entry: *const c_void,
    col: c_int,
    unit: u32,
    out: *mut DictKey,
) {
    let mut c = CpgCall::default();
    c.p[0] = index as *mut c_void;
    c.p[1] = entry as *mut c_void;
    c.i[0] = col as i64;
    c.u[0] = unit as u64;
    c.p[2] = out.cast();
    unsafe { ty_q(8, &mut c) };
}

pub(crate) unsafe fn sift_flip7_dc_seg_key(
    seg: *const c_void,
    col: c_int,
    unit: u32,
    out: *mut DictKey,
    seg_mcxt_out: *mut *mut HostMemCtx,
) {
    let mut c = CpgCall::default();
    c.p[0] = seg as *mut c_void;
    c.i[0] = col as i64;
    c.u[0] = unit as u64;
    c.p[2] = out.cast();
    unsafe { ty_q(9, &mut c) };
    unsafe { *seg_mcxt_out = c.p[3].cast() };
}

pub(crate) unsafe fn sift_flip7_dc_head_matches(hd: *const c_void, h: *const c_void) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = hd as *mut c_void;
    c.p[1] = h as *mut c_void;
    unsafe { ty_q(10, &mut c) };
    c.b[0]
}

pub(crate) fn sift_flip7_dc_retire_ring_slot() -> u32 {
    RETIRE_RING_CUR.fetch_add(1, Ordering::Relaxed) & 31
}

pub(crate) unsafe fn sift_flip7_dc_snap_info(
    snap: *const c_void,
    version_out: *mut u32,
    nsegs_out: *mut c_int,
) {
    let mut c = CpgCall::default();
    c.p[0] = snap as *mut c_void;
    unsafe { ty_q(11, &mut c) };
    unsafe {
        *version_out = c.u[0] as u32;
        *nsegs_out = c.i[0] as c_int;
    }
}

pub(crate) unsafe fn sift_flip7_dc_snap_gen(snap: *const c_void, idx: c_int) -> u64 {
    let mut c = CpgCall::default();
    c.p[0] = snap as *mut c_void;
    c.i[0] = idx as i64;
    unsafe { ty_q(12, &mut c) };
    c.u[0]
}

pub(crate) unsafe fn sift_flip7_dc_dict_meta(
    d: *mut c_void,
    n_out: *mut u32,
    needs_built_cb: *mut bool,
) {
    let mut c = CpgCall::default();
    c.p[0] = d;
    unsafe { ty_q(13, &mut c) };
    unsafe {
        *n_out = c.u[0] as u32;
        *needs_built_cb = c.b[0];
    }
}

pub(crate) unsafe fn sift_flip7_dc_dict_set_built(
    d: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    arg: *mut c_void,
) {
    let mut c = CpgCall::default();
    c.p[0] = d;
    c.p[1] = cb as *mut c_void;
    c.p[2] = arg;
    unsafe { ty_q(14, &mut c) };
}

unsafe fn dc_alloc_subcx(
    parent: *mut HostMemCtx,
    name: &core::ffi::CStr,
    sz: usize,
    zero: bool,
    cx_out: *mut *mut HostMemCtx,
) -> (*mut HostMemCtx, *mut c_void) {
    unsafe { *cx_out = ptr::null_mut() };
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    if unsafe { sift_cpg_mcxt_create(parent, name.as_ptr(), true, &mut cx, &mut eb) }
        != SiftStatus::Ok
    {
        return (ptr::null_mut(), ptr::null_mut());
    }
    let mut p = ptr::null_mut();
    if unsafe { sift_cpg_palloc(cx.cast(), sz, zero, &mut p, &mut eb) } != SiftStatus::Ok {
        return (ptr::null_mut(), ptr::null_mut());
    }
    (cx, p)
}

pub(crate) unsafe fn sift_flip7_dc_alloc_bisect(
    seg_mcxt: *mut HostMemCtx,
    cx_out: *mut *mut HostMemCtx,
) -> *mut c_void {
    let (cx, p) = unsafe {
        dc_alloc_subcx(
            seg_mcxt,
            c"sift cache segment bisection",
            core::mem::size_of::<SiftCBisectC>(),
            true,
            cx_out,
        )
    };
    if !p.is_null() {
        unsafe { *cx_out = cx };
    }
    p
}

pub(crate) unsafe fn sift_flip7_dc_alloc_bisect_slots(
    seg_mcxt: *mut HostMemCtx,
    slots: u32,
    cx_out: *mut *mut HostMemCtx,
) -> *mut c_void {
    let sz = core::mem::size_of::<SiftCBisectSlotsC>()
        + (slots as usize) * core::mem::size_of::<BisectSlotC>();
    let (cx, p) = unsafe {
        dc_alloc_subcx(
            seg_mcxt,
            c"sift cache segment bisection slots",
            sz,
            true,
            cx_out,
        )
    };
    if !p.is_null() {
        unsafe {
            (*p.cast::<SiftCBisectSlotsC>()).mask = slots.wrapping_sub(1);
            *cx_out = cx;
        }
    }
    p
}

pub(crate) unsafe fn sift_flip7_dc_alloc_lens(
    n: u32,
    counts: *const u32,
    nelems: u32,
    cx_out: *mut *mut HostMemCtx,
    size_out: *mut usize,
) -> *mut c_void {
    unsafe { *size_out = 0 };
    let sz = core::mem::size_of::<SiftCLensC>() + (n as usize) * core::mem::size_of::<u16>();
    let (cx, p) = unsafe {
        dc_alloc_subcx(
            sift_cpg_mcxt_current().cast(),
            c"sift cache segment lengths",
            sz,
            false,
            cx_out,
        )
    };
    if p.is_null() {
        return ptr::null_mut();
    }
    let l = p.cast::<SiftCLensC>();
    let kept = unsafe { l.add(1).cast::<u16>() };
    for i in 0..n as usize {
        unsafe { *kept.add(i) = *counts.add(i) as u16 };
    }
    unsafe {
        (*l).nelems = nelems;
        (*l).counts = kept;
        *cx_out = cx;
        *size_out = sz;
    }
    p
}

// ---- col_cluster.rs & col_shape.rs host wrappers ----

pub(crate) unsafe fn sift_flip7_col_emit_cluster_row(
    rsi: *mut c_void,
    index: *mut c_void,
    col_idx: c_int,
    def: *const SiftColDef,
    units: i64,
    lc_p: *const SiftLeafClust,
    scored: bool,
) {
    let mut eb = SiftErrBuf::default();
    let mut v = [0usize; 11];
    let mut nulls = [
        false, false, false, true, true, true, true, true, true, true, true,
    ];
    let d = unsafe { &*def };
    let nm: *const c_char = if !d.path.is_null() && unsafe { *d.path } != 0 {
        d.path
    } else {
        let info = unsafe { cm_rel_info(index) };
        let mut aq = CpgCall::default();
        aq.p[0] = info.p[1];
        aq.i[0] = d.attno as i64;
        unsafe { cm_q(20, &mut aq) };
        aq.p[2].cast()
    };
    v[0] = col_idx as usize;
    if unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(nm, &mut v[1], &mut eb) }
        != SiftStatus::Ok
    {
        return;
    }
    v[2] = units as usize;
    if scored {
        let lc = unsafe { &*lc_p };
        nulls[3] = false;
        v[3] = lc.n as usize;
        if !lc.useful_pct.is_nan() {
            nulls[4] = false;
            v[4] = unsafe { sift_cpg_f8_datum(lc.useful_pct) };
        }
        if lc.has_range {
            nulls[5] = false;
            nulls[6] = false;
            nulls[7] = false;
            nulls[10] = false;
            v[5] = unsafe { sift_cpg_f8_datum(lc.point) };
            v[6] = unsafe { sift_cpg_f8_datum(lc.range) };
            v[7] = unsafe { sift_cpg_f8_datum(lc.ideal) };
            v[10] = lc.depth as usize;
            if lc.has_corr {
                nulls[8] = false;
                v[8] = unsafe { sift_cpg_f8_datum(lc.corr) };
            }
            nulls[9] = false;
            if unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(lc.verdict, &mut v[9], &mut eb) }
                != SiftStatus::Ok
            {
                return;
            }
        }
    }
    let _ = unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nulls.as_ptr(), &mut eb) };
}

pub(crate) unsafe fn sift_flip7_shape_range_elem_oid(typid: u32) -> u32 {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.u[0] = typid as u64;
    if unsafe { ty_op_quiet(9, &mut c) } {
        c.u[1] as u32
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_flip7_shape_range_deser(
    d: usize,
    empty: *mut bool,
    lo_inf: *mut bool,
    lo_inc: *mut bool,
    lo_val: *mut i64,
    hi_inf: *mut bool,
    hi_inc: *mut bool,
    hi_val: *mut i64,
) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.u[0] = d as u64;
    if unsafe { ty_op_quiet(9, &mut c) } {
        unsafe {
            *empty = c.b[0];
            *lo_inf = c.b[1];
            *lo_inc = c.b[2];
            *hi_inf = c.b[3];
            *hi_inc = c.i[3] != 0;
            *lo_val = c.i[1];
            *hi_val = c.i[2];
        }
        true
    } else {
        false
    }
}

pub(crate) unsafe fn sift_flip7_shape_inet_info(
    d: usize,
    is_v4: *mut bool,
    bits: *mut c_int,
    prefix: *mut u64,
) {
    unsafe {
        *is_v4 = true;
        *bits = 0;
        *prefix = 0;
    }
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.u[0] = d as u64;
    if unsafe { ty_op_quiet(9, &mut c) } {
        let a = c.u[1].to_ne_bytes();
        let pref = if c.b[0] {
            u64::from(u32::from_be_bytes([a[0], a[1], a[2], a[3]]))
        } else {
            u64::from_be_bytes(a) >> 2
        };
        unsafe {
            *is_v4 = c.b[0];
            *bits = c.i[1] as c_int;
            *prefix = pref;
        }
    }
}

pub(crate) unsafe fn sift_flip7_shape_elem_key(typid: u32, operand: usize) -> i64 {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.u[0] = typid as u64;
    c.u[1] = operand as u64;
    if unsafe { ty_op_quiet(9, &mut c) } {
        c.i[1]
    } else {
        0
    }
}

pub(crate) unsafe fn sift_flip7_shape_fmgr_init(op: c_int, mcxt: *mut HostMemCtx) -> *mut c_void {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.i[1] = op as i64;
    c.p[0] = mcxt.cast();
    if unsafe { ty_op_quiet(9, &mut c) } {
        c.p[1]
    } else {
        ptr::null_mut()
    }
}

pub(crate) unsafe fn sift_flip7_shape_decide(
    unit: *const c_void,
    col: c_int,
    fn_info: *mut c_void,
    operand: usize,
    unary: bool,
    negate: bool,
    rows: *mut SiftColSel,
) {
    if unsafe { (*rows).count } == 0 {
        return;
    }
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = unit as *mut c_void;
    c.i[1] = col as i64;
    c.p[1] = fn_info;
    c.u[0] = operand as u64;
    c.b[0] = unary;
    c.b[1] = negate;
    c.p[2] = rows.cast();
    let _ = unsafe { ty_op_quiet(9, &mut c) };
}

pub(crate) unsafe fn sift_flip7_col_unit_def_shape(unit: *const c_void, col: c_int) -> c_int {
    let mut c = CpgCall::default();
    c.p[0] = unit as *mut c_void;
    c.i[0] = col as i64;
    unsafe { ty_q(15, &mut c) };
    c.i[1] as c_int
}
