use crate::abi::par::{
    AGGREC_DIST_FUSED, AGGREC_DIST_INT, CSiftAggDistRec, SIFT_DIST_CACHE_ENTRY_BYTES, SIFT_DIST_CACHE_SLOTS,
    SiftAggRecPutFn,
};
use crate::abi::pg_leaves::{
    PG_MAX_ALLOC_SIZE, c_try, ereport_err, group_dist_add_dkey, group_dist_count, group_dist_fast,
    group_dist_fused_merge_batch, group_dist_gflat_flush, group_dist_put_slot_prefix, group_dist_tiered_finish,
    group_spill_if_over, mcxt_alloc0, phase_visit, pwt_pg_entry, sift_bytes_init, sift_bytes_put, sift_bytes_reset,
    sift_bytes_room, sift_dist_cache_seen,
};
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::CSiftAggSlot64;
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::fast::CSiftInlineKey16;
use crate::host::{
    group_group_hash, sift_agg_group_scan_sink, sift_agg_key_generic, sift_rs_dist_fill_value, sift_rs_dist_value_head,
    sift_rs_par_dist_lean_aggs,
};
use crate::pipe::pg_exec::{
    CSiftDistinctU64, sift_du64_add, sift_du64_bytes_after, sift_du64_count, sift_du64_create, sift_du64_each,
    sift_du64g_add_batch, sift_du64g_create,
};
use crate::spill::group::SetIndex;
use crate::vexpr::agg_kern::sift_aggk_hash_bytes;
use crate::vexpr::dkey::sift_dkey_i64;
use crate::vexpr::host::{sift_ht_upsert, sift_ht_upsert_wide};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_agg_exec::par::radix_buf::{DistSlotBatch, ParDistBatcher};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_vec::VEC_LEN;
const DIST_OUT_FLUSH_MAX: u64 = 32 << 20;
#[inline]
pub const fn sift_aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}
#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
pub fn sift_agg_par_dist_lean(spec: &CSiftAggSpec) -> bool {
    for k in &*spec.keys {
        if sift_agg_key_generic(spec, k) {
            return false;
        }
    }
    sift_rs_par_dist_lean_aggs(spec)
}
pub fn check_record_size(rlen: usize) -> Result<(), SiftError> {
    if rlen > PG_MAX_ALLOC_SIZE {
        return Err(ereport_err(
            0,
            "a group key or a COUNT(DISTINCT) value is over 1 GB",
            None,
            Some("Group by or count a shorter value."),
        ));
    }
    Ok(())
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParDistOut {
    g: *mut CSiftAggGroup,
    cache: *mut c_void,
    flat: *mut *mut c_void,
    recs: CSiftBytes,
    put: SiftAggRecPutFn,
    put_arg: *mut c_void,
    flush_bytes: u64,
}
#[inline]
fn pref_hash(set: &CAggSet, prefix: &[u8]) -> u64 {
    unsafe {
        let p = prefix.as_ptr();
        let pl = prefix.len() as u32;
        let nl = ptr::read_unaligned(p.cast::<u64>());
        let len = if set.wide {
            (pl - 8) as usize
        } else if set.packed {
            16
        } else {
            8
        };
        group_group_hash(set, crate::guard::opt_slice(p.add(8), len), nl)
    }
}
unsafe extern "C" fn fused_sink(arg: *mut c_void, si: u32, fidx: u32, s: *const CSiftAggSlot64, val: u64, mask: u64) {
    unsafe {
        pwt_pg_entry(|| {
            let o = &mut *arg.cast::<CSiftAggParDistOut>();
            let set = (*o.g).set_ptr(si as usize);
            let fl = AGGREC_DIST_INT | AGGREC_DIST_FUSED;
            let mut pl = 0u32;
            let h = if (*set).nk == 0 {
                sift_aggk_hash1(val)
            } else {
                let g = o.g;
                let g = &mut *g;
                group_dist_put_slot_prefix(g, &*set, None, &(*s).key)?;
                pl = g.dkey.len - 4;
                pref_hash(&*set, opt_slice(g.dkey.buf.add(4), pl as usize))
            };
            let sz = maxalign((sift_rs_dist_value_head(fl, pl) + pl) as usize);
            check_record_size(sz)?;
            let room = c_try(|| sift_bytes_room(&mut o.recs, sz))?;
            let pref = if pl != 0 { (*o.g).dkey.buf.add(4) } else { ptr::null() };
            sift_rs_dist_fill_value(room.as_mut_ptr().cast(), sz as u32, fl, fidx, h, val, mask, pref, pl);
            let (put, pa, buf) = (o.put, o.put_arg, o.recs.buf);
            c_try(|| put(pa, buf, sz as u32))
        });
    }
}
unsafe extern "C" fn row_sink(arg: *mut c_void, si: u32, slot: u32, bytes: *const c_void, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let o = &mut *arg.cast::<CSiftAggParDistOut>();
            let b = bytes.cast::<u8>();
            let h0 = sift_aggk_hash_bytes(bytes, len);
            let cache = sift_pg_base::guard::opt_slice_mut(
                o.cache.cast::<crate::abi::inline::DistCacheEntry>(),
                SIFT_DIST_CACHE_SLOTS,
            );
            if sift_dist_cache_seen(cache, h0, slot, opt_slice(b, len as usize)) {
                return Ok(());
            }
            let (mut pl, mut val) = (0u32, 0i64);
            sift_pg_base::guard::copy_opt(b, (&raw mut pl).cast(), 4);
            sift_pg_base::guard::copy_opt(b.add((len - 8) as usize), (&raw mut val).cast(), 8);
            let sz = maxalign((sift_rs_dist_value_head(AGGREC_DIST_INT, pl) + pl) as usize);
            check_record_size(sz)?;
            let room = c_try(|| sift_bytes_room(&mut o.recs, sz))?;
            let h = pref_hash(&*(*o.g).set_ptr(si as usize), opt_slice(b.add(4), pl as usize));
            sift_rs_dist_fill_value(
                room.as_mut_ptr().cast(),
                sz as u32,
                AGGREC_DIST_INT,
                slot,
                h,
                val as u64,
                0,
                b.add(4),
                pl,
            );
            let (put, pa, buf) = (o.put, o.put_arg, o.recs.buf);
            c_try(|| put(pa, buf, sz as u32))
        });
    }
}
struct PlainSink {
    put: SiftAggRecPutFn,
    arg: *mut c_void,
    slot: u32,
}
fn put_plain(t: &PlainSink, v: u64) {
    unsafe {
        let mut rec = [0u8; size_of::<CSiftAggDistRec>()];
        sift_rs_dist_fill_value(
            rec.as_mut_ptr(),
            rec.len() as u32,
            AGGREC_DIST_INT,
            t.slot,
            sift_aggk_hash1(v),
            v,
            0,
            ptr::null(),
            0,
        );
        (t.put)(t.arg, rec.as_ptr(), rec.len() as u32);
    }
}
fn flush_plain(o: &mut CSiftAggParDistOut, s: &PlainSink) -> Result<(), SiftError> {
    unsafe {
        let setp = o.flat.add(s.slot as usize);
        let set = *setp;
        c_try(|| {
            sift_du64_each(&*set.cast(), |v| put_plain(s, v));
            crate::common::free_owned_handle(set.cast::<CSiftDistinctU64>());
        })?;
        *setp = ptr::null_mut();
    }
    Ok(())
}
unsafe extern "C" fn plain_sink(arg: *mut c_void, _si: u32, slot: u32, bytes: *const c_void, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let o = &mut *arg.cast::<CSiftAggParDistOut>();
            let mut v = 0u64;
            sift_pg_base::guard::copy_opt(bytes.cast::<u8>().add((len - 8) as usize), (&raw mut v).cast(), 8);
            let g = &*o.g;
            if !g.dfused.is_null() && *g.dfused.add(slot as usize) >= 0 {
                let s = PlainSink { put: o.put, arg: o.put_arg, slot };
                return c_try(|| put_plain(&s, v));
            }
            let fp = o.flat.add(slot as usize);
            if (*fp).is_null() {
                let bgt = o.flush_bytes / (g.ndist() as u64);
                *fp = sift_du64_create(McxtRef::from_raw(g.cx.cast()), bgt)?.as_ptr().cast();
            }
            if c_try(|| sift_du64_add(&mut *(*fp).cast(), core::slice::from_ref(&v)))? == 0 {
                let s = PlainSink { put: o.put, arg: o.put_arg, slot };
                flush_plain(o, &s)?;
                c_try(|| put_plain(&s, v))?;
            }
            Ok(())
        });
    }
}
pub fn sift_agg_par_dist_out_new<T>(
    g: &mut CSiftAggGroup,
    share: u64,
    put: SiftAggRecPutFn,
    arg: &mut T,
) -> *mut CSiftAggParDistOut {
    let arg = ptr::from_mut(arg).cast();
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(14);
            let cx = (*g).cx;
            let o_ptr = mcxt_alloc0(&*cx, size_of::<CSiftAggParDistOut>())?.cast::<CSiftAggParDistOut>();
            (*o_ptr).g = g;
            (*o_ptr).put = put;
            (*o_ptr).put_arg = arg;
            (*o_ptr).flush_bytes = (share / 4).min(DIST_OUT_FLUSH_MAX);
            (*o_ptr).recs = sift_bytes_init(&*cx);
            if (*(*g).set_ptr(0)).nk > 0 {
                (*o_ptr).cache = mcxt_alloc0(&*cx, SIFT_DIST_CACHE_SLOTS * SIFT_DIST_CACHE_ENTRY_BYTES)?.cast();
                c_try(|| sift_agg_group_scan_sink(g, row_sink, o_ptr.cast()))?;
            } else {
                (*o_ptr).flat = mcxt_alloc0(&*cx, size_of::<*mut c_void>() * ((*g).ndist() as usize))?.cast();
                c_try(|| sift_agg_group_scan_sink(g, plain_sink, o_ptr.cast()))?;
            }
            (*g).dist_fused_put = Some(fused_sink);
            Ok(o_ptr)
        })
    }
}
pub fn sift_agg_par_dist_load(o: &CSiftAggParDistOut) -> u64 {
    unsafe {
        let mut b = u64::from(o.recs.cap);
        if !o.flat.is_null() {
            for &f in opt_slice(o.flat, (*o.g).ndist().max(0) as usize) {
                if !f.is_null() {
                    b = b.wrapping_add(sift_du64_bytes_after(&*f.cast(), VEC_LEN as u32));
                }
            }
        }
        b
    }
}
pub unsafe fn sift_agg_par_dist_export(o: &mut CSiftAggParDistOut, put: SiftAggRecPutFn, arg: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(15);
            if !o.flat.is_null() {
                for k in 0..((*o.g).ndist() as usize) {
                    if !(*o.flat.add(k)).is_null() {
                        let s = PlainSink { put, arg, slot: k as u32 };
                        flush_plain(o, &s)?;
                    }
                }
            }
            Ok(())
        });
    }
}
/* ---- SiftAggParDist (partition owner consumer) ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParDist {
    g: *mut CSiftAggGroup,
    key: CSiftBytes,
    rs: *mut ParDistBatcher,
}
pub fn sift_agg_par_dist_new(g: &mut CSiftAggGroup) -> *mut CSiftAggParDist {
    unsafe {
        pwt_pg_entry(|| {
            let cx = g.cx;
            let d = &mut *mcxt_alloc0(&*cx, size_of::<CSiftAggParDist>())?.cast::<CSiftAggParDist>();
            d.g = g;
            let (rs, _) = sift_pg_base::pg::mcxt::pg_own_box(
                cx,
                ParDistBatcher::new(g.ndist().max(0) as usize, g.nfused().max(0) as usize),
            )?;
            d.rs = rs;
            d.key = sift_bytes_init(&*cx);
            Ok(ptr::from_mut(d))
        })
    }
}
fn add_gen(d: &mut CSiftAggParDist, sl: u32, prefix: &[u8], v: u64) -> Result<(), SiftError> {
    unsafe {
        let g = d.g;
        let set = (*g).set_ptr(0);
        c_try(|| {
            sift_bytes_reset(&mut d.key);
            if (*set).nk > 0 {
                sift_bytes_put(&mut d.key, &(prefix.len() as u32).to_ne_bytes());
                sift_bytes_put(&mut d.key, prefix);
            }
            sift_dkey_i64(&mut d.key, v as i64);
        })?;
        group_dist_add_dkey(&mut *g, SetIndex::at(0), sl, &raw const d.key)
    }
}
fn grp_gid(set: &mut CAggSet, h: u64, prefix: &[u8]) -> Result<u32, SiftError> {
    unsafe {
        let p = prefix.as_ptr();
        let pl = prefix.len() as u32;
        let nl = ptr::read_unaligned(p.cast::<u64>());
        let mut found = false;
        let slot = if set.wide {
            c_try(|| sift_ht_upsert_wide(&mut set.ht, h, p.add(8).cast(), pl - 8, nl, &raw mut found))?
        } else {
            let mut ik = CSiftInlineKey16::default();
            if set.packed {
                sift_pg_base::guard::copy_opt(p.add(8), (&raw mut ik).cast(), size_of::<CSiftInlineKey16>());
            } else {
                sift_pg_base::guard::copy_opt(p.add(8), (&raw mut ik.u64s[0]).cast(), 8);
                ik.u64s[1] = nl;
            }
            c_try(|| sift_ht_upsert(&raw mut set.ht, h, (&raw const ik).cast(), &raw mut found))?
        };
        Ok((*slot).ext_idx)
    }
}
fn flush_slot_impl(d: &mut CSiftAggParDist, sl32: u32, b: &mut DistSlotBatch) -> Result<(), SiftError> {
    let (sl, n) = (sl32 as usize, b.len() as u32);
    unsafe {
        let g_ptr = d.g;
        let set_ptr = (*g_ptr).set_ptr(0);
        let nk = (*set_ptr).nk;
        let mut done = 0u32;
        let can_fast = if nk == 0 {
            !(!(*set_ptr).dstate.flat_moved.is_null() && *(*set_ptr).dstate.flat_moved.add(sl))
        } else {
            group_dist_fast(&*set_ptr, sl32)
        };
        if can_fast {
            let bgt = (*g_ptr).dist_budget / (((*g_ptr).nsets() as u64) * ((*g_ptr).ndist() as u64));
            let cx = (*g_ptr).cx;
            let ndist = (*g_ptr).ndist() as usize;
            if nk == 0 {
                if (*set_ptr).dstate.flat.is_null() {
                    (*set_ptr).dstate.flat = mcxt_alloc0(&*cx, ndist * size_of::<*mut c_void>())?.cast();
                    (*set_ptr).dstate.flat_moved = mcxt_alloc0(&*cx, ndist)?.cast();
                }
                let fp = (*set_ptr).dstate.flat.add(sl);
                if (*fp).is_null() {
                    *fp = sift_du64_create(McxtRef::from_raw(cx.cast()), bgt)?.as_ptr().cast();
                }
                done = c_try(|| sift_du64_add(&mut *(*fp).cast(), &b.val))?;
            } else {
                if (*set_ptr).dstate.gflat.is_null() {
                    (*set_ptr).dstate.gflat = mcxt_alloc0(&*cx, ndist * size_of::<*mut c_void>())?.cast();
                    (*set_ptr).dstate.tier = mcxt_alloc0(&*cx, ndist * size_of::<u32>())?.cast();
                }
                let gfp = (*set_ptr).dstate.gflat.add(sl);
                if (*gfp).is_null() {
                    *gfp = sift_du64g_create(McxtRef::from_raw(cx.cast()), bgt)?.as_ptr().cast();
                }
                for i in 0..(n as usize) {
                    let off = b.off[i] as usize;
                    b.gid[i] = grp_gid(&mut *set_ptr, b.hash[i], &b.prefix[off..off + b.plen[i] as usize])?;
                }
                done = c_try(|| sift_du64g_add_batch(&mut *(*gfp).cast(), &b.gid[..n as usize], &b.val))?;
                group_spill_if_over(&mut *g_ptr)?;
            }
            if done < n {
                if nk == 0 {
                    let fset = *(*set_ptr).dstate.flat.add(sl);
                    c_try(|| {
                        sift_du64_each(&*fset.cast(), |v| {
                            pwt_pg_entry(|| add_gen(d, sl32, &[], v));
                        });
                        crate::common::free_owned_handle(fset.cast::<CSiftDistinctU64>());
                    })?;
                    *(*set_ptr).dstate.flat.add(sl) = ptr::null_mut();
                    *(*set_ptr).dstate.flat_moved.add(sl) = true;
                } else {
                    group_dist_gflat_flush(&mut *g_ptr, SetIndex::at(0))?;
                }
            }
        }
        for i in (done as usize)..(n as usize) {
            let off = b.off[i] as usize;
            add_gen(d, sl32, &b.prefix[off..off + b.plen[i] as usize], b.val[i])?;
        }
    }
    Ok(())
}
fn flush_fused_impl(
    g: &mut CSiftAggGroup,
    f: u32,
    b: &mut sift_agg_exec::par::radix_buf::FusedSlotBatch,
) -> Result<(), SiftError> {
    let n = b.base.len() as u32;
    unsafe {
        let set = &mut *g.set_ptr(0);
        for i in 0..(n as usize) {
            b.base.gid[i] = if set.nk > 0 {
                let off = b.base.off[i] as usize;
                grp_gid(set, b.base.hash[i], &b.base.prefix[off..off + b.base.plen[i] as usize])?
            } else {
                0
            };
        }
        group_dist_fused_merge_batch(g, SetIndex::at(0), f as i32, b)
    }
}
pub fn sift_agg_par_dist_add(d: &mut CSiftAggParDist, rec: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let g = d.g;
        (&mut *d.rs).add_rec(rec, |sl, b| flush_slot_impl(d, sl, b), |f, b| flush_fused_impl(&mut *g, f, b))
    }
}
pub fn sift_agg_par_dist_flush(d: &mut CSiftAggParDist) -> Result<(), SiftError> {
    unsafe {
        let g = d.g;
        (&mut *d.rs).flush_all(
            (*g).ndist().max(0) as usize,
            |sl, b| flush_slot_impl(d, sl, b),
            |f, b| flush_fused_impl(&mut *g, f, b),
        )
    }
}
pub fn sift_agg_par_dist_count(d: &mut CSiftAggParDist, sl: u32) -> Result<u64, SiftError> {
    unsafe {
        sift_agg_par_dist_flush(d)?;
        let g = &mut *d.g;
        let set = &*g.set_ptr(0);
        if set.nk == 0 && !g.dfused.is_null() && *g.dfused.add(sl as usize) >= 0 {
            let dagg = g.daggs()[sl as usize] as usize;
            let off = *g.off.add(dagg) as usize;
            group_dist_tiered_finish(g, SetIndex::at(0))?;
            let acc = &mut *(*g.set_ptr(0)).plain.byte_add(off);
            let c = acc.v0;
            acc.v0 = 0;
            return Ok(c);
        }
        if set.nk == 0 && !set.dstate.flat.is_null() && !(*set.dstate.flat.add(sl as usize)).is_null() {
            return Ok(sift_du64_count(&*(*set.dstate.flat.add(sl as usize)).cast()));
        }
        group_dist_count(g, sl)
    }
}
pub fn sift_agg_par_dist_reset(d: &mut CSiftAggParDist) {
    unsafe { (*d.rs).reset() };
}
