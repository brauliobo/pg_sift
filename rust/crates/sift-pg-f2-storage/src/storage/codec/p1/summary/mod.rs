mod observe;
pub(crate) use self::observe::{rd_bytes, rd_u32, rd_u64, sift_r3_p1_summary_observe, sift_r3_p1_summary_serialize};

use crate::f2::storage::abi::granule_gp::{SIFT_CELL_F8, SIFT_CELL_STR, SIFT_CHINT_AUTO, sift_r3_mcxt_current};
use crate::f2::storage::codec::p1::{
    CF2Rel, CP1ColSummary, CP1WorkerSummary, P1_DICT_ENTRY_MAX, P1_SUM_MAGIC, SIFT_P1_F8_SAMPLES,
    SIFT_P1_GLOBAL_BYTES_CAP, SIFT_P1_GLOBAL_DICT_CAP, SIFT_P1_INT_CARD_CAP, SIFT_P1_PREAGG_SAMPLES,
    SIFT_P1_STR_SAMPLE_BYTES, SIFT_P1_STR_SAMPLES, sift_r3_p1_ctx_mem_allocated,
};
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::common::{invalid_err, raw_slice, raw_slice_mut, scope_alloc, scope_free};
use crate::f2::storage::granule::enc::{sb_append_raw, sb_init};
use crate::f2::storage::l0::rowbuf::{FROZEN_TRANSACTION_ID, SIFT_CHINT_ASTEXT};
use core::ffi::c_char;
use core::ptr;
use sift_f2_l0::p1_observe::{
    P1_FAST_SLOTS, fast_str_slot, hll_add_str, observe_f8_reservoir, observe_int_col, scan_key_presence, tags_have_exc,
    xorshift64,
};
use sift_f2_l0::rows::{Rows, Values};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_table::rows::new_rows;
pub(crate) fn p1_dict_set_free_impl(cs: &mut CP1ColSummary) {
    unsafe {
        if !cs.dict_bytes.data.is_null() {
            scope_free(cs.dict_bytes.data.cast());
            cs.dict_bytes.data = ptr::null_mut();
            cs.dict_bytes.len = 0;
            cs.dict_bytes.maxlen = 0;
        }
        scope_free(cs.dict_off.cast());
        cs.dict_off = ptr::null_mut();
        scope_free(cs.dict_len.cast());
        cs.dict_len = ptr::null_mut();
        scope_free(cs.dict_freq.cast());
        cs.dict_freq = ptr::null_mut();
        scope_free(cs.dict_slots.cast());
        cs.dict_slots = ptr::null_mut();
    }
    cs.dict_n = 0;
    cs.dict_cap = 0;
    cs.dict_slot_cap = 0;
}
fn dict_set_rehash(cs: &mut CP1ColSummary, new_slot_cap: u32) -> Result<(), SiftError> {
    unsafe {
        let slots = scope_alloc((new_slot_cap as usize) * 4, false)?.leak().as_mut_ptr().cast::<i32>();
        sift_pg_base::guard::opt_slice_mut(slots.cast::<u8>(), (new_slot_cap as usize) * 4).fill(0xFF);
        let table = sift_pg_base::guard::opt_slice_mut(slots, new_slot_cap as usize);
        let offsets = opt_slice(cs.dict_off, cs.dict_n as usize);
        let lengths = opt_slice(cs.dict_len, cs.dict_n as usize);
        let mask = new_slot_cap - 1;
        for id in 0..cs.dict_n as usize {
            let (p, len) = (cs.dict_bytes.data.add(offsets[id] as usize), lengths[id]);
            let h = hash_bytes(opt_slice(p.cast::<u8>(), len as usize));
            let mut at = h & mask;
            while table[at as usize] >= 0 {
                at = (at + 1) & mask;
            }
            table[at as usize] = id as i32;
        }
        scope_free(cs.dict_slots.cast());
        cs.dict_slots = slots;
        cs.dict_slot_cap = new_slot_cap;
        Ok(())
    }
}
pub(crate) fn dict_set_insert_id(
    cs: &mut CP1ColSummary,
    target: &[u8],
    hash: u32,
    freq: u64,
    mut is_new: Option<&mut bool>,
) -> Result<i32, SiftError> {
    unsafe {
        let len = target.len() as u32;
        if let Some(ref mut fl) = is_new {
            **fl = false;
        }
        if cs.dict_overflow {
            return Ok(-1);
        }
        if len > P1_DICT_ENTRY_MAX || (cs.dict_bytes.len as u64) + (len as u64) > cs.dict_bytes_max as u64 {
            cs.dict_overflow = true;
            p1_dict_set_free_impl(cs);
            return Ok(-1);
        }
        if cs.dict_slots.is_null() {
            sb_init(&mut cs.dict_bytes)?;
            cs.dict_cap = 128;
            cs.dict_off = scope_alloc((cs.dict_cap as usize) * 4, false)?.leak().as_mut_ptr().cast();
            cs.dict_len = scope_alloc((cs.dict_cap as usize) * 4, false)?.leak().as_mut_ptr().cast();
            cs.dict_freq = scope_alloc((cs.dict_cap as usize) * 8, false)?.leak().as_mut_ptr().cast();
            dict_set_rehash(cs, 256)?;
        }
        if ((cs.dict_n as u64) + 1) * 2 > cs.dict_slot_cap as u64 {
            dict_set_rehash(cs, cs.dict_slot_cap * 2)?;
        }
        let mask = cs.dict_slot_cap - 1;
        let mut at = hash & mask;
        let slots = opt_slice(cs.dict_slots, cs.dict_slot_cap as usize);
        let offsets = opt_slice(cs.dict_off, cs.dict_n as usize);
        let lengths = opt_slice(cs.dict_len, cs.dict_n as usize);
        let d_bytes = opt_slice(cs.dict_bytes.data.cast::<u8>(), cs.dict_bytes.len.max(0) as usize);
        while slots[at as usize] >= 0 {
            let id = slots[at as usize] as usize;
            if lengths[id] == len {
                let off = offsets[id] as usize;
                if len == 0 || &d_bytes[off..off + len as usize] == target {
                    sift_pg_base::guard::opt_slice_mut(cs.dict_freq, cs.dict_n as usize)[id] += freq;
                    return Ok(id as i32);
                }
            }
            at = (at + 1) & mask;
        }
        if cs.dict_n >= cs.dict_max {
            cs.dict_overflow = true;
            p1_dict_set_free_impl(cs);
            return Ok(-1);
        }
        if cs.dict_n == cs.dict_cap {
            let ncap = cs.dict_max.min(cs.dict_cap * 2);
            for slot in [&mut cs.dict_off, &mut cs.dict_len] {
                *slot = sift_pg_base::pg::grow_typed(*slot, ncap as usize)?;
            }
            cs.dict_freq = sift_pg_base::pg::grow_typed(cs.dict_freq, ncap as usize)?;
            cs.dict_cap = ncap;
        }
        let (idx, cap) = (cs.dict_n as usize, cs.dict_cap as usize);
        sift_pg_base::guard::opt_slice_mut(cs.dict_off, cap)[idx] = cs.dict_bytes.len as u32;
        sift_pg_base::guard::opt_slice_mut(cs.dict_len, cap)[idx] = len;
        sift_pg_base::guard::opt_slice_mut(cs.dict_freq, cap)[idx] = freq;
        if !target.is_empty() {
            sb_append_raw(&mut cs.dict_bytes, target)?;
        }
        sift_pg_base::guard::opt_slice_mut(cs.dict_slots, cs.dict_slot_cap as usize)[at as usize] = idx as i32;
        if let Some(fl) = is_new {
            *fl = true;
        }
        cs.dict_n += 1;
        Ok(idx as i32)
    }
}
/// # Safety
/// `f` must describe an open relation.
pub(crate) fn sift_r3_p1_summary_begin(
    f: &CF2Rel,
    budget: usize,
    seed: u64,
) -> Result<super::CodecOwner<CP1WorkerSummary>, SiftError> {
    unsafe {
        let old = sift_r3_mcxt_current();
        let cx = crate::storage::abi::base::sift_f2d_mcxt_create(Some(&*old), c"sift f2 p1 summary")?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res: Result<super::CodecOwner<CP1WorkerSummary>, SiftError> = (|| {
            let sum_ptr = scope_alloc(core::mem::size_of::<CP1WorkerSummary>(), true)?
                .leak()
                .as_mut_ptr()
                .cast::<CP1WorkerSummary>();
            let sum = &mut *sum_ptr;
            let nc = (f.ncols as usize).max(1);
            let dict_max = SIFT_P1_GLOBAL_DICT_CAP.min(128usize.max(budget / (128 * nc))) as u32;
            let dict_bytes_max = SIFT_P1_GLOBAL_BYTES_CAP.min(8192usize.max(budget / (4 * nc))) as u32;
            let str_cap = SIFT_P1_STR_SAMPLES.min(64usize.max(budget / (256 * nc))) as u32;
            let f8_cap = SIFT_P1_F8_SAMPLES.min(64usize.max(budget / (128 * nc))) as u32;
            sum.cx = cx;
            sum.f = f as *const CF2Rel;
            sum.budget = budget;
            sum.ncols = f.ncols;
            sum.cols = scope_alloc(nc * core::mem::size_of::<CP1ColSummary>(), true)?.leak().as_mut_ptr().cast();
            sum.prng_state = seed ^ 0x517C_C1B7_2722_0A95u64;
            let f_ncols = f.ncols.max(0) as usize;
            let (f_hints, f_kinds, f_parents) =
                (opt_slice(f.spec.hints, f_ncols), opt_slice(f.kinds, f_ncols), opt_slice(f.parent, f_ncols));
            for (c, cs) in sift_pg_base::guard::opt_slice_mut(sum.cols, f_ncols).iter_mut().enumerate() {
                let h = f_hints.get(c).copied().unwrap_or(SIFT_CHINT_AUTO);
                cs.kind = f_kinds[c] as u8;
                cs.hint = h & !SIFT_CHINT_ASTEXT;
                cs.astext = (h & SIFT_CHINT_ASTEXT) != 0;
                cs.group1 = f_parents.get(c).copied().filter(|&p| p >= 0).map_or(0, |p| (p + 1) as u8);
                cs.dict_max = dict_max;
                cs.dict_bytes_max = dict_bytes_max;
                if cs.kind == (SIFT_CELL_STR as u8) && cs.hint != SIFT_CHINT_AUTO {
                    cs.dict_overflow = true;
                }
                if cs.kind == (SIFT_CELL_STR as u8) && (cs.hint == SIFT_CHINT_AUTO || cs.astext) {
                    cs.sample_cap = str_cap;
                    cs.str_samp = scope_alloc((str_cap as usize) * core::mem::size_of::<*mut c_char>(), true)?
                        .leak()
                        .as_mut_ptr()
                        .cast();
                    cs.str_samp_len = scope_alloc((str_cap as usize) * 4, true)?.leak().as_mut_ptr().cast();
                    cs.str_samp_tag = scope_alloc(str_cap as usize, true)?.leak().as_mut_ptr().cast();
                } else if cs.kind == (SIFT_CELL_F8 as u8) {
                    cs.sample_cap = f8_cap;
                    cs.f8_samp = scope_alloc((f8_cap as usize) * 8, false)?.leak().as_mut_ptr().cast();
                }
            }
            if f.spec.preagg && !f.spec.preagg_decl.is_null() {
                sum.preagg_cap = SIFT_P1_PREAGG_SAMPLES.min(256usize.max(budget / 256)) as u32;
                sum.preagg_mem_cap = (32 * 1024usize).max((8 * 1024 * 1024usize).min(budget / 16));
                (sum.preagg, _) = pg_own_box(cx.cast(), new_rows(&f.spec)?)?;
            }
            Ok(super::CodecOwner::new(sum, observe::release_summary))
        })();
        drop(_mcxt);
        if res.is_err() {
            pg_mcxt_delete(cx);
        }
        res
    }
}
fn observe_str_sample(prng: &mut u64, cs: &mut CP1ColSummary, s: &[u8], tag: u8) -> Result<(), SiftError> {
    unsafe {
        let clen = (s.len() as u32).min(512);
        if cs.sample_cap == 0 {
            return Ok(());
        }
        cs.seen += 1;
        let cap = cs.sample_cap as usize;
        let (samps, lens, tags) = (
            sift_pg_base::guard::opt_slice_mut(cs.str_samp, cap),
            sift_pg_base::guard::opt_slice_mut(cs.str_samp_len, cap),
            sift_pg_base::guard::opt_slice_mut(cs.str_samp_tag, cap),
        );
        if cs.nsamples < cs.sample_cap && cs.str_samp_bytes + (clen as u64) <= SIFT_P1_STR_SAMPLE_BYTES as u64 {
            let pos = cs.nsamples as usize;
            cs.nsamples += 1;
            let copy = if clen > 0 {
                let p = scope_alloc(clen as usize, false)?.leak().as_mut_ptr().cast::<c_char>();
                sift_pg_base::guard::copy_opt(s.as_ptr(), p.cast::<u8>(), clen as usize);
                p
            } else {
                ptr::null_mut()
            };
            (samps[pos], lens[pos], tags[pos]) = (copy, clen, tag);
            cs.str_samp_bytes += clen as u64;
            return Ok(());
        }
        let idx = xorshift64(prng) % cs.seen;
        if idx < cs.nsamples as u64 {
            let pos = idx as usize;
            let delta = (clen as i64) - (lens[pos] as i64);
            if (cs.str_samp_bytes as i64) + delta <= SIFT_P1_STR_SAMPLE_BYTES as i64 {
                let copy = if clen > 0 {
                    let p = scope_alloc(clen as usize, false)?.leak().as_mut_ptr().cast::<c_char>();
                    sift_pg_base::guard::copy_opt(s.as_ptr(), p.cast::<u8>(), clen as usize);
                    p
                } else {
                    ptr::null_mut()
                };
                scope_free(samps[pos].cast());
                (samps[pos], lens[pos], tags[pos]) = (copy, clen, tag);
                cs.str_samp_bytes = ((cs.str_samp_bytes as i64) + delta) as u64;
            }
        }
        Ok(())
    }
}
#[inline]
fn p1_int_seen_add(cs: &mut CP1ColSummary, v: i64) {
    if cs.int_seen[..cs.int_ndist as usize].contains(&v) {
        return;
    }
    if (cs.int_ndist as usize) >= SIFT_P1_INT_CARD_CAP {
        cs.int_overflow = true;
    } else {
        cs.int_seen[cs.int_ndist as usize] = v;
        cs.int_ndist += 1;
    }
}
