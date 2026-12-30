use crate::f2::consts::SIFT_PART_DESC_DV_META;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::consts::{
    SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL,
};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::granule::part::write_abi::CZone;
use crate::f2::storage::granule::part::{SEC_ZONES, part_ncols, part_ngranules};
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_r3_dv_extents_push, sift_r3_dv_settle, sift_r3_dv_write,
};
use crate::f2::storage::l0::delvec::pg::sift_r3_dv_settle_aux_try;
use crate::f2::storage::l0::delvec::{
    CDvGranuleEntry, CDvHeaderData, CExtent, INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED,
    dv_entries_off, sift_r3_dv_alloc_scratch_cx, sift_r3_dv_delete_release_cx,
};
use crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv;
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_release, sift_r3_pin_open};
use crate::f2::storage::part::base::format_abi::sift_r3_pf_manifest_new_gen_try;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::base::read::sift_r3_part_read_section;
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_HAS_TIME0, SIFT_ZONE_NONE};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::delvec_algo::dv_dirty_zone_bounds;
use sift_host::SiftError;
pub(crate) unsafe fn dv_drop_desc(d: *mut CPartDesc) {
    unsafe {
        let base = d.cast::<u8>();
        (*d).dv_blk = INVALID_BLOCK_NUMBER;
        (*d).dv_nblocks = 0;
        (*d).dv_gen = 0;
        (*d).dv_max_xid = 0;
        base.add(64).cast::<u64>().write_unaligned(0); // ndead
        (*d).flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
        let sf = base.add(228).cast::<u16>();
        *sf &= !(SIFT_PART_DESC_HAS_DELTA_TAIL
            | SIFT_PART_DESC_DV_TAIL_KNOWN
            | SIFT_PART_DESC_DV_META);
        base.add(232).cast::<u64>().write_unaligned(0); // dv_nrows
        base.add(240).cast::<i64>().write_unaligned(0); // dv_time_min
        base.add(248).cast::<i64>().write_unaligned(0); // dv_time_max
    }
}
struct PinReleaseGuard(*mut c_void);
impl Drop for PinReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_f2_pin_release(self.0.cast()) };
        }
    }
}
struct ScratchCxGuard {
    _guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    scx: *mut sift_abi::HostMemCtx,
}
impl ScratchCxGuard {
    unsafe fn enter(name: &core::ffi::CStr, eb: &mut SiftErrBuf) -> Result<Self, SiftError> {
        unsafe {
            let old = sift_r3_mcxt_current();
            let scx: *mut sift_abi::HostMemCtx =
                { sift_r3_dv_alloc_scratch_cx(old, name.as_ptr(), eb) }.cast();
            if scx.is_null() {
                return Err(err_from_buf(SiftStatus::ErrOom, eb));
            }
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(scx);
            Ok(Self {
                _guard: Some(_guard),
                scx,
            })
        }
    }
}
impl Drop for ScratchCxGuard {
    fn drop(&mut self) {
        self._guard.take();
        unsafe {
            sift_r3_dv_delete_release_cx(self.scx);
        }
    }
}
pub(crate) unsafe fn dv_settle_part_impl(
    rel: *mut HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        sift_r3_dv_settle_aux_try(0, rel, 0, 0, &mut store, ptr::null_mut())?;
        let mut pin = ptr::null_mut();
        let st1 = sift_r3_pin_open(rel, store, d, part_id, true, &mut pin, &mut eb);
        sift_pg_base::pg::error::check_status(st1, &eb)?;
        let _pin_guard = PinReleaseGuard(pin);
        let mut scratch = ScratchCxGuard::enter(c"sift dv settle", &mut eb)?;
        let mut dv = ptr::null();
        sift_r3_pin_dv(rel, pin, &mut dv)?;
        let (mut stripped, mut settled) = (0u64, ptr::null_mut());
        sift_r3_dv_settle(dv, horizon, &mut stripped, &mut settled)?;
        scratch._guard.take();
        if stripped != 0 {
            sift_r3_dv_settle_aux_try(
                1,
                rel,
                (*d).dv_blk,
                stripped,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
        }
        sift_r3_dv_extents_push(rel, d, release, nrelease)?;
        if (*settled).ndirty == 0 {
            dv_drop_desc(d);
        } else {
            scratch._guard = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch.scx));
            let mut new_gen = 0u64;
            let st5 = sift_r3_pf_manifest_new_gen_try(rel, &mut new_gen, &mut eb);
            sift_pg_base::pg::error::check_status(st5, &eb)?;
            let mut out_ext = CExtent::default();
            (*settled).dv_gen = new_gen;
            sift_r3_dv_write(rel, settled, part_id, d, &mut out_ext)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_dv_set_meta_try(
    rel: *mut HostRel,
    part_id: u32,
    h_ptr: *const CDvHeaderData,
    d: *mut CPartDesc,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut tcol: c_int = -1;
        sift_r3_dv_settle_aux_try(2, rel, 0, 0, ptr::null_mut(), &mut tcol)?;
        let (ndirty, ndead, flags, ext_flags, hdr_blk, ngranules, tmin0, tmax0) = {
            let h = &*h_ptr;
            let base = d.cast::<u8>();
            base.add(232).cast::<u64>().write_unaligned(h.ndead_total);
            {
                let _p = base.add(228).cast::<u16>();
                _p.write_unaligned(_p.read_unaligned() & (!SIFT_PART_DESC_DV_META));
            }
            base.add(240).cast::<i64>().write_unaligned(0);
            base.add(248).cast::<i64>().write_unaligned(0);
            (
                h.ndirty_granules,
                h.ndead_total,
                (*d).flags,
                ((*d).level >> 8) as u8,
                (*d).header_blk,
                base.add(224).cast::<u32>().read_unaligned(),
                base.add(160).cast::<i64>().read_unaligned(),
                base.add(176).cast::<i64>().read_unaligned(),
            )
        };
        if ndirty == 0 || ndead == 0 {
            {
                let base = d.cast::<u8>();
                base.add(240).cast::<i64>().write_unaligned(i64::MAX);
                base.add(248).cast::<i64>().write_unaligned(i64::MIN);
                {
                    let _p = base.add(228).cast::<u16>();
                    _p.write_unaligned(_p.read_unaligned() | (SIFT_PART_DESC_DV_META));
                }
            }
            return Ok(());
        }
        if (flags & (SIFT_PART_FLAG_HAS_TIME0 as u16)) != 0 && tmin0 <= tmax0 {
            {
                let base = d.cast::<u8>();
                base.add(240).cast::<i64>().write_unaligned(tmin0);
                base.add(248).cast::<i64>().write_unaligned(tmax0);
                {
                    let _p = base.add(228).cast::<u16>();
                    _p.write_unaligned(_p.read_unaligned() | (SIFT_PART_DESC_DV_META));
                }
            }
            if hdr_blk != INVALID_BLOCK_NUMBER
                && (ext_flags & SIFT_PART_EXT_REMOTE) == 0
                && ngranules != 0
                && tcol >= 0
            {
                let _scratch = ScratchCxGuard::enter(c"sift dv meta", &mut eb)?;
                let mut part: *mut sift_pg_col::host::types::CSiftPart = ptr::null_mut();
                let st1 = sift_r3_part_open_desc(rel, d, part_id, &mut part, &mut eb);
                sift_pg_base::pg::error::check_status(st1, &eb)?;
                let mut zlen = 0u64;
                let mut zones_ptr = core::ptr::null_mut();
                let st2 = sift_r3_part_read_section(
                    rel,
                    part,
                    SEC_ZONES,
                    &mut zlen,
                    &mut zones_ptr,
                    &mut eb,
                );
                sift_pg_base::pg::error::check_status(st2, &eb)?;
                let (p_ng, p_nc) = (part_ngranules(part), u32::from(part_ncols(part)));
                let need_zlen =
                    u64::from(p_nc) * u64::from(p_ng) * (core::mem::size_of::<CZone>() as u64);
                if !zones_ptr.is_null() && (tcol as u32) < p_nc && zlen >= need_zlen {
                    let dirty_gids: Vec<u32> = {
                        let eoff = dv_entries_off(h_ptr.cast::<u8>()) as usize;
                        let esz = core::mem::size_of::<CDvGranuleEntry>();
                        let raw = opt_slice(
                            h_ptr.byte_add(eoff).cast::<u8>(),
                            (ndirty as usize).saturating_mul(esz),
                        );
                        raw.chunks_exact(esz)
                            .map(|c| {
                                c.as_ptr()
                                    .cast::<CDvGranuleEntry>()
                                    .read_unaligned()
                                    .granule_id
                            })
                            .collect()
                    };
                    let tz = {
                        let base_z = zones_ptr
                            .cast::<CZone>()
                            .add((tcol as usize) * (p_ng as usize));
                        opt_slice(base_z, p_ng as usize)
                    };
                    let (lo, hi) = dv_dirty_zone_bounds(
                        &dirty_gids,
                        p_ng,
                        |g| {
                            let z = &tz[g as usize];
                            (z.min, z.max, z.flags)
                        },
                        SIFT_ZONE_NONE,
                    );
                    {
                        let base = d.cast::<u8>();
                        base.add(240).cast::<i64>().write_unaligned(lo);
                        base.add(248).cast::<i64>().write_unaligned(hi);
                    }
                }
            }
        }
        Ok(())
    }
}
