//! Parallel group-fold engine (`ParEnv`, `ParLocal`, `sift_agg_par_engine_make`,
//! `sift_agg_par_local_cap`, `sift_agg_par_local_group`, `sift_agg_par_merge_group`,
//! `sift_agg_par_engine_end`) (replaces `src/host_pg/agg_exec_par_exec_b.c`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec};
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::compact_emit::group_compact_bytes;
use crate::agg::exec::group::dist::{group_dist_dict_load, group_dist_key_hash};
use crate::agg::exec::group::fast::CSiftInlineKey16;
use crate::agg::exec::par::exec_bridges::sift_rs_par_split_batch_half;
use crate::agg::exec::scan::stats::{CSiftAggParWorkerStats, sift_agg_par_fold_stats};
use crate::agg::exec::vexpr::agg_kern::sift_aggk_hash_bytes;
use crate::agg::exec::{
    abi::agg::{CAggAcc, CSiftHugeBytes},
    common::{agg_is_ext, agg_is_gen, agg_is_text_mm},
};
use crate::r3_apv_ffi::group_ffi::group_group_hash;
use crate::r3_apv_ffi::par_coord::{sift_rs_par_ht_growth, sift_rs_par_plain_set_hash};
use crate::r3_core_ffi::memtrack::{sift_mem_release_os, sift_mem_used};

use crate::agg::exec::abi::{
    par::{
        AGGGEN_INIT, AGGGEN_NULL, AGGREC_DIST, CParEnv, CParLocal, CSiftAggRecHdr, CSiftMorsel,
        PG_LOG, SAGG_P_RADIX_UNGROUPED_DIST, SIFT_DIST_CACHE_ENTRY_BYTES, SIFT_DIST_CACHE_SLOTS,
        SIFT_TSLOT_INLINE, SiftAggRecPutFn,
    },
    win_topn::{AGG_GEN_ONE_SORTED_OFF, CAggGen, CSiftTextSlot},
};
use crate::agg::exec::par::dist::{
    check_record_size, sift_agg_par_dist_load, sift_agg_par_dist_out_new, sift_aggk_hash1,
};
use crate::agg::exec::par::exec::sift_agg_par_share;
use crate::agg::exec::par::node::sift_agg_src_par;
use crate::agg::exec::par::units::{sift_agg_par_begin_unit, sift_agg_par_read_unit};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::{
        abi::pg_leaves::{
            c_try, elog_str, ereport_err, group_dist_live_bytes, group_ext_merge,
            group_ext_merge_text, mcxt_alloc, mcxt_alloc0, mcxt_cur, mcxt_switch, my_proc_pid,
            palloc0, phase_visit, pwt_pg_entry, repalloc, sift_agg_acc_combine, sift_agg_nan_op,
            sift_alloc_grow, sift_dist_cache_seen, sift_hbytes_init, sift_hbytes_put,
            sift_hbytes_reset, sift_ht_bytes, sift_mem_fits, sift_tslot_bytes, test_phase_gate,
        },
        generic::exports::{
            agg_gen_bytes, agg_gen_state_put, agg_gen_state_stream, agg_gen_state_take,
        },
    },
    pg::externs::{MemoryContextMemAllocated, pfree},
    r3_apv_ffi::core_a::{
        genkeys::sift_agg_genkeys_bytes,
        group_node::{
            sift_agg_group_free, sift_agg_group_new_within, sift_agg_group_scan_sink,
            sift_agg_group_update,
        },
    },
    sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
};

pub(crate) const SEEN_ENTRY_BYTES: u64 = 64;
pub(crate) const PAR_TAIL_CHUNK: usize = 64 << 20;

#[inline]
pub(crate) const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) fn group_is_gen(a: &CSiftAggCall) -> bool {
    agg_is_gen(a.kind)
}

#[inline]
pub(crate) fn group_is_text_slot(a: &CSiftAggCall) -> bool {
    a.kind == sift_abi::agg::SAGG_STRING_AGG || agg_is_text_mm(a.kind, a.arg.typid)
}

