//! Pure-Rust replacements for `static inline` C header helpers and PG compatibility
//! macros previously declared in `sift_externs.rs` (`agg_pwt_ffi`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_agg_vexpr::group_ops::{
    Acc, AccOp, FoldErr, acc_combine, agg_nan_op_index, classify_acc_op,
};

use crate::agg::exec::abi::agg::{CAggAcc, CSiftHugeBytes};
use crate::agg::exec::abi::spec::{CSiftAggCall, CSiftAggExt, CSiftAggSpec};
use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftSaltedHT, SIFT_HT_NO_EXT};
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes, CSiftRadixShape};
use crate::agg::exec::win::partsort::CSiftAggSource;
use crate::c_host::sift_host_limit_get;
use crate::r3_apv_ffi::group_ffi::nan_mask;

use crate::agg::exec::abi::{
    par::{PWT_TAG_RELABEL, SIFT_DIST_CACHE_SLOTS, SIFT_TSLOT_INLINE},
    win_topn::{CSiftCardStatsView, CSiftColCardStats, CSiftTextSlot},
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::{
        abi::pg_leaves::{
            MemoryContextAlloc, PG_MAX_ALLOC_SIZE, ereport_err, fast, float_overflow_error,
            node_fields, node_tag, p_u64, pg_op, pwt_pg_entry, repalloc, repalloc_huge, u64_p,
        },
        pipe::pg_exec::sift_agg_wide_overflow,
        vexpr::host::sift_ht_init_ex,
    },
    pg::externs::{MemoryContextAllocExtended, pfree, work_mem},
};

use crate::abi::consts::MCXT_ALLOC_HUGE;
use crate::agg::exec::consts::DIST_PHASE_FAST;
use crate::agg::exec::consts::DIST_TIER_MOVED;
use crate::agg::exec::consts::SIFT_AGG_ORD_LEAF;
use crate::agg::exec::consts::SIFT_DIST_CACHE_BYTES;

#[inline]
pub(crate) fn agg_enabled() -> bool {
    crate::agg::exec::abi::misc::sift_enable_agg.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn agg_exact_float() -> bool {
    crate::agg::exec::abi::misc::sift_agg_exact_float.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn sift_f2_granule_rows() -> u32 {
    // SAFETY: `sift_host_limit_get` reads immutable limit override.
    unsafe { sift_host_limit_get(c"f2_granule_rows".as_ptr(), SIFT_GRANULE_ROWS as i64) as u32 }
}

#[inline]
pub(crate) fn sift_mem_fits(budget: usize, held: usize, growth: usize) -> bool {
    held <= budget && growth <= budget - held
}

#[inline]
pub(crate) unsafe fn sift_work_budget() -> u64 {
    // SAFETY: reads PG GUC `work_mem`.
    let wm = unsafe { work_mem };
    (wm.max(1) as u64) * 1024
}

#[inline]
pub(crate) unsafe fn sift_alloc_grow(cap: usize, need: usize, what: *const c_char) -> usize {
    if need > PG_MAX_ALLOC_SIZE {
        // SAFETY: `what` is a valid C string; `pwt_pg_entry` raises PG ERROR cleanly.
        let label = unsafe { CStr::from_ptr(what) }
            .to_str()
            .unwrap_or("allocation");
        let msg = format!(
            "{} needs {} kB, more than one allocation holds ({} kB)",
            label,
            need / 1024,
            PG_MAX_ALLOC_SIZE / 1024
        );
        unsafe {
            pwt_pg_entry::<()>(|| {
                Err(ereport_err(
                    0,
                    &msg,
                    None,
                    Some("Use shorter or fewer key and value columns."),
                ))
            });
        }
    }
    let doubled = if cap > PG_MAX_ALLOC_SIZE / 2 {
        PG_MAX_ALLOC_SIZE
    } else {
        cap * 2
    };
    need.max(doubled).min(PG_MAX_ALLOC_SIZE)
}

#[inline]
pub(crate) fn sift_par_budget_join(b: *mut c_void, gen_v: u32) -> bool {
    fast(20, p_u64(b), 1, u64::from(gen_v)) != 0
}

#[inline]
pub(crate) fn sift_par_budget_leave(b: *mut c_void, gen_v: u32) -> bool {
    fast(20, p_u64(b), 2, u64::from(gen_v)) != 0
}

#[inline]
pub(crate) fn sift_par_budget_close(b: *mut c_void, consumers: u32) -> bool {
    fast(20, p_u64(b), 3, u64::from(consumers)) != 0
}

#[inline]
pub(crate) fn sift_path_disabled(p: *const c_void) -> bool {
    fast(11, p_u64(p), 1, 0) != 0
}

#[inline]
pub(crate) unsafe fn sift_tupdesc_finalize(td: *mut c_void) {
    // SAFETY: runs PG op 13 sub-op 0 via `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let _ = pg_op(13, &[0, p_u64(td)])?;
            Ok(())
        });
    }
}

