use crate::am::relation_access::{attribute_info, sift_cpg_srf_put};
use crate::host::types::{BisectSlotC, SiftCBisectC, SiftCBisectSlotsC, SiftLeafClust};
use crate::leaves::{access, values};
use crate::pg_prim::sift_cpg_f8_datum;
use crate::types::{RETIRE_RING_CUR, SiftCLensC};
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::{
    SIFT_COLT_BYTEA, SIFT_COLT_INTERVAL, SIFT_COLT_MACADDR, SIFT_COLT_MACADDR8, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER,
    SIFT_COLT_TIMETZ, SIFT_COLT_UUID, SIFT_COLT_VARLENA,
};
use sift_abi::handles::{SegHead, SiftCDict, SiftColSegment, SiftColUnit, SiftSegEntry, SiftSegHeaderData};
use sift_abi::pg::{NAMEDATALEN, NAMEOID};
use sift_abi::{HostMemCtx, HostRel};
use sift_col_am::dictcache::DictKey;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, copy_opt, host_out, opt_slice};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::mcxt::pg_alloc_in;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_core::abi::SiftColDef;
use sift_pg_core::sys::root::col::abi::{SiftColSel, SiftColValue};
use sift_pg_sys::pg::FmgrInfo;

pub fn sift_flip7_types_values_to_datum(
    def: &SiftColDef,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    vals: &[SiftColValue],
    mcxt: McxtRef<'_>,
) -> Result<usize, SiftError> {
    // SAFETY: caller supplies all lanes and live payloads matching `def.col_type`.
    unsafe {
        let (ty, val) = (def.col_type, &vals[0]);
        match ty {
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
                        return crate::pg_prim::text_datum_bytes(opt_slice(val.v.s.cast::<u8>(), val.len as usize));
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
                ptr::from_ref(def),
                vals.as_ptr(),
                mcxt.as_ptr().cast(),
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
    unsafe {
        sift_pg_base::pg::frame::global::result_out(ptr::null_mut(), |out| {
            *out = host_out(ptr::null_mut(), |o, eb| {
                values::sift_cm_dc_register(
                    (oldest as *mut u8).cast(),
                    (evict_one as *mut u8).cast(),
                    (evict_all as *mut u8).cast(),
                    (bytes as *mut u8).cast(),
                    (relcache_cb as *mut u8).cast(),
                    o,
                    eb,
                )
            })?
            .cast();
            Ok(())
        })
    }
}

pub fn sift_flip7_dc_mem_allocated(cx: McxtRef<'_>) -> usize {
    crate::leaves::safe::mcxt_mem_allocated(cx)
}

pub fn sift_flip7_dc_pin_register(
    mcxt: McxtRef<'_>,
    ent_id: u64,
    unpin_cb: unsafe extern "C" fn(u64),
) -> Result<(), sift_host::SiftError> {
    // SAFETY: the callback accepts this entry id when the pin context resets.
    call_host(|eb| unsafe {
        values::sift_cm_dc_pin_register(mcxt.as_ptr().cast(), ent_id, (unpin_cb as *mut u8).cast(), eb)
    })
}

pub fn sift_flip7_dc_rel_exists(spc_oid: u32, rel_number: u32) -> Result<bool, SiftError> {
    crate::leaves::safe::dc_rel_exists(spc_oid, rel_number)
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
    d: &mut SiftCDict,
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void),
    id: u64,
) {
    // SAFETY: the callback reads the identifier as an address without dereferencing it.
    unsafe {
        values::sift_cm_dc_dict_set_built(
            ptr::from_mut(d).cast(),
            (cb as *mut u8).cast(),
            ptr::without_provenance_mut(id as usize),
        )
    };
}

#[derive(Debug)]
pub struct CacheChunk<'a> {
    size: usize,
    context: PgMemCtx<'a>,
    data: ptr::NonNull<c_void>,
}
impl<'a> CacheChunk<'a> {
    fn new(parent: McxtRef<'a>, name: &'static CStr, size: usize, zero: bool) -> Option<Self> {
        let context = sift_pg_base::kept::ok_or_keep_non_oom(PgMemCtx::small(parent, name))?;
        // The new context owns this allocation until publication.
        let data = sift_pg_base::kept::ok_or_keep_non_oom(pg_alloc_in(context.mcxt().as_ptr(), size, zero))?.cast();
        Some(Self { size, context, data: ptr::NonNull::new(data)? })
    }

