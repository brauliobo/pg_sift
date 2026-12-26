//! Parallel group-fold engine (`ParEnv`, `ParLocal`, `sift_agg_par_engine_make`,
//! `sift_agg_par_local_cap`, `sift_agg_par_local_group`, `sift_agg_par_merge_group`,
//! `sift_agg_par_engine_end`) (replaces `src/host_pg/agg_exec_par_exec_b.c`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg::exec::abi::agg::CAggAcc;
use crate::agg::exec::abi::spec::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::abi::vec::{CSiftAggSlot64, SIFT_HT_MIN_SLOTS};
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::group::fast::CSiftInlineKey16;
use crate::agg::exec::group::rec::CSiftAggStrIn;
use crate::agg::exec::hash::table::sift_ht_clear;
use crate::agg::exec::par::exec_bridges::sift_rs_par_presize_slots;
use crate::agg::exec::spill::group::group_slot_keys;
use crate::agg::exec::unnest::tail::sift_rs_par_groups_est_split;
use crate::r3_apv_ffi::par_coord::{sift_rs_par_local_cap, sift_rs_par_plain_set_hash};
use crate::r3_core_ffi::memtrack::sift_mem_init_slice;

use crate::agg::exec::abi::{
    par::{
        AGG_RESET_EXPORT, AGG_RESET_RECYCLE, AGGREC_DATUM_KEYS, AGGREC_DIST, AGGREC_DIST_INT,
        AGGREC_PLAIN, AGGREC_WIDE, CParEnv, CParLocal, CSiftAggParDsmHdr, CSiftAggParEngine,
        CSiftAggParRun, CSiftAggRecHdr, CSiftAggRecSink, PG_LOG, SAGG_P_RADIX_UNGROUPED_DIST,
        SIFT_BUDGET_HASH_MEM,
    },
    win_topn::{CAggGen, CSiftAggScanSrc},
};
use crate::agg::exec::par::dist::{
    check_record_size, sift_agg_par_dist_add, sift_agg_par_dist_count, sift_agg_par_dist_export,
    sift_agg_par_dist_flush, sift_agg_par_dist_lean, sift_agg_par_dist_new,
    sift_agg_par_dist_reset,
};
use crate::agg::exec::par::exec::{merge_part_keep_inner, sift_agg_par_share};
use crate::agg::exec::par::node::sift_agg_src_par;
use crate::agg::exec::par::units::{sift_agg_par_reader, sift_agg_par_reader_close};
use crate::{
    agg::exec::{
        abi::pg_leaves::{
            c_try, elog_str, group_acc_op, group_compact_flush, group_dist_add, group_dist_count,
            group_dist_dict_drain, group_dist_flush_set, group_dist_valued, group_keys_put,
            group_keys_take, group_reset_state, group_sets_settle, group_sets_unfold,
            group_spill_if_over, group_table_only, mcxt_alloc, mcxt_alloc0, mcxt_switch,
            my_proc_pid, pwt_pg_entry, sift_agg_acc_combine, sift_agg_nan_op,
            sift_agg_topk_run_offer_groups, sift_hbytes_free, sift_hbytes_init, sift_hbytes_reset,
            sift_ht_bytes, sift_ht_ext, sift_ht_wide_key, test_phase_gate,
        },
        generic::exports::agg_gen_hold,
        vexpr::host::{
            sift_ht_presize, sift_ht_shrink_to, sift_ht_upsert, sift_ht_upsert_batch,
            sift_ht_upsert_wide,
        },
    },
    pg::externs::pfree,
    r3_apv_ffi::core_a::group_node::{
        sift_agg_group_finish, sift_agg_group_may_overflow, sift_agg_group_next,
    },
    sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
};

use crate::agg::exec::par::fold::*;

