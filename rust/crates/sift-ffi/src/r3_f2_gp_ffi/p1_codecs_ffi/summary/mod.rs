//! Live C-ABI cutover replacing `src/col/f2/build/p1_summary.c`.

mod observe;
pub(crate) use self::observe::{rd_bytes, rd_u32, rd_u64};
pub use self::observe::{
    sift_p1_dict_set_free, sift_p1_hll_estimate, sift_p1_summary_free, sift_r3_p1_dict_set_insert,
    sift_r3_p1_rd_bytes, sift_r3_p1_rd_u32, sift_r3_p1_rd_u64, sift_r3_p1_sb_put_u32,
    sift_r3_p1_sb_put_u64, sift_r3_p1_summary_begin, sift_r3_p1_summary_observe_rowbuf,
    sift_r3_p1_summary_serialize,
};

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::p1_observe::{
    P1_FAST_SLOTS, fast_str_slot, hll_add, hll_estimate, observe_f8_reservoir, observe_int_col,
    scan_key_presence, tags_have_exc, xorshift64,
};
use sift_host::SiftError;

use crate::c_host::{sift_host_hash_bytes, sift_host_realloc};
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, sift_r3_mcxt_current,
    sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::{sb_append, sb_append_raw, sb_init};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CF2Rel, CP1ColSummary, CP1WorkerSummary, P1_DICT_ENTRY_MAX, P1_SUM_MAGIC, SIFT_P1_F8_SAMPLES,
    SIFT_P1_GLOBAL_BYTES_CAP, SIFT_P1_GLOBAL_DICT_CAP, SIFT_P1_INT_CARD_CAP,
    SIFT_P1_PREAGG_SAMPLES, SIFT_P1_STR_SAMPLE_BYTES, SIFT_P1_STR_SAMPLES, fmix64, rowbuf_values,
    sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CRowBuf, FROZEN_TRANSACTION_ID, SIFT_CHINT_ASTEXT, sift_r3_rb_ctx_delete,
    sift_r3_rowbuf_copy_row, sift_r3_rowbuf_new_named, sift_rowbuf_free,
};
use crate::r3_f2_gp_ffi::{
    err_from_buf, invalid_err, raw_slice, raw_slice_mut, scope_alloc, scope_free, status_from_eb,
};

pub(crate) fn p1_hll_estimate_impl(hll: *const u64) -> u64 {
    if hll.is_null() {
        return 0;
    }
    // SAFETY: caller provides a 64-word HLL register buffer.
    let regs = unsafe { &*hll.cast::<[u64; 64]>() };
    hll_estimate(regs)
}

