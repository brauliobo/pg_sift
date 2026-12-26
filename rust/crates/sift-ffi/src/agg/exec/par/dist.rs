//! Parallel COUNT(DISTINCT) flat-set producer (`SiftAggParDistOut`) and consumer
//! (`SiftAggParDist`) (replaces Part 2 of `src/host_pg/agg_exec_par_radix.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_agg_exec::par::radix_buf::{DistSlotBatch, ParDistBatcher};
use sift_host::SiftError;
use sift_vec::VEC_LEN;

use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::agg::exec::group::fast::CSiftInlineKey16;
use crate::agg::exec::vexpr::agg_kern::sift_aggk_hash_bytes;
use crate::r3_apv_ffi::group_ffi::group_group_hash;
use crate::r3_apv_ffi::par_radix::{
    sift_rs_dist_fill_value, sift_rs_dist_value_head, sift_rs_par_dist_lean_aggs,
};

use crate::agg::exec::abi::par::{
    AGGREC_DIST_FUSED, AGGREC_DIST_INT, CSiftAggDistRec, SIFT_DIST_CACHE_ENTRY_BYTES,
    SIFT_DIST_CACHE_SLOTS, SiftAggRecPutFn,
};
use crate::{
    agg::exec::{
        abi::pg_leaves::{
            PG_MAX_ALLOC_SIZE, c_try, ereport_err, group_dist_add_dkey, group_dist_count,
            group_dist_fast, group_dist_fused_merge_batch, group_dist_gflat_flush,
            group_dist_put_slot_prefix, group_dist_tiered_finish, group_spill_if_over, mcxt_alloc0,
            mcxt_switch, phase_visit, pwt_pg_entry, sift_bytes_init, sift_bytes_put,
            sift_bytes_reset, sift_bytes_room, sift_dist_cache_seen, sift_rs_own,
        },
        pipe::pg_exec::{
            sift_du64_add, sift_du64_bytes_after, sift_du64_count, sift_du64_create,
            sift_du64_each, sift_du64_free, sift_du64g_add_batch, sift_du64g_create,
        },
        vexpr::{
            dkey::sift_dkey_i64,
            host::{sift_ht_upsert, sift_ht_upsert_wide},
        },
    },
    r3_apv_ffi::core_a::{datum::sift_agg_key_generic, group_node::sift_agg_group_scan_sink},
};

const DIST_OUT_FLUSH_MAX: u64 = 32 << 20;

#[inline]
pub(crate) const fn sift_aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_lean(spec: *const CSiftAggSpec) -> bool {
    // SAFETY: `spec` is valid.
    unsafe {
        for k in 0..((*spec).nkeys as usize) {
            if sift_agg_key_generic(spec, (*spec).key.add(k)) {
                return false;
            }
        }
        sift_rs_par_dist_lean_aggs(spec.cast())
    }
}

pub(crate) fn check_record_size(rlen: usize) -> Result<(), SiftError> {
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_check_record_size(rlen: usize) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| check_record_size(rlen));
    }
}

#[repr(C)]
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
unsafe fn pref_hash(set: *const CAggSet, p: *const u8, pl: u32) -> u64 {
    // SAFETY: `p` has at least 8 bytes (nulls u64 followed by key bytes).
    unsafe {
        let mut nl = 0u64;
        ptr::copy_nonoverlapping(p, (&raw mut nl).cast(), 8);
        group_group_hash(set.cast(), p.add(8).cast(), pl - 8, nl)
    }
}

unsafe extern "C" fn fused_sink(
    arg: *mut c_void,
    si: u32,
    fidx: u32,
    s: *const CSiftAggSlot64,
    val: u64,
    mask: u64,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let o = &mut *arg.cast::<CSiftAggParDistOut>();
            let set = (*o.g).set.add(si as usize);
            let fl = AGGREC_DIST_INT | AGGREC_DIST_FUSED;
            let mut pl = 0u32;
            let h = if (*set).nk == 0 {
                sift_aggk_hash1(val)
            } else {
                let g = o.g;
                group_dist_put_slot_prefix(g, set, &raw mut (*g).dkey, s)?;
                pl = (*g).dkey.len - 4;
                pref_hash(set, (*g).dkey.buf.add(4), pl)
            };
            let sz = maxalign((sift_rs_dist_value_head(fl, pl) + pl) as usize);
            check_record_size(sz)?;
            let room = c_try(|| sift_bytes_room(&raw mut o.recs, sz as u32))?;
            let pref = if pl != 0 {
                (*o.g).dkey.buf.add(4)
            } else {
                ptr::null()
            };
            sift_rs_dist_fill_value(room, sz as u32, fl, fidx, h, val, mask, pref, pl);
            let put = o.put;
            let pa = o.put_arg;
            let buf = o.recs.buf;
            c_try(|| put(pa, buf, sz as u32))
        });
    }
}