unsafe extern "C" fn par_lexport(loc: *mut c_void, sink: *const CSiftAggRecSink) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let e = (*l).env;
            let g = (*l).g;
            let naggs = (*(*e).spec).naggs as usize;
            let accs = naggs * size_of::<CAggAcc>();
            let base = size_of::<CSiftAggRecHdr>() + accs;
            let put_fn = (*sink).put.unwrap_or_else(|| unreachable!());
            let sarg = (*sink).arg;
            if (*l).scanning && (*g).ndist > 0 {
                let sp = (*e).dist_put;
                let sa = (*e).relief_arg;
                (*e).dist_put = (*sink).put;
                (*e).relief_arg = sarg;
                let res = (|| -> Result<(), SiftError> {
                    for s in 0..((*g).nsets as usize) {
                        let set = (*g).set.add(s);
                        group_dist_flush_set(g, set)?;
                    }
                    Ok(())
                })();
                (*e).dist_put = sp;
                (*e).relief_arg = sa;
                res?;
            }
            group_sets_settle(g)?;
            if sift_agg_group_may_overflow(g) {
                (*(*e).hdr).overflow_risk.store(1, Ordering::Release);
            }
            if (*l).scanning && (*e).lean {
                let do_p = (*l).dist_out;
                c_try(|| sift_agg_par_dist_export(do_p.cast(), put_fn, sarg))?;
            } else if !(*l).seen.is_null() {
                group_dist_dict_drain(g, park_dist_cb, l.cast())?;
            }
            if !(*g).r#gen.is_null() {
                let g_gen = (*g).r#gen;
                c_try(|| agg_gen_hold(g_gen))?;
            }
            let mut out_vec = if (*e).has_tail {
                vec![CAggAcc::default(); naggs.max(1)]
            } else {
                Vec::new()
            };
            for s in 0..((*g).nsets as usize) {
                let set = (*g).set.add(s);
                if (*set).nk == 0 {
                    let mut tc = TailCur { j: 0, first: true };
                    let mut h = CSiftAggRecHdr {
                        len: 0,
                        set_idx: s as u16,
                        flags: AGGREC_PLAIN,
                        hash64: sift_rs_par_plain_set_hash(s as u32),
                        key: CSiftInlineKey16::default(),
                    };
                    loop {
                        let more = (*e).has_tail
                            && tail_build(
                                l,
                                (*set).plain,
                                out_vec.as_mut_ptr(),
                                &raw mut (*l).tail,
                                &mut tc,
                            )?;
                        let len = maxalign(base + (*l).tail.len);
                        check_record_size(len)?;
                        h.len = len as u32;
                        let rec = rec_room(l, len)?;
                        ptr::copy_nonoverlapping(
                            (&raw const h).cast::<u8>(),
                            rec,
                            size_of::<CSiftAggRecHdr>(),
                        );
                        let src_acc = if (*e).has_tail {
                            out_vec.as_ptr()
                        } else {
                            (*set).plain
                        };
                        ptr::copy_nonoverlapping(
                            src_acc.cast::<u8>(),
                            rec.add(size_of::<CSiftAggRecHdr>()),
                            accs,
                        );
                        if len > base {
                            ptr::write_bytes(rec.add(base), 0, len - base);
                        }
                        if (*l).tail.len != 0 {
                            ptr::copy_nonoverlapping((*l).tail.buf, rec.add(base), (*l).tail.len);
                        }
                        c_try(|| put_fn(sarg, rec, h.len))?;
                        if !more {
                            break;
                        }
                    }
                    ptr::write_bytes((*set).plain.cast::<u8>(), 0, accs);
                } else {
                    let dk = !(*g).gkeys.is_null();
                    let fixed = !dk && !(*set).wide && !(*e).has_tail && (*sink).room.is_some();
                    let has_cmp = !(*set).cmp.is_null();
                    group_compact_flush(g, set)?;
                    let cap = (*set).ht.capacity as usize;
                    for idx in 0..cap {
                        if *(*set).ht.ctrl.add(idx) == 0 {
                            continue;
                        }
                        let slot = (*set).ht.slots.add(idx);
                        let mut h = CSiftAggRecHdr {
                            len: 0,
                            set_idx: s as u16,
                            flags: if (*set).wide { AGGREC_WIDE } else { 0 },
                            hash64: (*slot).hash64,
                            key: CSiftInlineKey16 { u64s: (*slot).key },
                        };
                        let acc = sift_ht_ext(&raw const (*set).ht, slot).cast::<CAggAcc>();
                        if fixed {
                            let room_fn = (*sink).room.unwrap_or_else(|| unreachable!());
                            let rm = c_try(|| room_fn(sarg, (*slot).hash64, base as u32))?;
                            if !rm.is_null() {
                                h.len = base as u32;
                                ptr::copy_nonoverlapping(
                                    (&raw const h).cast::<u8>(),
                                    rm,
                                    size_of::<CSiftAggRecHdr>(),
                                );
                                ptr::copy_nonoverlapping(
                                    acc.cast::<u8>(),
                                    rm.add(size_of::<CSiftAggRecHdr>()),
                                    accs,
                                );
                                continue;
                            }
                        }
                        let (kb, klen): (*const u8, usize) = if dk {
                            let mut ky = [0i64; SIFT_AGG_MAX_KEYS];
                            let mut st: [CSiftAggStrIn; SIFT_AGG_MAX_KEYS] = core::mem::zeroed();
                            let mut nl = 0u64;
                            group_slot_keys(
                                g.cast(),
                                set.cast(),
                                (&raw const (*set).ht).cast(),
                                slot.cast(),
                                ky.as_mut_ptr(),
                                st.as_mut_ptr().cast(),
                                &raw mut nl,
                            );
                            c_try(|| sift_hbytes_reset(&raw mut (*l).keys))?;
                            h.hash64 = group_keys_put(
                                g,
                                set,
                                ky.as_ptr(),
                                st.as_ptr(),
                                nl,
                                &raw mut (*l).keys,
                            )?;
                            h.flags = AGGREC_DATUM_KEYS;
                            h.key.u64s[0] = nl;
                            ((*l).keys.buf, (*l).keys.len)
                        } else {
                            let mut wl = 0u32;
                            let p = if (*set).wide {
                                sift_ht_wide_key(&raw const (*set).ht, slot, &raw mut wl)
                            } else {
                                ptr::null()
                            };
                            if (h.flags & AGGREC_WIDE) != 0 {
                                h.key.u64s[0] = (*slot).key[1];
                                h.key.u64s[1] = u64::from(wl);
                            }
                            (p, wl as usize)
                        };
                        let mut tc = TailCur { j: 0, first: true };
                        loop {
                            let more = (*e).has_tail
                                && tail_build(
                                    l,
                                    acc,
                                    out_vec.as_mut_ptr(),
                                    &raw mut (*l).tail,
                                    &mut tc,
                                )?;
                            let rl = maxalign(base + klen + (*l).tail.len);
                            check_record_size(rl)?;
                            h.len = rl as u32;
                            let rec = rec_room(l, rl)?;
                            if rl > base + klen {
                                ptr::write_bytes(rec.add(base + klen), 0, rl - base - klen);
                            }
                            if klen != 0 {
                                ptr::copy_nonoverlapping(kb, rec.add(base), klen);
                            }
                            if (*l).tail.len != 0 {
                                ptr::copy_nonoverlapping(
                                    (*l).tail.buf,
                                    rec.add(base + klen),
                                    (*l).tail.len,
                                );
                            }
                            ptr::copy_nonoverlapping(
                                (&raw const h).cast::<u8>(),
                                rec,
                                size_of::<CSiftAggRecHdr>(),
                            );
                            let src_acc = if (*e).has_tail { out_vec.as_ptr() } else { acc };
                            ptr::copy_nonoverlapping(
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
                    sift_ht_clear(&raw mut (*set).ht);
                    if (sift_ht_bytes(&raw const (*set).ht) as u64) >= sift_agg_par_share((*e).hdr)
                        && (*set).ht.capacity > SIFT_HT_MIN_SLOTS
                    {
                        let target = ((*set).ht.capacity / 2).max(SIFT_HT_MIN_SLOTS);
                        c_try(|| sift_ht_shrink_to(&raw mut (*set).ht, target))?;
                    }
                    if has_cmp {
                        (*set).cmp_off = false;
                    }
                }
            }
            let old = mcxt_switch((*l).cx);
            let reset_res = (|| -> Result<(), SiftError> {
                if !(*l).rec.is_null() {
                    let rp = (*l).rec.cast::<c_void>();
                    c_try(|| pfree(rp))?;
                }
                (*l).rec = ptr::null_mut();
                (*l).rec_cap = 0;
                if !(*g).gkeys.is_null() {
                    let lcx = (*l).cx;
                    c_try(|| {
                        sift_hbytes_free(&raw mut (*l).keys);
                        sift_hbytes_init(&raw mut (*l).keys, lcx);
                    })?;
                }
                let lcx = (*l).cx;
                c_try(|| {
                    sift_hbytes_free(&raw mut (*l).tail);
                    sift_hbytes_init(&raw mut (*l).tail, lcx);
                })
            })();
            mcxt_switch(old);
            reset_res?;
            group_reset_state(g, AGG_RESET_EXPORT)
        });
    }
}

