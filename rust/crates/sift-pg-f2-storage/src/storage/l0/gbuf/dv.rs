use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{err_from_buf, raw_slice, scope_alloc, scope_free, status_from_eb};
use crate::f2::storage::l0::delvec::dv::dv_read_stream_impl;
use crate::f2::storage::l0::delvec::dv_delta::dv_stamp_impl;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::l0::delvec::{
    CDv, CDvGran, DESC_DV_BLK_OFF, DESC_DV_GEN_OFF, DESC_DV_NBLOCKS_OFF, DESC_FLAGS_OFF, DESC_NDEAD_OFF,
    INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED, desc_u16_mut, desc_u32_mut, desc_u64_mut,
    sift_r3_dv_read_coverage,
};
use crate::f2::storage::l0::gbuf::{
    CSiftF2PartPin, sift_cache_adopt_in_raw, sift_cache_commit, sift_cache_delete_cx_raw, sift_cache_resync_context,
    sift_f2_pin_uncache, sift_r3_gb_cache_create_cx_in, sift_r3_gb_count_dv_full_load, sift_r3_gb_count_dv_v2_neg_hit,
};
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftF2PartPin;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{DvDescSnap, dv_cov_granule_clean, dv_cov_matches, dv_desc_is_older, dv_part_takes_delta};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result_out;
#[inline]
unsafe fn read_desc_snap(d: *const CPartDesc) -> DvDescSnap {
    let dm = d.cast_mut();
    unsafe {
        DvDescSnap {
            dv_gen: *desc_u64_mut(dm, DESC_DV_GEN_OFF),
            dv_blk: *desc_u32_mut(dm, DESC_DV_BLK_OFF),
            dv_nblocks: *desc_u32_mut(dm, DESC_DV_NBLOCKS_OFF),
            ndead: *desc_u64_mut(dm, DESC_NDEAD_OFF),
            flags: *desc_u16_mut(dm, DESC_FLAGS_OFF),
        }
    }
}
fn pin_retire_dv(pin: &CSiftF2PartPin) {
    unsafe {
        let refcnt = pin.refcnt.get();
        let dv_cx = pin.dv_cx.get();
        if refcnt <= 1 {
            sift_cache_delete_cx_raw(dv_cx.cast());
        } else if pin.dv_old.get().is_null() {
            pin.dv_old.set(dv_cx);
        } else if !dv_cx.is_null() {
            sift_cache_adopt_in_raw(dv_cx.cast(), pin.dv_old.get().cast());
        }
    }
}
pub unsafe fn sift_f2_pin_take_desc(pin_p: *mut c_void, d: *const CPartDesc) {
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let d_snap = read_desc_snap(d);
        let cur_snap = read_desc_snap(&raw const pin.desc);
        if pin.refcnt.get() > 1 && dv_desc_is_older(&d_snap, &cur_snap) {
            return;
        }
        sift_pg_base::guard::copy_opt(d, &raw mut (*pin_p.cast::<CSiftF2PartPin>()).desc, 1);
        pin.dv_current.set(false);
    }
}
fn pin_load_dv(rel: &HostRel, pin: &CSiftF2PartPin, d: *const CPartDesc) -> Result<(), SiftError> {
    unsafe {
        let snap = read_desc_snap(d);
        let (mut cx, mut dv, mut len) = (ptr::null_mut(), ptr::null_mut(), 0u32);
        if snap.dv_blk != INVALID_BLOCK_NUMBER {
            let mut eb = SiftErrBuf::default();
            cx = {
                let cur_cx = sift_r3_mcxt_current();
                sift_r3_gb_cache_create_cx_in(cur_cx, c"sift cache f2 part pin dv".as_ptr(), &mut eb)
            };
            if cx.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let (ng, gdir) =
                ((*pin.part.cast::<sift_pg_col::host::types::CSiftPart>()).hdr().ngranules as usize, pin.gdir);
            let res = (|| -> Result<*mut CDv, SiftError> {
                let rows = scope_alloc(ng.max(1) * 2, false)?.cast::<u16>();
                let gd_bytes = raw_slice(gdir.cast::<u8>(), ng * 64);
                for g in 0..ng {
                    let off = g * 64 + 12;
                    *rows.add(g) = u16::from_ne_bytes([gd_bytes[off], gd_bytes[off + 1]]);
                }
                let r = dv_read_stream_impl(rel, d, rows, &mut len);
                scope_free(rows);
                r
            })();
            drop(_mcxt);
            match res {
                Ok(p) => {
                    dv = p;
                    sift_r3_gb_count_dv_full_load();
                    sift_cache_adopt_in_raw(cx, pin.cx.cast());
                }
                Err(e) => {
                    sift_cache_delete_cx_raw(cx);
                    return Err(e);
                }
            }
        }
        pin_retire_dv(pin);
        pin.dv_cx.set(cx.cast());
        pin.dv.set(dv);
        pin.dv_gen.set(snap.dv_gen);
        pin.dv_blk.set(snap.dv_blk);
        pin.dv_len.set(len);
        if pin.dv_cov_valid.get()
            && !dv_cov_matches(
                true,
                pin.dv_cov_gen.get(),
                pin.dv_cov_blk.get(),
                pin.dv_cov_len.get(),
                snap.dv_gen,
                snap.dv_blk,
                len,
                true,
            )
        {
            if !pin.dv_cov_bits.get().is_null() {
                scope_free(pin.dv_cov_bits.get());
                pin.dv_cov_bits.set(ptr::null_mut());
            }
            pin.dv_cov_valid.set(false);
        }
        Ok(())
    }
}
fn pin_dv_ensure(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    have_slen: bool,
    cur_slen: u32,
) -> Result<*const CDv, SiftError> {
    unsafe {
        let (d, is_cur, p_gen, p_blk, p_len, d_snap) = {
            let d = &raw const pin.desc;
            (d, pin.dv_current.get(), pin.dv_gen.get(), pin.dv_blk.get(), pin.dv_len.get(), read_desc_snap(d))
        };
        if !is_cur {
            let mut need = d_snap.dv_gen != p_gen || d_snap.dv_blk != p_blk;
            if !need && dv_part_takes_delta(&d_snap, SIFT_PART_FLAG_DV_SETTLED as u16) {
                let slen = if have_slen { cur_slen } else { dv_stamp_impl(rel.as_ptr(), d_snap.dv_blk)?.pages };
                need = slen != p_len;
            }
            if need {
                pin_load_dv(rel, pin, d)?;
                if !pin.uncached.get() {
                    sift_cache_resync_context(pin.cx.cast());
                    if !sift_cache_commit() {
                        sift_f2_pin_uncache(ptr::from_ref(pin).cast_mut().cast());
                    }
                }
            }
            pin.dv_current.set(true);
        }
        Ok(pin.dv.get())
    }
}
fn pin_dv_cov_clean(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    g: u32,
    have_slen: &mut bool,
    slen_out: &mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let (d, d_snap, has_dv, p_gen, p_blk, p_len, cov_valid, cov_gen, cov_blk, cov_len) = {
            let d = &raw const pin.desc;
            (
                d,
                read_desc_snap(d),
                !pin.dv.get().is_null(),
                pin.dv_gen.get(),
                pin.dv_blk.get(),
                pin.dv_len.get(),
                pin.dv_cov_valid.get(),
                pin.dv_cov_gen.get(),
                pin.dv_cov_blk.get(),
                pin.dv_cov_len.get(),
            )
        };
        if d_snap.dv_blk == INVALID_BLOCK_NUMBER {
            return Ok(true);
        }
        let takes = dv_part_takes_delta(&d_snap, SIFT_PART_FLAG_DV_SETTLED as u16);
        if has_dv && p_gen == d_snap.dv_gen && p_blk == d_snap.dv_blk {
            let mut cur_len = p_len;
            if takes {
                cur_len = dv_stamp_impl(rel.as_ptr(), d_snap.dv_blk)?.pages;
                *have_slen = true;
                *slen_out = cur_len;
            }
            if cur_len == p_len {
                let clean = {
                    pin.dv_current.set(true);
                    if dv_cov_matches(
                        cov_valid,
                        cov_gen,
                        cov_blk,
                        cov_len,
                        d_snap.dv_gen,
                        d_snap.dv_blk,
                        cur_len,
                        takes,
                    ) {
                        let bits = raw_slice(pin.dv_cov_bits.get(), pin.dv_cov_nwords.get() as usize);
                        dv_cov_granule_clean(bits, g)
                    } else {
                        false
                    }
                };
                if clean {
                    sift_r3_gb_count_dv_v2_neg_hit();
                    return Ok(true);
                }
                return Ok(false);
            }
        }
        let mut need_cov =
            !dv_cov_matches(cov_valid, cov_gen, cov_blk, cov_len, d_snap.dv_gen, d_snap.dv_blk, 0, false);
        if !need_cov && takes {
            let sl = if *have_slen {
                *slen_out
            } else {
                let v = dv_stamp_impl(rel.as_ptr(), d_snap.dv_blk)?.pages;
                *have_slen = true;
                *slen_out = v;
                v
            };
            need_cov = sl != cov_len;
        }
        if need_cov {
            let (st, eb, ok, slen) = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pin.cx.cast());
                let (mut bits, mut nwords, mut slen, mut ok) = (ptr::null_mut(), 0u32, 0u32, false);
                let mut eb = SiftErrBuf::default();
                let st = sift_r3_dv_read_coverage(rel.as_ptr(), d, &mut bits, &mut nwords, &mut slen, &mut ok, &mut eb);
                drop(_mcxt);
                if st == SiftStatus::Ok {
                    if !pin.dv_cov_bits.get().is_null() {
                        scope_free(pin.dv_cov_bits.get());
                        pin.dv_cov_bits.set(ptr::null_mut());
                    }
                    pin.dv_cov_valid.set(ok);
                    pin.dv_cov_bits.set(bits);
                    pin.dv_cov_nwords.set(nwords);
                    pin.dv_cov_gen.set(d_snap.dv_gen);
                    pin.dv_cov_blk.set(d_snap.dv_blk);
                    pin.dv_cov_len.set(slen);
                }
                (st, eb, ok, slen)
            };
            sift_pg_base::pg::error::check_status(st, &eb)?;
            if ok {
                *have_slen = true;
                *slen_out = slen;
            }
        }
        let clean = if pin.dv_cov_valid.get() {
            let bits = raw_slice(pin.dv_cov_bits.get(), pin.dv_cov_nwords.get() as usize);
            dv_cov_granule_clean(bits, g)
        } else {
            false
        };
        if clean {
            sift_r3_gb_count_dv_v2_neg_hit();
            return Ok(true);
        }
        Ok(false)
    }
}
pub unsafe fn sift_f2_pin_dv(p_0: &HostRel, p_1: *mut SiftF2PartPin) -> *const CDv {
    unsafe { pg_result_out(p_0.as_ptr(), core::ptr::null(), |out| sift_r3_pin_dv(p_0, p_1.cast(), out)) }
}
pub unsafe fn sift_r3_pin_dv(rel: &HostRel, pin_p: *mut c_void, out: *mut *const CDv) -> Result<(), SiftError> {
    unsafe { *out = pin_dv_ensure(rel, &*pin_p.cast::<CSiftF2PartPin>(), false, 0)? };
    Ok(())
}
pub unsafe extern "C" fn sift_f2_pin_dv_granule(
    p_0: *mut HostRel,
    p_1: *mut SiftF2PartPin,
    p_2: u32,
) -> *const CDvGran {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, core::ptr::null(), |out, eb| {
            crate::guard::run_ffi(eb, || sift_r3_pin_dv_granule(p_0, p_1.cast(), p_2, out))
        })
    }
}
pub unsafe fn sift_r3_pin_dv_granule(
    rel: *mut HostRel,
    pin_p: *mut c_void,
    g: u32,
    out: *mut *const CDvGran,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let (mut have_slen, mut cur_slen) = (false, 0u32);
        let (is_cur, dv_is_null, fast_clean) = {
            let cur = pin.dv_current.get();
            let nul = pin.dv.get().is_null();
            let clean = cur
                && !nul
                && pin.dv_cov_valid.get()
                && dv_cov_granule_clean(raw_slice(pin.dv_cov_bits.get(), pin.dv_cov_nwords.get() as usize), g);
            (cur, nul, clean)
        };
        if !is_cur {
            if pin_dv_cov_clean(&*rel, pin, g, &mut have_slen, &mut cur_slen)? {
                *out = ptr::null();
                return Ok(());
            }
        } else if dv_is_null {
            *out = ptr::null();
            return Ok(());
        } else if fast_clean {
            sift_r3_gb_count_dv_v2_neg_hit();
            *out = ptr::null();
            return Ok(());
        }
        let dv = pin_dv_ensure(&*rel, pin, have_slen, cur_slen)?;
        *out = if dv.is_null() { ptr::null() } else { sift_dv_granule(dv, g) };
        Ok(())
    }
}
