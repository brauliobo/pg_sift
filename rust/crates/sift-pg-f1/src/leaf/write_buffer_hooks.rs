use crate::core::batch::SiftColRowC;
use crate::lane::write::{OpenLanes, f1lt_lane_refresh_rs};
use crate::leaf::pg;
use crate::store::host::StoreCallback;
use crate::store::ops::Directory;
use crate::table::col::api::SiftColSchema;
pub(crate) use crate::table::col::api::def_has_kinds;
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::arena::{ArenaC, wbuf_arena_put_impl};
use crate::wbuf::core_wbuf::WritePiece;
use crate::wbuf::core_wbuf::{RowWriteSpec, wbuf_limit_pages};
use crate::wbuf::core_wbuf::{sift_rs_cwbuf_invalidate_plans, sift_rs_wbuf_encode_row};
use crate::wbuf::{
    RefRowC, SIFT_COL_FORMAT_REFBUF, SIFT_COLR_CONT, SiftCWbufHintC, StringInfoDataC, wbuf_hs, wbuf_room,
};
pub(crate) use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
pub(crate) use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg_leaf;
pub(crate) const WBUF_SEG_ROOTS_NOW: u16 = 0x0004;
#[repr(C)]
pub(crate) struct OvfArgC {
    pub(crate) seg_gen: u64,
    pub(crate) mask: u32,
    pub(crate) jmask: u32,
}
pub(crate) use crate::host::sift_dsm_unmap;
pub(crate) use crate::pg::externs::{MemoryContextMemAllocated, MemoryContextSetParent};
unsafe extern "C" {
    pub(crate) fn sift_col_maint_make_room(index: *mut HostRel) -> bool;
}
pub(crate) fn wbuf_or_ovf_cb_rs(segs: &mut [crate::bm25::SiftSegEntry], a: &OvfArgC) {
    for e in segs {
        if e.seg_gen == a.seg_gen {
            e.reserved |= a.mask;
            e.sum_dl |= u64::from(a.jmask);
        }
    }
}
pub(crate) fn wbuf_set_ref_cb_rs(segs: &mut [crate::bm25::SiftSegEntry], target: u64) {
    for e in segs {
        if e.seg_gen == target && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
            e.format = SIFT_COL_FORMAT_REFBUF as u8;
        }
    }
}
pub(crate) fn wbuf_arena_init_cb_rs(storage: &mut core::mem::MaybeUninit<ArenaC>, slots_max: c_int) {
    let a = &mut crate::common::init_zero(storage).data;
    a.slots_max = slots_max;
    a.freehead = -1;
    for s in &mut a.slot {
        s.rebuilder = -1;
    }
}
#[inline]
pub(crate) fn wbuf_key_leaf_pg(index: &sift_abi::HostRel) -> c_int {
    unsafe { pg::write_buffer_key(index) as i64 as c_int }
}
#[inline]
pub(crate) fn rel_tablespace(index: &HostRel) -> u32 {
    unsafe {
        sift_pg_base::sys::pg_pg_class_tablespace(sift_pg_base::sys::pg_relation_class(index.as_ptr().cast())) as u32
    }
}
#[inline]
pub(crate) fn rel_needs_wal(index: &sift_abi::HostRel) -> bool {
    unsafe {
        sift_pg_base::sys::pg_pg_class_persistence(sift_pg_base::sys::pg_relation_class(index.as_ptr().cast())) == b'p'
    }
}
#[inline]
pub(crate) fn rel_uses_local_bufs(index: &sift_abi::HostRel) -> bool {
    unsafe { pg::relation_uses_local_buffers(index) }
}
pub(crate) fn rel_schema_and_hint<'a>(
    index: &'a HostRel,
    hint_out: &mut SiftCWbufHintC,
) -> Result<&'a SiftColSchema, SiftError> {
    let schema = unsafe { pg::buffer_relation(index, ptr::from_mut(hint_out).cast()) }?.1;
    unsafe { schema.cast::<SiftColSchema>().as_ref() }
        .ok_or_else(|| SiftError::invariant("sift_col: missing relation schema"))
}
#[inline]
pub(crate) fn rel_set_hint(index: &sift_abi::HostRel, hint: &SiftCWbufHintC) {
    unsafe { pg::set_buffer_hint(index, ptr::from_ref(hint).cast()) };
}
pub(crate) fn invalidate_plans_try(heapoid: u32) -> Result<(), SiftError> {
    unsafe { pg::cache_invalidate_relcache_by_relid(u64::from(heapoid)) }
}
pub(crate) fn flag_overflow_try(
    index: &HostRel,
    seg_gen: u64,
    mask: u32,
    jmask: u32,
    ovf_known: &mut u32,
    jnull_known: &mut u32,
) -> Result<(), SiftError> {
    let dir = Directory::read(index)?;
    for e in dir.columns() {
        if e.seg_gen == seg_gen {
            if (mask & !e.reserved) != 0 || (jmask & !(e.sum_dl as u32)) != 0 {
                let mut arg = OvfArgC { seg_gen, mask, jmask };
                unsafe { pg::lane_update(index, (&raw mut arg).cast()) }?;
                let heapoid = index.indexed_table().unwrap_or_default();
                crate::common::host_out((), |_, err| sift_rs_cwbuf_invalidate_plans(heapoid, err))?;
                #[cfg(feature = "testing")]
                {
                    let _ = unsafe { pg::test_inval(index.as_ptr().cast()) };
                }
            }
            *ovf_known = e.reserved | mask;
            *jnull_known = (e.sum_dl as u32) | jmask;
        }
    }
    Ok(())
}
pub(crate) fn flag_ref_try(index: &HostRel, seg_gen: u64) -> Result<(), SiftError> {
    let dir = Directory::read(index)?;
    let mut g = seg_gen;
    for e in dir.columns() {
        if e.seg_gen == seg_gen && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
            unsafe { pg::lane_publish(index, (&raw mut g).cast()) }?;
        }
    }
    Ok(())
}
pub(crate) fn lane_refresh_try(
    index: &HostRel,
    schema_hash: u32,
    hs: usize,
    format: u16,
    hr: &mut SiftCWbufHintC,
) -> Result<(), SiftError> {
    let flags = if crate::leaf::scan_visibility::test_no_roots() { 0 } else { WBUF_SEG_ROOTS_NOW };
    let room = || {
        let call = (sift_col_maint_make_room as *const u8).cast_mut().cast::<core::ffi::c_void>();
        // SAFETY: the callback takes the open index that it is called with.
        let ask = unsafe { pg_leaf!(StoreCallback; n0: 6, p0: call, p1: index.as_ptr()).try_run() };
        ask.map(|answer| answer.b0)
    };
    let mut open = OpenLanes::default();
    f1lt_lane_refresh_rs(index, schema_hash, "column definitions", hs, format, flags, &room, &mut open)?;
    (hr.seg_gen, hr.hdr, hr.format, hr.tail) = (open.generation, open.header_blk, open.format, open.tails);
    Ok(())
}
pub(crate) fn lane_lock_tail_try(
    index: &HostRel,
    seg_gen: u64,
    tails: &[u32; crate::wbuf::SIFT_LANES],
) -> Result<(c_int, c_int), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut lane = 0;
            let buf = crate::lane::write::sift_lane_lock_tail(
                index.as_ptr(),
                seg_gen,
                tails.as_ptr(),
                sift_pg_base::abi::consts::SIFT_LANES as i32,
                &mut lane,
            );
            (lane, buf)
        })
    }
}
pub(crate) fn wbuf_write_row_impl(
    index: &HostRel,
    hr: &SiftCWbufHintC,
    spec: &RowWriteSpec<'_>,
) -> Result<(bool, u32), SiftError> {
    let limit = wbuf_limit_pages(index);
    let hs = wbuf_hs(hr.format);
    let mut cur_buf = spec.cur_buf;
    let mut crossed = false;
    let mut done = 0;
    loop {
        let payload = &spec.payload[done..];
        let avail = pend_page_room(cur_buf) & !3;
        let n = payload.len().min(avail.saturating_sub(size_of::<crate::wbuf::SiftColRecHeadC>()));
        let piece = WritePiece {
            tid: spec.tid,
            flags: if done == 0 { spec.flags } else { SIFT_COLR_CONT },
            payload: &payload[..n],
            key: if done == 0 { spec.key.copied() } else { None },
        };
        if n == payload.len() {
            let tail = unsafe { write_pieces(index, cur_buf, hs, core::slice::from_ref(&piece))? };
            return Ok((crossed, tail));
        }
        let place = n > 0 && (done > 0 || crate::wbuf::recsize(payload.len()) > wbuf_room(hs));
        let (buf, grew) = unsafe {
            pg::lane_grow(
                index.as_ptr().cast(),
                hr.seg_gen,
                u64::from(hr.hdr),
                i64::from(spec.lane),
                i64::from(cur_buf),
                hs as u64,
                u64::from(limit),
                place,
                ptr::from_ref(&piece).cast(),
            )
        }?;
        cur_buf = buf as c_int;
        crossed |= grew;
        if place {
            done += n;
        }
    }
}
#[inline]
pub(crate) fn pend_page_room(buf: c_int) -> usize {
    unsafe { pg::lane_room(i64::from(buf)) as usize }
}
pub(crate) unsafe fn write_pieces(
    index: &HostRel,
    buf: c_int,
    hs: usize,
    pieces: &[WritePiece<'_>],
) -> Result<u32, SiftError> {
    unsafe { pg::page_edit_begin(index, buf, hs, pieces.as_ptr().cast(), pieces.len()) }
}
#[inline]
pub(crate) fn col_tag_valid(vr: &SiftColValueC) -> bool {
    vr.tag == 8
        || vr.tag == 0
        || if vr.overflow {
            vr.tag <= 6
        } else if vr.isnull {
            vr.tag == 7
        } else {
            vr.tag <= 3
        }
}
pub(crate) fn ref_fetch_try(
    index: &HostRel,
    seg_gen: u64,
    rows: &mut [RefRowC],
    ord: &[usize],
    refpay: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    unsafe {
        let (env, schema) = pg::fetch_begin(index)?;
        let schema = &*schema;
        let res = (|| -> Result<(), SiftError> {
            for &idx in ord {
                let x = &mut rows[idx];
                let mut row = SiftColRowC::default();
                let what =
                    pg::fetch_tuple(env, &raw const x.tid, u64::from(x.xmin), (&raw mut row).cast())? as i64 as c_int;
                if what != 0 {
                    x.gone = what == 1;
                    if x.gone {
                        let _ = wbuf_arena_put_impl(index, seg_gen, &x.tid, x.xmin, None, usize::MAX);
                    }
                    continue;
                }
                x.off = refpay.len as usize;
                let _ = sift_rs_wbuf_encode_row(refpay, schema, &row)?;
                x.len = (refpay.len as usize) - x.off;
                x.live = true;
                let vals = sift_pg_base::guard::opt_slice(refpay.data.add(x.off).cast::<u8>(), x.len);
                wbuf_arena_put_impl(index, seg_gen, &x.tid, x.xmin, Some(vals), usize::MAX)?;
                pg::fetch_reset(env)?;
            }
            Ok(())
        })();
        let end_res = pg::fetch_end(env);
        res.and(end_res)
    }
}
pub(crate) fn ref_rebuild_gate_try() -> Result<(), SiftError> {
    unsafe { pg::test_gate() }
}
pub(crate) use crate::leaf::arena_sort::*;
