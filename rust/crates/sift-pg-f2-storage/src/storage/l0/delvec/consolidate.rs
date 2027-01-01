use crate::f2::consts::SIFT_PART_DESC_DV_META;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::consts::{SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::granule::part::write_abi::CZone;
use crate::f2::storage::granule::part::{SEC_ZONES, part_ncols, part_ngranules};
use crate::f2::storage::l0::delvec::dv_exports::{sift_r3_dv_extents_push, sift_r3_dv_settle, sift_r3_dv_write};
use crate::f2::storage::l0::delvec::pg::sift_r3_dv_settle_aux_try;
use crate::f2::storage::l0::delvec::{
    CDvGranuleEntry, CDvHeaderData, INVALID_BLOCK_NUMBER, SIFT_PART_FLAG_DV_SETTLED, dv_entries_off,
    sift_r3_dv_alloc_scratch_cx, sift_r3_dv_delete_release_cx,
};
use crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv;
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_release, sift_r3_pin_open};
use crate::f2::storage::part::base::api::sift_r3_part_read_section;
use crate::f2::storage::part::base::format_abi::sift_r3_pf_manifest_new_gen_try;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_HAS_TIME0, SIFT_ZONE_NONE};
use sift_f2_l0::delvec_algo::dv_dirty_zone_bounds;
use sift_host::SiftError;
use sift_pg_base::abi::CSiftPartDesc;
fn dv_drop_desc(d: &mut CSiftPartDesc) {
    d.dv_blk = INVALID_BLOCK_NUMBER;
    d.dv_nblocks = 0;
    d.dv_gen = 0;
    d.dv_max_xid = 0;
    d.ndead = 0;
    d.flags &= !(SIFT_PART_FLAG_DV_SETTLED as u16);
    d.section_flags &=
        !u32::from(SIFT_PART_DESC_HAS_DELTA_TAIL | SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_DV_META);
    d.dv_nrows = 0;
    d.dv_time_min = 0;
    d.dv_time_max = 0;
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
    unsafe fn enter(name: &core::ffi::CStr) -> Result<Self, SiftError> {
        unsafe {
            let old = sift_r3_mcxt_current();
            let scx = sift_r3_dv_alloc_scratch_cx(old, name.as_ptr())?;
            let _guard = sift_pg_base::pg::PgMcxtGuard::switch(scx);
            Ok(Self { _guard: Some(_guard), scx })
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
pub unsafe fn dv_settle_part_impl(
    rel: &HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut store = ptr::null_mut();
        sift_r3_dv_settle_aux_try(0, rel, 0, 0, &mut store, ptr::null_mut())?;
        let mut pin = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_pin_open(rel.as_ptr(), store, d, part_id, true, &mut pin))?;
        let _pin_guard = PinReleaseGuard(pin);
        let mut scratch = ScratchCxGuard::enter(c"sift dv settle")?;
        let mut dv = ptr::null();
        sift_r3_pin_dv(rel, pin, &mut dv)?;
        let (mut stripped, mut settled) = (0u64, ptr::null_mut());
        sift_r3_dv_settle(dv, horizon, &mut stripped, &mut settled)?;
        scratch._guard.take();
        if stripped != 0 {
            sift_r3_dv_settle_aux_try(1, rel, (*d).dv_blk, stripped, ptr::null_mut(), ptr::null_mut())?;
        }
        sift_r3_dv_extents_push(rel, &*d.cast(), release, nrelease)?;
        if (*settled).ndirty == 0 {
            dv_drop_desc(&mut *d.cast::<CSiftPartDesc>());
        } else {
            scratch._guard = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch.scx));
            let new_gen = sift_r3_pf_manifest_new_gen_try(rel)?;
            let mut out_ext = CExtent::default();
            (*settled).dv_gen = new_gen;
            sift_r3_dv_write(rel, settled, part_id, d, &mut out_ext)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_dv_set_meta_try(
    rel: &HostRel,
    part_id: u32,
    h: &CDvHeaderData,
    stream: &[u8],
    d: &mut CSiftPartDesc,
) -> Result<(), SiftError> {
    unsafe {
        let mut tcol: c_int = -1;
        sift_r3_dv_settle_aux_try(2, rel, 0, 0, ptr::null_mut(), &mut tcol)?;
        let ndirty = h.ndirty_granules;
        d.dv_nrows = h.ndead_total;
        d.section_flags &= !u32::from(SIFT_PART_DESC_DV_META);
        d.dv_time_min = 0;
        d.dv_time_max = 0;
        if ndirty == 0 || h.ndead_total == 0 {
            d.dv_time_min = i64::MAX;
            d.dv_time_max = i64::MIN;
            d.section_flags |= u32::from(SIFT_PART_DESC_DV_META);
            return Ok(());
        }
        if (d.flags & (SIFT_PART_FLAG_HAS_TIME0 as u16)) != 0 && d.time_min[0] <= d.time_max[0] {
            d.dv_time_min = d.time_min[0];
            d.dv_time_max = d.time_max[0];
            d.section_flags |= u32::from(SIFT_PART_DESC_DV_META);
            if d.header_blk != INVALID_BLOCK_NUMBER
                && (d.ext_flags & SIFT_PART_EXT_REMOTE) == 0
                && d.ngranules != 0
                && tcol >= 0
            {
                let _scratch = ScratchCxGuard::enter(c"sift dv meta")?;
                let mut part: *mut sift_pg_col::host::types::CSiftPart = ptr::null_mut();
                sift_pg_base::host_result!(sift_r3_part_open_desc(
                    rel.as_ptr(),
                    ptr::from_mut(d).cast(),
                    part_id,
                    &mut part
                ))?;
                let mut zlen = 0u64;
                let mut zones_ptr = core::ptr::null_mut();
                sift_pg_base::host_result!(sift_r3_part_read_section(
                    rel.as_ptr(),
                    part,
                    SEC_ZONES,
                    &mut zlen,
                    &mut zones_ptr
                ))?;
                let (p_ng, p_nc) = (part_ngranules(&*part), u32::from(part_ncols(&*part)));
                let need_zlen = u64::from(p_nc) * u64::from(p_ng) * (core::mem::size_of::<CZone>() as u64);
                if !zones_ptr.is_null() && (tcol as u32) < p_nc && zlen >= need_zlen {
                    let dirty_gids: Vec<u32> = {
                        let eoff = dv_entries_off(h, stream)?;
                        let esz = core::mem::size_of::<CDvGranuleEntry>();
                        let raw = &stream[eoff..eoff + ndirty as usize * esz];
                        raw.chunks_exact(esz)
                            .map(|c| sift_abi::bytes::u32_at(c, core::mem::offset_of!(CDvGranuleEntry, granule_id)))
                            .collect()
                    };
                    let tz = {
                        let base_z = zones_ptr.cast::<CZone>().add((tcol as usize) * (p_ng as usize));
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
                    d.dv_time_min = lo;
                    d.dv_time_max = hi;
                }
            }
        }
        Ok(())
    }
}