unsafe extern "C" fn row_sink(
    arg: *mut c_void,
    si: u32,
    slot: u32,
    bytes: *const c_void,
    len: u32,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let o = &mut *arg.cast::<CSiftAggParDistOut>();
            let b = bytes.cast::<u8>();
            let h0 = sift_aggk_hash_bytes(bytes, len);
            if sift_dist_cache_seen(o.cache, h0, slot, bytes, len) {
                return Ok(());
            }
            let mut pl = 0u32;
            let mut val = 0i64;
            ptr::copy_nonoverlapping(b, (&raw mut pl).cast(), 4);
            ptr::copy_nonoverlapping(b.add((len - 8) as usize), (&raw mut val).cast(), 8);
            let sz = maxalign((sift_rs_dist_value_head(AGGREC_DIST_INT, pl) + pl) as usize);
            check_record_size(sz)?;
            let room = c_try(|| sift_bytes_room(&raw mut o.recs, sz as u32))?;
            let h = pref_hash((*o.g).set.add(si as usize), b.add(4), pl);
            sift_rs_dist_fill_value(
                room,
                sz as u32,
                AGGREC_DIST_INT,
                slot,
                h,
                val as u64,
                0,
                b.add(4),
                pl,
            );
            let put = o.put;
            let pa = o.put_arg;
            let buf = o.recs.buf;
            c_try(|| put(pa, buf, sz as u32))
        });
    }
}

#[repr(C)]
struct PlainSink {
    put: SiftAggRecPutFn,
    arg: *mut c_void,
    slot: u32,
}