unsafe fn merge_rec(l: *mut CParLocal, rec: *const u8) -> Result<bool, SiftError> {
    // SAFETY: decodes one record header + payload and merges into `l->g`.
    unsafe {
        let g = (*l).g;
        let h = &*rec.cast::<CSiftAggRecHdr>();
        if (h.flags & AGGREC_DIST_INT) != 0 {
            if (*l).dist.is_null() {
                (*l).dist = c_try(|| sift_agg_par_dist_new(g))?.cast();
            }
            let dist = (*l).dist;
            c_try(|| sift_agg_par_dist_add(dist.cast(), rec))?;
            return Ok(false);
        }
        let set = (*g).set.add(h.set_idx as usize);
        if (h.flags & AGGREC_DIST) != 0 {
            let payload = rec.add(size_of::<CSiftAggRecHdr>());
            group_dist_add(g, set, h.key.u64s[0] as u32, payload, h.key.u64s[1] as u32)?;
            return Ok(false);
        }
        let accs = rec.add(size_of::<CSiftAggRecHdr>()).cast::<CAggAcc>();
        let kb = rec.add(
            size_of::<CSiftAggRecHdr>()
                + ((*(*(*l).env).spec).naggs as usize) * size_of::<CAggAcc>(),
        );
        let mut tail = kb.cast::<c_char>();
        if (h.flags & AGGREC_PLAIN) != 0 {
            combine_accs(l, (*set).plain, accs, tail)?;
            (*set).plain_row = true;
            return Ok(false);
        }
        let mut found = false;
        let slot = if (h.flags & AGGREC_DATUM_KEYS) != 0 {
            group_keys_take(g, set, &raw mut (*set).ht, h.key.u64s[0], &raw mut tail)?
        } else if (h.flags & AGGREC_WIDE) != 0 {
            let kl = h.key.u64s[1] as u32;
            tail = tail.add(kl as usize);
            c_try(|| {
                sift_ht_upsert_wide(
                    &raw mut (*set).ht,
                    h.hash64,
                    kb.cast(),
                    kl,
                    h.key.u64s[0],
                    &raw mut found,
                )
            })?
        } else {
            c_try(|| {
                sift_ht_upsert(
                    &raw mut (*set).ht,
                    h.hash64,
                    (&raw const h.key).cast(),
                    &raw mut found,
                )
            })?
        };
        let dst = sift_ht_ext(&raw const (*set).ht, slot).cast::<CAggAcc>();
        combine_accs(l, dst, accs, tail)?;
        Ok(true)
    }
}