#[inline]
pub(crate) fn group_is_ext(a: &CSiftAggCall) -> bool {
    agg_is_ext(a.kind, a.arg.typid)
}

#[inline]
pub(crate) fn agg_has_record_tail(a: &CSiftAggCall) -> bool {
    group_is_gen(a) || group_is_text_slot(a)
}

#[inline]
pub(crate) fn scan_group_bytes(sp: &CSiftAggSpec) -> u64 {
    (2 * (size_of::<CSiftAggSlot64>() + 1) + (sp.naggs.max(1) as usize) * size_of::<CAggAcc>())
        as u64
}

#[inline]
pub(crate) fn star_preserves_dim(mode: u32) -> bool {
    // SAGG_J_RIGHT_EQUI = 6, SAGG_J_FULL_EQUI = 7, SAGG_J_RANGE_RIGHT = 10, SAGG_J_RIGHT_ANTI = 11
    matches!(mode, 6 | 7 | 10 | 11)
}

pub(crate) struct TailCur {
    pub(crate) j: i32,
    pub(crate) first: bool,
}

unsafe fn gen_is_sorted(g: *const CSiftAggGroup, k: usize) -> bool {
    // SAFETY: reads `g->gen->agg[k]->sorted` at verified offset `AGG_GEN_ONE_SORTED_OFF`.
    unsafe {
        let g_gen = (*g).r#gen.cast::<CAggGen>();
        let one = *(*g_gen).agg.add(k);
        *one.add(AGG_GEN_ONE_SORTED_OFF) != 0
    }
}

pub(crate) unsafe fn tail_build(
    l: *const CParLocal,
    acc: *const CAggAcc,
    out: *mut CAggAcc,
    buf: *mut CSiftHugeBytes,
    tc: &mut TailCur,
) -> Result<bool, SiftError> {
    // SAFETY: serializes variable-length generic/text accumulator tails into `buf`.
    unsafe {
        let sp = &*(*(*l).env).spec;
        let naggs = sp.naggs;
        ptr::write_bytes(out, 0, naggs as usize);
        if tc.first {
            for k in 0..(naggs as usize) {
                let a = &*sp.agg.add(k);
                let ak = &*acc.add(k);
                let gt = group_is_gen(a)
                    && if gen_is_sorted((*l).g, k) {
                        ak.v1 != 0
                    } else {
                        (ak.n & AGGGEN_INIT) != 0 && (ak.n & AGGGEN_NULL) == 0
                    };
                let tslot = &*(ak as *const CAggAcc).cast::<CSiftTextSlot>();
                let tt = group_is_text_slot(a) && ak.n > 0 && (tslot.pad & SIFT_TSLOT_INLINE) == 0;
                if !gt && !tt {
                    *out.add(k) = *ak;
                }
            }
            tc.first = false;
        }
        c_try(|| sift_hbytes_reset(buf))?;
        while tc.j < naggs {
            let j = tc.j as usize;
            let a = &*sp.agg.add(j);
            let aj = &*acc.add(j);
            if group_is_gen(a) {
                if gen_is_sorted((*l).g, j) {
                    if aj.v1 == 0 {
                        tc.j += 1;
                        continue;
                    }
                    let g_gen = (*(*l).g).r#gen;
                    if (*buf).len >= PAR_TAIL_CHUNK
                        || c_try(|| {
                            agg_gen_state_stream(
                                g_gen,
                                tc.j,
                                (&raw const *aj).cast(),
                                out.add(j).cast(),
                                buf.cast(),
                                true,
                            )
                        })?
                    {
                        return Ok(true);
                    }
                } else if (aj.n & AGGGEN_INIT) != 0 && (aj.n & AGGGEN_NULL) == 0 {
                    let prev = (*buf).len;
                    if prev >= PAR_TAIL_CHUNK {
                        return Ok(true);
                    }
                    *out.add(j) = *aj;
                    let g_gen = (*(*l).g).r#gen;
                    c_try(|| agg_gen_state_put(g_gen, tc.j, (&raw const *aj).cast(), buf.cast()))?;
                    if prev > 0 && (*buf).len > PAR_TAIL_CHUNK {
                        (*buf).len = prev;
                        *out.add(j) = CAggAcc::default();
                        return Ok(true);
                    }
                }
            } else if group_is_text_slot(a)
                && aj.n > 0
                && ((*(aj as *const CAggAcc).cast::<CSiftTextSlot>()).pad & SIFT_TSLOT_INLINE) == 0
            {
                let mut len = 0u32;
                let w = sift_tslot_bytes((aj as *const CAggAcc).cast(), &raw mut len);
                if (*buf).len > 0 && (*buf).len + (len as usize) > PAR_TAIL_CHUNK {
                    return Ok(true);
                }
                *out.add(j) = *aj;
                c_try(|| sift_hbytes_put(buf, w.cast(), len as usize))?;
            }
            tc.j += 1;
        }
    }
    Ok(false)
}

