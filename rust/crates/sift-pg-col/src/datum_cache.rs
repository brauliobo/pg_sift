use crate::am::relation_access::{
    attribute_info, cm_rel_info, sift_cpg_cstr_to_text, sift_cpg_mcxt_current, sift_cpg_srf_put,
};
use crate::host::types::{BisectSlotC, SiftCBisectC, SiftCBisectSlotsC, SiftLeafClust};
use crate::leaves::{access, values};
use crate::pg_prim::{sift_cpg_f8_datum, sift_cpg_mcxt_mem_alloc_rec};
use crate::types::{RETIRE_RING_CUR, SiftCLensC};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_BYTEA, SIFT_COLT_DATE, SIFT_COLT_ENUM, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8,
    SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_INTERVAL, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8,
    SIFT_COLT_MONEY, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLT_TIME, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
    SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::handles::{SegHead, SiftCDict, SiftColSegment, SiftColUnit, SiftSegEntry, SiftSegHeaderData};
use sift_abi::pg::{NAMEDATALEN, NAMEOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_col_am::dictcache::DictKey;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, copy_opt, host_out, opt_slice};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColSel, SiftColValue};

pub unsafe fn sift_flip7_types_values_to_datum(
    def: *const SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    v: *const SiftColValue,
    cx: *mut HostMemCtx,
) -> Result<usize, SiftError> {
    // SAFETY: caller guarantees `def`, `v`, and `cx` are valid and `v` matches `def.col_type`.
    unsafe {
        let (ty, val) = ((*def).col_type, &*v);
        let mcxt = McxtRef::from_raw(cx);
        match ty {
            SIFT_COLT_BOOL => return Ok(usize::from(val.v.i != 0)),
            SIFT_COLT_INT2 => return Ok(val.v.i as i16 as usize),
            SIFT_COLT_INT4 | SIFT_COLT_DATE => return Ok(val.v.i as i32 as usize),
            SIFT_COLT_FLOAT4 => return Ok(sift_pg_base::pg::float4::datum(val.v.f)),
            SIFT_COLT_FLOAT8 => return Ok(val.v.f.to_bits() as usize),
            SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ | SIFT_COLT_MONEY | SIFT_COLT_TIME => {
                return Ok(val.v.i as usize);
            }
            SIFT_COLT_ENUM => return Ok(val.v.i as u32 as usize),
            SIFT_COLT_UUID | SIFT_COLT_MACADDR | SIFT_COLT_MACADDR8 | SIFT_COLT_TIMETZ => {
                let asz = match ty {
                    SIFT_COLT_UUID => 16,
                    SIFT_COLT_MACADDR => 6,
                    SIFT_COLT_MACADDR8 => 8,
                    _ => 16,
                };
                let csz = if ty == SIFT_COLT_TIMETZ { 12 } else { asz };
                let dst = mcxt.alloc_zeroed_slice::<u8>(asz)?;
                dst[..csz].copy_from_slice(opt_slice(val.v.s.cast::<u8>(), csz));
                return Ok(dst.as_mut_ptr() as usize);
            }
            SIFT_COLT_BYTEA | SIFT_COLT_VARLENA => {
                let dst = mcxt.alloc_zeroed_slice::<u8>(val.len as usize)?;
                copy_opt(val.v.s.cast::<u8>(), dst.as_mut_ptr(), val.len as usize);
                return Ok(dst.as_mut_ptr() as usize);
            }
            SIFT_COLT_OTHER if !typbyval => {
                let dst = mcxt.alloc_zeroed_slice::<u8>(val.len as usize)?;
                copy_opt(val.v.s.cast::<u8>(), dst.as_mut_ptr(), val.len as usize);
                return Ok(dst.as_mut_ptr() as usize);
            }
            SIFT_COLT_NUMERIC | SIFT_COLT_INTERVAL | SIFT_COLT_OTHER => {}
            _ => {
                let bc_res = host_out(0u64, |o, eb| access::sift_cm_base_type(u64::from(typid), o, eb))?;
                return mcxt.switch(|| {
                    if bc_res as u32 != NAMEOID {
                        return host_out(0usize, |o, eb| sift_cpg_cstr_to_text(val.v.s, val.len as i32, o, eb));
                    }
                    let dst = mcxt.alloc_zeroed_slice::<u8>(NAMEDATALEN)?;
                    let n = (val.len as usize).min(NAMEDATALEN - 1);
                    copy_opt(val.v.s.cast::<u8>(), dst.as_mut_ptr(), n);
                    Ok(dst.as_mut_ptr() as usize)
                });
            }
        }
        host_out(0u64, |o, eb| {
            values::sift_cm_types_values_to_datum(
                def.cast_mut().cast(),
                v.cast_mut().cast(),
                cx.cast(),
                i64::from(typlen),
                o,
                eb,
            )
        })
        .map(|d| d as usize)
    }
}