unsafe extern "C" fn par_lmerge(loc: *mut c_void, rec: *const u8) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            let old = mcxt_switch((*g).cx);
            let res = (|| -> Result<(), SiftError> {
                group_sets_unfold(g)?;
                for s in 0..((*g).nsets as usize) {
                    let set = (*g).set.add(s);
                    group_compact_flush(g, set)?;
                }
                if merge_rec(l, rec)? {
                    group_spill_if_over(g)?;
                }
                Ok(())
            })();
            mcxt_switch(old);
            res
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
    unsafe fn flush(&mut self, l: *mut CParLocal) -> Result<(), SiftError> {
        if self.n == 0 {
            return Ok(());
        }
        // SAFETY: batch-upserts inline keys into `set.ht` and combines accumulators.
        unsafe {
            let set = (*(*l).g).set.add(self.si as usize);
            let accs = ((*(*(*l).env).spec).naggs as usize) * size_of::<CAggAcc>();
            let n = self.n as u32;
            c_try(|| {
                sift_ht_upsert_batch(
                    &raw mut (*set).ht,
                    self.hash.as_ptr(),
                    self.key.as_ptr().cast(),
                    n,
                    self.slot.as_mut_ptr(),
                );
            })?;
            for i in 0..self.n {
                let dst = sift_ht_ext(&raw const (*set).ht, self.slot[i]).cast::<CAggAcc>();
                let src = self.rec[i]
                    .add(size_of::<CSiftAggRecHdr>())
                    .cast::<CAggAcc>();
                let tail = self.rec[i]
                    .add(size_of::<CSiftAggRecHdr>() + accs)
                    .cast::<c_char>();
                combine_accs(l, dst, src, tail)?;
            }
            self.n = 0;
        }
        Ok(())
    }
}