pub(crate) unsafe fn combine_accs(
    l: *mut CParLocal,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    mut tail: *const c_char,
) -> Result<(), SiftError> {
    // SAFETY: merges all `naggs` accumulators from `src` + `tail` into `dst`.
    unsafe {
        let e = (*l).env;
        let sp = &*(*e).spec;
        let g = (*l).g;
        for j in 0..(sp.naggs as usize) {
            let a = sp.agg.add(j);
            let dj = dst.add(j);
            let sj = src.add(j);
            if group_is_gen(&*a) {
                let g_gen = (*g).r#gen;
                tail = c_try(|| agg_gen_state_take(g_gen, j as i32, dj.cast(), sj.cast(), tail))?;
            } else if group_is_text_slot(&*a) {
                let ts = &*sj.cast::<CSiftTextSlot>();
                let inl = (ts.pad & SIFT_TSLOT_INLINE) != 0;
                if ts.n > 0 {
                    let bytes = if inl {
                        (&raw const ts.v0).cast::<c_char>()
                    } else {
                        tail
                    };
                    group_ext_merge_text(g, a, dj, sj, bytes)?;
                    if !inl {
                        tail = tail.add(ts.v1 as usize);
                    }
                }
            } else if group_is_ext(&*a) {
                group_ext_merge(g, a, dj, sj)?;
            } else {
                let op = *(*e).op.add(j);
                let nan = sift_agg_nan_op(a);
                c_try(|| sift_agg_acc_combine(op, nan, dj, sj))?;
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn rec_room(l: *mut CParLocal, len: usize) -> Result<*mut u8, SiftError> {
    // SAFETY: grows `l->rec` buffer in `l->cx`.
    unsafe {
        if len > (*l).rec_cap {
            let cur_cap = (*l).rec_cap;
            let nc = c_try(|| {
                sift_alloc_grow(cur_cap, len, c"a record of a parallel aggregate".as_ptr())
            })?;
            let old_p = (*l).rec;
            let cx = (*l).cx;
            (*l).rec = if !old_p.is_null() {
                c_try(|| repalloc(old_p.cast(), nc))?.cast()
            } else {
                mcxt_alloc(cx, nc)?.cast()
            };
            (*l).rec_cap = nc;
        }
        Ok((*l).rec)
    }
}

unsafe extern "C" fn dist_flush_put_cb(arg: *mut c_void, rec: *const u8, len: u32) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = arg.cast::<CParLocal>();
            let e = (*l).env;
            let old = mcxt_switch((*e).cx);
            let put = (*e).dist_put.unwrap_or_else(|| unreachable!());
            let rarg = (*e).relief_arg;
            let res = c_try(|| put(rarg, rec, len));
            mcxt_switch(old);
            res
        });
    }
}

