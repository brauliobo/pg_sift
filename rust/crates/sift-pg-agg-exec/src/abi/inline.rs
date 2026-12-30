use crate::abi::agg::{CAggAcc, CSiftHugeBytes};
use crate::abi::par::{PWT_TAG_RELABEL, SIFT_DIST_CACHE_SLOTS, SIFT_TSLOT_INLINE};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    MemoryContextAlloc, PG_MAX_ALLOC_SIZE, c_try, ereport_err, fast_budget_close, fast_budget_join,
    fast_budget_leave, fast_disabled, float_overflow_error, node_fields, node_tag, pg_realloc,
    pwt_pg_entry, repalloc_huge_try, sift_pwt_finalize, sift_pwt_invariant, u64_p,
};
use crate::abi::spec::{CSiftAggCall, CSiftAggExt, CSiftAggSpec};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT, SIFT_HT_NO_EXT};
use crate::abi::win_topn::{CSiftCardStatsView, CSiftColCardStats, CSiftTextSlot};
use crate::c::sift_host_limit_get;
use crate::consts::{DIST_PHASE_FAST, DIST_TIER_MOVED, SIFT_AGG_ORD_LEAF, SIFT_DIST_CACHE_BYTES};
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes, CSiftRadixShape};
use crate::host::nan_mask;
use crate::pg::externs::{MemoryContextAllocExtended, pfree, work_mem};
use crate::pipe::pg_exec::sift_agg_wide_overflow;
use crate::vexpr::host::sift_ht_init_ex;
use crate::win::partsort::CSiftAggSource;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_agg_vexpr::group::{Acc, AccOp, FoldErr, acc_combine, agg_nan_op_index, classify_acc_op};
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
use sift_pg_base::abi::externs::MemoryContextDelete;
#[inline]
pub fn agg_enabled() -> bool {
    crate::abi::misc::sift_enable_agg.load(Ordering::Relaxed)
}
#[inline]
pub fn agg_exact_float() -> bool {
    crate::abi::misc::sift_agg_exact_float.load(Ordering::Relaxed)
}
#[inline]
pub fn sift_f2_granule_rows() -> u32 {
    unsafe { sift_host_limit_get(c"f2_granule_rows".as_ptr(), SIFT_GRANULE_ROWS as i64) as u32 }
}
#[inline]
pub fn sift_mem_fits(budget: usize, held: usize, growth: usize) -> bool {
    held <= budget && growth <= budget - held
}
#[inline]
pub unsafe fn sift_work_budget() -> u64 {
    let wm = unsafe { work_mem };
    (wm.max(1) as u64) * 1024
}
#[inline]
pub unsafe fn sift_alloc_grow(cap: usize, need: usize, what: *const c_char) -> usize {
    unsafe {
        if need > PG_MAX_ALLOC_SIZE {
            let label = sift_pg_base::guard::opt_cstr(what).unwrap_or("allocation");
            let msg = format!(
                "{} needs {} kB, more than one allocation holds ({} kB)",
                label,
                need / 1024,
                PG_MAX_ALLOC_SIZE / 1024
            );
            pwt_pg_entry::<()>(|| {
                Err(ereport_err(
                    0,
                    &msg,
                    None,
                    Some("Use shorter or fewer key and value columns."),
                ))
            });
        }
        let doubled = if cap > PG_MAX_ALLOC_SIZE / 2 {
            PG_MAX_ALLOC_SIZE
        } else {
            cap * 2
        };
        need.max(doubled).min(PG_MAX_ALLOC_SIZE)
    }
}
#[inline]
pub fn sift_par_budget_join(b: *mut c_void, gen_v: u32) -> bool {
    fast_budget_join(opaque(b), u64::from(gen_v)) != 0
}
#[inline]
pub fn sift_par_budget_leave(b: *mut c_void, gen_v: u32) -> bool {
    fast_budget_leave(opaque(b), u64::from(gen_v)) != 0
}
#[inline]
pub fn sift_par_budget_close(b: *mut c_void, consumers: u32) -> bool {
    fast_budget_close(opaque(b), u64::from(consumers)) != 0
}
#[inline]
pub fn sift_path_disabled(p: *const c_void) -> bool {
    fast_disabled(opaque(p)) != 0
}
#[inline]
pub fn sift_tupdesc_finalize(td: *mut sift_abi::PgTupleDesc) {
    pwt_pg_entry(|| unsafe { c_try(|| sift_pwt_finalize(td)) });
}
#[inline]
pub unsafe fn sift_collate_is_c(collid: u32) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            crate::abi::pg_leaves::c_try(|| {
                crate::shared::externs::sift_f2e_pg_collate_is_c(collid)
            })
        })
    }
}
#[inline]
pub unsafe fn sift_collation_deterministic(collid: u32) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let mut ok = false;
            crate::guard::call_host(|eb| {
                ok = crate::pg::externs::sift_f2e_pg_collation_deterministic(collid, eb);
                let raw = (*eb).status;
                if raw == 0 {
                    sift_abi::SiftStatus::Ok
                } else {
                    sift_abi::SiftStatus::from_u32(raw)
                }
            })?;
            Ok(ok)
        })
    }
}
#[inline]
pub unsafe fn sift_strip_relabel(mut n: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    while !n.is_null() && node_tag(n) == PWT_TAG_RELABEL {
        let Ok(f) = node_fields(22, n.cast()) else {
            break;
        };
        n = u64_p(f[0]);
    }
    n
}
#[inline]
pub fn sift_radix_parts(participants: c_int) -> u32 {
    let target = (participants.max(0) as u32).saturating_mul(4);
    target.max(16).min(128).next_power_of_two()
}
#[inline]
pub unsafe fn sift_hbytes_init(b: *mut CSiftHugeBytes, cx: *mut HostMemCtx) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(b.cast::<u8>(), size_of::<CSiftHugeBytes>()).fill(0);
        (*b).cx = cx;
    }
}
#[inline]
pub unsafe fn sift_hbytes_free(b: *mut CSiftHugeBytes) {
    unsafe {
        if !(*b).buf.is_null() {
            pfree((*b).buf.cast());
        }
        sift_pg_base::guard::opt_slice_mut(b.cast::<u8>(), size_of::<CSiftHugeBytes>()).fill(0);
    }
}
#[inline]
pub fn sift_hbytes_reset(b: &mut CSiftHugeBytes) {
    b.len = 0;
}
#[inline]
pub unsafe fn sift_hbytes_room(b: *mut CSiftHugeBytes, more: usize) -> *mut u8 {
    unsafe {
        let need = (*b).len.wrapping_add(more);
        if need < (*b).len {
            pwt_pg_entry::<()>(|| {
                Err(ereport_err(
                    0,
                    "byte buffer size overflow",
                    None,
                    Some("Use shorter or fewer key and value columns."),
                ))
            });
        }
        if need > (*b).cap {
            let base = (*b).cap.max(1024);
            let ncap = core::iter::successors(Some(base), |&c| {
                Some(if c <= usize::MAX / 2 { c * 2 } else { need })
            })
            .find(|&c| c >= need)
            .unwrap_or(need);
            (*b).cap = ncap;
            (*b).buf = if (*b).buf.is_null() {
                MemoryContextAllocExtended((*b).cx, (*b).cap, MCXT_ALLOC_HUGE).cast()
            } else {
                crate::common::pg_run(ptr::null_mut(), || {
                    repalloc_huge_try((*b).buf.cast(), (*b).cap)
                })
            };
        }
        let at = if (*b).buf.is_null() {
            ptr::null_mut()
        } else {
            (*b).buf.add((*b).len)
        };
        at
    }
}
#[inline]
pub unsafe fn sift_hbytes_put(b: *mut CSiftHugeBytes, p: *const c_void, n: usize) {
    unsafe {
        if n > 0 {
            let dst = sift_hbytes_room(b, n);
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), dst, n);
        }
        (*b).len += n;
    }
}
#[inline]
pub unsafe fn sift_bytes_init(b: *mut CSiftBytes, cx: *mut HostMemCtx) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(b.cast::<u8>(), size_of::<CSiftBytes>()).fill(0);
        (*b).cx = cx;
    }
}
#[inline]
pub fn sift_bytes_reset(b: &mut CSiftBytes) {
    b.len = 0;
}
#[inline]
pub unsafe fn sift_bytes_room(b: *mut CSiftBytes, more: u32) -> *mut u8 {
    unsafe {
        let need = u64::from((*b).len) + u64::from(more);
        if need > u64::from((*b).cap) {
            if need > (PG_MAX_ALLOC_SIZE as u64) {
                let msg = format!("a key of {} bytes is over 1 GB", need);
                pwt_pg_entry::<()>(|| {
                    Err(ereport_err(
                        0,
                        &msg,
                        None,
                        Some("Group by or count a shorter value."),
                    ))
                });
            }
            let cap = (u64::from((*b).cap) * 2)
                .max(need)
                .max(64)
                .min(PG_MAX_ALLOC_SIZE as u64) as u32;
            (*b).cap = cap;
            (*b).buf = if (*b).buf.is_null() {
                MemoryContextAlloc((*b).cx, cap as usize).cast()
            } else {
                crate::common::pg_run(ptr::null_mut(), || {
                    pg_realloc((*b).buf.cast(), cap as usize)
                })
            };
        }
        (*b).buf.add((*b).len as usize)
    }
}
#[inline]
pub unsafe fn sift_bytes_put(b: *mut CSiftBytes, p: *const c_void, n: u32) {
    unsafe {
        if n > 0 {
            let dst = sift_bytes_room(b, n);
            sift_pg_base::guard::copy_opt(p.cast::<u8>(), dst, n as usize);
        }
        (*b).len += n;
    }
}
#[inline]
pub unsafe fn sift_tslot_bytes(ts: *const c_void, len: *mut u32) -> *const c_char {
    unsafe {
        let s = &*ts.cast::<CSiftTextSlot>();
        *len = s.v1 as u32;
        if (s.pad & SIFT_TSLOT_INLINE) != 0 {
            (&raw const s.v0).cast::<c_char>()
        } else {
            crate::abi::pg_leaves::u64_p::<c_char>(s.v0).cast_const()
        }
    }
}
#[repr(C)]
struct DistCacheEntry {
    hash: u64,
    tag: u32,
    len1: u32,
    bytes: [u8; SIFT_DIST_CACHE_BYTES],
}
#[inline]
pub unsafe fn sift_dist_cache_seen(
    cache: *mut c_void,
    hash: u64,
    tag: u32,
    bytes: *const c_void,
    len: u32,
) -> bool {
    let n = len as usize;
    if n > SIFT_DIST_CACHE_BYTES {
        return false;
    }
    unsafe {
        let idx = (hash as usize) & (SIFT_DIST_CACHE_SLOTS - 1);
        let e = &mut *cache.cast::<DistCacheEntry>().add(idx);
        let inp = if n == 0 {
            &[]
        } else {
            crate::guard::opt_slice(bytes.cast::<u8>(), n)
        };
        if e.len1 == len + 1 && e.hash == hash && e.tag == tag && e.bytes[..n] == *inp {
            return true;
        }
        e.hash = hash;
        e.tag = tag;
        e.len1 = len + 1;
        if n != 0 {
            e.bytes[..n].copy_from_slice(inp);
        }
        false
    }
}
#[inline]
pub unsafe fn sift_rec_table_init(ht: *mut CSiftSaltedHT, slots: u32, s: &CSiftRadixShape) {
    unsafe {
        if !(s.ext_dist_off == SIFT_HT_NO_EXT || (!s.inline_ext && s.flush.is_null())) {
            let _ = c_try(|| {
                sift_pwt_invariant(
                    c"a group table keeps its count(DISTINCT) sets in an inline state or flushes them as the caller's records".as_ptr(),
                )
            });
        }
        sift_ht_init_ex(ht, slots, s.wide_key, s.ext_stride, s.ext_dist_off);
        (*ht).inline_ext = s.inline_ext;
    }
}
#[inline]
pub fn sift_ht_bytes(ht: &CSiftSaltedHT) -> usize {
    let h = ht;
    (h.capacity as usize) * (size_of::<CSiftAggSlot64>() + 1)
        + (h.ext_cap as usize) * (h.ext_stride as usize)
        + (h.arena_cap as usize)
}
#[inline]
pub unsafe fn sift_ht_ext(ht: *const CSiftSaltedHT, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe {
        let (h, s) = (&*ht, &*slot);
        if h.inline_ext {
            s.agg_raw.as_ptr().cast_mut()
        } else {
            h.ext_slab
                .add((s.ext_idx as usize) * (h.ext_stride as usize))
        }
    }
}
#[repr(C)]
pub(crate) struct WideKeyHdr {
    pub(crate) len: u32,
    bytes: [u8; 0],
}
#[inline]
pub unsafe fn sift_ht_wide_key(
    _ht: *const CSiftSaltedHT,
    slot: *const CSiftAggSlot64,
    len: *mut u32,
) -> *const u8 {
    unsafe {
        let r = crate::abi::pg_leaves::u64_p::<WideKeyHdr>((*slot).key[0]).cast_const();
        *len = (*r).len;
        (*r).bytes.as_ptr()
    }
}
#[inline]
pub unsafe fn group_acc_op(a: *const CSiftAggCall) -> u32 {
    let c = unsafe { &*a };
    match classify_acc_op(c.kind, c.arg.typid, c.arg.derive, agg_exact_float()) {
        AccOp::None => 0,
        AccOp::Count => 1,
        AccOp::CountPiece => 2,
        AccOp::SumInt => 3,
        AccOp::SumWide => 4,
        AccOp::SumF64 => 5,
        AccOp::SumF64Row => 6,
        AccOp::MinInt => 7,
        AccOp::MaxInt => 8,
        AccOp::MinF64 => 9,
        AccOp::MaxF64 => 10,
        AccOp::ArgMax => 11,
        AccOp::ArgMin => 12,
    }
}
#[inline]
const fn acc_op_from_u32(v: u32) -> AccOp {
    match v {
        1 => AccOp::Count,
        2 => AccOp::CountPiece,
        3 => AccOp::SumInt,
        4 => AccOp::SumWide,
        5 => AccOp::SumF64,
        6 => AccOp::SumF64Row,
        7 => AccOp::MinInt,
        8 => AccOp::MaxInt,
        9 => AccOp::MinF64,
        10 => AccOp::MaxF64,
        11 => AccOp::ArgMax,
        12 => AccOp::ArgMin,
        _ => AccOp::None,
    }
}
#[inline]
pub fn sift_agg_nan_op(c: &CSiftAggCall) -> u32 {
    agg_nan_op_index(c.kind, c.arg.typid) as u32
}
#[inline]
const fn acc_from_c(a: &CAggAcc) -> Acc {
    Acc {
        n: a.n,
        v0: a.v0,
        v1: a.v1,
        aux: a.aux,
    }
}
#[inline]
pub unsafe fn sift_agg_acc_combine(op: u32, nan: u32, d: &mut CAggAcc, src: &CAggAcc) {
    unsafe {
        let mut dv = acc_from_c(d);
        let sv = acc_from_c(src);
        if let Err(e) = acc_combine(acc_op_from_u32(op), nan_mask(nan as usize), &mut dv, &sv) {
            match e {
                FoldErr::FloatOverflow => float_overflow_error(),
                FoldErr::WideOverflow => sift_agg_wide_overflow(),
            }
        }
        d.n = dv.n;
        d.v0 = dv.v0;
        d.v1 = dv.v1;
        d.aux = dv.aux;
    }
}
#[inline]
pub unsafe fn group_dist_live_bytes(g: *const CSiftAggGroup) -> u64 {
    unsafe { crate::group::dist_tiered::group_dist_live_bytes(g.cast()) }
}
#[inline]
pub unsafe fn group_dist_valued(g: *const CSiftAggGroup, slot: u32) -> bool {
    unsafe {
        let w = (slot >> 6) as usize;
        w < ((*g).dvalued_words as usize) && ((*(*g).dvalued.add(w) >> (slot & 63)) & 1) != 0
    }
}
#[inline]
pub unsafe fn group_dist_fast(set: *const CAggSet, k: u32) -> bool {
    unsafe {
        let ds = &(*set).dstate;
        ds.phase == DIST_PHASE_FAST
            && (ds.tier.is_null() || *ds.tier.add(k as usize) != DIST_TIER_MOVED)
    }
}
#[inline]
pub unsafe fn sift_agg_elem_ord_slot(el: *const c_void) -> c_int {
    unsafe {
        let e = &*el.cast::<crate::abi::spec::CSiftAggXElem>();
        for c in 0..(e.ncols.max(0) as usize) {
            if e.col_leaf[c] == SIFT_AGG_ORD_LEAF {
                return c as i32;
            }
        }
        -1
    }
}
#[inline]
pub unsafe fn sift_agg_spec_part_oid(sp: *const CSiftAggSpec, k: c_int) -> u32 {
    unsafe {
        let s = &*sp;
        if s.nparts > 0 && k >= 0 && k < s.nparts && !s.part_index.is_null() {
            *s.part_index.add(k as usize)
        } else {
            s.relid
        }
    }
}
#[inline]
pub unsafe fn sift_agg_spec_part_is_table(sp: *const CSiftAggSpec, k: c_int) -> bool {
    unsafe {
        let s = &*sp;
        if s.nparts > 0 && k >= 0 && k < s.nparts && !s.part_is_table.is_null() {
            *s.part_is_table.add(k as usize)
        } else {
            s.is_table
        }
    }
}
#[inline]
pub unsafe fn sift_agg_spec_source_attno(s: &CSiftAggSpec, source: c_int, attno: i16) -> i16 {
    unsafe {
        if s.nparts > 0
            && source >= 0
            && source < s.nparts
            && attno > 0
            && i32::from(attno) <= s.part_ncols
            && !s.part_attno.is_null()
        {
            *s.part_attno
                .add((source as usize) * (s.part_ncols as usize) + (attno as usize) - 1)
        } else {
            attno
        }
    }
}
#[inline]
pub unsafe fn sift_card_col(v: *const CSiftCardStatsView, col: u32) -> *const CSiftColCardStats {
    unsafe {
        let Some(s) = v.as_ref() else {
            return ptr::null();
        };
        if col >= s.ncols {
            return ptr::null();
        }
        if let Some(ensure_fn) = s.ensure_col {
            ensure_fn(v, col);
        }
        s.cols.add(col as usize)
    }
}
#[inline]
pub unsafe fn sift_agg_ext_piped(ext: *const c_void) -> bool {
    unsafe {
        let Some(x) = ext.cast::<CSiftAggExt>().as_ref() else {
            return false;
        };
        x.ndims > 0 || x.series.lo > 0
    }
}
#[inline]
pub unsafe fn sift_agg_release_src_cx(src: *mut *mut CSiftAggSource, cx: *mut *mut HostMemCtx) {
    unsafe {
        if !(*src).is_null() {
            let s = *src;
            *src = ptr::null_mut();
            if let Some(close_fn) = (*s).close {
                close_fn(s);
            }
        }
        if !(*cx).is_null() {
            let c = *cx;
            *cx = ptr::null_mut();
            MemoryContextDelete(c);
        }
    }
}