pub unsafe fn sift_flip7_dc_register(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
    relcache_cb: unsafe extern "C" fn(),
) -> *mut HostMemCtx {
    // SAFETY: caller provides static C-ABI cache callbacks.
    host_out(ptr::null_mut(), |o, eb| unsafe {
        values::sift_cm_dc_register(
            (oldest as *mut u8).cast(),
            (evict_one as *mut u8).cast(),
            (evict_all as *mut u8).cast(),
            (bytes as *mut u8).cast(),
            (relcache_cb as *mut u8).cast(),
            o,
            eb,
        )
    })
    .unwrap_or(ptr::null_mut())
    .cast()
}

pub fn sift_flip7_dc_mem_allocated(cx: McxtRef<'_>) -> usize {
    // SAFETY: the borrow keeps the context live for the measurement.
    unsafe { sift_cpg_mcxt_mem_alloc_rec(cx.as_ptr(), true) }
}

pub unsafe fn sift_flip7_dc_pin_register(mcxt: McxtRef<'_>, ent_id: u64, unpin_cb: unsafe extern "C" fn(u64)) {
    // SAFETY: the callback accepts this entry id when the pin context resets.
    let _ = call_host(|eb| unsafe {
        values::sift_cm_dc_pin_register(mcxt.as_ptr().cast(), ent_id, (unpin_cb as *mut u8).cast(), eb)
    });
}

pub fn sift_flip7_dc_rel_exists(spc_oid: u32, rel_number: u32) -> bool {
    // SAFETY: `spc_oid` and `rel_number` are plain OIDs.
    host_out(true, |o, eb| unsafe { values::sift_cm_dc_rel_exists(u64::from(spc_oid), u64::from(rel_number), o, eb) })
        .unwrap_or(true)
}

pub fn sift_flip7_dc_retire_ring_slot() -> u32 {
    ring_index(RETIRE_RING_CUR.fetch_add(1, Ordering::Relaxed), c"retire_ring") & 31
}

#[inline]
pub fn ring_index(at: u32, _site: &'static CStr) -> u32 {
    #[cfg(feature = "testing")]
    // SAFETY: test-only GUC and instrumentation callback.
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

pub fn memo_slot(next: &mut u32, size: usize, site: &'static CStr) -> usize {
    let at = *next;
    *next = at.wrapping_add(1);
    ring_index(at, site) as usize % size
}

pub unsafe fn sift_flip7_dc_dict_set_built(
    d: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    arg: *mut c_void,
) {
    // SAFETY: caller guarantees `d`, `cb`, and `arg` are valid.
    unsafe { values::sift_cm_dc_dict_set_built(d, (cb as *mut u8).cast(), arg) };
}

struct CacheChunk<'a> {
    context: PgMemCtx<'a>,
    data: ptr::NonNull<c_void>,
}
impl<'a> CacheChunk<'a> {
    fn new(parent: McxtRef<'a>, name: &'static CStr, size: usize, zero: bool) -> Option<Self> {
        let context = PgMemCtx::small(parent, name).ok()?;
        // SAFETY: the new context owns this allocation until publication.
        let data = unsafe { crate::pg_prim::palloc_in_res(context.mcxt().as_ptr(), size, zero) }.ok()?;
        Some(Self { context, data: ptr::NonNull::new(data)? })
    }

