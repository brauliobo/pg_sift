use crate::am::relation_access::{
    attribute_info, cm_rel_info, sift_cpg_cstr_to_text, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_palloc, sift_cpg_srf_put,
};
use crate::host::types::{BisectSlotC, SiftCBisectC, SiftCBisectSlotsC, SiftLeafClust};
use crate::leaves::{access, values};
use crate::pg_prim::{sift_cpg_f8_datum, sift_cpg_mcxt_create, sift_cpg_mcxt_mem_alloc_rec};
use crate::types::{RETIRE_RING_CUR, SiftCLensC};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM, SIFT_COLT_FLOAT4,
    SIFT_COLT_FLOAT8, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_INTERVAL,
    SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_TIMETZ, SIFT_COLT_UUID,
    SIFT_COLT_VARLENA,
};
use sift_abi::handles::{
    SegHead, SiftCDict, SiftColSegment, SiftColUnit, SiftSegEntry, SiftSegHeaderData,
};
use sift_abi::pg::{NAMEDATALEN, NAMEOID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_col_am::dictcache::DictKey;
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColSel, SiftColValue};
pub unsafe fn sift_flip7_types_values_to_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const SiftColValue,
    cx: *mut HostMemCtx,
) -> usize {
    let (ty, val) = unsafe { ((*def).col_type, &*v) };
    match ty {
        SIFT_COLT_BOOL => return (unsafe { val.v.i } != 0) as usize,
        SIFT_COLT_INT2 => return unsafe { val.v.i } as i16 as usize,
        SIFT_COLT_INT4 | SIFT_COLT_DATE => return unsafe { val.v.i } as i32 as usize,
        SIFT_COLT_FLOAT4 => {
            return sift_pg_base::pg::float4::narrow(unsafe { val.v.f }).to_bits() as usize;
        }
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
            if unsafe { sift_cpg_palloc(cx, asz, true, &mut p, &mut eb) } == SiftStatus::Ok {
                unsafe { ptr::copy_nonoverlapping(val.v.s.cast::<u8>(), p.cast::<u8>(), csz) };
                return p as usize;
            }
            return 0;
        }
        SIFT_COLT_BYTEA | SIFT_COLT_VARLENA => {
            let mut p = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            if unsafe { sift_cpg_palloc(cx, val.len as usize, true, &mut p, &mut eb) }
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
            if unsafe { sift_cpg_palloc(cx, val.len as usize, true, &mut p, &mut eb) }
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
            let mut bc_res: u64 = 0;
            let mut eb = SiftErrBuf::default();
            let _ = unsafe { access::sift_cm_base_type(typid as u64, &mut bc_res, &mut eb) };
            let old = unsafe { sift_cpg_mcxt_switch(cx) };
            let mut res = 0usize;
            if bc_res as u32 != NAMEOID {
                let _ =
                    unsafe { sift_cpg_cstr_to_text(val.v.s, val.len as i32, &mut res, &mut eb) };
            } else {
                let mut p = ptr::null_mut();
                if unsafe { sift_cpg_palloc(cx, NAMEDATALEN, true, &mut p, &mut eb) }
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
    let mut c_res: u64 = 0;
    if unsafe {
        values::sift_cm_types_values_to_datum(
            (def as *mut u8).cast(),
            (v as *mut u8).cast(),
            cx.cast(),
            typlen as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res as usize
    } else {
        0
    }
}
pub unsafe fn sift_flip7_dc_register(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    relcache_cb: unsafe extern "C" fn(),
) -> *mut HostMemCtx {
    let mut c_res = ptr::null_mut();
    if unsafe {
        values::sift_cm_dc_register(
            (oldest as *mut u8).cast(),
            (evict_one as *mut u8).cast(),
            (evict_all as *mut u8).cast(),
            (bytes as *mut u8).cast(),
            (relcache_cb as *mut u8).cast(),
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res.cast()
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_flip7_dc_mem_allocated(cx: *mut HostMemCtx) -> usize {
    unsafe { sift_cpg_mcxt_mem_alloc_rec(cx, true) }
}
pub unsafe fn sift_flip7_dc_pin_register(
    mcxt: *mut HostMemCtx,
    ent_id: u64,
    unpin_cb: unsafe extern "C" fn(u64),
) {
    let _ = unsafe {
        values::sift_cm_dc_pin_register(
            mcxt.cast(),
            ent_id,
            (unpin_cb as *mut u8).cast(),
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    };
}
pub unsafe fn sift_flip7_dc_rel_exists(spc_oid: u32, rel_number: u32) -> bool {
    let mut c_res: bool = false;
    if unsafe {
        values::sift_cm_dc_rel_exists(
            spc_oid as u64,
            rel_number as u64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res
    } else {
        true
    }
}
pub fn sift_flip7_dc_retire_ring_slot() -> u32 {
    ring_index(
        RETIRE_RING_CUR.fetch_add(1, Ordering::Relaxed),
        c"retire_ring",
    ) & 31
}
#[inline]
pub fn ring_index(at: u32, _site: &'static core::ffi::CStr) -> u32 {
    #[cfg(feature = "testing")]
    unsafe {
        unsafe extern "C" {
            static sift_ring_test_start: u32;
            fn sift_ring_test_note(site: *const c_char, at: u32);
        }
        let shifted = at.wrapping_add(sift_ring_test_start);
        sift_ring_test_note(_site.as_ptr(), shifted);
        return shifted;
    }
    #[cfg(not(feature = "testing"))]
    at
}
pub fn memo_slot(next: &mut u32, size: usize, site: &'static core::ffi::CStr) -> usize {
    let at = *next;
    *next = at.wrapping_add(1);
    ring_index(at, site) as usize % size
}
pub unsafe fn sift_flip7_dc_dict_set_built(
    d: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    arg: *mut c_void,
) {
    unsafe { values::sift_cm_dc_dict_set_built(d, (cb as *mut u8).cast(), arg) };
}
unsafe fn dc_alloc_subcx(
    parent: *mut HostMemCtx,
    name: &core::ffi::CStr,
    sz: usize,
    zero: bool,
    cx_out: &mut *mut HostMemCtx,
) -> (*mut HostMemCtx, *mut c_void) {
    *cx_out = ptr::null_mut();
    let mut cx = ptr::null_mut();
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
pub unsafe fn sift_flip7_dc_alloc_bisect(
    seg_mcxt: *mut HostMemCtx,
    cx_out: &mut *mut HostMemCtx,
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
        *cx_out = cx;
    }
    p
}
pub unsafe fn sift_flip7_dc_alloc_bisect_slots(
    seg_mcxt: *mut HostMemCtx,
    slots: u32,
    cx_out: &mut *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        let sz = core::mem::size_of::<SiftCBisectSlotsC>()
            + (slots as usize) * core::mem::size_of::<BisectSlotC>();
        let (cx, p) = dc_alloc_subcx(
            seg_mcxt,
            c"sift cache segment bisection slots",
            sz,
            true,
            cx_out,
        );
        if !p.is_null() {
            (*p.cast::<SiftCBisectSlotsC>()).mask = slots.wrapping_sub(1);
            *cx_out = cx;
        }
        p
    }
}
pub unsafe fn sift_flip7_dc_alloc_lens(
    n: u32,
    counts: *const u32,
    nelems: u32,
    cx_out: &mut *mut HostMemCtx,
    size_out: &mut usize,
) -> *mut c_void {
    *size_out = 0;
    let sz = core::mem::size_of::<SiftCLensC>() + (n as usize) * core::mem::size_of::<u16>();
    let (cx, p) = unsafe {
        dc_alloc_subcx(
            sift_cpg_mcxt_current(),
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
pub unsafe fn sift_flip7_col_emit_cluster_row(
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    index: *mut HostRel,
    col_idx: c_int,
    def: &SiftColDef,
    units: i64,
    lc_p: *const SiftLeafClust,
    scored: bool,
) {
    let mut eb = SiftErrBuf::default();
    let mut v = [0usize; 11];
    let mut nulls = [
        false, false, false, true, true, true, true, true, true, true, true,
    ];
    let d = def;
    let nm: *const c_char = if !d.path.is_null() && unsafe { *d.path } != 0 {
        d.path
    } else {
        let info = unsafe { cm_rel_info(index) };
        let aq = unsafe { attribute_info(info.desc, d.attno) };
        aq.name
    };
    v[0] = col_idx as usize;
    if unsafe { crate::pg_prim::cstr_to_text_z(nm, &mut v[1], &mut eb) } != SiftStatus::Ok {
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
            if unsafe { crate::pg_prim::cstr_to_text_z(lc.verdict, &mut v[9], &mut eb) }
                != SiftStatus::Ok
            {
                return;
            }
        }
    }
    let _ = unsafe { sift_cpg_srf_put(rsi.cast(), v.as_ptr(), nulls.as_ptr(), &mut eb) };
}
pub unsafe fn sift_flip7_shape_range_elem_oid(typid: u32) -> u32 {
    let mut c_res: u64 = 0;
    if unsafe {
        values::sift_cm_shape_range_elem_oid(typid as u64, &mut c_res, &mut SiftErrBuf::default())
            == SiftStatus::Ok
    } {
        c_res as u32
    } else {
        0
    }
}
#[derive(Debug)]
pub struct SiftFlip7ShapeRangeDeserArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub d: usize,
    pub empty: &'a0 mut bool,
    pub lo_inf: &'a1 mut bool,
    pub lo_inc: &'a2 mut bool,
    pub lo_val: &'a3 mut i64,
    pub hi_inf: &'a4 mut bool,
    pub hi_inc: &'a5 mut bool,
    pub hi_val: &'a6 mut i64,
}
pub unsafe fn sift_flip7_shape_range_deser(
    SiftFlip7ShapeRangeDeserArgs {
        d,
        empty,
        lo_inf,
        lo_inc,
        lo_val,
        hi_inf,
        hi_inc,
        hi_val,
    }: SiftFlip7ShapeRangeDeserArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    let mut c_b0: bool = false;
    let mut c_b1: bool = false;
    let mut c_b2: bool = false;
    let mut c_b3: bool = false;
    let mut c_i1: i64 = 0;
    let mut c_i2: i64 = 0;
    let mut c_i3: i64 = 0;
    if unsafe {
        values::sift_cm_shape_range_deser(
            d as u64,
            &mut c_b0,
            &mut c_b1,
            &mut c_b2,
            &mut c_b3,
            &mut c_i3,
            &mut c_i1,
            &mut c_i2,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        *empty = c_b0;
        *lo_inf = c_b1;
        *lo_inc = c_b2;
        *hi_inf = c_b3;
        *hi_inc = c_i3 != 0;
        *lo_val = c_i1;
        *hi_val = c_i2;
        true
    } else {
        false
    }
}
pub unsafe fn sift_flip7_shape_inet_info(
    d: usize,
    is_v4: &mut bool,
    bits: &mut c_int,
    prefix: &mut u64,
) {
    *is_v4 = true;
    *bits = 0;
    *prefix = 0;
    let mut c_b0: bool = false;
    let mut c_i1: i64 = 0;
    let mut c_u1: u64 = 0;
    if unsafe {
        values::sift_cm_shape_inet_info(
            d as u64,
            &mut c_b0,
            &mut c_i1,
            &mut c_u1,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        let a = c_u1.to_ne_bytes();
        let pref = if c_b0 {
            u64::from(u32::from_be_bytes([a[0], a[1], a[2], a[3]]))
        } else {
            u64::from_be_bytes(a) >> 2
        };
        *is_v4 = c_b0;
        *bits = c_i1 as i32;
        *prefix = pref;
    }
}
pub unsafe fn sift_flip7_shape_elem_key(typid: u32, operand: usize) -> i64 {
    let mut c_res: i64 = 0;
    if unsafe {
        values::sift_cm_shape_elem_key(
            typid as u64,
            operand as u64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res
    } else {
        0
    }
}
pub unsafe fn sift_flip7_shape_fmgr_init(op: c_int, mcxt: *mut HostMemCtx) -> *mut c_void {
    let mut c_res = ptr::null_mut();
    if unsafe {
        values::sift_cm_shape_fmgr_init(
            mcxt.cast(),
            op as i64,
            &mut c_res,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    } {
        c_res
    } else {
        ptr::null_mut()
    }
}
pub unsafe fn sift_flip7_shape_decide(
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
    let _ = unsafe {
        values::sift_cm_shape_decide(
            rows.cast(),
            (unit as *mut u8).cast(),
            col as i64,
            unary,
            fn_info,
            operand as u64,
            negate,
            &mut SiftErrBuf::default(),
        ) == SiftStatus::Ok
    };
}
sift_pg_base::pg_extern! {
    pub fn sift_flip7_dc_note_hit(hit: bool);
    pub fn sift_flip7_dc_entry_key(index: *const sift_abi::HostRel, entry: *const SiftSegEntry, col: c_int, unit: u32, out: *mut DictKey);
    pub fn sift_flip7_dc_seg_key(seg: *const SiftColSegment, col: c_int, unit: u32, out: *mut DictKey, seg_mcxt_out: *mut *mut HostMemCtx);
}
sift_pg_base::pg_extern! {
    pub fn sift_flip7_dc_backend_cache_kb() -> c_int;
    pub fn sift_flip7_dc_index_loc(index: *const sift_abi::HostRel, spc: *mut u32, db: *mut u32, rel: *mut u32);
    pub fn sift_flip7_dc_head_matches(hd: *const SegHead, h: *const SiftSegHeaderData) -> bool;
    pub fn sift_flip7_dc_snap_info(snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot, version_out: *mut u32, nsegs_out: *mut c_int);
    pub fn sift_flip7_dc_snap_gen(snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot, idx: c_int) -> u64;
    pub fn sift_flip7_dc_dict_meta(d: *mut SiftCDict, n_out: *mut u32, needs_built_cb: *mut bool);
    pub fn sift_flip7_col_unit_def_shape(unit: *const SiftColUnit, col: c_int) -> c_int;
}