pub(crate) unsafe extern "C" fn park_dist_cb(
    arg: *mut c_void,
    si: u32,
    slot: u32,
    bytes: *const c_void,
    len: u32,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = arg.cast::<CParLocal>();
            let id = (si << 16) | slot;
            let set = (*(*l).g).set.add(si as usize);
            let h0 = sift_aggk_hash_bytes(bytes, len);
            if sift_dist_cache_seen((*l).seen, h0, id, bytes, len) {
                return Ok(());
            }
            let h = if (*set).nk == 0 {
                if u32::from((*(*(*l).env).hdr).strategy) == SAGG_P_RADIX_UNGROUPED_DIST {
                    sift_aggk_hash1(h0)
                } else {
                    sift_rs_par_plain_set_hash(si)
                }
            } else if !(*(*l).g).gkeys.is_null() {
                group_dist_key_hash(bytes.cast())
            } else {
                let mut pl = 0u32;
                let mut nl = 0u64;
                let b = bytes.cast::<u8>();
                ptr::copy_nonoverlapping(b, (&raw mut pl).cast(), 4);
                ptr::copy_nonoverlapping(b.add(4), (&raw mut nl).cast(), 8);
                group_group_hash(set.cast(), b.add(12).cast(), pl - 8, nl)
            };
            let sz = maxalign(size_of::<CSiftAggRecHdr>() + (len as usize));
            check_record_size(sz)?;
            let mut hd = CSiftAggRecHdr {
                len: sz as u32,
                set_idx: si as u16,
                flags: AGGREC_DIST,
                hash64: h,
                key: CSiftInlineKey16::default(),
            };
            hd.key.u64s[0] = u64::from(slot);
            hd.key.u64s[1] = u64::from(len);
            let rec = rec_room(l, sz)?;
            ptr::copy_nonoverlapping(
                (&raw const hd).cast::<u8>(),
                rec,
                size_of::<CSiftAggRecHdr>(),
            );
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>(),
                rec.add(size_of::<CSiftAggRecHdr>()),
                len as usize,
            );
            let tail_off = size_of::<CSiftAggRecHdr>() + (len as usize);
            if sz > tail_off {
                ptr::write_bytes(rec.add(tail_off), 0, sz - tail_off);
            }
            let e = (*l).env;
            let old = mcxt_switch((*e).cx);
            let put = (*e).dist_put.unwrap_or_else(|| unreachable!());
            let rarg = (*e).relief_arg;
            let res = c_try(|| put(rarg, rec, sz as u32));
            mcxt_switch(old);
            res
        });
    }
}

unsafe fn batch_growth(g: *const CSiftAggGroup, rows: u32) -> u64 {
    phase_visit(0);
    // SAFETY: reads `g->set[i].ht` dimensions.
    unsafe {
        let mut gr = 0u64;
        for i in 0..((*g).nsets as usize) {
            let set = &*(*g).set.add(i);
            if set.nk == 0 || ((*g).fold >= 0 && !(*g).fold_off && (i as i32) != (*g).fold) {
                continue;
            }
            let ht = &set.ht;
            gr += sift_rs_par_ht_growth(
                ht.count,
                ht.capacity,
                ht.grow_at,
                ht.inline_ext,
                ht.ext_cap,
                ht.ext_stride,
                rows,
            );
        }
        gr
    }
}

unsafe fn batch_to_local_inner(
    e: *mut CParEnv,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    phase_visit(1);
    // SAFETY: checks memory fit, triggers relief / binary-split batch if needed, updates group.
    unsafe {
        let l = (*e).cur;
        let g = (*l).g;
        (*l).growth = batch_growth(g, u32::from((*bs).n_active));
        if (*l).growth != 0
            && (*e).relief.is_some()
            && !sift_mem_fits(
                sift_agg_par_local_cap(e.cast(), (*g).budget) as usize,
                sift_mem_used((&raw mut (*g).mt).cast()),
                batch_growth(g, 1) as usize,
            )
        {
            let relief = (*e).relief.unwrap_or_else(|| unreachable!());
            let rarg = (*e).relief_arg;
            c_try(|| relief(rarg))?;
            (*l).growth = 0;
            let held = sift_mem_used((&raw mut (*g).mt).cast());
            let gr = batch_growth(g, u32::from((*bs).n_active));
            if !sift_mem_fits((*g).budget as usize, held, gr as usize) {
                if (*bs).n_active <= 1 {
                    let det = format!(
                        "The group holds {} bytes and needs {} more within {} bytes.",
                        held,
                        gr,
                        (*g).budget
                    );
                    return Err(ereport_err(
                        0,
                        "one aggregate row exceeds its share of work_mem",
                        Some(&det),
                        None,
                    ));
                }
                let mut sa: CSiftBatchSel = core::mem::zeroed();
                let mut sb: CSiftBatchSel = core::mem::zeroed();
                sa.n_raw = (*bs).n_raw;
                sb.n_raw = (*bs).n_raw;
                sift_rs_par_split_batch_half(
                    (*bs).n_raw,
                    (*bs).n_active,
                    (*bs).mask.as_ptr(),
                    sa.mask.as_mut_ptr(),
                    sb.mask.as_mut_ptr(),
                    &raw mut sa.n_active,
                    &raw mut sb.n_active,
                );
                if sa.n_active != 0 {
                    batch_to_local_inner(e, &raw const sa, kv, av)?;
                }
                if sb.n_active != 0 {
                    batch_to_local_inner(e, &raw const sb, kv, av)?;
                }
                return Ok(());
            }
        }
        (*l).growth = 0;
        c_try(|| sift_agg_group_update(g, bs, kv.cast(), av.cast()))?;
        if let Some(relief) = (*e).relief {
            let rarg = (*e).relief_arg;
            c_try(|| relief(rarg))?;
        }
    }
    Ok(())
}