pub(crate) fn p1_dict_set_free_impl(cs: &mut CP1ColSummary) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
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
    let slots = scope_alloc((new_slot_cap as usize) * 4, false)?.cast::<i32>();
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(slots.cast::<u8>(), 0xFF, (new_slot_cap as usize) * 4) };
    let mask = new_slot_cap - 1;
    for id in 0..cs.dict_n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { cs.dict_bytes.data.add(*cs.dict_off.add(id) as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let len = unsafe { *cs.dict_len.add(id) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let h = unsafe { sift_host_hash_bytes(p.cast::<u8>(), len as usize) };
        let mut at = h & mask;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while unsafe { *slots.add(at as usize) } >= 0 {
            at = (at + 1) & mask;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *slots.add(at as usize) = id as i32 };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(cs.dict_slots.cast()) };
    cs.dict_slots = slots;
    cs.dict_slot_cap = new_slot_cap;
    Ok(())
}

#[inline]
fn p1_fast_str_slot(s: *const c_char, len: u32) -> usize {
    // SAFETY: `s` holds `len` readable bytes when `len > 0`.
    fast_str_slot(unsafe { raw_slice(s.cast::<u8>(), len as usize) })
}

pub(crate) fn dict_set_insert_id(
    cs: &mut CP1ColSummary,
    s: *const c_char,
    len: u32,
    hash: u32,
    freq: u64,
    mut is_new: Option<&mut bool>,
) -> Result<i32, SiftError> {
    if let Some(ref mut fl) = is_new {
        **fl = false;
    }
    if cs.dict_overflow {
        return Ok(-1);
    }
    if len > P1_DICT_ENTRY_MAX
        || (cs.dict_bytes.len as u64) + (len as u64) > cs.dict_bytes_max as u64
    {
        cs.dict_overflow = true;
        p1_dict_set_free_impl(cs);
        return Ok(-1);
    }
    if cs.dict_slots.is_null() {
        sb_init(&mut cs.dict_bytes)?;
        cs.dict_cap = 128;
        cs.dict_off = scope_alloc((cs.dict_cap as usize) * 4, false)?.cast();
        cs.dict_len = scope_alloc((cs.dict_cap as usize) * 4, false)?.cast();
        cs.dict_freq = scope_alloc((cs.dict_cap as usize) * 8, false)?.cast();
        dict_set_rehash(cs, 256)?;
    }
    if ((cs.dict_n as u64) + 1) * 2 > cs.dict_slot_cap as u64 {
        dict_set_rehash(cs, cs.dict_slot_cap * 2)?;
    }
    let mask = cs.dict_slot_cap - 1;
    let mut at = hash & mask;
    let target = if len == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    while unsafe { *cs.dict_slots.add(at as usize) } >= 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let id = unsafe { *cs.dict_slots.add(at as usize) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *cs.dict_len.add(id) } == len {
            let eq = len == 0 || {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let cand = unsafe {
                    slice::from_raw_parts(
                        cs.dict_bytes
                            .data
                            .add(*cs.dict_off.add(id) as usize)
                            .cast::<u8>(),
                        len as usize,
                    )
                };
                cand == target
            };
            if eq {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *cs.dict_freq.add(id) += freq };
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
        unsafe fn repalloc_t<T>(slot: &mut *mut T, n: usize) -> Result<(), SiftError> {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: reallocates `slot` to `n` elements of `T`.
            let p = unsafe {
                sift_host_realloc(
                    (*slot).cast(),
                    ptr::null_mut(),
                    n * core::mem::size_of::<T>(),
                    &mut eb,
                )
            };
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            *slot = p.cast();
            Ok(())
        }
        // SAFETY: grows dictionary parallel arrays to `ncap`.
        unsafe {
            repalloc_t(&mut cs.dict_off, ncap as usize)?;
            repalloc_t(&mut cs.dict_len, ncap as usize)?;
            repalloc_t(&mut cs.dict_freq, ncap as usize)?;
        }
        cs.dict_cap = ncap;
    }
    let idx = cs.dict_n as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *cs.dict_off.add(idx) = cs.dict_bytes.len as u32;
        *cs.dict_len.add(idx) = len;
        *cs.dict_freq.add(idx) = freq;
    }
    if len > 0 {
        sb_append_raw(&mut cs.dict_bytes, s.cast::<u8>(), len as usize)?;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *cs.dict_slots.add(at as usize) = idx as i32 };
    if let Some(fl) = is_new {
        *fl = true;
    }
    cs.dict_n += 1;
    Ok(idx as i32)
}