    /// Transfer the child context and its allocation to the segment or cache.
    pub fn into_raw_parts(self) -> (*mut HostMemCtx, *mut c_void, usize) {
        (self.context.into_raw(), self.data.as_ptr(), self.size)
    }
}

pub fn sift_flip7_dc_alloc_bisect(parent: McxtRef<'_>) -> Option<CacheChunk<'_>> {
    CacheChunk::new(parent, c"sift cache segment bisection", size_of::<SiftCBisectC>(), true)
}

pub fn sift_flip7_dc_alloc_bisect_slots(parent: McxtRef<'_>, slots: u32) -> Option<CacheChunk<'_>> {
    let sz = (slots as usize).checked_mul(size_of::<BisectSlotC>())?.checked_add(size_of::<SiftCBisectSlotsC>())?;
    let chunk = CacheChunk::new(parent, c"sift cache segment bisection slots", sz, true)?;
    // SAFETY: the zeroed chunk starts with the slot header.
    unsafe { (*chunk.data.as_ptr().cast::<SiftCBisectSlotsC>()).mask = slots.wrapping_sub(1) };
    Some(chunk)
}

pub fn sift_flip7_dc_alloc_lens<'a>(parent: McxtRef<'a>, counts: &[u32], nelems: u32) -> Option<CacheChunk<'a>> {
    let sz = size_of::<SiftCLensC>() + counts.len() * size_of::<u16>();
    let chunk = CacheChunk::new(parent, c"sift cache segment lengths", sz, true)?;
    // SAFETY: the header and its trailing counts occupy the whole private chunk.
    unsafe {
        let raw = sift_pg_base::view::counted_mut(chunk.data.as_ptr().cast::<u8>(), sz);
        let (hdr, tail) = raw.split_at_mut(size_of::<SiftCLensC>());
        let kept = sift_pg_base::view::counted_mut(tail.as_mut_ptr().cast::<u16>(), counts.len());
        for (dst, &count) in kept.iter_mut().zip(counts) {
            *dst = count as u16;
        }
        hdr.as_mut_ptr().cast::<SiftCLensC>().write(SiftCLensC { nelems, counts: kept.as_mut_ptr() });
    }
    Some(chunk)
}

pub fn sift_flip7_col_emit_cluster_row(
    rsi: &mut sift_pg_sys::pg::ReturnSetInfo,
    index: &HostRel,
    col_idx: c_int,
    def: &SiftColDef,
    units: i64,
    score: Option<&SiftLeafClust>,
) -> Result<(), SiftError> {
    let mut v = [0usize; 11];
    let mut nulls = [false, false, false, true, true, true, true, true, true, true, true];
    // SAFETY: `index` is open; caller guarantees `rsi`, `def.path`, and the score strings are valid.
    unsafe {
        let nm = if let Some(path) = def.path().filter(|p| !p.is_empty()) {
            path.as_ptr()
        } else {
            attribute_info(crate::am::relation_access::rel_info(index).desc, def.attno).name
        };
        v[0] = col_idx as usize;
        v[1] = crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(nm))?;
        v[2] = units as usize;
        if let Some(lc) = score {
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
                v[9] = crate::pg_prim::text_datum_bytes(sift_pg_base::cstr::cstr_bytes(lc.verdict))?;
            }
        }
        sift_cpg_srf_put(&*ptr::from_mut(rsi), &v, &nulls)
    }
}