unsafe extern "C" fn batch_to_local_cb(
    arg: *mut c_void,
    bs: *const CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| batch_to_local_inner(arg.cast(), bs, kv, av));
    }
}

unsafe fn open_scan(e: *mut CParEnv, ch: u32) -> Result<*mut c_void, SiftError> {
    // SAFETY: opens parallel scan source `ch` inside `e->scan_cx`.
    unsafe {
        let src = (*e).sources.add(ch as usize);
        let ops = sift_agg_src_par(src);
        let begin_fn = (*ops).begin.unwrap_or_else(|| unreachable!());
        let old = mcxt_switch((*e).scan_cx);
        let res = (|| -> Result<*mut c_void, SiftError> {
            let sc = c_try(|| {
                begin_fn(
                    (*src).spec,
                    (*src).heap,
                    (*src).index,
                    (*src).keys,
                    (*src).nkeys,
                    (*src).quals,
                    (*e).snap,
                    &raw mut (*e).stats,
                    (*e).star,
                    ptr::null_mut(),
                    Some(batch_to_local_cb),
                    e.cast(),
                )
            })?;
            *(*e).scan.add(ch as usize) = sc;
            let hdr = (*e).hdr;
            let rdr = (*e).reader;
            c_try(|| sift_agg_par_begin_unit(hdr, rdr.cast(), ops, sc, ch))?;
            Ok(sc)
        })();
        mcxt_switch(old);
        let sc = res?;
        (*e).scan_bytes = MemoryContextMemAllocated(((*e).scan_cx).cast(), true);
        (*e).direct_bytes = MemoryContextMemAllocated(((*e).cx).cast(), false);
        Ok(sc)
    }
}

pub(crate) unsafe fn scan_into_inner(l: *mut CParLocal) -> Result<(), SiftError> {
    phase_visit(2);
    // SAFETY: configures distinct sink for `l` on first scan call.
    unsafe {
        let e = (*l).env;
        if !(*l).scanning {
            let old = mcxt_switch((*l).cx);
            (*l).scanning = true;
            let res = if (*e).lean {
                let g = (*l).g;
                let share = sift_agg_par_share((*e).hdr);
                c_try(|| sift_agg_par_dist_out_new(g, share, dist_flush_put_cb, l.cast()))
                    .map(|p| (*l).dist_out = p.cast())
            } else {
                let r = if (*(*l).g).ndist > 0 {
                    palloc0(SIFT_DIST_CACHE_SLOTS * SIFT_DIST_CACHE_ENTRY_BYTES)
                        .map(|p| (*l).seen = p)
                } else {
                    Ok(())
                };
                r.and_then(|()| {
                    let g = (*l).g;
                    c_try(|| sift_agg_group_scan_sink(g, park_dist_cb, l.cast()))
                })
            };
            mcxt_switch(old);
            res?;
        }
        (*e).cur = l;
    }
    Ok(())
}