#[inline]
pub(crate) unsafe fn sift_collate_is_c(collid: u32) -> bool {
    // SAFETY: calls `f2_agg_pg_leaf_a.c`'s `sift_f2e_pg_collate_is_c` under `c_try`.
    unsafe {
        pwt_pg_entry(|| {
            crate::agg::exec::abi::pg_leaves::c_try(|| {
                crate::f2::agg::proj::ctx_key::sift_f2e_pg_collate_is_c(collid)
            })
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_collation_deterministic(collid: u32) -> bool {
    // SAFETY: calls `f2_agg_pg_leaf_a.c`'s `sift_f2e_pg_collation_deterministic` under `host_try`.
    unsafe {
        pwt_pg_entry(|| {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                ok = crate::f2::agg::proj::ctx_key::sift_f2e_pg_collation_deterministic(collid, eb);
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
pub(crate) unsafe fn sift_strip_relabel(mut n: *mut c_void) -> *mut c_void {
    while !n.is_null() && node_tag(n) == PWT_TAG_RELABEL {
        // SAFETY: `node_fields(22, n)` reads `RelabelType.arg`.
        let Ok(f) = node_fields(22, n) else {
            break;
        };
        n = u64_p(f[0]);
    }
    n
}

#[inline]
pub(crate) fn sift_radix_parts(participants: c_int) -> u32 {
    let mut p = 16u32;
    let target = (participants.max(0) as u32).saturating_mul(4);
    while p < target && p < 128 {
        p <<= 1;
    }
    p
}

#[inline]
pub(crate) unsafe fn sift_hbytes_init(b: *mut CSiftHugeBytes, cx: *mut HostMemCtx) {
    // SAFETY: `b` is writable.
    unsafe {
        ptr::write_bytes(b.cast::<u8>(), 0, size_of::<CSiftHugeBytes>());
        (*b).cx = cx.cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_hbytes_free(b: *mut CSiftHugeBytes) {
    // SAFETY: `b` is writable; frees PG allocation if non-null.
    unsafe {
        if !(*b).buf.is_null() {
            pfree((*b).buf.cast());
        }
        ptr::write_bytes(b.cast::<u8>(), 0, size_of::<CSiftHugeBytes>());
    }
}

#[inline]
pub(crate) unsafe fn sift_hbytes_reset(b: *mut CSiftHugeBytes) {
    // SAFETY: `b` is writable.
    unsafe { (*b).len = 0 };
}

#[inline]
pub(crate) unsafe fn sift_hbytes_room(b: *mut CSiftHugeBytes, more: usize) -> *mut u8 {
    // SAFETY: grows `b->buf` with `MCXT_ALLOC_HUGE` to hold `len + more` bytes and returns `&buf[len]`.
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
            let mut ncap = (*b).cap.max(1024);
            while ncap < need {
                ncap = if ncap <= usize::MAX / 2 {
                    ncap * 2
                } else {
                    need
                };
            }
            (*b).cap = ncap;
            (*b).buf = if (*b).buf.is_null() {
                MemoryContextAllocExtended((*b).cx.cast(), (*b).cap, MCXT_ALLOC_HUGE).cast()
            } else {
                repalloc_huge((*b).buf.cast(), (*b).cap).cast()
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
pub(crate) unsafe fn sift_hbytes_put(b: *mut CSiftHugeBytes, p: *const c_void, n: usize) {
    // SAFETY: reserves `n` bytes and copies `p[..n]`.
    unsafe {
        if n > 0 {
            let dst = sift_hbytes_room(b, n);
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, n);
        }
        (*b).len += n;
    }
}

#[inline]
pub(crate) unsafe fn sift_bytes_init(b: *mut CSiftBytes, cx: *mut HostMemCtx) {
    // SAFETY: `b` is writable.
    unsafe {
        ptr::write_bytes(b.cast::<u8>(), 0, size_of::<CSiftBytes>());
        (*b).cx = cx.cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_bytes_reset(b: *mut CSiftBytes) {
    // SAFETY: `b` is writable.
    unsafe { (*b).len = 0 };
}

#[inline]
pub(crate) unsafe fn sift_bytes_room(b: *mut CSiftBytes, more: u32) -> *mut u8 {
    // SAFETY: grows `b->buf` up to `MaxAllocSize`.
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
                MemoryContextAlloc((*b).cx.cast(), cap as usize).cast()
            } else {
                repalloc((*b).buf.cast(), cap as usize).cast()
            };
        }
        (*b).buf.add((*b).len as usize)
    }
}

#[inline]
pub(crate) unsafe fn sift_bytes_put(b: *mut CSiftBytes, p: *const c_void, n: u32) {
    // SAFETY: ensures room and appends `n` bytes.
    unsafe {
        if n > 0 {
            let dst = sift_bytes_room(b, n);
            ptr::copy_nonoverlapping(p.cast::<u8>(), dst, n as usize);
        }
        (*b).len += n;
    }
}

#[inline]
pub(crate) unsafe fn sift_tslot_bytes(ts: *const c_void, len: *mut u32) -> *const c_char {
    // SAFETY: `ts` points to a valid `SiftTextSlot`.
    unsafe {
        let s = &*ts.cast::<CSiftTextSlot>();
        *len = s.v1 as u32;
        if (s.pad & SIFT_TSLOT_INLINE) != 0 {
            (&raw const s.v0).cast::<c_char>()
        } else {
            s.v0 as usize as *const c_char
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
pub(crate) unsafe fn sift_dist_cache_seen(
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
    // SAFETY: `cache` covers `SIFT_DIST_CACHE_SLOTS` entries.
    unsafe {
        let idx = (hash as usize) & (SIFT_DIST_CACHE_SLOTS - 1);
        let e = &mut *cache.cast::<DistCacheEntry>().add(idx);
        let inp = if n == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(bytes.cast::<u8>(), n)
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
pub(crate) unsafe fn sift_rec_table_init(
    ht: *mut CSiftSaltedHT,
    slots: u32,
    sh: *const CSiftRadixShape,
) {
    // SAFETY: `sh` and `ht` are valid; checks invariant and calls `sift_ht_init_ex`.
    unsafe {
        let s = &*sh;
        if !(s.ext_dist_off == SIFT_HT_NO_EXT || (!s.inline_ext && s.flush.is_null())) {
            let _ = pg_op(
                2,
                &[p_u64(
                    c"a group table keeps its count(DISTINCT) sets in an inline state or flushes them as the caller's records".as_ptr(),
                )],
            );
        }
        sift_ht_init_ex(ht, slots, s.wide_key, s.ext_stride, s.ext_dist_off);
        (*ht).inline_ext = s.inline_ext;
    }
}

#[inline]
pub(crate) unsafe fn sift_ht_bytes(ht: *const CSiftSaltedHT) -> usize {
    // SAFETY: `ht` is valid.
    unsafe {
        let h = &*ht;
        (h.capacity as usize) * (size_of::<CSiftAggSlot64>() + 1)
            + (h.ext_cap as usize) * (h.ext_stride as usize)
            + (h.arena_cap as usize)
    }
}

#[inline]
pub(crate) unsafe fn sift_ht_ext(ht: *const CSiftSaltedHT, slot: *const CSiftAggSlot64) -> *mut u8 {
    // SAFETY: `ht` and `slot` are valid.
    unsafe {
        let h = &*ht;
        let s = &*slot;
        if h.inline_ext {
            s.agg_raw.as_ptr().cast_mut()
        } else {
            h.ext_slab
                .add((s.ext_idx as usize) * (h.ext_stride as usize))
        }
    }
}

#[repr(C)]
struct WideKeyHdr {
    len: u32,
    bytes: [u8; 0],
}

#[inline]
pub(crate) unsafe fn sift_ht_wide_key(
    _ht: *const CSiftSaltedHT,
    slot: *const CSiftAggSlot64,
    len: *mut u32,
) -> *const u8 {
    // SAFETY: `slot->key[0]` stores `SiftWideKey *` in wide-key HTs.
    unsafe {
        let r = (*slot).key[0] as usize as *const WideKeyHdr;
        *len = (*r).len;
        (*r).bytes.as_ptr()
    }
}

#[inline]
pub(crate) unsafe fn group_acc_op(a: *const CSiftAggCall) -> u32 {
    // SAFETY: `a` is valid.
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
pub(crate) unsafe fn sift_agg_nan_op(a: *const CSiftAggCall) -> u32 {
    // SAFETY: `a` is valid.
    let c = unsafe { &*a };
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
pub(crate) unsafe fn sift_agg_acc_combine(
    op: u32,
    nan: u32,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
) {
    // SAFETY: `dst` and `src` are valid `CAggAcc` pointers; zero `Drop` locals across overflow raise.
    unsafe {
        let d = &mut *dst;
        let mut dv = acc_from_c(d);
        let sv = acc_from_c(&*src);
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
pub(crate) unsafe fn group_dist_live_bytes(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: delegates to crate-local Rust `group_dist_live_bytes`.
    unsafe { crate::agg::exec::group::dist_tiered::group_dist_live_bytes(g.cast()) }
}

#[inline]
pub(crate) unsafe fn group_dist_valued(g: *const CSiftAggGroup, slot: u32) -> bool {
    // SAFETY: `g` is valid.
    unsafe {
        let w = (slot >> 6) as usize;
        w < ((*g).dvalued_words as usize) && ((*(*g).dvalued.add(w) >> (slot & 63)) & 1) != 0
    }
}

#[inline]
pub(crate) unsafe fn group_dist_fast(set: *const CAggSet, k: u32) -> bool {
    // SAFETY: `set` is valid.
    unsafe {
        let ds = &(*set).dstate;
        ds.phase == DIST_PHASE_FAST
            && (ds.tier.is_null() || *ds.tier.add(k as usize) != DIST_TIER_MOVED)
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_elem_ord_slot(el: *const c_void) -> c_int {
    // SAFETY: `el` points to `CSiftAggXElem`.
    unsafe {
        let e = &*el.cast::<crate::agg::exec::abi::spec::CSiftAggXElem>();
        for c in 0..(e.ncols.max(0) as usize) {
            if e.col_leaf[c] == SIFT_AGG_ORD_LEAF {
                return c as c_int;
            }
        }
        -1
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_part_oid(sp: *const CSiftAggSpec, k: c_int) -> u32 {
    // SAFETY: `sp` is valid.
    unsafe {
        let s = &*sp;
        if s.nparts > 0 {
            *s.part_index.add(k as usize)
        } else {
            s.relid
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_part_is_table(sp: *const CSiftAggSpec, k: c_int) -> bool {
    // SAFETY: `sp` is valid.
    unsafe {
        let s = &*sp;
        if s.nparts > 0 {
            *s.part_is_table.add(k as usize)
        } else {
            s.is_table
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_spec_source_attno(
    sp: *const CSiftAggSpec,
    source: c_int,
    attno: i16,
) -> i16 {
    // SAFETY: `sp` is valid.
    unsafe {
        let s = &*sp;
        if s.nparts > 0 && attno > 0 && i32::from(attno) <= s.part_ncols {
            *s.part_attno
                .add((source as usize) * (s.part_ncols as usize) + (attno as usize) - 1)
        } else {
            attno
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_card_col(
    v: *const CSiftCardStatsView,
    col: u32,
) -> *const CSiftColCardStats {
    // SAFETY: `v` is null-checked before reading.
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
pub(crate) unsafe fn sift_agg_ext_piped(ext: *const c_void) -> bool {
    // SAFETY: `ext` is null-checked before reading.
    unsafe {
        let Some(x) = ext.cast::<CSiftAggExt>().as_ref() else {
            return false;
        };
        x.ndims > 0 || x.series.lo > 0
    }
}

#[inline]
pub(crate) unsafe fn sift_agg_release_src_cx(
    src: *mut *mut CSiftAggSource,
    cx: *mut *mut HostMemCtx,
) {
    // SAFETY: closes non-null source and deletes non-null MemoryContext.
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
            MemoryContextDelete(c.cast());
        }
    }
}