fn p1_summary_begin_impl(
    f: &CF2Rel,
    budget: usize,
    seed: u64,
) -> Result<*mut CP1WorkerSummary, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates worker summary context.
    let cx = unsafe { super::wire::rb_ctx_create_named(old, c"sift f2 p1 summary")? };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(cx);
    }
    let res: Result<*mut CP1WorkerSummary, SiftError> = (|| {
        let sum_ptr =
            scope_alloc(core::mem::size_of::<CP1WorkerSummary>(), true)?.cast::<CP1WorkerSummary>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sum = unsafe { &mut *sum_ptr };
        let nc = (f.ncols as usize).max(1);
        let dict_max = SIFT_P1_GLOBAL_DICT_CAP.min(128usize.max(budget / (128 * nc))) as u32;
        let dict_bytes_max = SIFT_P1_GLOBAL_BYTES_CAP.min(8192usize.max(budget / (4 * nc))) as u32;
        let str_cap = SIFT_P1_STR_SAMPLES.min(64usize.max(budget / (256 * nc))) as u32;
        let f8_cap = SIFT_P1_F8_SAMPLES.min(64usize.max(budget / (128 * nc))) as u32;
        sum.cx = cx;
        sum.f = f as *const CF2Rel;
        sum.budget = budget;
        sum.ncols = f.ncols;
        sum.cols = scope_alloc(nc * core::mem::size_of::<CP1ColSummary>(), true)?.cast();
        sum.prng_state = seed ^ 0x517C_C1B7_2722_0A95u64;
        for c in 0..f.ncols as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cs = unsafe { &mut *sum.cols.add(c) };
            let h = if !f.spec.hints.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *f.spec.hints.add(c) }
            } else {
                SIFT_CHINT_AUTO
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            cs.kind = unsafe { *f.kinds.add(c) } as u8;
            cs.hint = h & !SIFT_CHINT_ASTEXT;
            cs.astext = (h & SIFT_CHINT_ASTEXT) != 0;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            cs.group1 = if !f.parent.is_null() && unsafe { *f.parent.add(c) } >= 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                (unsafe { *f.parent.add(c) } + 1) as u8
            } else {
                0
            };
            cs.dict_max = dict_max;
            cs.dict_bytes_max = dict_bytes_max;
            if cs.kind == (SIFT_CELL_STR as u8) && cs.hint != SIFT_CHINT_AUTO {
                cs.dict_overflow = true;
            }
            if cs.kind == (SIFT_CELL_STR as u8) && (cs.hint == SIFT_CHINT_AUTO || cs.astext) {
                cs.sample_cap = str_cap;
                cs.str_samp = scope_alloc(
                    (str_cap as usize) * core::mem::size_of::<*mut c_char>(),
                    true,
                )?
                .cast();
                cs.str_samp_len = scope_alloc((str_cap as usize) * 4, true)?.cast();
                cs.str_samp_tag = scope_alloc(str_cap as usize, true)?.cast();
            } else if cs.kind == (SIFT_CELL_F8 as u8) {
                cs.sample_cap = f8_cap;
                cs.f8_samp = scope_alloc((f8_cap as usize) * 8, false)?.cast();
            }
        }
        if f.spec.preagg && !f.spec.preagg_decl.is_null() {
            sum.preagg_cap = SIFT_P1_PREAGG_SAMPLES.min(256usize.max(budget / 256)) as u32;
            sum.preagg_mem_cap = (32 * 1024usize).max((8 * 1024 * 1024usize).min(budget / 16));
            let mut rb_out: *mut CRowBuf = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_rowbuf_new_named(
                        &f.spec,
                        c"sift p1 preagg sample".as_ptr(),
                        &mut rb_out,
                        eb,
                    )
                }
            })?;
            sum.preagg_rb = rb_out;
        }
        Ok(sum_ptr)
    })();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    if res.is_err() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_rb_ctx_delete(cx) };
    }
    res
}

fn observe_str_sample(
    prng: &mut u64,
    cs: &mut CP1ColSummary,
    s: *const c_char,
    len: u32,
    tag: u8,
) -> Result<(), SiftError> {
    let clen = len.min(512);
    if cs.sample_cap == 0 {
        return Ok(());
    }
    cs.seen += 1;
    if cs.nsamples < cs.sample_cap
        && cs.str_samp_bytes + (clen as u64) <= SIFT_P1_STR_SAMPLE_BYTES as u64
    {
        let pos = cs.nsamples as usize;
        cs.nsamples += 1;
        let copy = if clen > 0 {
            let p = scope_alloc(clen as usize, false)?.cast::<c_char>();
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), p.cast::<u8>(), clen as usize) };
            p
        } else {
            ptr::null_mut()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *cs.str_samp.add(pos) = copy;
            *cs.str_samp_len.add(pos) = clen;
            *cs.str_samp_tag.add(pos) = tag;
        }
        cs.str_samp_bytes += clen as u64;
        return Ok(());
    }
    let idx = xorshift64(prng) % cs.seen;
    if idx < cs.nsamples as u64 {
        let pos = idx as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let old_len = unsafe { *cs.str_samp_len.add(pos) } as i64;
        let delta = (clen as i64) - old_len;
        if (cs.str_samp_bytes as i64) + delta <= SIFT_P1_STR_SAMPLE_BYTES as i64 {
            let copy = if clen > 0 {
                let p = scope_alloc(clen as usize, false)?.cast::<c_char>();
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::copy_nonoverlapping(s.cast::<u8>(), p.cast::<u8>(), clen as usize) };
                p
            } else {
                ptr::null_mut()
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                scope_free((*cs.str_samp.add(pos)).cast());
                *cs.str_samp.add(pos) = copy;
                *cs.str_samp_len.add(pos) = clen;
                *cs.str_samp_tag.add(pos) = tag;
            }
            cs.str_samp_bytes = ((cs.str_samp_bytes as i64) + delta) as u64;
        }
    }
    Ok(())
}

#[inline]
fn p1_int_seen_add(cs: &mut CP1ColSummary, v: i64) {
    for j in 0..cs.int_ndist as usize {
        if cs.int_seen[j] == v {
            return;
        }
    }
    if (cs.int_ndist as usize) >= SIFT_P1_INT_CARD_CAP {
        cs.int_overflow = true;
    } else {
        cs.int_seen[cs.int_ndist as usize] = v;
        cs.int_ndist += 1;
    }
}