    fn publish(self, cx_out: &mut *mut HostMemCtx) -> *mut c_void {
        *cx_out = self.context.into_raw();
        self.data.as_ptr()
    }
}

pub fn sift_flip7_dc_alloc_bisect(seg_mcxt: McxtRef<'_>, cx_out: &mut *mut HostMemCtx) -> *mut c_void {
    *cx_out = ptr::null_mut();
    CacheChunk::new(seg_mcxt, c"sift cache segment bisection", size_of::<SiftCBisectC>(), true)
        .map_or(ptr::null_mut(), |chunk| chunk.publish(cx_out))
}

pub fn sift_flip7_dc_alloc_bisect_slots(
    seg_mcxt: McxtRef<'_>,
    slots: u32,
    cx_out: &mut *mut HostMemCtx,
) -> *mut c_void {
    *cx_out = ptr::null_mut();
    let Some(sz) = (slots as usize)
        .checked_mul(size_of::<BisectSlotC>())
        .and_then(|n| n.checked_add(size_of::<SiftCBisectSlotsC>()))
    else {
        return ptr::null_mut();
    };
    let Some(chunk) = CacheChunk::new(seg_mcxt, c"sift cache segment bisection slots", sz, true) else {
        return ptr::null_mut();
    };
    // SAFETY: the zeroed chunk starts with the slot header.
    unsafe { (*chunk.data.as_ptr().cast::<SiftCBisectSlotsC>()).mask = slots.wrapping_sub(1) };
    chunk.publish(cx_out)
}

pub fn sift_flip7_dc_alloc_lens(
    counts: &[u32],
    nelems: u32,
    cx_out: &mut *mut HostMemCtx,
    size_out: &mut usize,
) -> *mut c_void {
    *cx_out = ptr::null_mut();
    *size_out = 0;
    let sz = size_of::<SiftCLensC>() + counts.len() * size_of::<u16>();
    // SAFETY: the current context stays active until the cache takes over the child.
    let parent = unsafe { McxtRef::from_raw(sift_cpg_mcxt_current()) };
    let Some(chunk) = CacheChunk::new(parent, c"sift cache segment lengths", sz, false) else {
        return ptr::null_mut();
    };
    // SAFETY: the header and its trailing counts occupy the whole private chunk.
    unsafe {
        let l = chunk.data.as_ptr().cast::<SiftCLensC>();
        let kept = l.add(1).cast::<u16>();
        for (i, &count) in counts.iter().enumerate() {
            kept.add(i).write(count as u16);
        }
        l.write(SiftCLensC { nelems, counts: kept });
    }
    *size_out = sz;
    chunk.publish(cx_out)
}

pub unsafe fn sift_flip7_col_emit_cluster_row(
    rsi: *mut sift_pg_sys::pg::ReturnSetInfo,
    index: &HostRel,
    col_idx: c_int,
    def: &SiftColDef,
    units: i64,
    lc_p: *const SiftLeafClust,
    scored: bool,
) {
    let mut v = [0usize; 11];
    let mut nulls = [false, false, false, true, true, true, true, true, true, true, true];
    // SAFETY: `index` is open; caller guarantees `rsi`, `def.path`, and `lc_p` (when `scored`) are valid.
    unsafe {
        let nm = if !def.path.is_null() && *def.path != 0 {
            def.path
        } else {
            attribute_info(cm_rel_info(index.as_ptr()).desc, def.attno).name
        };
        v[0] = col_idx as usize;
        let Ok(nm_txt) = crate::pg_prim::cstr_to_text_z(nm) else { return };
        v[1] = nm_txt;
        v[2] = units as usize;
        if scored {
            let lc = &*lc_p;
            nulls[3] = false;
            v[3] = lc.n as usize;
            if !lc.useful_pct.is_nan() {
                nulls[4] = false;
                v[4] = sift_cpg_f8_datum(lc.useful_pct);
            }
            if lc.has_range {
                (nulls[5], nulls[6], nulls[7], nulls[10]) = (false, false, false, false);
                v[5] = sift_cpg_f8_datum(lc.point);
                v[6] = sift_cpg_f8_datum(lc.range);
                v[7] = sift_cpg_f8_datum(lc.ideal);
                v[10] = lc.depth as usize;
                if lc.has_corr {
                    nulls[8] = false;
                    v[8] = sift_cpg_f8_datum(lc.corr);
                }
                nulls[9] = false;
                let Ok(v_txt) = crate::pg_prim::cstr_to_text_z(lc.verdict) else { return };
                v[9] = v_txt;
            }
        }
        let _ = sift_pg_base::host_result!(sift_cpg_srf_put(rsi.cast(), v.as_ptr(), nulls.as_ptr()));
    }
}

