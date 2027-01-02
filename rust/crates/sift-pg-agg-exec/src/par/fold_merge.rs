use crate::abi::par::{
    AGG_RESET_EXPORT, AGG_RESET_RECYCLE, AGGREC_DATUM_KEYS, AGGREC_DIST, AGGREC_DIST_INT, AGGREC_PLAIN, AGGREC_WIDE,
    CParEnv, CParLocal, CSiftAggParDsmHdr, CSiftAggParEngine, CSiftAggParRun, CSiftAggRecHdr, CSiftAggRecSink, PG_LOG,
    SAGG_P_RADIX_UNGROUPED_DIST, SIFT_BUDGET_HASH_MEM,
};
use crate::abi::pg_leaves::{
    c_try, elog_str, fold_error, group_acc_op, group_compact_flush, group_dist_add, group_dist_count,
    group_dist_dict_drain, group_dist_flush_set, group_dist_valued, group_keys_put, group_keys_take, group_reset_state,
    group_sets_settle, group_sets_unfold, group_spill_if_over, group_table_only, mcxt_alloc, mcxt_alloc0, my_proc_pid,
    pwt_pg_entry, sift_agg_acc_combine, sift_agg_nan_op, sift_agg_topk_run_offer_groups, sift_hbytes_free,
    sift_hbytes_reset, sift_ht_wide_key, test_phase_gate,
};
use crate::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, SIFT_HT_MIN_SLOTS};
use crate::abi::win_topn::CSiftAggScanSrc;
use crate::generic::exports::agg_gen_hold;
use crate::group::abi::CSiftAggGroup;
use crate::group::fast::CSiftInlineKey16;
use crate::group::rec::CSiftAggStrIn;
use crate::hash::table::sift_ht_clear;
use crate::host::{
    sift_agg_group_finish, sift_agg_group_may_overflow, sift_agg_group_next, sift_mem_allocset_exact_create,
    sift_mem_init_slice, sift_rs_par_local_cap, sift_rs_par_plain_set_hash,
};
use crate::par::dist::{
    check_record_size, sift_agg_par_dist_add, sift_agg_par_dist_count, sift_agg_par_dist_export,
    sift_agg_par_dist_flush, sift_agg_par_dist_lean, sift_agg_par_dist_new, sift_agg_par_dist_reset,
};
use crate::par::exec::{merge_part_keep_inner, sift_agg_par_share};
use crate::par::fold::*;
use crate::par::node::sift_agg_src_par;
use crate::par::shared::ParHdr;
use crate::par::units::{par_reader, par_reader_close};
use crate::pg::externs::pfree;
use crate::spill::group::SetIndex;
use crate::spill::group::group_slot_keys;
use crate::vexpr::host::{
    sift_ht_presize, sift_ht_shrink_to, sift_ht_upsert, sift_ht_upsert_batch, sift_ht_upsert_wide,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_agg_exec::agg_tail::par_groups_est_split;
use sift_agg_vexpr::pipe::mode_preserves_dim;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
unsafe extern "C" fn par_lexport(loc: *mut c_void, sink: *const CSiftAggRecSink) {
    unsafe {
        pwt_pg_entry(|| {
            let l_ptr = loc.cast::<CParLocal>();
            let e_ptr = (*l_ptr).env;
            let g_ptr = (*l_ptr).g;
            let sink = &*sink;
            let naggs = (&*(*e_ptr).spec).calls.len();
            let accs = naggs * size_of::<Acc>();
            let base = size_of::<CSiftAggRecHdr>() + accs;
            let put_fn = sift_pg_base::guard::require_cb(sink.put, "put")?;
            let sarg = sink.arg;
            let nsets = (*g_ptr).nsets().max(0) as usize;
            if (*l_ptr).scanning && (*g_ptr).ndist() > 0 {
                let (sp, sa) = ((*e_ptr).dist_put, (*e_ptr).relief_arg);
                (*e_ptr).dist_put = sink.put;
                (*e_ptr).relief_arg = sarg;
                let res = (|| -> Result<(), SiftError> {
                    for s in 0..nsets {
                        group_dist_flush_set(&mut *g_ptr, SetIndex::at(s as u32))?;
                    }
                    Ok(())
                })();
                (*e_ptr).dist_put = sp;
                (*e_ptr).relief_arg = sa;
                res?;
            }
            group_sets_settle(&mut *g_ptr)?;
            if sift_agg_group_may_overflow(g_ptr.as_ref()) {
                (*(*e_ptr).hdr).overflow_risk.store(1, Ordering::Release);
            }
            if (*l_ptr).scanning && (*e_ptr).lean {
                c_try(|| sift_agg_par_dist_export(&mut *(*l_ptr).dist_out.cast(), put_fn, sarg))?;
            } else if !(*l_ptr).seen.is_null() {
                group_dist_dict_drain(&mut *g_ptr, |g, si, slot, key| {
                    super::fold::park_dist(&mut *l_ptr, g, si, slot, key)
                })?;
            }
            if let Some(ag) = (*g_ptr).r#gen.as_mut() {
                agg_gen_hold(ag)?;
            }
            let has_tail = (*e_ptr).has_tail;
            let mut out_vec = if has_tail { vec![Acc::default(); naggs.max(1)] } else { Vec::new() };
            for s in 0..nsets {
                let set_ptr = (*g_ptr).set_ptr(s);
                if (*set_ptr).nk == 0 {
                    let mut tc = TailCur { j: 0, first: true };
                    let mut h = CSiftAggRecHdr {
                        len: 0,
                        set_idx: s as u16,
                        flags: AGGREC_PLAIN,
                        hash64: sift_rs_par_plain_set_hash(s as u32),
                        key: CSiftInlineKey16::default(),
                    };
                    loop {
                        let more = has_tail
                            && tail_build(
                                &mut *l_ptr,
                                opt_slice((*set_ptr).plain, naggs),
                                &mut out_vec[..naggs],
                                &mut tc,
                            )?;
                        let len = maxalign(base + (*l_ptr).tail.len);
                        check_record_size(len)?;
                        h.len = len as u32;
                        let rec = rec_room(&mut *l_ptr, len)?;
                        let mut cur = crate::common::ByteCursor::new(opt_slice_mut(rec, len));
                        cur.put_pod(&h);
                        let src_acc = if has_tail { out_vec.as_ptr() } else { (*set_ptr).plain };
                        cur.put_bytes(opt_slice(src_acc.cast::<u8>(), accs));
                        if (*l_ptr).tail.len != 0 {
                            cur.put_bytes(opt_slice((*l_ptr).tail.buf, (*l_ptr).tail.len));
                        }
                        if len > cur.pos() {
                            cur.put_zero(len - cur.pos());
                        }
                        c_try(|| put_fn(sarg, rec, h.len))?;
                        if !more {
                            break;
                        }
                    }
                    opt_slice_mut((*set_ptr).plain.cast::<u8>(), accs).fill(0);
                } else {
                    let dk = !(*g_ptr).gkeys.is_null();
                    let fixed = !dk && !(*set_ptr).wide && !has_tail && sink.room.is_some();
                    let has_cmp = (*set_ptr).is_compact();
                    group_compact_flush(&mut *g_ptr, SetIndex::at(s as u32))?;
                    for slot in (*set_ptr).ht.groups() {
                        let (slot_hash, slot_key) = (slot.hash64, slot.key);
                        let mut h = CSiftAggRecHdr {
                            len: 0,
                            set_idx: s as u16,
                            flags: if (*set_ptr).wide { AGGREC_WIDE } else { 0 },
                            hash64: slot_hash,
                            key: CSiftInlineKey16 { u64s: slot_key },
                        };
                        let acc = (*set_ptr).ht.state_ptr(slot).cast::<Acc>();
                        if fixed {
                            let room_fn = sift_pg_base::guard::require_cb(sink.room, "room")?;
                            let rm = c_try(|| room_fn(sarg, slot_hash, base as u32))?;
                            if !rm.is_null() {
                                h.len = base as u32;
                                sift_pg_base::guard::copy_opt(
                                    (&raw const h).cast::<u8>(),
                                    rm,
                                    size_of::<CSiftAggRecHdr>(),
                                );
                                sift_pg_base::guard::copy_opt(
                                    acc.cast::<u8>(),
                                    rm.add(size_of::<CSiftAggRecHdr>()),
                                    accs,
                                );
                                continue;
                            }
                        }
                        let (kb, klen): (*const u8, usize) = if dk {
                            let mut ky = [0i64; SIFT_AGG_MAX_KEYS];
                            let mut st: [CSiftAggStrIn; SIFT_AGG_MAX_KEYS] = FromZeros::new_zeroed();
                            let mut nl = 0u64;
                            group_slot_keys(
                                &*g_ptr,
                                &*set_ptr,
                                &slot_key,
                                ky.as_mut_ptr(),
                                st.as_mut_ptr().cast(),
                                &raw mut nl,
                            );
                            c_try(|| sift_hbytes_reset(&mut (*l_ptr).keys))?;
                            h.hash64 = group_keys_put(
                                (*g_ptr).gkeys.cast::<sift_abi::handles::SiftAggGenKeys>().as_mut(),
                                &*set_ptr,
                                &ky,
                                &st,
                                nl,
                                &mut (*l_ptr).keys,
                            )?;
                            h.flags = AGGREC_DATUM_KEYS;
                            h.key.u64s[0] = nl;
                            ((*l_ptr).keys.buf, (*l_ptr).keys.len)
                        } else {
                            let mut wl = 0u32;
                            let p = if (*set_ptr).wide {
                                sift_ht_wide_key(&raw const (*set_ptr).ht, slot, &raw mut wl)
                            } else {
                                ptr::null()
                            };
                            if (h.flags & AGGREC_WIDE) != 0 {
                                h.key.u64s[0] = slot_key[1];
                                h.key.u64s[1] = u64::from(wl);
                            }
                            (p, wl as usize)
                        };
                        let mut tc = TailCur { j: 0, first: true };
                        loop {
                            let more = has_tail
                                && tail_build(&mut *l_ptr, opt_slice(acc, naggs), &mut out_vec[..naggs], &mut tc)?;
                            let rl = maxalign(base + klen + (*l_ptr).tail.len);
                            check_record_size(rl)?;
                            h.len = rl as u32;
                            let rec = rec_room(&mut *l_ptr, rl)?;
                            if rl > base + klen {
                                opt_slice_mut(rec.add(base + klen), rl - base - klen).fill(0);
                            }
                            if klen != 0 {
                                sift_pg_base::guard::copy_opt(kb, rec.add(base), klen);
                            }
                            if (*l_ptr).tail.len != 0 {
                                sift_pg_base::guard::copy_opt(
                                    (*l_ptr).tail.buf,
                                    rec.add(base + klen),
                                    (*l_ptr).tail.len,
                                );
                            }
                            sift_pg_base::guard::copy_opt(
                                (&raw const h).cast::<u8>(),
                                rec,
                                size_of::<CSiftAggRecHdr>(),
                            );
                            let src_acc = if has_tail { out_vec.as_ptr() } else { acc };
                            sift_pg_base::guard::copy_opt(
                                src_acc.cast::<u8>(),
                                rec.add(size_of::<CSiftAggRecHdr>()),
                                accs,
                            );
                            c_try(|| put_fn(sarg, rec, h.len))?;
                            if !more {
                                break;
                            }
                        }
                    }
                    sift_ht_clear(&raw mut (*set_ptr).ht);
                    if ((*set_ptr).ht.bytes() as u64) >= sift_agg_par_share((*e_ptr).hdr)
                        && (*set_ptr).ht.capacity() > SIFT_HT_MIN_SLOTS
                    {
                        let target = ((*set_ptr).ht.capacity() / 2).max(SIFT_HT_MIN_SLOTS);
                        c_try(|| sift_ht_shrink_to(&raw mut (*set_ptr).ht, target))?;
                    }
                    if has_cmp {
                        (*set_ptr).cmp_off = false;
                    }
                }
            }
            {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l_ptr).cx);
                if !(*l_ptr).rec.is_null() {
                    c_try(|| pfree((*l_ptr).rec.cast()))?;
                }
                (*l_ptr).rec = ptr::null_mut();
                (*l_ptr).rec_cap = 0;
                if !(*g_ptr).gkeys.is_null() {
                    c_try(|| sift_hbytes_free(&mut (*l_ptr).keys))?;
                }
                c_try(|| sift_hbytes_free(&mut (*l_ptr).tail))?;
            }
            group_reset_state(&mut *g_ptr, AGG_RESET_EXPORT)
        });
    }
}
fn merge_rec(l: &mut CParLocal, h: &CSiftAggRecHdr, bytes: &[u8]) -> Result<bool, SiftError> {
    unsafe {
        let g = l.g;
        let rec = bytes.as_ptr();
        if (h.flags & AGGREC_DIST_INT) != 0 {
            if l.dist.is_null() {
                l.dist = c_try(|| sift_agg_par_dist_new(&mut *g))?.cast();
            }
            sift_agg_par_dist_add(&mut *l.dist.cast(), bytes)?;
            return Ok(false);
        }
        let set = &mut *(*g).set_ptr(h.set_idx as usize);
        if (h.flags & AGGREC_DIST) != 0 {
            let payload = rec.add(size_of::<CSiftAggRecHdr>());
            group_dist_add(
                &mut *g,
                SetIndex::at(h.set_idx as u32),
                h.key.u64s[0] as u32,
                payload,
                h.key.u64s[1] as u32,
            )?;
            return Ok(false);
        }
        let naggs = (&*(*l.env).spec).calls.len();
        let accs_off = size_of::<CSiftAggRecHdr>();
        let kb_off = accs_off + naggs * size_of::<Acc>();
        let accs = opt_slice(rec.add(accs_off).cast::<Acc>(), naggs);
        let kb = rec.add(kb_off);
        let mut tail = &bytes[kb_off..];
        if (h.flags & AGGREC_PLAIN) != 0 {
            combine_accs(l, opt_slice_mut(set.plain, naggs), accs, tail)?;
            set.plain_row = true;
            return Ok(false);
        }
        let mut found = false;
        let slot = if (h.flags & AGGREC_DATUM_KEYS) != 0 {
            let (layout, ht) = crate::spill::group::SetKeys::split(set);
            group_keys_take(&mut *g, layout, ht, h.key.u64s[0], &mut tail)?
        } else if (h.flags & AGGREC_WIDE) != 0 {
            let kl = h.key.u64s[1] as u32;
            tail = &tail[kl as usize..];
            c_try(|| sift_ht_upsert_wide(&mut set.ht, h.hash64, kb.cast(), kl, h.key.u64s[0], &raw mut found))?
        } else {
            c_try(|| sift_ht_upsert(&raw mut set.ht, h.hash64, (&raw const h.key).cast(), &raw mut found))?
        };
        let dst = opt_slice_mut(set.ht.state_ptr(slot).cast::<Acc>(), naggs);
        combine_accs(l, dst, accs, tail)?;
        Ok(true)
    }
}
unsafe extern "C" fn par_lmerge(loc: *mut c_void, rec: *const u8) {
    unsafe {
        pwt_pg_entry(|| {
            let l = &mut *loc.cast::<CParLocal>();
            let g = l.g;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*g).cx);
            group_sets_unfold(&mut *g)?;
            for i in 0..(*g).nsets() {
                group_compact_flush(&mut *g, SetIndex::at(i as u32))?;
            }
            let h = &*rec.cast::<CSiftAggRecHdr>();
            if merge_rec(l, h, opt_slice(rec, h.len as usize))? {
                group_spill_if_over(&mut *g)?;
            }
            Ok(())
        });
    }
}
struct MBatch {
    n: usize,
    si: u16,
    rec: [*const u8; 32],
    hash: [u64; 32],
    key: [CSiftInlineKey16; 32],
    slot: [*mut CSiftAggSlot64; 32],
}
impl MBatch {
    fn new() -> Self {
        Self {
            n: 0,
            si: 0,
            rec: [ptr::null(); 32],
            hash: [0; 32],
            key: [CSiftInlineKey16::default(); 32],
            slot: [ptr::null_mut(); 32],
        }
    }
    fn flush(&mut self, l: &mut CParLocal) -> Result<(), SiftError> {
        if self.n == 0 {
            return Ok(());
        }
        unsafe {
            let set = &mut *(*l.g).set_ptr(self.si as usize);
            let naggs = (&*(*l.env).spec).calls.len();
            let accs_bytes = naggs * size_of::<Acc>();
            let n = self.n as u32;
            c_try(|| {
                sift_ht_upsert_batch(
                    &mut set.ht,
                    self.hash.as_ptr(),
                    self.key.as_ptr().cast(),
                    n,
                    self.slot.as_mut_ptr(),
                );
            })?;
            for i in 0..self.n {
                let rlen = (*self.rec[i].cast::<CSiftAggRecHdr>()).len as usize;
                let dst = opt_slice_mut(set.ht.state_ptr(self.slot[i]).cast::<Acc>(), naggs);
                let src = opt_slice(self.rec[i].add(size_of::<CSiftAggRecHdr>()).cast::<Acc>(), naggs);
                let tail_off = size_of::<CSiftAggRecHdr>() + accs_bytes;
                let tail = opt_slice(self.rec[i].add(tail_off), rlen.saturating_sub(tail_off));
                combine_accs(l, dst, src, tail)?;
            }
            self.n = 0;
        }
        Ok(())
    }
}
unsafe extern "C" fn par_lmerge_blk(loc: *mut c_void, blk: *const u8, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let l = &mut *loc.cast::<CParLocal>();
            let g = l.g;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*g).cx);
            let mut b = MBatch::new();
            let mut grps = false;
            group_sets_unfold(&mut *g)?;
            for i in 0..(*g).nsets() {
                group_compact_flush(&mut *g, SetIndex::at(i as u32))?;
            }
            let mut rem = opt_slice(blk, len as usize);
            let special = AGGREC_WIDE | AGGREC_DIST | AGGREC_PLAIN | AGGREC_DIST_INT | AGGREC_DATUM_KEYS;
            while !rem.is_empty() {
                let rp = rem.as_ptr();
                let h = &*rp.cast::<CSiftAggRecHdr>();
                if (h.flags & special) != 0 || (*(*g).set_ptr(h.set_idx as usize)).ht.lock_at() != 0 {
                    b.flush(l)?;
                    grps |= merge_rec(l, h, &rem[..h.len as usize])?;
                } else {
                    if b.n != 0 && b.si != h.set_idx {
                        b.flush(l)?;
                    }
                    b.si = h.set_idx;
                    b.rec[b.n] = rp;
                    b.hash[b.n] = h.hash64;
                    b.key[b.n] = h.key;
                    b.n += 1;
                    grps = true;
                    if b.n == 32 {
                        b.flush(l)?;
                    }
                }
                rem = &rem[h.len as usize..];
            }
            b.flush(l)?;
            if grps {
                group_spill_if_over(&mut *g)?;
            }
            Ok(())
        });
    }
}
unsafe extern "C" fn par_lpresize(loc: *mut c_void, n: u64) {
    unsafe {
        pwt_pg_entry(|| {
            let l = &*loc.cast::<CParLocal>();
            let g = &mut *l.g;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.cx);
            let entry_bytes = (size_of::<CSiftAggSlot64>() + 1 + (g.stride as usize)) as u64;
            let cap = sift_agg_exec::par::exec::par_presize_slots(g.budget, g.dist_budget, entry_bytes, n);
            if g.ndist() == 0 && !(*l.env).lean {
                for set in g.sets_mut() {
                    if set.nk > 0 {
                        c_try(|| sift_ht_presize(&raw mut set.ht, cap))?;
                    }
                }
            }
            Ok(())
        });
    }
}
unsafe extern "C" fn par_lbound(loc: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let g = &mut *(*loc.cast::<CParLocal>()).g;
            g.dist_put = None;
            g.dist_arg = ptr::null_mut();
            if !g.r#gen.is_null() {
                (*g.r#gen).limit = g.budget;
            }
            if test_phase_gate() != 0 {
                elog_str(PG_LOG, &format!("ADMIT {} {} bound grant={}", test_phase_gate(), my_proc_pid(), g.budget))?;
            }
            Ok(())
        });
    }
}
unsafe extern "C" fn par_lfin(loc: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let l = &*loc.cast::<CParLocal>();
            if !l.dist.is_null() {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l.g).cx);
                sift_agg_par_dist_flush(&mut *l.dist.cast())?;
            }
            c_try(|| sift_agg_group_finish(l.g))
        });
    }
}
unsafe extern "C" fn par_lnext(loc: *mut c_void, v: *mut u64, nl: *mut bool) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let l = &*loc.cast::<CParLocal>();
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l.env).tuple_cx);
            c_try(|| sift_agg_group_next(l.g, v.cast(), nl))
        })
    }
}
unsafe extern "C" fn par_loffer(loc: *mut c_void, tk: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let g = (*loc.cast::<CParLocal>()).g;
            sift_agg_topk_run_offer_groups(&mut *tk.cast(), &mut *g, None)
        });
    }
}
unsafe extern "C" fn par_ldcnt(loc: *const c_void, sl: u32) -> u64 {
    unsafe {
        pwt_pg_entry(|| {
            let l = &*loc.cast::<CParLocal>();
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*l.g).cx);
            if !l.dist.is_null() {
                sift_agg_par_dist_count(&mut *l.dist.cast(), sl)
            } else {
                group_dist_count(&mut *l.g, sl)
            }
        })
    }
}
unsafe extern "C" fn par_lreset(loc: *mut c_void) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            let l = &*loc.cast::<CParLocal>();
            let g = &*l.g;
            if g.spilled || g.frozen {
                return Ok(false);
            }
            if !l.dist.is_null() {
                sift_agg_par_dist_reset(&mut *l.dist.cast());
            }
            group_reset_state(&mut *l.g, AGG_RESET_RECYCLE)?;
            Ok(true)
        })
    }
}
unsafe extern "C" fn par_lset_dist(loc: *mut c_void, sl: u32, tot: u64) {
    unsafe {
        let g = (*loc.cast::<CParLocal>()).g;
        if !group_dist_valued(&*g, sl) {
            let g = &*g;
            let dagg = g.daggs()[sl as usize] as usize;
            (*(*g.set_ptr(0)).plain.add(dagg)).v0 = tot;
        }
    }
}
unsafe extern "C" fn par_ltake_sums(into: *mut c_void, from: *const c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let f = &*from.cast::<CParLocal>();
            let (fg, tg, e) = (&*f.g, &*(*into.cast::<CParLocal>()).g, &*f.env);
            let aggs = &(&*e.spec).calls[..];
            let naggs = aggs.len();
            let (daggs, ops) = (fg.daggs(), opt_slice(e.op, naggs));
            let (dsts, srcs) = (opt_slice_mut((*tg.set_ptr(0)).plain, naggs), opt_slice((*fg.set_ptr(0)).plain, naggs));
            for (k, &dagg) in daggs.iter().enumerate() {
                if group_dist_valued(&*f.g, k as u32) {
                    let da = dagg as usize;
                    let nan = sift_agg_nan_op(&aggs[da]);
                    sift_agg_acc_combine(ops[da], nan, &mut dsts[da], &srcs[da]).map_err(fold_error)?;
                }
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_par_engine_make(
    eng: *mut CSiftAggParEngine,
    sp: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    tcx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    hdr: *mut CSiftAggParDsmHdr,
    srcs: *const CSiftAggScanSrc,
    star: *mut c_void,
    snap: *mut sift_abi::HostSnap,
) {
    unsafe {
        pwt_pg_entry(|| {
            let (sp_r, hdr_r) = (&*sp, ParHdr::from_raw(hdr));
            let e = &mut *mcxt_alloc0(&*cx, size_of::<CParEnv>())?.cast::<CParEnv>();
            e.spec = sp;
            e.part_spec = *sp_r;
            e.scan_spec = *sp_r;
            e.cx = cx;
            e.scan_cx = c_try(|| sift_mem_allocset_exact_create(cx, c"sift agg parallel scan".as_ptr()))?.cast();
            e.desc = desc.cast();
            e.tuple_cx = tcx;
            e.hdr = hdr;
            e.sources = srcs;
            e.star = star;
            e.nsources = hdr_r.n_children;
            e.snap = snap;
            if let Some(reader) = par_reader(hdr_r)? {
                let storage = mcxt_alloc(&*cx, core::mem::size_of_val(&reader))?;
                storage.cast::<super::units::CSiftAggParReader>().write(reader);
                e.reader = storage.cast();
            }
            e.scan = if hdr_r.n_children != 0 {
                mcxt_alloc0(&*cx, (hdr_r.n_children as usize) * size_of::<*mut c_void>())?.cast()
            } else {
                ptr::null_mut()
            };
            e.lean = sift_agg_par_dist_lean(&*sp);
            e.op = mcxt_alloc(&*cx, sp_r.calls.len().max(1) * size_of::<u32>())?.cast();
            let (part_groups, scan_groups) = par_groups_est_split(
                u64::from(sp_r.groups_est),
                hdr_r.radix_nparts,
                sift_agg_par_share(hdr),
                scan_group_bytes(sp_r),
            );
            (e.part_spec.groups_est, e.scan_spec.groups_est) = (part_groups as u32, scan_groups as u32);
            sift_mem_init_slice(
                (&raw mut e.owner).cast(),
                c"agg_participant".as_ptr(),
                cx,
                false,
                SIFT_BUDGET_HASH_MEM,
                hdr_r.mem_budget.slot_bytes as usize,
            );
            sift_mem_init_slice(
                (&raw mut e.scan_mt).cast(),
                c"agg_scan".as_ptr(),
                e.scan_cx,
                false,
                SIFT_BUDGET_HASH_MEM,
                hdr_r.mem_budget.slot_bytes as usize,
            );
            e.scan_mt.parent = &raw mut e.owner;
            let naggs = sp_r.calls.len();
            let aggs = &sp_r.calls[..naggs];
            let ops = opt_slice_mut(e.op, naggs);
            for (j, a) in aggs.iter().enumerate() {
                ops[j] = group_acc_op(a);
                e.has_tail |= agg_has_record_tail(a);
            }
            let has_unmatched = !sp_r.ext.is_null() && {
                let ext = &*sp_r.ext;
                ext.dim[..ext.ndims as usize].iter().any(|d| mode_preserves_dim(d.mode as i32))
            };
            *eng = CSiftAggParEngine {
                env: ptr::from_mut(e).cast(),
                local_new: Some(par_lnew),
                scan_new: Some(par_snew),
                local_free: Some(par_lfree),
                scan_hook: Some(par_shook),
                scan_morsel: Some(par_smorsel),
                scan_unmatched: has_unmatched.then_some(par_sunmatched),
                local_load: Some(par_lload),
                local_groups: Some(par_lgroups),
                local_export: Some(par_lexport),
                local_merge: Some(par_lmerge),
                local_merge_block: Some(par_lmerge_blk),
                local_bound: Some(par_lbound),
                local_presize: Some(par_lpresize),
                local_finish: Some(par_lfin),
                local_next: Some(par_lnext),
                local_offer: Some(par_loffer),
                local_dist_count: Some(par_ldcnt),
                local_set_dist: Some(par_lset_dist),
                local_take_sums: Some(par_ltake_sums),
                local_reset: Some(par_lreset),
            };
            Ok(())
        });
    }
}
pub fn sift_agg_par_local_cap(e: &CParEnv, bgt: u64) -> u64 {
    unsafe {
        let h = &*e.hdr;
        sift_rs_par_local_cap(
            h.mem_budget.slot_bytes,
            bgt,
            e.direct_bytes,
            e.scan_bytes,
            u32::from(h.strategy) == SAGG_P_RADIX_UNGROUPED_DIST,
        )
    }
}
pub unsafe extern "C" fn sift_agg_par_local_group(loc: *mut CParLocal) -> *mut CSiftAggGroup {
    unsafe {
        pwt_pg_entry(|| {
            let l = &mut *loc;
            scan_into_inner(&mut *l)?;
            Ok(l.g)
        })
    }
}
pub fn sift_agg_par_merge_group(r: &mut CSiftAggParRun, g: &mut CSiftAggGroup) {
    unsafe {
        pwt_pg_entry(|| {
            let mut into: CParLocal = FromZeros::new_zeroed();
            into.env = (*(*r).eng).env.cast();
            into.g = g;
            for i in 0..g.nsets() {
                if g.sets()[i as usize].nk > 0 {
                    group_table_only(g, SetIndex::at(i as u32))?;
                }
            }
            let r = &mut *r;
            for p in 0..(*r.coord).n_parts {
                merge_part_keep_inner(r, (&raw mut into).cast(), p, false)?;
            }
            if !into.dist.is_null() {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*g).cx);
                sift_agg_par_dist_flush(&mut *into.dist.cast())?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_par_engine_end(eng: *mut CSiftAggParEngine) {
    unsafe {
        pwt_pg_entry(|| {
            let e = &mut *(*eng).env.cast::<CParEnv>();
            let n = e.nsources as usize;
            let scans = opt_slice_mut(e.scan, n);
            let srcs = opt_slice(e.sources, n);
            for (k, sc) in scans.iter_mut().enumerate() {
                if !sc.is_null() {
                    let end_fn = sift_pg_base::guard::require_cb(sift_agg_src_par(&srcs[k])?.end, "end")?;
                    let cur = *sc;
                    c_try(|| end_fn(cur))?;
                    if test_phase_gate() != 0 {
                        elog_str(
                            PG_LOG,
                            &format!("ADMIT {} {} source_end child={}", test_phase_gate(), my_proc_pid(), k),
                        )?;
                    }
                    *sc = ptr::null_mut();
                }
            }
            if !e.reader.is_null() {
                let reader = core::mem::replace(&mut e.reader, ptr::null_mut());
                par_reader_close(Some(reader.cast::<super::units::CSiftAggParReader>().read()))?;
                c_try(|| crate::pg::externs::pfree(reader.cast()))?;
            }
            Ok(())
        });
    }
}