pub fn sift_flip7_shape_range_elem_oid(typid: u32) -> Result<u32, SiftError> {
    crate::leaves::safe::shape_range_elem_oid(typid).map(|oid| oid as u32)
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

pub fn sift_flip7_shape_range_deser(
    SiftFlip7ShapeRangeDeserArgs { d, empty, lo_inf, lo_inc, lo_val, hi_inf, hi_inc, hi_val }: SiftFlip7ShapeRangeDeserArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    let (c_b0, c_b1, c_b2, c_b3, c_i3, c_i1, c_i2) = crate::leaves::safe::shape_range_deser(d)?;
    (*empty, *lo_inf, *lo_inc, *hi_inf, *hi_inc, *lo_val, *hi_val) = (c_b0, c_b1, c_b2, c_b3, c_i3 != 0, c_i1, c_i2);
    Ok(())
}

pub fn sift_flip7_shape_inet_info(
    d: usize,
    is_v4: &mut bool,
    bits: &mut c_int,
    prefix: &mut u64,
) -> Result<(), SiftError> {
    let (c_b0, c_i1, c_u1) = crate::leaves::safe::shape_inet_info(d)?;
    let a = c_u1.to_ne_bytes();
    *is_v4 = c_b0;
    *bits = c_i1 as i32;
    *prefix = if c_b0 { u64::from(u32::from_be_bytes([a[0], a[1], a[2], a[3]])) } else { u64::from_be_bytes(a) >> 2 };
    Ok(())
}

pub fn sift_flip7_shape_elem_key(typid: u32, operand: usize) -> Result<i64, SiftError> {
    crate::leaves::safe::shape_elem_key(typid, operand)
}

pub fn sift_flip7_shape_fmgr_init(op: c_int, mcxt: McxtRef<'_>) -> Result<PgRef<'_, FmgrInfo>, SiftError> {
    // SAFETY: fmgr_info_cxt initializes the function in the supplied context.
    unsafe {
        let info = host_out(ptr::null_mut(), |o, eb| {
            values::sift_cm_shape_fmgr_init(mcxt.as_ptr().cast(), i64::from(op), o, eb)
        })?;
        PgRef::from_raw(info.cast()).ok_or_else(|| SiftError::invariant("missing function info"))
    }
}

pub fn sift_flip7_shape_decide(
    unit: &SiftColUnit,
    col: c_int,
    fn_info: PgRef<'_, FmgrInfo>,
    operand: usize,
    unary: bool,
    negate: bool,
    rows: &mut SiftColSel,
) -> Result<(), SiftError> {
    crate::leaves::safe::shape_decide(unit, col, fn_info, operand, unary, negate, rows)
}

sift_pg_base::pg_plain_fns! {
    pub sift_flip7_dc_entry_key(index: &sift_abi::HostRel, entry: &SiftSegEntry, col: c_int, unit: u32, out: &mut DictKey) -> () => {
        let loc = (*index.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_locator;
        let e = &*ptr::from_ref(entry).cast::<crate::host::types::agg::SiftSegEntry>();
        *out = DictKey { spc_oid: loc.spcOid, db_oid: loc.dbOid, rel_number: loc.relNumber, header_blk: e.header_blk, gen_id: e.seg_gen, ndocs: e.ndocs, col, unit };
    };
    pub sift_flip7_dc_snap_gen(snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot, idx: c_int) -> u64 => {
        let (h, e) = (size_of::<sift_pg_base::abi::engine::CSiftDirSnapshot>(), size_of::<crate::host::types::agg::SiftSegEntry>());
        let at = h + (idx as usize) * e;
        (*sift_pg_base::view::slice_i32(snap.cast::<u8>(), (at + e) as i32)[at..].as_ptr().cast::<crate::host::types::agg::SiftSegEntry>()).seg_gen
    };
    pub sift_flip7_dc_dict_meta(d: &SiftCDict, n_out: &mut u32, needs_built_cb: &mut bool) -> () => {
        let d = &*ptr::from_ref(d).cast::<crate::host::types::SiftCDictC>();
        (*n_out, *needs_built_cb) = (d.n, d.slots.is_null() || d.sorted.is_null());
    };
    pub sift_flip7_dc_note_hit(hit: bool) -> () => values::dc_note_hit(hit);
    pub sift_flip7_dc_seg_key(seg: &SiftColSegment, col: c_int, unit: u32, out: &mut DictKey, seg_mcxt_out: &mut *mut HostMemCtx) -> () => {
        let segment = &*ptr::from_ref(seg).cast::<crate::host::types::SiftColSegmentC>();
        let loc = (*segment.index.cast::<sift_pg_sys::pg::RelationData>()).rd_locator;
        *out = DictKey {
            spc_oid: loc.spcOid,
            db_oid: loc.dbOid,
            rel_number: loc.relNumber,
            header_blk: segment.entry.header_blk,
            gen_id: segment.entry.seg_gen,
            ndocs: segment.entry.ndocs,
            col,
            unit,
        };
        *seg_mcxt_out = segment.mcxt;
    };
    pub sift_flip7_dc_backend_cache_kb() -> c_int => values::sift_backend_cache_kb;
    pub sift_flip7_dc_head_matches(hd: &SegHead, h: &SiftSegHeaderData) -> bool => {
        let hd = &*ptr::from_ref(hd).cast::<crate::host::types::SegHeadC>();
        let h_ptr = ptr::from_ref(h).cast::<crate::host::types::SiftSegHeaderDataC>();
        let hdrlen = 132 + ((*h_ptr).nextents as usize) * 8;
        hd.hdrlen == hdrlen && opt_slice(hd.hdr.cast::<u8>(), hd.hdrlen) == opt_slice(h_ptr.cast::<u8>(), hd.hdrlen)
    };
}