pub fn sift_flip7_shape_range_elem_oid(typid: u32) -> Result<u32, SiftError> {
    // SAFETY: `typid` is a plain OID.
    host_out(0u64, |o, eb| unsafe { values::sift_cm_shape_range_elem_oid(u64::from(typid), o, eb) })
        .map(|oid| oid as u32)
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
    SiftFlip7ShapeRangeDeserArgs { d, empty, lo_inf, lo_inc, lo_val, hi_inf, hi_inc, hi_val }: SiftFlip7ShapeRangeDeserArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let (mut c_b0, mut c_b1, mut c_b2, mut c_b3) = (false, false, false, false);
    let (mut c_i1, mut c_i2, mut c_i3) = (0i64, 0i64, 0i64);
    // SAFETY: caller guarantees `d` is a valid range datum.
    call_host(|eb| unsafe {
        values::sift_cm_shape_range_deser(
            d as u64, &mut c_b0, &mut c_b1, &mut c_b2, &mut c_b3, &mut c_i3, &mut c_i1, &mut c_i2, eb,
        )
    })?;
    (*empty, *lo_inf, *lo_inc, *hi_inf, *hi_inc, *lo_val, *hi_val) = (c_b0, c_b1, c_b2, c_b3, c_i3 != 0, c_i1, c_i2);
    Ok(())
}

pub unsafe fn sift_flip7_shape_inet_info(
    d: usize,
    is_v4: &mut bool,
    bits: &mut c_int,
    prefix: &mut u64,
) -> Result<(), SiftError> {
    let (mut c_b0, mut c_i1, mut c_u1) = (false, 0i64, 0u64);
    // SAFETY: caller guarantees `d` is a valid inet/cidr datum.
    call_host(|eb| unsafe { values::sift_cm_shape_inet_info(d as u64, &mut c_b0, &mut c_i1, &mut c_u1, eb) })?;
    let a = c_u1.to_ne_bytes();
    *is_v4 = c_b0;
    *bits = c_i1 as i32;
    *prefix = if c_b0 { u64::from(u32::from_be_bytes([a[0], a[1], a[2], a[3]])) } else { u64::from_be_bytes(a) >> 2 };
    Ok(())
}

pub unsafe fn sift_flip7_shape_elem_key(typid: u32, operand: usize) -> Result<i64, SiftError> {
    // SAFETY: caller guarantees `operand` is a valid datum for `typid`.
    host_out(0i64, |o, eb| unsafe { values::sift_cm_shape_elem_key(u64::from(typid), operand as u64, o, eb) })
}

pub unsafe fn sift_flip7_shape_fmgr_init(op: c_int, mcxt: *mut HostMemCtx) -> Result<*mut c_void, SiftError> {
    // SAFETY: caller guarantees `mcxt` is a valid `MemoryContext`.
    host_out(ptr::null_mut(), |o, eb| unsafe { values::sift_cm_shape_fmgr_init(mcxt.cast(), i64::from(op), o, eb) })
}

pub unsafe fn sift_flip7_shape_decide(
    unit: *const c_void,
    col: c_int,
    fn_info: *mut c_void,
    operand: usize,
    unary: bool,
    negate: bool,
    rows: *mut SiftColSel,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `rows`, `unit`, `fn_info`, and `operand` are valid.
    unsafe {
        if (*rows).count == 0 {
            return Ok(());
        }
        call_host(|eb| {
            values::sift_cm_shape_decide(
                rows.cast(),
                unit.cast_mut().cast(),
                i64::from(col),
                unary,
                fn_info,
                operand as u64,
                negate,
                eb,
            )
        })
    }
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