unsafe extern "C" fn put_plain_cb(arg: *mut c_void, v: u64) {
    // SAFETY: `arg` points to `PlainSink`; builds fixed-size `CSiftAggDistRec`.
    unsafe {
        let t = &*arg.cast::<PlainSink>();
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

unsafe fn flush_plain(o: *mut CSiftAggParDistOut, s: &mut PlainSink) -> Result<(), SiftError> {
    // SAFETY: drains and frees flat distinct set for `s.slot`.
    unsafe {
        let setp = (*o).flat.add(s.slot as usize);
        let set = *setp;
        c_try(|| {
            sift_du64_each(
                set.cast(),
                put_plain_cb as *const c_void,
                (s as *mut PlainSink).cast(),
            );
            sift_du64_free(set.cast());
        })?;
        *setp = ptr::null_mut();
    }
    Ok(())
}

unsafe extern "C" fn plain_sink(
    arg: *mut c_void,
    _si: u32,
    slot: u32,
    bytes: *const c_void,
    len: u32,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let o = arg.cast::<CSiftAggParDistOut>();
            let mut v = 0u64;
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>().add((len - 8) as usize),
                (&raw mut v).cast(),
                8,
            );
            let g = (*o).g;
            if !(*g).dfused.is_null() && *(*g).dfused.add(slot as usize) >= 0 {
                let mut s = PlainSink {
                    put: (*o).put,
                    arg: (*o).put_arg,
                    slot,
                };
                return c_try(|| put_plain_cb((&raw mut s).cast(), v));
            }
            let fp = (*o).flat.add(slot as usize);
            if (*fp).is_null() {
                let bgt = (*o).flush_bytes / ((*g).ndist as u64);
                let cx = (*g).cx;
                *fp = c_try(|| sift_du64_create(cx.cast(), bgt))?.cast();
            }
            let fset = *fp;
            if c_try(|| sift_du64_add(fset.cast(), &raw const v, 1))? == 0 {
                let mut s = PlainSink {
                    put: (*o).put,
                    arg: (*o).put_arg,
                    slot,
                };
                flush_plain(o, &mut s)?;
                c_try(|| put_plain_cb((&raw mut s).cast(), v))?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_out_new(
    g: *mut CSiftAggGroup,
    share: u64,
    put: SiftAggRecPutFn,
    arg: *mut c_void,
) -> *mut CSiftAggParDistOut {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(14);
            let cx = (*g).cx;
            let o = mcxt_alloc0(cx, size_of::<CSiftAggParDistOut>())?.cast::<CSiftAggParDistOut>();
            (*o).g = g;
            (*o).put = put;
            (*o).put_arg = arg;
            (*o).flush_bytes = (share / 4).min(DIST_OUT_FLUSH_MAX);
            c_try(|| sift_bytes_init(&raw mut (*o).recs, cx))?;
            if (*(*g).set).nk > 0 {
                (*o).cache = mcxt_alloc0(cx, SIFT_DIST_CACHE_SLOTS * SIFT_DIST_CACHE_ENTRY_BYTES)?;
                c_try(|| sift_agg_group_scan_sink(g, row_sink, o.cast()))?;
            } else {
                (*o).flat =
                    mcxt_alloc0(cx, size_of::<*mut c_void>() * ((*g).ndist as usize))?.cast();
                c_try(|| sift_agg_group_scan_sink(g, plain_sink, o.cast()))?;
            }
            (*g).dist_fused_put = Some(fused_sink);
            Ok(o)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_load(o: *const CSiftAggParDistOut) -> u64 {
    // SAFETY: reads `o->recs.cap` and flat distinct sets.
    unsafe {
        let mut b = u64::from((*o).recs.cap);
        if !(*o).flat.is_null() {
            for k in 0..((*(*o).g).ndist as usize) {
                let f = *(*o).flat.add(k);
                if !f.is_null() {
                    b = b.wrapping_add(sift_du64_bytes_after(f.cast(), VEC_LEN as u32));
                }
            }
        }
        b
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_export(
    o: *mut CSiftAggParDistOut,
    put: SiftAggRecPutFn,
    arg: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(15);
            if !(*o).flat.is_null() {
                for k in 0..((*(*o).g).ndist as usize) {
                    if !(*(*o).flat.add(k)).is_null() {
                        let mut s = PlainSink {
                            put,
                            arg,
                            slot: k as u32,
                        };
                        flush_plain(o, &mut s)?;
                    }
                }
            }
            Ok(())
        });
    }
}

/* ---- SiftAggParDist (partition owner consumer) ---- */

#[repr(C)]
pub struct CSiftAggParDist {
    g: *mut CSiftAggGroup,
    key: CSiftBytes,
    rs: *mut ParDistBatcher,
}

unsafe extern "C" fn drop_dist_batcher(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated by `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<ParDistBatcher>()) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_new(g: *mut CSiftAggGroup) -> *mut CSiftAggParDist {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let cx = (*g).cx;
            let d = mcxt_alloc0(cx, size_of::<CSiftAggParDist>())?.cast::<CSiftAggParDist>();
            (*d).g = g;
            let rs = Box::into_raw(Box::new(ParDistBatcher::new(
                (*g).ndist.max(0) as usize,
                (*g).nfused.max(0) as usize,
            )));
            (*d).rs = rs;
            let _ = c_try(|| sift_rs_own(cx, rs.cast(), drop_dist_batcher))?;
            c_try(|| sift_bytes_init(&raw mut (*d).key, cx))?;
            Ok(d)
        })
    }
}

unsafe fn add_gen(
    d: *mut CSiftAggParDist,
    sl: u32,
    p: *const u8,
    pl: u32,
    v: u64,
) -> Result<(), SiftError> {
    // SAFETY: appends `(pl, prefix, v)` to `d.key` and calls `group_dist_add_dkey`.
    unsafe {
        let g = (*d).g;
        let set = (*g).set;
        c_try(|| {
            sift_bytes_reset(&raw mut (*d).key);
            if (*set).nk > 0 {
                sift_bytes_put(&raw mut (*d).key, (&raw const pl).cast(), 4);
                sift_bytes_put(&raw mut (*d).key, p.cast(), pl);
            }
            sift_dkey_i64(&raw mut (*d).key, v as i64);
        })?;
        group_dist_add_dkey(g, set, sl, &raw const (*d).key)
    }
}

#[repr(C)]
struct MvCtx {
    d: *mut CSiftAggParDist,
    sl: u32,
}

unsafe extern "C" fn mv_val_cb(arg: *mut c_void, v: u64) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let t = &*arg.cast::<MvCtx>();
            add_gen(t.d, t.sl, ptr::null(), 0, v)
        });
    }
}

unsafe fn grp_gid(set: *mut CAggSet, h: u64, p: *const u8, pl: u32) -> Result<u32, SiftError> {
    // SAFETY: upserts group key prefix into `set.ht` and returns `ext_idx`.
    unsafe {
        let mut nl = 0u64;
        ptr::copy_nonoverlapping(p, (&raw mut nl).cast(), 8);
        let mut found = false;
        let slot = if (*set).wide {
            c_try(|| {
                sift_ht_upsert_wide(
                    &raw mut (*set).ht,
                    h,
                    p.add(8).cast(),
                    pl - 8,
                    nl,
                    &raw mut found,
                )
            })?
        } else {
            let mut ik = CSiftInlineKey16::default();
            if (*set).packed {
                ptr::copy_nonoverlapping(
                    p.add(8),
                    (&raw mut ik).cast(),
                    size_of::<CSiftInlineKey16>(),
                );
            } else {
                ptr::copy_nonoverlapping(p.add(8), (&raw mut ik.u64s[0]).cast(), 8);
                ik.u64s[1] = nl;
            }
            c_try(|| {
                sift_ht_upsert(
                    &raw mut (*set).ht,
                    h,
                    (&raw const ik).cast(),
                    &raw mut found,
                )
            })?
        };
        Ok((*slot).ext_idx)
    }
}

unsafe fn flush_slot_impl(
    d: *mut CSiftAggParDist,
    sl: usize,
    b: &mut DistSlotBatch,
) -> Result<(), SiftError> {
    let sl32 = sl as u32;
    let n = b.len() as u32;
    // SAFETY: inserts batch into flat/gflat distinct sets or spills to `add_gen`.
    unsafe {
        let g = (*d).g;
        let set = (*g).set;
        let mut done = 0u32;
        let can_fast = if (*set).nk == 0 {
            !(!(*set).dstate.flat_moved.is_null() && *(*set).dstate.flat_moved.add(sl))
        } else {
            group_dist_fast(set, sl32)
        };
        if can_fast {
            let bgt = (*g).dist_budget / (((*g).nsets as u64) * ((*g).ndist as u64));
            if (*set).nk == 0 {
                if (*set).dstate.flat.is_null() {
                    (*set).dstate.flat =
                        mcxt_alloc0((*g).cx, ((*g).ndist as usize) * size_of::<*mut c_void>())?
                            .cast();
                    (*set).dstate.flat_moved = mcxt_alloc0((*g).cx, (*g).ndist as usize)?.cast();
                }
                let fp = (*set).dstate.flat.add(sl);
                if (*fp).is_null() {
                    let cx = (*g).cx;
                    *fp = c_try(|| sift_du64_create(cx.cast(), bgt))?.cast();
                }
                let fset = *fp;
                let vals = b.val.as_ptr();
                done = c_try(|| sift_du64_add(fset.cast(), vals, n))?;
            } else {
                if (*set).dstate.gflat.is_null() {
                    (*set).dstate.gflat =
                        mcxt_alloc0((*g).cx, ((*g).ndist as usize) * size_of::<*mut c_void>())?
                            .cast();
                    (*set).dstate.tier =
                        mcxt_alloc0((*g).cx, ((*g).ndist as usize) * size_of::<u32>())?.cast();
                }
                let gfp = (*set).dstate.gflat.add(sl);
                if (*gfp).is_null() {
                    let cx = (*g).cx;
                    *gfp = c_try(|| sift_du64g_create(cx.cast(), bgt))?.cast();
                }
                for i in 0..(n as usize) {
                    let off = b.off[i] as usize;
                    b.gid[i] = grp_gid(set, b.hash[i], b.prefix.as_ptr().add(off), b.plen[i])?;
                }
                let gf = *gfp;
                let gp = b.gid.as_ptr();
                let vp = b.val.as_ptr();
                done = c_try(|| sift_du64g_add_batch(gf.cast(), gp, vp, n))?;
                group_spill_if_over(g)?;
            }
            if done < n {
                if (*set).nk == 0 {
                    let mut to = MvCtx { d, sl: sl32 };
                    let fset = *(*set).dstate.flat.add(sl);
                    c_try(|| {
                        sift_du64_each(
                            fset.cast(),
                            mv_val_cb as *const c_void,
                            (&raw mut to).cast(),
                        );
                        sift_du64_free(fset.cast());
                    })?;
                    *(*set).dstate.flat.add(sl) = ptr::null_mut();
                    *(*set).dstate.flat_moved.add(sl) = true;
                } else {
                    group_dist_gflat_flush(g, set)?;
                }
            }
        }
        for i in (done as usize)..(n as usize) {
            let off = b.off[i] as usize;
            add_gen(d, sl32, b.prefix.as_ptr().add(off), b.plen[i], b.val[i])?;
        }
    }
    Ok(())
}

unsafe fn flush_fused_impl(
    d: *mut CSiftAggParDist,
    f: usize,
    b: &mut sift_agg_exec::par::radix_buf::FusedSlotBatch,
) -> Result<(), SiftError> {
    let n = b.base.len() as u32;
    // SAFETY: computes group IDs and merges fused distinct batch into `d.g`.
    unsafe {
        let g = (*d).g;
        let set = (*g).set;
        for i in 0..(n as usize) {
            b.base.gid[i] = if (*set).nk > 0 {
                let off = b.base.off[i] as usize;
                grp_gid(
                    set,
                    b.base.hash[i],
                    b.base.prefix.as_ptr().add(off),
                    b.base.plen[i],
                )?
            } else {
                0
            };
        }
        let gp = b.base.gid.as_ptr();
        let vp = b.base.val.as_ptr();
        let mp = b.mask.as_ptr();
        let pp = b.base.prefix.as_ptr();
        let op = b.base.off.as_ptr();
        let plp = b.base.plen.as_ptr();
        group_dist_fused_merge_batch(g, set, f as i32, gp, vp, mp, pp, op, plp, n)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_add(d: *mut CSiftAggParDist, rec: *const u8) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let rlen = u32::from_ne_bytes(*(rec.cast::<[u8; 4]>())) as usize;
            let bytes = slice::from_raw_parts(rec, rlen);
            (&mut *(*d).rs).add_rec(
                bytes,
                |sl, b| flush_slot_impl(d, sl as usize, b),
                |f, b| flush_fused_impl(d, f as usize, b),
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_flush(d: *mut CSiftAggParDist) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let ndist = (*(*d).g).ndist.max(0) as usize;
            (&mut *(*d).rs).flush_all(
                ndist,
                |sl, b| flush_slot_impl(d, sl as usize, b),
                |f, b| flush_fused_impl(d, f as usize, b),
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_count(d: *mut CSiftAggParDist, sl: u32) -> u64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let g = (*d).g;
            let set = (*g).set;
            let ndist = (*g).ndist.max(0) as usize;
            (&mut *(*d).rs).flush_all(
                ndist,
                |slot, b| flush_slot_impl(d, slot as usize, b),
                |f, b| flush_fused_impl(d, f as usize, b),
            )?;
            if (*set).nk == 0 && !(*g).dfused.is_null() && *(*g).dfused.add(sl as usize) >= 0 {
                let dagg = *(*g).dagg.add(sl as usize) as usize;
                let off = *(*g).off.add(dagg) as usize;
                let acc = (*set)
                    .plain
                    .cast::<u8>()
                    .add(off)
                    .cast::<crate::agg::exec::abi::agg::CAggAcc>();
                group_dist_tiered_finish(g, set)?;
                let c = (*acc).v0;
                (*acc).v0 = 0;
                return Ok(c);
            }
            if (*set).nk == 0
                && !(*set).dstate.flat.is_null()
                && !(*(*set).dstate.flat.add(sl as usize)).is_null()
            {
                return Ok(sift_du64_count(
                    (*(*set).dstate.flat.add(sl as usize)).cast(),
                ));
            }
            group_dist_count(g, sl)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_reset(d: *mut CSiftAggParDist) {
    // SAFETY: resets Rust batcher buffers.
    unsafe { (*(*d).rs).reset() };
}

#[allow(dead_code)]
pub(crate) fn _keep_dist_mcxt(_cx: *mut sift_abi::HostMemCtx) {
    let _ = mcxt_switch;
}
