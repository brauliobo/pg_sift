use crate::abi::bm::SIFT_PAGE_PAYLOAD;

use crate::core::SiftCUnitViewC;
use crate::host::{
    sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_read_ranges, sift_sr_point, sift_sr_release, sift_sr_unlock,
};
use crate::lane::live::{live_byte_kept_rs, live_byte_rs, live_clear_rs};
use crate::lane::live2::{live_bits, live_ndead};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::*;
use crate::seg::SiftColSegmentC;
use crate::seg::core::SiftSrRangeC;
use crate::seg::segment::{Segment, SegmentReader};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f1_store::live_audit::live_start;

#[inline]
pub(crate) unsafe fn sift_r3_sr_point(seg: Segment<'_>) {
    unsafe { sift_sr_point(seg.sr.get().cast()) };
}
pub(crate) fn sift_r3_live_ndead(seg: Segment<'_>) -> Result<u64, sift_host::SiftError> {
    live_ndead(seg.live_pages()).map(u64::from)
}
#[inline]
pub(crate) fn sift_r3_work_mem_kb() -> u64 {
    unsafe { work_mem as u64 }
}
pub(crate) fn sift_r3_rel_locator(seg: Segment<'_>) -> (u32, u32) {
    let (db, file) = unsafe { pg::rd_locator(core::ptr::from_ref(seg.record()).cast_mut().cast()) };
    (db as u32, file as u32)
}
#[inline]
pub(crate) unsafe fn sift_r3_dv_has_unit(seg: Segment<'_>, u: u32) -> bool {
    !unsafe { pg::unit(core::ptr::from_ref(seg.record()).cast_mut().cast(), u64::from(u)) }.is_null()
}
pub(crate) use crate::core::unit_read::sift_rs_cunit_row_keys as sift_r3_cunit_row_keys;
pub(crate) unsafe fn sift_r3_probe_check_heap(
    index: &HostRel,
    attno: i16,
    col_type: u8,
) -> Result<(i16, u32, bool), sift_host::SiftError> {
    // SAFETY: caller passes valid index relation.
    unsafe {
        use sift_abi::{col, pg as oid};
        let ty = match col_type {
            col::SIFT_COLT_INT2 => oid::INT2OID,
            col::SIFT_COLT_INT4 => oid::INT4OID,
            col::SIFT_COLT_INT8 => oid::INT8OID,
            col::SIFT_COLT_DATE => oid::DATEOID,
            col::SIFT_COLT_TIMESTAMP => oid::TIMESTAMPOID,
            col::SIFT_COLT_TIMESTAMPTZ => oid::TIMESTAMPTZOID,
            _ => 0,
        };
        if attno < 1 || ty == 0 {
            return Ok((0, 0, false));
        }
        let (_, qi) = crate::leaf::helpers::index_attribute(index, i64::from(attno - 1));
        let (indnatts, hatt, hrel) = (qi.6 as i16, qi.1 as i16, qi.5 as u32);
        if attno > indnatts || hatt <= 0 {
            return Ok((0, 0, false));
        }
        let c = pg::relation_get(u64::from(hrel), i64::from(hatt))?;
        let mut ok = false;
        if !c.1.is_null() {
            ok = c.2 && i64::from(hatt) <= c.3 && c.4 && c.5 == u64::from(ty);
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::RelationClose(c.1.cast()))?;
        }
        Ok((hatt, hrel, ok))
    }
}
pub(crate) unsafe fn sift_r3_probe_open_rel(
    hrel: u32,
) -> Result<Option<(sift_pg_base::pg::OpenRel, u32)>, sift_host::SiftError> {
    // SAFETY: opens heap relation `hrel`.
    let c = unsafe { pg::relation_get(u64::from(hrel), 0) }?;
    Ok(unsafe { sift_pg_base::pg::OpenRel::from_open(c.1.cast()) }.map(|rel| (rel, c.0 as u32)))
}
pub(crate) unsafe fn sift_r3_probe_read_key(
    rel: &HostRel,
    blk: u32,
    off: u16,
    att: i16,
    wide: bool,
    two: bool,
) -> Result<Option<i64>, sift_host::SiftError> {
    let (found, key) =
        unsafe { pg::read_buffer(rel.as_ptr().cast(), u64::from(off), u64::from(blk), i64::from(att), wide, two)? };
    Ok((found != 0).then_some(key))
}
pub(crate) unsafe fn sift_r3_sr_get_copy<const OPEN: bool>(
    seg: SegmentReader<'_, OPEN>,
    mut off: u64,
    dst: &mut [core::mem::MaybeUninit<u8>],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = seg.sr.get().cast();
        for chunk in dst.chunks_mut(SIFT_PAGE_PAYLOAD * 8) {
            let p = chunk.as_mut_ptr().cast::<u8>();
            let n = chunk.len();
            let mut src = ptr::null();
            sift_pg_base::host_result!(sift_rs_r3_sr_get(sr, off, n, p.cast(), &mut src))?;
            if src != p.cast() {
                sift_pg_base::guard::copy_opt(src.cast::<u8>(), p, n);
            }
            off += n as u64;
        }
        sift_sr_unlock(sr);
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_sr_init(s: &SiftColSegmentC) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid segment with initialized header.
    unsafe {
        let hdr = s.hdr;
        let exts = hdr.cast::<u8>().add(crate::abi::bm::SEG_HDR_EXTENTS_OFF);
        sift_pg_base::host_result!(sift_rs_r3_sr_init(
            s.sr.get().cast(),
            s.index,
            exts.cast(),
            (&*hdr).nextents as i32,
            s.entry.seg_gen,
        ))
    }
}
pub(crate) unsafe fn sift_r3_sr_release(seg: &SiftColSegmentC) {
    // SAFETY: caller passes valid segment.
    unsafe { sift_sr_release(seg.sr.get().cast()) };
}
pub(crate) unsafe fn sift_r3_sr_read_ranges(seg: Segment<'_>, r: &[SiftSrRangeC]) -> Result<u64, sift_host::SiftError> {
    // SAFETY: caller passes valid segment and `n` ranges.
    sift_pg_base::guard::host_out(0u64, |out, err| unsafe {
        sift_rs_r3_sr_read_ranges(seg.sr.get().cast(), r.as_ptr().cast(), r.len() as c_int, out, err)
    })
}
pub(crate) unsafe fn sift_r3_format_error(index: &HostRel, fmt: c_int) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid index relation.
    unsafe { pg::segment_error(index.as_ptr().cast(), i64::from(fmt)) }
}
pub(crate) unsafe fn sift_r3_set_unit_view_fill(v: &mut SiftCUnitViewC, seg: Segment<'_>, u: u32) {
    // SAFETY: caller passes valid unit view and segment pointers.
    unsafe { pg::fill_u(ptr::from_mut(v).cast(), core::ptr::from_ref(seg.record()).cast_mut().cast(), u64::from(u)) };
}
pub(crate) fn sift_r3_live_byte_kept(seg: Segment<'_>, byte_off: u32) -> Result<u8, sift_host::SiftError> {
    let pv = seg.state();
    let mut pin = pv.live_pin.get();
    let byte = live_byte_kept_rs(&seg.live_pages(), SIFT_LIVE_HDR_BYTES + u64::from(byte_off), &mut pin);
    pv.live_pin.set(pin);
    byte
}
pub(crate) unsafe fn sift_r3_live_dirty_scan(
    seg: Segment<'_>,
    first: u32,
    n: u32,
    bits_sl: &mut [u64],
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller passes valid segment and optional output bitset buffer.
    unsafe {
        let (mut buf, mut any) = (0i32, false);
        bits_sl.fill(0);
        let (sbdir, sb_lo, live) = (seg.units(), seg.header().sb_lo, seg.live_pages());
        for u in first..first + n {
            if bits_sl.is_empty() && any {
                break;
            }
            let i = sbdir[u as usize].id - sb_lo;
            let mut d = sift_r3_dv_has_unit(seg, u);
            if !d {
                let byte = match live_byte_rs(&live, SIFT_LIVE_HDR_BYTES + u64::from(i / 8), &mut buf) {
                    Ok(b) => b,
                    Err(e) => {
                        if buf != 0 {
                            let _ = pg::unlock_release_buffer(i64::from(buf));
                        }
                        return Err(e);
                    }
                };
                d = ((byte >> (i % 8)) & 1) != 0;
            }
            if d {
                any = true;
                if !bits_sl.is_empty() {
                    bits_sl[(u / 64) as usize] |= 1u64 << (u % 64);
                }
            }
        }
        if buf != 0 {
            pg::unlock_release_buffer(i64::from(buf))?;
        }
        Ok(any)
    }
}
pub(crate) fn sift_r3_live_bits(
    seg: Segment<'_>,
    rank_base: u64,
    nrows: u32,
    bits: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    live_bits(seg.live_pages(), rank_base, nrows, bits)
}
pub(crate) fn sift_r3_mark_dirty_clear(seg: Segment<'_>, sbidx: u32, bits: &[u64]) -> Result<(), sift_host::SiftError> {
    unsafe { pg::seg_mark_dirty(core::ptr::from_ref(seg.record()).cast_mut().cast())? };
    let l = &seg.live_pages();
    live_clear_rs(
        l,
        SIFT_LIVE_HDR_BYTES + u64::from(sbidx / 8),
        1u8 << (sbidx % 8),
        live_start(l.nsb) as u64 * 8,
        bits,
        None,
    )
}