unsafe fn local_make(
    e: *mut CParEnv,
    sp: *const CSiftAggSpec,
    whole: bool,
    scan: bool,
) -> Result<*mut CParLocal, SiftError> {
    // SAFETY: allocates `CParLocal` and its `SiftAggGroup` inside `e->cx`.
    unsafe {
        let l = mcxt_alloc0((*e).cx, size_of::<CParLocal>())?.cast::<CParLocal>();
        let old = mcxt_cur();
        let bgt = sift_agg_par_share((*e).hdr);
        (*l).env = e;
        let lcx = c_try(|| {
            sift_mem_allocset_exact_create(((*e).cx).cast(), c"sift agg parallel state".as_ptr())
        })?;
        (*l).cx = lcx.cast();
        let g = c_try(|| sift_agg_group_new_within(sp, lcx, (*e).desc, bgt))?;
        (*l).g = g;
        (*g).mt.parent = &raw mut (*e).owner;
        mcxt_switch(lcx.cast());
        let init_res = (|| -> Result<(), SiftError> {
            if !(*g).gkeys.is_null() {
                c_try(|| sift_hbytes_init(&raw mut (*l).keys, lcx.cast()))?;
            }
            c_try(|| sift_hbytes_init(&raw mut (*l).tail, lcx.cast()))
        })();
        mcxt_switch(old);
        init_res?;
        if !whole {
            for s in 0..((*g).nsets as usize) {
                (*(*g).set.add(s)).plain_row = false;
            }
        }
        if test_phase_gate() != 0 {
            let owner_str = if whole {
                "whole"
            } else if scan {
                "scan"
            } else {
                "merge"
            };
            let parent_str = if !(*g).mt.parent.is_null() {
                CStr::from_ptr((*(*g).mt.parent).name)
                    .to_str()
                    .unwrap_or("none")
            } else {
                "none"
            };
            elog_str(
                PG_LOG,
                &format!(
                    "ADMIT {} {} make seg={} owner={} parent={} request={} grant={} class={} live={} direct={}",
                    test_phase_gate(),
                    my_proc_pid(),
                    (*(*e).hdr).seg_handle,
                    owner_str,
                    parent_str,
                    bgt,
                    (*g).mt.budget,
                    (*g).mt.cls,
                    MemoryContextMemAllocated(lcx.cast(), true),
                    MemoryContextMemAllocated(((*e).cx).cast(), false)
                ),
            )?;
        }
        (*e).direct_bytes = MemoryContextMemAllocated(((*e).cx).cast(), false);
        Ok(l)
    }
}

pub(crate) unsafe extern "C" fn par_lnew(env: *mut c_void, whole: bool) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let e = env.cast::<CParEnv>();
            let sp = if whole {
                (*e).spec
            } else {
                &raw const (*e).part_spec
            };
            local_make(e, sp, whole, false).map(|p| p.cast())
        })
    }
}

pub(crate) unsafe extern "C" fn par_snew(env: *mut c_void) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let e = env.cast::<CParEnv>();
            local_make(e, &raw const (*e).scan_spec, false, true).map(|p| p.cast())
        })
    }
}

pub(crate) unsafe extern "C" fn par_lfree(loc: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let pk = MemoryContextMemAllocated(((*l).cx).cast(), true);
            let g = (*l).g;
            let cx = (*l).cx;
            c_try(|| {
                sift_agg_group_free(g);
                MemoryContextDelete(cx.cast());
            })?;
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} free seg={} bytes={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*(*(*l).env).hdr).seg_handle,
                        pk
                    ),
                )?;
            }
            c_try(|| pfree(l.cast()))?;
            sift_mem_release_os(pk);
            Ok(())
        });
    }
}

pub(crate) unsafe extern "C" fn par_shook(
    env: *mut c_void,
    f: Option<unsafe extern "C" fn(*mut c_void)>,
    put: Option<SiftAggRecPutFn>,
    arg: *mut c_void,
) {
    // SAFETY: `env` is valid `CParEnv`.
    unsafe {
        let e = env.cast::<CParEnv>();
        (*e).relief = f;
        (*e).dist_put = put;
        (*e).relief_arg = arg;
    }
}