unsafe extern "C" fn par_lmerge_blk(loc: *mut c_void, blk: *const u8, len: u32) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            let old = mcxt_switch((*g).cx);
            let res = (|| -> Result<(), SiftError> {
                let mut b = MBatch::new();
                let mut grps = false;
                group_sets_unfold(g)?;
                for s in 0..((*g).nsets as usize) {
                    let set = (*g).set.add(s);
                    group_compact_flush(g, set)?;
                }
                let mut off = 0u32;
                let special =
                    AGGREC_WIDE | AGGREC_DIST | AGGREC_PLAIN | AGGREC_DIST_INT | AGGREC_DATUM_KEYS;
                while off < len {
                    let rp = blk.add(off as usize);
                    let h = &*rp.cast::<CSiftAggRecHdr>();
                    if (h.flags & special) != 0
                        || (*(*g).set.add(h.set_idx as usize)).ht.lock_at != 0
                    {
                        b.flush(l)?;
                        grps |= merge_rec(l, rp)?;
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
                    off += h.len;
                }
                b.flush(l)?;
                if grps {
                    group_spill_if_over(g)?;
                }
                Ok(())
            })();
            mcxt_switch(old);
            res
        });
    }
}

unsafe extern "C" fn par_lpresize(loc: *mut c_void, n: u64) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            let old = mcxt_switch((*g).cx);
            let res = (|| -> Result<(), SiftError> {
                let entry_bytes = (size_of::<CSiftAggSlot64>() + 1 + ((*g).stride as usize)) as u64;
                let cap = sift_rs_par_presize_slots((*g).budget, (*g).dist_budget, entry_bytes, n);
                if (*g).ndist == 0 && !(*(*l).env).lean {
                    for s in 0..((*g).nsets as usize) {
                        let set = (*g).set.add(s);
                        if (*set).nk > 0 {
                            c_try(|| sift_ht_presize(&raw mut (*set).ht, cap))?;
                        }
                    }
                }
                Ok(())
            })();
            mcxt_switch(old);
            res
        });
    }
}

unsafe extern "C" fn par_lbound(loc: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            (*g).dist_put = None;
            (*g).dist_arg = ptr::null_mut();
            if !(*g).r#gen.is_null() {
                (*(*g).r#gen.cast::<CAggGen>()).limit = (*g).budget;
            }
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} bound grant={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*g).budget
                    ),
                )?;
            }
            Ok(())
        });
    }
}

unsafe extern "C" fn par_lfin(loc: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            let old = mcxt_switch((*g).cx);
            let res = if !(*l).dist.is_null() {
                let d = (*l).dist;
                c_try(|| sift_agg_par_dist_flush(d.cast()))
            } else {
                Ok(())
            };
            mcxt_switch(old);
            res?;
            c_try(|| sift_agg_group_finish(g))
        });
    }
}

