use crate::abi::par::{
    AGGGEN_INIT, AGGGEN_NULL, AGGREC_DIST, CParEnv, CParLocal, CSiftAggRecHdr, PG_LOG, SAGG_P_RADIX_UNGROUPED_DIST,
    SIFT_DIST_CACHE_ENTRY_BYTES, SIFT_DIST_CACHE_SLOTS, SIFT_TSLOT_INLINE, SiftAggRecPutFn,
};
use crate::abi::pg_leaves::{
    c_try, elog_str, ereport_err, fold_error, group_dist_live_bytes, group_ext_merge, group_ext_merge_text, mcxt_alloc,
    mcxt_alloc0, my_proc_pid, palloc0, phase_visit, pwt_pg_entry, sift_agg_acc_combine, sift_agg_nan_op,
    sift_alloc_grow, sift_dist_cache_seen, sift_hbytes_init, sift_hbytes_put, sift_hbytes_reset, sift_mem_fits,
    sift_tslot_bytes, test_phase_gate,
};
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::abi::win_topn::CSiftTextSlot;
use crate::common::{agg_is_ext, agg_is_gen, agg_is_text_mm};
use crate::generic::exports::{agg_gen_bytes, agg_gen_state_put, agg_gen_state_stream, agg_gen_state_take};
use crate::group::abi::CSiftAggGroup;
use crate::group::compact_emit::group_compact_bytes;
use crate::group::dist::{group_dist_dict_load, group_dist_key_hash};
use crate::group::fast::CSiftInlineKey16;
use crate::host::{
    group_group_hash, sift_agg_genkeys_bytes, sift_agg_group_free, sift_agg_group_new_within, sift_agg_group_scan_sink,
    sift_agg_group_update, sift_mem_allocset_exact_create, sift_mem_release_os, sift_mem_used, sift_rs_par_ht_growth,
    sift_rs_par_plain_set_hash,
};
use crate::par::dist::{check_record_size, sift_agg_par_dist_load, sift_agg_par_dist_out_new, sift_aggk_hash1};
use crate::par::exec::sift_agg_par_share;
use crate::par::node::sift_agg_src_par;
use crate::par::shared::ParHdr;
use crate::par::units::{par_begin_unit, par_read_unit};
use crate::pg::externs::{MemoryContextMemAllocated, pfree};
use crate::scan::stats::{CSiftAggParWorkerStats, sift_agg_par_fold_stats};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::agg_kern::sift_aggk_hash_bytes;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_agg_exec::par::exec::split_batch_mask_half;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_shm::morsel::Morsel;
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
    (2 * (size_of::<CSiftAggSlot64>() + 1) + sp.calls.len().max(1) * size_of::<Acc>()) as u64
}
#[derive(Debug)]
pub struct TailCur {
    pub j: i32,
    pub first: bool,
}
fn gen_is_sorted(g: &CSiftAggGroup, k: usize) -> bool {
    unsafe {
        let one = (*g.r#gen).calls()[k];
        (*one).sorted
    }
}
pub fn tail_build(l: &mut CParLocal, acc: &[Acc], out_acc: &mut [Acc], tc: &mut TailCur) -> Result<bool, SiftError> {
    unsafe {
        let sp = &*(*l.env).spec;
        let g = &*l.g;
        let buf_r = &mut l.tail;
        let naggs = sp.calls.count();
        let aggs = &sp.calls[..naggs.max(0) as usize];
        out_acc.fill(Acc::default());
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
                        || agg_gen_state_stream(&mut *g.r#gen, tc.j, aj, &mut out_acc[j], buf_r)?
                    {
                        return Ok(true);
                    }
                } else if (aj.n & AGGGEN_INIT) != 0 && (aj.n & AGGGEN_NULL) == 0 {
                    let prev = buf_r.len;
                    if prev >= PAR_TAIL_CHUNK {
                        return Ok(true);
                    }
                    out_acc[j] = *aj;
                    agg_gen_state_put(&mut *g.r#gen, tc.j, aj, buf_r)?;
                    if prev > 0 && buf_r.len > PAR_TAIL_CHUNK {
                        buf_r.len = prev;
                        out_acc[j] = Acc::default();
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
                c_try(|| sift_hbytes_put(buf_r, opt_slice(w.cast(), len as usize)))?;
            }
            tc.j += 1;
        }
    }
    Ok(false)
}
pub fn combine_accs(l: &CParLocal, dsts: &mut [Acc], srcs: &[Acc], tail: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let e = &*l.env;
        let sp = &*e.spec;
        let g = l.g;
        let naggs = sp.calls.len();
        let (aggs, ops) = (&sp.calls[..naggs], opt_slice(e.op, naggs));
        let mut rem = tail;
        for j in 0..naggs {
            let (a, dj, sj) = (&aggs[j], &mut dsts[j], &srcs[j]);
            if group_is_gen(a) {
                let next = agg_gen_state_take(&mut *(*g).r#gen, j as i32, dj, sj, rem.as_ptr().cast())?;
                rem = &rem[next.cast::<u8>().addr() - rem.as_ptr().addr()..];
            } else if group_is_text_slot(a) {
                let ts = &*ptr::from_ref(sj).cast::<CSiftTextSlot>();
                if ts.n > 0 {
                    let inl = (ts.pad & SIFT_TSLOT_INLINE) != 0;
                    let bytes = if inl {
                        opt_slice((&raw const ts.v0).cast::<u8>(), sj.v1 as usize)
                    } else {
                        &rem[..sj.v1 as usize]
                    };
                    group_ext_merge_text(&mut (*g).tx, a, dj, sj, bytes)?;
                    if !inl {
                        rem = &rem[ts.v1 as usize..];
                    }
                }
            } else if group_is_ext(a) {
                group_ext_merge(&mut *g, a, dj, sj)?;
            } else {
                let nan = sift_agg_nan_op(a);
                sift_agg_acc_combine(ops[j], nan, dj, sj).map_err(fold_error)?;
            }
        }
    }
    Ok(())
}
pub fn rec_room(l: &mut CParLocal, len: usize) -> Result<*mut u8, SiftError> {
    unsafe {
        if len > l.rec_cap {
            let nc = c_try(|| sift_alloc_grow(l.rec_cap, len, c"a record of a parallel aggregate"))?;
            l.rec = if !l.rec.is_null() {
                sift_pg_base::pg::repalloc_checked(l.rec.cast(), nc)?.cast()
            } else {
                mcxt_alloc(&*l.cx.cast(), nc)?.cast()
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
pub unsafe extern "C" fn park_dist_cb(arg: *mut c_void, si: u32, slot: u32, bytes: *const c_void, len: u32) {
    unsafe {
        let l = &mut *arg.cast::<CParLocal>();
        pwt_pg_entry(|| park_dist(l, &*l.g, si, slot, opt_slice(bytes.cast(), len as usize)));
    }
}
pub(super) fn park_dist(l: &mut CParLocal, g: &CSiftAggGroup, si: u32, slot: u32, key: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let (bytes, len) = (key.as_ptr().cast::<c_void>(), key.len() as u32);
        let id = (si << 16) | slot;
        let set = &*g.set_ptr(si as usize);
        let h0 = sift_aggk_hash_bytes(bytes, len);
        let cache = sift_pg_base::guard::opt_slice_mut(
            l.seen.cast::<crate::abi::inline::DistCacheEntry>(),
            SIFT_DIST_CACHE_SLOTS,
        );
        if sift_dist_cache_seen(cache, h0, id, key) {
            return Ok(());
        }
        let h = if set.nk == 0 {
            if u32::from((*(*l.env).hdr).strategy) == SAGG_P_RADIX_UNGROUPED_DIST {
                sift_aggk_hash1(h0)
            } else {
                sift_rs_par_plain_set_hash(si)
            }
        } else if !g.gkeys.is_null() {
            group_dist_key_hash(bytes.cast())
        } else {
            let pl = u32::from_ne_bytes(key[..4].try_into().unwrap_or([0; 4]));
            let nl = u64::from_ne_bytes(key[4..12].try_into().unwrap_or([0; 8]));
            let len = if set.wide {
                (pl - 8) as usize
            } else if set.packed {
                16
            } else {
                8
            };
            group_group_hash(set, &key[12..12 + len], nl)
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
        let hdr_sz = size_of::<CSiftAggRecHdr>();
        let rec_s = opt_slice_mut(rec, sz);
        rec_s[..hdr_sz].copy_from_slice(opt_slice((&raw const hd).cast::<u8>(), hdr_sz));
        rec_s[hdr_sz..hdr_sz + key.len()].copy_from_slice(key);
        rec_s[hdr_sz + key.len()..].fill(0);
        let e = &*l.env;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(e.cx);
        let put = sift_pg_base::guard::require_cb(e.dist_put, "dist_put")?;
        let res = c_try(|| put(e.relief_arg, rec, sz as u32));
        drop(_old_mcxt);
        res
    }
}
fn batch_growth(g: &CSiftAggGroup, rows: u32) -> u64 {
    phase_visit(0);
    let mut gr = 0u64;
    for (i, set) in g.sets().iter().enumerate() {
        if set.nk == 0 || (g.fold >= 0 && !g.fold_off && (i as i32) != g.fold) {
            continue;
        }
        let ht = &set.ht;
        gr += sift_rs_par_ht_growth(
            ht.count(),
            ht.capacity(),
            ht.grow_at(),
            ht.inline_ext(),
            ht.ext_cap(),
            ht.ext_stride(),
            rows,
        );
    }
    gr
}
fn batch_to_local_inner(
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
                sift_agg_par_local_cap(e_r, g.budget) as usize,
                sift_mem_used(&mut *(&raw mut g.mt).cast()),
                batch_growth(g, 1) as usize,
            )
        {
            let relief = sift_pg_base::guard::require_cb(e_r.relief, "relief")?;
            c_try(|| relief(e_r.relief_arg))?;
            l.growth = 0;
            let held = sift_mem_used(&mut *(&raw mut g.mt).cast());
            let gr = batch_growth(g, u32::from(bs.n_active));
            if !sift_mem_fits(g.budget as usize, held, gr as usize) {
                if bs.n_active <= 1 {
                    let det =
                        format!("The group holds {} bytes and needs {} more within {} bytes.", held, gr, g.budget);
                    return Err(ereport_err(0, "one aggregate row exceeds its share of work_mem", Some(&det), None));
                }
                let mut sa: CSiftBatchSel = FromZeros::new_zeroed();
                let mut sb: CSiftBatchSel = FromZeros::new_zeroed();
                sa.n_raw = bs.n_raw;
                sb.n_raw = bs.n_raw;
                (sa.n_active, sb.n_active) =
                    split_batch_mask_half(bs.n_raw, bs.n_active, &bs.mask, &mut sa.mask, &mut sb.mask);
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
fn open_scan(e: &mut CParEnv, ch: u32) -> Result<*mut sift_abi::handles::SiftAggScan, SiftError> {
    let e: *mut CParEnv = e;
    unsafe {
        let nsrc = (*e).nsources.max(0) as usize;
        let src = &opt_slice((*e).sources, nsrc)[ch as usize];
        let ops = sift_agg_src_par(src)?;
        let begin_fn = sift_pg_base::guard::require_cb(ops.begin, "begin")?;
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
            opt_slice_mut((*e).scan, nsrc)[ch as usize] = sc;
            par_begin_unit(
                ParHdr::from_raw((*e).hdr),
                (*e).reader.cast::<super::units::CSiftAggParReader>().as_ref(),
                ops,
                &mut *sc,
                ch as usize,
            )?;
            Ok(sc)
        })();
        drop(_old_mcxt);
        let sc = res?;
        (*e).scan_bytes = MemoryContextMemAllocated((*e).scan_cx, true);
        (*e).direct_bytes = MemoryContextMemAllocated((*e).cx, false);
        Ok(sc)
    }
}
pub fn scan_into_inner(l: &mut CParLocal) -> Result<(), SiftError> {
    let l: *mut CParLocal = l;
    phase_visit(2);
    unsafe {
        let e = (*l).env;
        if !(*l).scanning {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l).cx);
            (*l).scanning = true;
            let res = if (*e).lean {
                let share = sift_agg_par_share((*e).hdr);
                c_try(|| sift_agg_par_dist_out_new(&mut *(*l).g, share, dist_flush_put_cb, &mut *l))
                    .map(|p| (*l).dist_out = p.cast())
            } else {
                let r = if (*(*l).g).ndist() > 0 {
                    palloc0(SIFT_DIST_CACHE_SLOTS * SIFT_DIST_CACHE_ENTRY_BYTES).map(|p| (*l).seen = p.cast())
                } else {
                    Ok(())
                };
                r.and_then(|()| {
                    c_try(|| {
                        sift_agg_group_scan_sink(
                            &mut *(*l).g,
                            park_dist_cb,
                            sift_pg_base::pg::borrow::PgRef::from_raw(l.cast()),
                        )
                    })
                })
            };
            drop(_old_mcxt);
            res?;
        }
        (*e).cur = l;
    }
    Ok(())
}
fn local_make(e: &mut CParEnv, sp: &CSiftAggSpec, whole: bool, scan: bool) -> Result<*mut CParLocal, SiftError> {
    let e: *mut CParEnv = e;
    unsafe {
        let l = &mut *mcxt_alloc0(&*((*e).cx).cast(), size_of::<CParLocal>())?.cast::<CParLocal>();
        let bgt = sift_agg_par_share((*e).hdr);
        l.env = e;
        let lcx = c_try(|| sift_mem_allocset_exact_create((*e).cx, c"sift agg parallel state".as_ptr()))?;
        l.cx = lcx;
        let g_ptr = c_try(|| sift_agg_group_new_within(sp, lcx, (*e).desc.cast(), bgt))?;
        l.g = g_ptr;
        (*g_ptr).mt.parent = &raw mut (*e).owner;
        if !(*g_ptr).gkeys.is_null() {
            l.keys = sift_hbytes_init(&*lcx);
        }
        l.tail = sift_hbytes_init(&*lcx);
        if !whole {
            for set in (*g_ptr).sets_mut() {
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
            let sp = if whole { (*e).spec } else { &raw const (*e).part_spec };
            local_make(&mut *e, &*sp, whole, false).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn par_snew(env: *mut c_void) -> *mut c_void {
    unsafe {
        pwt_pg_entry(|| {
            let e = env.cast::<CParEnv>();
            let sp = &raw const (*e).scan_spec;
            local_make(&mut *e, &*sp, false, true).map(|p| p.cast())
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
                    &format!("ADMIT {} {} free seg={} bytes={}", test_phase_gate(), my_proc_pid(), seg_handle, pk),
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
            let sc = if !(*(*e).scan).is_null() { *(*e).scan } else { open_scan(&mut *e, 0)? };
            scan_into_inner(&mut *l)?;
            let unm = sift_pg_base::guard::require_cb(sift_agg_src_par(&*(*e).sources)?.unmatched, "unmatched")?;
            c_try(|| unm(sc))
        });
    }
}
pub unsafe extern "C" fn par_smorsel(loc: *mut c_void, m: *const Morsel, st: *mut CSiftAggParWorkerStats) {
    unsafe {
        pwt_pg_entry(|| {
            phase_visit(3);
            let l = loc.cast::<CParLocal>();
            let e = (*l).env;
            let (hdr, mut rng) = (ParHdr::from_raw((*e).hdr), *m);
            scan_into_inner(&mut *l)?;
            while rng.n != 0 {
                let (u, rf) =
                    par_read_unit(hdr, (*e).reader.cast::<super::units::CSiftAggParReader>().as_mut(), &mut rng)?;
                let k = u32::from((*rf).child_idx);
                let nsrc = (*e).nsources.max(0) as usize;
                let sc_p = opt_slice((*e).scan, nsrc)[k as usize];
                let sc = if !sc_p.is_null() { sc_p } else { open_scan(&mut *e, k)? };
                let morsel_fn = sift_pg_base::guard::require_cb(
                    sift_agg_src_par(&opt_slice((*e).sources, nsrc)[k as usize])?.morsel,
                    "morsel",
                )?;
                c_try(|| morsel_fn(sc, (*l).g, rf, u.first, u.n))?;
            }
            if let Some(st) = st.as_mut() {
                sift_agg_par_fold_stats(st, &(*e).stats, &(*e).seen);
            }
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
            + g.r#gen.as_ref().map_or(0, |ag| agg_gen_bytes(ag))
            + (l.rec_cap as u64)
            + (l.tail.cap as u64)
            + (l.keys.cap as u64)
            + if !g.gkeys.is_null() { sift_agg_genkeys_bytes(&*g.gkeys) } else { 0 };
        if l.scanning && g.ndist() > 0 {
            b += group_dist_live_bytes(g)
                + if (*l.env).lean {
                    sift_agg_par_dist_load(&*l.dist_out.cast())
                } else {
                    (SIFT_DIST_CACHE_SLOTS as u64) * (SIFT_DIST_CACHE_ENTRY_BYTES as u64)
                        + group_dist_dict_load(&*l.g) * FOLD_SEEN_ENTRY_BYTES
                };
        }
        for set in g.sets() {
            if set.nk > 0 {
                b += (set.ht.bytes() as u64) + group_compact_bytes(set);
            }
        }
        b.max(MemoryContextMemAllocated(l.cx, true) as u64) + l.growth
    }
}
pub unsafe extern "C" fn par_lgroups(loc: *const c_void) -> u64 {
    unsafe {
        let g = &*(*loc.cast::<CParLocal>()).g;
        g.sets().iter().map(|set| u64::from(set.ht.count())).sum()
    }
}
pub use crate::par::fold_merge::*;