pub(crate) unsafe extern "C" fn par_sunmatched(loc: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let e = (*l).env;
            let sc = if !(*(*e).scan).is_null() {
                *(*e).scan
            } else {
                open_scan(e, 0)?
            };
            scan_into_inner(l)?;
            let unm = (*sift_agg_src_par((*e).sources))
                .unmatched
                .unwrap_or_else(|| unreachable!());
            c_try(|| unm(sc))
        });
    }
}

pub(crate) unsafe extern "C" fn par_smorsel(
    loc: *mut c_void,
    m: *const CSiftMorsel,
    st: *mut CSiftAggParWorkerStats,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(3);
            let l = loc.cast::<CParLocal>();
            let e = (*l).env;
            let mut rng = *m;
            scan_into_inner(l)?;
            while rng.n != 0 {
                let mut u = CSiftMorsel::default();
                let hdr = (*e).hdr;
                let rdr = (*e).reader;
                let rf =
                    c_try(|| sift_agg_par_read_unit(hdr, rdr.cast(), &raw mut rng, &raw mut u))?;
                let k = u32::from((*rf).child_idx);
                let sc = if !(*(*e).scan.add(k as usize)).is_null() {
                    *(*e).scan.add(k as usize)
                } else {
                    open_scan(e, k)?
                };
                let morsel_fn = (*sift_agg_src_par((*e).sources.add(k as usize)))
                    .morsel
                    .unwrap_or_else(|| unreachable!());
                let g = (*l).g;
                c_try(|| morsel_fn(sc, g, rf, u.first, u.n))?;
            }
            sift_agg_par_fold_stats(st, &raw const (*e).stats, &raw const (*e).seen);
            (*e).seen = (*e).stats;
            (*e).scan_bytes = MemoryContextMemAllocated(((*e).scan_cx).cast(), true);
            (*e).direct_bytes = MemoryContextMemAllocated(((*e).cx).cast(), false);
            Ok(())
        });
    }
}

pub(crate) unsafe extern "C" fn par_lload(loc: *const c_void) -> u64 {
    // SAFETY: sums memory tracked by `ParLocal`.
    unsafe {
        let l = &*loc.cast::<CParLocal>();
        let g = &*l.g;
        let mut b = g.tx.cap
            + if !g.r#gen.is_null() {
                agg_gen_bytes(g.r#gen)
            } else {
                0
            }
            + (l.rec_cap as u64)
            + (l.tail.cap as u64)
            + (l.keys.cap as u64)
            + if !g.gkeys.is_null() {
                sift_agg_genkeys_bytes(g.gkeys.cast())
            } else {
                0
            };
        if l.scanning && g.ndist > 0 {
            b += group_dist_live_bytes(l.g)
                + if (*l.env).lean {
                    sift_agg_par_dist_load(l.dist_out.cast())
                } else {
                    (SIFT_DIST_CACHE_SLOTS as u64) * (SIFT_DIST_CACHE_ENTRY_BYTES as u64)
                        + group_dist_dict_load(l.g) * SEEN_ENTRY_BYTES
                };
        }
        for s in 0..(g.nsets as usize) {
            let set = &*g.set.add(s);
            if set.nk > 0 {
                b += (sift_ht_bytes(&raw const set.ht) as u64)
                    + group_compact_bytes(
                        (set as *const crate::agg::exec::group::abi::CAggSet).cast(),
                    );
            }
        }
        b.max(MemoryContextMemAllocated(l.cx.cast(), true) as u64) + l.growth
    }
}

pub(crate) unsafe extern "C" fn par_lgroups(loc: *const c_void) -> u64 {
    // SAFETY: sums `ht.count` across grouping sets.
    unsafe {
        let g = &*(*loc.cast::<CParLocal>()).g;
        let mut n = 0u64;
        for s in 0..(g.nsets as usize) {
            n += u64::from((*g.set.add(s)).ht.count);
        }
        n
    }
}

pub(crate) use crate::agg::exec::par::fold_merge::*;