unsafe extern "C" fn par_lnext(loc: *mut c_void, v: *mut u64, nl: *mut bool) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let old = mcxt_switch((*(*l).env).tuple_cx);
            let g = (*l).g;
            let res = c_try(|| sift_agg_group_next(g, v.cast(), nl));
            mcxt_switch(old);
            res
        })
    }
}

unsafe extern "C" fn par_loffer(loc: *mut c_void, tk: *mut c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let g = (*loc.cast::<CParLocal>()).g;
            sift_agg_topk_run_offer_groups(tk, g, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        });
    }
}

unsafe extern "C" fn par_ldcnt(loc: *const c_void, sl: u32) -> u64 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            let old = mcxt_switch((*g).cx);
            let res = if !(*l).dist.is_null() {
                let d = (*l).dist;
                c_try(|| sift_agg_par_dist_count(d.cast(), sl))
            } else {
                group_dist_count(g, sl)
            };
            mcxt_switch(old);
            res
        })
    }
}

unsafe extern "C" fn par_lreset(loc: *mut c_void) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            let g = (*l).g;
            if (*g).spilled || (*g).frozen {
                return Ok(false);
            }
            if !(*l).dist.is_null() {
                sift_agg_par_dist_reset((*l).dist.cast());
            }
            group_reset_state(g, AGG_RESET_RECYCLE)?;
            Ok(true)
        })
    }
}

unsafe extern "C" fn par_lset_dist(loc: *mut c_void, sl: u32, tot: u64) {
    // SAFETY: writes final ungrouped distinct count into plain accumulator slot.
    unsafe {
        let g = (*loc.cast::<CParLocal>()).g;
        if !group_dist_valued(g, sl) {
            let dagg = *(*g).dagg.add(sl as usize) as usize;
            (*(*(*g).set).plain.add(dagg)).v0 = tot;
        }
    }
}

