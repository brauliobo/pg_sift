use crate::abi::agg::CAggAcc;
use crate::abi::par::{
    AGGGEN_INIT, AGGGEN_NULL, AGGREC_DIST, CParEnv, CParLocal, CSiftAggRecHdr, CSiftMorsel, PG_LOG,
    SAGG_P_RADIX_UNGROUPED_DIST, SIFT_DIST_CACHE_ENTRY_BYTES, SIFT_DIST_CACHE_SLOTS,
    SIFT_TSLOT_INLINE, SiftAggRecPutFn,
};
use crate::abi::pg_leaves::{
    c_try, elog_str, ereport_err, group_dist_live_bytes, group_ext_merge, group_ext_merge_text,
    mcxt_alloc, mcxt_alloc0, my_proc_pid, palloc0, pg_realloc, phase_visit, pwt_pg_entry,
    sift_agg_acc_combine, sift_agg_nan_op, sift_alloc_grow, sift_dist_cache_seen, sift_hbytes_init,
    sift_hbytes_put, sift_hbytes_reset, sift_ht_bytes, sift_mem_fits, sift_tslot_bytes,
    test_phase_gate,
};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::abi::win_topn::{CAggGen, CSiftTextSlot};
use crate::common::{agg_is_ext, agg_is_gen, agg_is_text_mm};
use crate::generic::exports::{
    agg_gen_bytes, agg_gen_state_put, agg_gen_state_stream, agg_gen_state_take,
};
use crate::group::abi::CSiftAggGroup;
use crate::group::compact_emit::group_compact_bytes;
use crate::group::dist::{group_dist_dict_load, group_dist_key_hash};
use crate::group::fast::CSiftInlineKey16;
use crate::host::{
    group_group_hash, sift_agg_genkeys_bytes, sift_agg_group_free, sift_agg_group_new_within,
    sift_agg_group_scan_sink, sift_agg_group_update, sift_mem_allocset_exact_create,
    sift_mem_release_os, sift_mem_used, sift_rs_par_ht_growth, sift_rs_par_plain_set_hash,
};
use crate::par::dist::{
    check_record_size, sift_agg_par_dist_load, sift_agg_par_dist_out_new, sift_aggk_hash1,
};
use crate::par::exec::sift_agg_par_share;
use crate::par::exec_bridges::sift_rs_par_split_batch_half;
use crate::par::node::sift_agg_src_par;
use crate::par::units::{sift_agg_par_begin_unit, sift_agg_par_read_unit};
use crate::pg::externs::{MemoryContextMemAllocated, pfree};
use crate::scan::stats::{CSiftAggParWorkerStats, sift_agg_par_fold_stats};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::agg_kern::sift_aggk_hash_bytes;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
pub const FOLD_SEEN_ENTRY_BYTES: u64 = 64;
pub const PAR_TAIL_CHUNK: usize = 64 << 20;
#[inline]
pub const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
#[inline]
pub fn group_is_gen(a: &CSiftAggCall) -> bool {
    agg_is_gen(a.kind)
}
#[inline]
pub fn group_is_text_slot(a: &CSiftAggCall) -> bool {
    a.kind == sift_abi::agg::SAGG_STRING_AGG || agg_is_text_mm(a.kind, a.arg.typid)
}
#[inline]
pub fn group_is_ext(a: &CSiftAggCall) -> bool {
    agg_is_ext(a.kind, a.arg.typid)
}
#[inline]
pub fn agg_has_record_tail(a: &CSiftAggCall) -> bool {
    group_is_gen(a) || group_is_text_slot(a)
}
#[inline]
pub fn scan_group_bytes(sp: &CSiftAggSpec) -> u64 {
    (2 * (size_of::<CSiftAggSlot64>() + 1) + (sp.naggs.max(1) as usize) * size_of::<CAggAcc>())
        as u64
}
#[derive(Debug)]
pub struct TailCur {
    pub j: i32,
    pub first: bool,
}
fn gen_is_sorted(g: &CSiftAggGroup, k: usize) -> bool {
    unsafe {
        let g_gen = g.r#gen.cast::<CAggGen>();
        let one = *(*g_gen).agg.add(k);
        (*one).sorted
    }
}
pub unsafe fn tail_build(
    l: &mut CParLocal,
    acc: &[CAggAcc],
    out_acc: &mut [CAggAcc],
    tc: &mut TailCur,
) -> Result<bool, SiftError> {
    unsafe {
        let sp = &*(*l.env).spec;
        let g = &*l.g;
        let buf_r = &mut l.tail;
        let naggs = sp.naggs;
        let aggs = opt_slice(sp.agg, naggs.max(0) as usize);
        out_acc.fill(CAggAcc::default());
        if tc.first {
            for k in 0..(naggs as usize) {
                let (a, ak) = (&aggs[k], &acc[k]);
                let gt = group_is_gen(a)
                    && if gen_is_sorted(g, k) {
                        ak.v1 != 0
                    } else {
                        (ak.n & AGGGEN_INIT) != 0 && (ak.n & AGGGEN_NULL) == 0
                    };
                let tslot = &*ptr::from_ref(ak).cast::<CSiftTextSlot>();
                let tt = group_is_text_slot(a) && ak.n > 0 && (tslot.pad & SIFT_TSLOT_INLINE) == 0;
                if !gt && !tt {
                    out_acc[k] = *ak;
                }
            }
            tc.first = false;
        }
        c_try(|| sift_hbytes_reset(buf_r))?;
        while tc.j < naggs {
            let j = tc.j as usize;
            let (a, aj) = (&aggs[j], &acc[j]);
            if group_is_gen(a) {
                if gen_is_sorted(g, j) {
                    if aj.v1 == 0 {
                        tc.j += 1;
                        continue;
                    }
                    if buf_r.len >= PAR_TAIL_CHUNK
                        || c_try(|| {
                            agg_gen_state_stream(
                                g.r#gen.cast(),
                                tc.j,
                                ptr::from_ref(aj).cast(),
                                ptr::from_mut(&mut out_acc[j]).cast(),
                                ptr::from_mut(buf_r).cast(),
                                true,
                            )
                        })?
                    {
                        return Ok(true);
                    }
                } else if (aj.n & AGGGEN_INIT) != 0 && (aj.n & AGGGEN_NULL) == 0 {
                    let prev = buf_r.len;
                    if prev >= PAR_TAIL_CHUNK {
                        return Ok(true);
                    }
                    out_acc[j] = *aj;
                    c_try(|| {
                        agg_gen_state_put(
                            g.r#gen.cast(),
                            tc.j,
                            ptr::from_ref(aj).cast(),
                            ptr::from_mut(buf_r).cast(),
                        )
                    })?;
                    if prev > 0 && buf_r.len > PAR_TAIL_CHUNK {
                        buf_r.len = prev;
                        out_acc[j] = CAggAcc::default();
                        return Ok(true);
                    }
                }
            } else if group_is_text_slot(a)
                && aj.n > 0
                && ((*ptr::from_ref(aj).cast::<CSiftTextSlot>()).pad & SIFT_TSLOT_INLINE) == 0
            {
                let mut len = 0u32;
                let w = sift_tslot_bytes(ptr::from_ref(aj).cast(), &raw mut len);
                if buf_r.len > 0 && buf_r.len + (len as usize) > PAR_TAIL_CHUNK {
                    return Ok(true);
                }
                out_acc[j] = *aj;
                c_try(|| sift_hbytes_put(buf_r, w.cast(), len as usize))?;
            }
            tc.j += 1;
        }
    }
    Ok(false)
}
pub unsafe fn combine_accs(
    l: &CParLocal,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    mut tail: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        let e = &*l.env;
        let sp = &*e.spec;
        let g = l.g;
        let naggs = sp.naggs.max(0) as usize;
        let (aggs, ops, dsts, srcs) = (
            opt_slice(sp.agg, naggs),
            opt_slice(e.op, naggs),
            opt_slice_mut(dst, naggs),
            opt_slice(src, naggs),
        );
        for j in 0..naggs {
            let (a, dj, sj) = (&aggs[j], &mut dsts[j], &srcs[j]);
            if group_is_gen(a) {
                tail = c_try(|| {
                    agg_gen_state_take(
                        (*g).r#gen.cast(),
                        j as i32,
                        ptr::from_mut(dj).cast(),
                        ptr::from_ref(sj).cast(),
                        tail,
                    )
                })?;
            } else if group_is_text_slot(a) {
                let ts = &*ptr::from_ref(sj).cast::<CSiftTextSlot>();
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
            } else if group_is_ext(a) {
                group_ext_merge(g, a, dj, sj)?;
            } else {
                let nan = sift_agg_nan_op(a);
                c_try(|| sift_agg_acc_combine(ops[j], nan, dj, sj))?;
            }
        }
    }
    Ok(())
}
pub unsafe fn rec_room(l: &mut CParLocal, len: usize) -> Result<*mut u8, SiftError> {
    unsafe {
        if len > l.rec_cap {
            let nc = c_try(|| {
                sift_alloc_grow(l.rec_cap, len, c"a record of a parallel aggregate".as_ptr())
            })?;
            l.rec = if !l.rec.is_null() {
                pg_realloc(l.rec.cast(), nc)?.cast()
            } else {
                mcxt_alloc(l.cx, nc)?.cast()
            };
            l.rec_cap = nc;
        }
        Ok(l.rec)
    }
}
unsafe extern "C" fn dist_flush_put_cb(arg: *mut c_void, rec: *const u8, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let e = &*(*arg.cast::<CParLocal>()).env;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(e.cx);
            let put = sift_pg_base::guard::require_cb(e.dist_put, "dist_put")?;
            let res = c_try(|| put(e.relief_arg, rec, len));
            drop(_old_mcxt);
            res
        });
    }
}
pub unsafe extern "C" fn park_dist_cb(
    arg: *mut c_void,
    si: u32,
    slot: u32,
    bytes: *const c_void,
    len: u32,
) {
    unsafe {
        pwt_pg_entry(|| {
            let l = &mut *arg.cast::<CParLocal>();
            let id = (si << 16) | slot;
            let set = &*(*l.g).set.add(si as usize);
            let h0 = sift_aggk_hash_bytes(bytes, len);
            if sift_dist_cache_seen(l.seen.cast(), h0, id, bytes.cast(), len) {
                return Ok(());
            }
            let h = if set.nk == 0 {
                if u32::from((*(*l.env).hdr).strategy) == SAGG_P_RADIX_UNGROUPED_DIST {
                    sift_aggk_hash1(h0)
                } else {
                    sift_rs_par_plain_set_hash(si)
                }
            } else if !(*l.g).gkeys.is_null() {
                group_dist_key_hash(bytes.cast())
            } else {
                let (mut pl, mut nl) = (0u32, 0u64);
                let b = bytes.cast::<u8>();
                sift_pg_base::guard::copy_opt(b, (&raw mut pl).cast(), 4);
                sift_pg_base::guard::copy_opt(b.add(4), (&raw mut nl).cast(), 8);
                group_group_hash(set, b.add(12).cast(), pl - 8, nl)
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
            sift_pg_base::guard::copy_opt(
                (&raw const hd).cast::<u8>(),
                rec,
                size_of::<CSiftAggRecHdr>(),
            );
            sift_pg_base::guard::copy_opt(
                bytes.cast::<u8>(),
                rec.add(size_of::<CSiftAggRecHdr>()),
                len as usize,
            );
            let tail_off = size_of::<CSiftAggRecHdr>() + (len as usize);
            if sz > tail_off {
                opt_slice_mut(rec.add(tail_off), sz - tail_off).fill(0);
            }
            let e = &*l.env;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(e.cx);
            let put = sift_pg_base::guard::require_cb(e.dist_put, "dist_put")?;
            let res = c_try(|| put(e.relief_arg, rec, sz as u32));
            drop(_old_mcxt);
            res
        });
    }
}
fn batch_growth(g: &CSiftAggGroup, rows: u32) -> u64 {
    phase_visit(0);
    unsafe {
        let mut gr = 0u64;
        for (i, set) in opt_slice(g.set, g.nsets.max(0) as usize).iter().enumerate() {
            if set.nk == 0 || (g.fold >= 0 && !g.fold_off && (i as i32) != g.fold) {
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
    bs: &CSiftBatchSel,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    phase_visit(1);
    unsafe {
        let e_r = &*e;
        let l = &mut *e_r.cur;
        let g = &mut *l.g;
        l.growth = batch_growth(g, u32::from(bs.n_active));
        if l.growth != 0
            && e_r.relief.is_some()
            && !sift_mem_fits(
                sift_agg_par_local_cap(e, g.budget) as usize,
                sift_mem_used((&raw mut g.mt).cast()),
                batch_growth(g, 1) as usize,
            )
        {
            let relief = sift_pg_base::guard::require_cb(e_r.relief, "relief")?;
            c_try(|| relief(e_r.relief_arg))?;
            l.growth = 0;
            let held = sift_mem_used((&raw mut g.mt).cast());
            let gr = batch_growth(g, u32::from(bs.n_active));
            if !sift_mem_fits(g.budget as usize, held, gr as usize) {
                if bs.n_active <= 1 {
                    let det = format!(
                        "The group holds {} bytes and needs {} more within {} bytes.",
                        held, gr, g.budget
                    );
                    return Err(ereport_err(
                        0,
                        "one aggregate row exceeds its share of work_mem",
                        Some(&det),
                        None,
                    ));
                }
                let mut sa: CSiftBatchSel = FromZeros::new_zeroed();
                let mut sb: CSiftBatchSel = FromZeros::new_zeroed();
                sa.n_raw = bs.n_raw;
                sb.n_raw = bs.n_raw;
                sift_rs_par_split_batch_half(
                    bs.n_raw,
                    bs.n_active,
                    bs.mask.as_ptr(),
                    sa.mask.as_mut_ptr(),
                    sb.mask.as_mut_ptr(),
                    &raw mut sa.n_active,
                    &raw mut sb.n_active,
                );
                if sa.n_active != 0 {
                    batch_to_local_inner(e, &sa, kv, av)?;
                }
                if sb.n_active != 0 {
                    batch_to_local_inner(e, &sb, kv, av)?;
                }
                return Ok(());
            }
        }
        l.growth = 0;
        c_try(|| sift_agg_group_update(l.g, bs, kv.cast(), av.cast()))?;
        if let Some(relief) = e_r.relief {
            c_try(|| relief(e_r.relief_arg))?;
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
    unsafe { pwt_pg_entry(|| batch_to_local_inner(arg.cast(), &*bs, kv, av)) };
}
unsafe fn open_scan(
    e: *mut CParEnv,
    ch: u32,
) -> Result<*mut sift_abi::handles::SiftAggScan, SiftError> {
    unsafe {
        let src = &*(*e).sources.add(ch as usize);
        let ops = sift_agg_src_par(src);
        let begin_fn = sift_pg_base::guard::require_cb((*ops).begin, "begin")?;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*e).scan_cx);
        let res = (|| -> Result<*mut sift_abi::handles::SiftAggScan, SiftError> {
            let sc = c_try(|| {
                begin_fn(
                    src.spec,
                    src.heap,
                    src.index,
                    src.keys,
                    src.nkeys,
                    src.quals,
                    (*e).snap,
                    &raw mut (*e).stats,
                    (*e).star.cast(),
                    ptr::null_mut(),
                    Some(batch_to_local_cb),
                    e.cast(),
                )
            })?;
            *(*e).scan.add(ch as usize) = sc;
            c_try(|| sift_agg_par_begin_unit((*e).hdr, (*e).reader.cast(), ops, sc, ch))?;
            Ok(sc)
        })();
        drop(_old_mcxt);
        let sc = res?;
        (*e).scan_bytes = MemoryContextMemAllocated((*e).scan_cx, true);
        (*e).direct_bytes = MemoryContextMemAllocated((*e).cx, false);
        Ok(sc)
    }
}
pub unsafe fn scan_into_inner(l: *mut CParLocal) -> Result<(), SiftError> {
    phase_visit(2);
    unsafe {
        let e = (*l).env;
        if !(*l).scanning {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l).cx);
            (*l).scanning = true;
            let res = if (*e).lean {
                let share = sift_agg_par_share((*e).hdr);
                c_try(|| sift_agg_par_dist_out_new((*l).g, share, dist_flush_put_cb, l.cast()))
                    .map(|p| (*l).dist_out = p.cast())
            } else {
                let r = if (*(*l).g).ndist > 0 {
                    palloc0(SIFT_DIST_CACHE_SLOTS * SIFT_DIST_CACHE_ENTRY_BYTES)
                        .map(|p| (*l).seen = p.cast())
                } else {
                    Ok(())
                };
                r.and_then(|()| {
                    c_try(|| sift_agg_group_scan_sink((*l).g, park_dist_cb, l.cast()))
                })
            };
            drop(_old_mcxt);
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
    unsafe {
        let l = &mut *mcxt_alloc0((*e).cx, size_of::<CParLocal>())?.cast::<CParLocal>();
        let bgt = sift_agg_par_share((*e).hdr);
        l.env = e;
        let lcx =
            c_try(|| sift_mem_allocset_exact_create((*e).cx, c"sift agg parallel state".as_ptr()))?;
        l.cx = lcx;
        let g_ptr = c_try(|| sift_agg_group_new_within(sp, lcx, (*e).desc.cast(), bgt))?;
        l.g = g_ptr;
        (*g_ptr).mt.parent = &raw mut (*e).owner;
        {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(lcx);
            if !(*g_ptr).gkeys.is_null() {
                c_try(|| sift_hbytes_init(&raw mut l.keys, lcx))?;
            }
            c_try(|| sift_hbytes_init(&raw mut l.tail, lcx))?;
        }
        if !whole {
            for set in opt_slice_mut((*g_ptr).set, (*g_ptr).nsets.max(0) as usize) {
                set.plain_row = false;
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
            let parent_str = if !(*g_ptr).mt.parent.is_null() {
                sift_pg_base::guard::opt_cstr((*(*g_ptr).mt.parent).name).unwrap_or("none")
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
                    (*g_ptr).mt.budget,
                    (*g_ptr).mt.cls,
                    MemoryContextMemAllocated(lcx, true),
                    MemoryContextMemAllocated((*e).cx, false)
                ),
            )?;
        }
        (*e).direct_bytes = MemoryContextMemAllocated((*e).cx, false);
        Ok(ptr::from_mut(l))
    }
}
pub unsafe extern "C" fn par_lnew(env: *mut c_void, whole: bool) -> *mut c_void {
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
pub unsafe extern "C" fn par_snew(env: *mut c_void) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            let e = env.cast::<CParEnv>();
            let sp = &raw const (*e).scan_spec;
            local_make(e, sp, false, true).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn par_lfree(loc: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let l_ptr = loc.cast::<CParLocal>();
            let (g, cx, seg_handle) = {
                let l = &*l_ptr;
                (l.g, l.cx, (*(*l.env).hdr).seg_handle)
            };
            let pk = MemoryContextMemAllocated(cx, true);
            c_try(|| {
                sift_agg_group_free(g);
                MemoryContextDelete(cx);
            })?;
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} free seg={} bytes={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        seg_handle,
                        pk
                    ),
                )?;
            }
            c_try(|| pfree(l_ptr.cast()))?;
            sift_mem_release_os(pk);
            Ok(())
        });
    }
}
pub unsafe extern "C" fn par_shook(
    env: *mut c_void,
    f: Option<unsafe extern "C" fn(*mut c_void)>,
    put: Option<SiftAggRecPutFn>,
    arg: *mut c_void,
) {
    unsafe {
        let e = &mut *env.cast::<CParEnv>();
        e.relief = f;
        e.dist_put = put;
        e.relief_arg = arg;
    }
}
pub unsafe extern "C" fn par_sunmatched(loc: *mut c_void) {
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
            let unm = sift_pg_base::guard::require_cb(
                (*sift_agg_src_par((*e).sources)).unmatched,
                "unmatched",
            )?;
            c_try(|| unm(sc))
        });
    }
}
pub unsafe extern "C" fn par_smorsel(
    loc: *mut c_void,
    m: *const CSiftMorsel,
    st: *mut CSiftAggParWorkerStats,
) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(3);
            let l = loc.cast::<CParLocal>();
            let e = (*l).env;
            let mut rng = *m;
            scan_into_inner(l)?;
            while rng.n != 0 {
                let mut u = CSiftMorsel::default();
                let rf = c_try(|| {
                    sift_agg_par_read_unit(
                        (*e).hdr,
                        (*e).reader.cast(),
                        &raw mut rng,
                        &raw mut u,
                    )
                })?;
                let k = u32::from((*rf).child_idx);
                let sc = if !(*(*e).scan.add(k as usize)).is_null() {
                    *(*e).scan.add(k as usize)
                } else {
                    open_scan(e, k)?
                };
                let morsel_fn = sift_pg_base::guard::require_cb(
                    (*sift_agg_src_par((*e).sources.add(k as usize))).morsel,
                    "morsel",
                )?;
                c_try(|| morsel_fn(sc, (*l).g, rf, u.first, u.n))?;
            }
            sift_agg_par_fold_stats(st, &raw const (*e).stats, &raw const (*e).seen);
            (*e).seen = (*e).stats;
            (*e).scan_bytes = MemoryContextMemAllocated((*e).scan_cx, true);
            (*e).direct_bytes = MemoryContextMemAllocated((*e).cx, false);
            Ok(())
        });
    }
}
pub unsafe extern "C" fn par_lload(loc: *const c_void) -> u64 {
    unsafe {
        let l = &*loc.cast::<CParLocal>();
        let g = &*l.g;
        let mut b = g.tx.cap
            + if !g.r#gen.is_null() {
                agg_gen_bytes(g.r#gen.cast_const().cast())
            } else {
                0
            }
            + (l.rec_cap as u64)
            + (l.tail.cap as u64)
            + (l.keys.cap as u64)
            + if !g.gkeys.is_null() {
                sift_agg_genkeys_bytes(g.gkeys)
            } else {
                0
            };
        if l.scanning && g.ndist > 0 {
            b += group_dist_live_bytes(l.g)
                + if (*l.env).lean {
                    sift_agg_par_dist_load(l.dist_out.cast())
                } else {
                    (SIFT_DIST_CACHE_SLOTS as u64) * (SIFT_DIST_CACHE_ENTRY_BYTES as u64)
                        + group_dist_dict_load(l.g) * FOLD_SEEN_ENTRY_BYTES
                };
        }
        for set in opt_slice(g.set, g.nsets.max(0) as usize) {
            if set.nk > 0 {
                b += (sift_ht_bytes(&set.ht) as u64)
                    + group_compact_bytes(ptr::from_ref(set).cast());
            }
        }
        b.max(MemoryContextMemAllocated(l.cx, true) as u64) + l.growth
    }
}
pub unsafe extern "C" fn par_lgroups(loc: *const c_void) -> u64 {
    unsafe {
        let g = &*(*loc.cast::<CParLocal>()).g;
        opt_slice(g.set, g.nsets.max(0) as usize)
            .iter()
            .map(|set| u64::from(set.ht.count))
            .sum()
    }
}
pub use crate::par::fold_merge::*;