unsafe extern "C" fn par_ltake_sums(into: *mut c_void, from: *const c_void) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let f = from.cast::<CParLocal>();
            let fg = (*f).g;
            let tg = (*into.cast::<CParLocal>()).g;
            let e = (*f).env;
            for k in 0..((*fg).ndist as usize) {
                if group_dist_valued(fg, k as u32) {
                    let da = *(*fg).dagg.add(k) as usize;
                    let op = *(*e).op.add(da);
                    let nan = sift_agg_nan_op((*(*e).spec).agg.add(da));
                    let dst = (*(*tg).set).plain.add(da);
                    let src = (*(*fg).set).plain.add(da);
                    c_try(|| sift_agg_acc_combine(op, nan, dst, src))?;
                }
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_engine_make(
    eng: *mut CSiftAggParEngine,
    sp: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    tcx: *mut HostMemCtx,
    desc: *mut c_void,
    hdr: *mut CSiftAggParDsmHdr,
    srcs: *const CSiftAggScanSrc,
    star: *mut c_void,
    snap: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let e = mcxt_alloc0(cx, size_of::<CParEnv>())?.cast::<CParEnv>();
            (*e).spec = sp;
            (*e).part_spec = *sp;
            (*e).scan_spec = *sp;
            (*e).cx = cx;
            (*e).scan_cx = c_try(|| {
                sift_mem_allocset_exact_create(cx.cast(), c"sift agg parallel scan".as_ptr())
            })?
            .cast();
            (*e).desc = desc;
            (*e).tuple_cx = tcx;
            (*e).hdr = hdr;
            (*e).sources = srcs;
            (*e).star = star;
            (*e).nsources = (*hdr).n_children;
            (*e).snap = snap;
            (*e).reader = c_try(|| sift_agg_par_reader(hdr))?.cast();
            (*e).scan = if (*hdr).n_children != 0 {
                mcxt_alloc0(cx, ((*hdr).n_children as usize) * size_of::<*mut c_void>())?.cast()
            } else {
                ptr::null_mut()
            };
            (*e).lean = sift_agg_par_dist_lean(sp);
            (*e).op = mcxt_alloc(cx, ((*sp).naggs.max(1) as usize) * size_of::<u32>())?.cast();
            sift_rs_par_groups_est_split(
                u64::from((*sp).groups_est),
                (*hdr).radix_nparts,
                sift_agg_par_share(hdr),
                scan_group_bytes(&*sp),
                &raw mut (*e).part_spec.groups_est,
                &raw mut (*e).scan_spec.groups_est,
            );
            sift_mem_init_slice(
                (&raw mut (*e).owner).cast(),
                c"agg_participant".as_ptr(),
                cx.cast(),
                false,
                SIFT_BUDGET_HASH_MEM as i32,
                (*hdr).mem_budget.slot_bytes as usize,
            );
            sift_mem_init_slice(
                (&raw mut (*e).scan_mt).cast(),
                c"agg_scan".as_ptr(),
                (*e).scan_cx.cast(),
                false,
                SIFT_BUDGET_HASH_MEM as i32,
                (*hdr).mem_budget.slot_bytes as usize,
            );
            (*e).scan_mt.parent = &raw mut (*e).owner;
            for j in 0..((*sp).naggs as usize) {
                let a = (*sp).agg.add(j);
                *(*e).op.add(j) = group_acc_op(a);
                (*e).has_tail |= agg_has_record_tail(&*a);
            }
            let mut has_unmatched = false;
            if !(*sp).ext.is_null() {
                let ext = &*(*sp).ext;
                for d in 0..(ext.ndims as usize) {
                    if star_preserves_dim(ext.dim[d].mode) {
                        has_unmatched = true;
                        break;
                    }
                }
            }
            *eng = CSiftAggParEngine {
                env: e.cast(),
                local_new: Some(par_lnew),
                scan_new: Some(par_snew),
                local_free: Some(par_lfree),
                scan_hook: Some(par_shook),
                scan_morsel: Some(par_smorsel),
                scan_unmatched: if has_unmatched {
                    Some(par_sunmatched)
                } else {
                    None
                },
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_local_cap(env: *const c_void, bgt: u64) -> u64 {
    // SAFETY: `env` is a valid `CParEnv`.
    unsafe {
        let e = &*env.cast::<CParEnv>();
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_local_group(loc: *mut c_void) -> *mut CSiftAggGroup {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let l = loc.cast::<CParLocal>();
            scan_into_inner(l)?;
            Ok((*l).g)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_merge_group(r: *mut CSiftAggParRun, g: *mut CSiftAggGroup) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let mut into: CParLocal = core::mem::zeroed();
            into.env = (*(*r).eng).env.cast();
            into.g = g;
            for s in 0..((*g).nsets as usize) {
                let set = (*g).set.add(s);
                if (*set).nk > 0 {
                    group_table_only(g, set)?;
                }
            }
            for p in 0..(*(*r).coord).n_parts {
                merge_part_keep_inner(r, (&raw mut into).cast(), p, false)?;
            }
            if !into.dist.is_null() {
                let old = mcxt_switch((*g).cx);
                let d = into.dist;
                let res = c_try(|| sift_agg_par_dist_flush(d.cast()));
                mcxt_switch(old);
                res?;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_engine_end(eng: *mut CSiftAggParEngine) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let e = (*eng).env.cast::<CParEnv>();
            for k in 0..((*e).nsources as usize) {
                let sc = *(*e).scan.add(k);
                if !sc.is_null() {
                    let end_fn = (*sift_agg_src_par((*e).sources.add(k)))
                        .end
                        .unwrap_or_else(|| unreachable!());
                    c_try(|| end_fn(sc))?;
                    if test_phase_gate() != 0 {
                        elog_str(
                            PG_LOG,
                            &format!(
                                "ADMIT {} {} source_end child={}",
                                test_phase_gate(),
                                my_proc_pid(),
                                k
                            ),
                        )?;
                    }
                    *(*e).scan.add(k) = ptr::null_mut();
                }
            }
            let rdr = (*e).reader;
            c_try(|| sift_agg_par_reader_close(rdr.cast()))?;
            (*e).reader = ptr::null_mut();
            Ok(())
        });
    }
}
