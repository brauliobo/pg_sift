pub use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::col::pg_prim::{sift_cpg_dir_free, sift_cpg_rel_indrelid};
use crate::core::batch::SiftColRowC;
use crate::lane::lane::{SiftRsF1LaneRefreshArgs, sift_rs_f1_lane_refresh};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::sift_r3_dir_segs_raw_ptr;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::arena::{ArenaC, SiftRsWbufArenaPutArgs, sift_rs_wbuf_arena_put};
use crate::wbuf::core_wbuf::{sift_rs_cwbuf_invalidate_plans, sift_rs_wbuf_encode_row};
use crate::wbuf::{
    ARENA_GONE, RefRowC, SIFT_COL_FORMAT_REFBUF, SIFT_COLR_CONT, SiftCWbufHintC, SiftCWbufReaderC,
    WbufKeyC, wbuf_hs, wbuf_room,
};
pub(crate) use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
pub(crate) use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub(crate) const SIFT_COL_REC_HEAD_BYTES: usize = 12;
pub(crate) const WBUF_SEG_ROOTS_NOW: u16 = 0x0004;
#[repr(C)]
pub(crate) struct OvfArgC {
    pub(crate) seg_gen: u64,
    pub(crate) mask: u32,
    pub(crate) jmask: u32,
}
#[repr(C)]
pub(crate) struct PieceArgC {
    pub(crate) tid: *const CItemPointerData,
    pub(crate) flags: u16,
    pub(crate) _pad: [u8; 6],
    pub(crate) payload: *const u8,
    pub(crate) len: usize,
    pub(crate) key: *const WbufKeyC,
    pub(crate) spans: bool,
    pub(crate) _pad2: [u8; 7],
}
#[repr(C)]
pub(crate) struct PageWalkC {
    pub(crate) index: *mut HostRel,
    pub(crate) hs: usize,
    pub(crate) schema: *const SiftColSchema,
}
#[repr(C)]
pub(crate) struct B3RefFetchEnvC {
    pub(crate) raw: [usize; 12],
}
pub(crate) use crate::host::sift_dsm_unmap;
pub(crate) use crate::pg::externs::{
    ConditionVariableBroadcast, ConditionVariableCancelSleep, ConditionVariablePrepareToSleep,
    GetCurrentStatementStartTimestamp, MemoryContextMemAllocated, MemoryContextSetParent,
};
unsafe extern "C" {
    pub(crate) fn HistoricSnapshotActive() -> bool;
    pub(crate) fn TimestampDifferenceExceeds(start: i64, stop: i64, msec: i32) -> bool;
    pub(crate) fn sift_col_maint_make_room(index: *mut HostRel) -> bool;
}
pub(crate) unsafe fn wbuf_or_ovf_cb_rs(dir: *mut c_void, arg: *mut OvfArgC) {
    let a = unsafe { &*arg };
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs_raw_ptr(dir, &mut nsegs) };
    for i in 0..(nsegs.max(0) as usize) {
        let e = unsafe { &mut *segs.add(i) };
        if e.seg_gen == a.seg_gen {
            e.reserved |= a.mask;
            e.sum_dl |= u64::from(a.jmask);
        }
    }
}
pub(crate) unsafe fn wbuf_set_ref_cb_rs(dir: *mut c_void, arg: *mut c_void) {
    unsafe {
        let target = *arg.cast::<u64>();
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs_raw_ptr(dir, &mut nsegs);
        for i in 0..(nsegs.max(0) as usize) {
            let e = &mut *segs.add(i);
            if e.seg_gen == target && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
                e.format = SIFT_COL_FORMAT_REFBUF as u8;
            }
        }
    }
}
pub(crate) unsafe fn wbuf_arena_init_cb_rs(ptr_in: *mut ArenaC, slots_max: c_int) {
    unsafe {
        ptr::write_bytes(ptr_in.cast::<u8>(), 0, size_of::<ArenaC>());
        let a = &mut *ptr_in;
        a.slots_max = slots_max;
        a.freehead = -1;
        for s in &mut a.slot {
            s.rebuilder = -1;
        }
    }
}
#[inline]
#[allow(dead_code)]
pub(crate) unsafe fn write_buffer_limit_kb(index: *mut sift_abi::HostRel) -> u64 {
    unsafe { pg::write_buffer_limit(index.cast()) }
}
#[inline]
pub(crate) unsafe fn wbuf_key_leaf_pg(index: *mut sift_abi::HostRel) -> c_int {
    unsafe { pg::write_buffer_key(index.cast()) as i64 as c_int }
}
#[inline]
pub(crate) unsafe fn rel_locator(index: *const sift_abi::HostRel, loc: *mut CRelFileLocator) {
    let _ = unsafe { pg::relation_locator(loc.cast(), index.cast_mut().cast()) };
}
#[inline]
pub(crate) unsafe fn rel_tablespace(index: *const sift_abi::HostRel) -> u32 {
    unsafe { pg::reltablespace(index.cast_mut().cast()) as u32 }
}
#[inline]
pub(crate) unsafe fn rel_needs_wal(index: *const sift_abi::HostRel) -> bool {
    unsafe { pg::relation_needs_wal(index.cast_mut().cast()) != 0 }
}
#[inline]
pub(crate) unsafe fn rel_uses_local_bufs(index: *const sift_abi::HostRel) -> bool {
    unsafe { pg::relation_uses_local_buffers(index.cast_mut().cast()) != 0 }
}
pub(crate) unsafe fn rel_schema_and_hint(
    index: *mut HostRel,
    schema_out: &mut *const SiftColSchema,
    hint_out: *mut SiftCWbufHintC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { pg::raw::buffer_relation(index.cast(), hint_out.cast(), err) };
    if st == SiftStatus::Ok {
        *schema_out = c.1.cast();
    }
    st
}
#[inline]
pub(crate) unsafe fn rel_set_hint(index: *mut sift_abi::HostRel, hint: *const SiftCWbufHintC) {
    unsafe { pg::set_buffer_hint(index.cast(), hint.cast_mut().cast()) };
}
pub(crate) unsafe fn invalidate_plans_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::cache_invalidate_relcache_by_relid(u64::from(heapoid), err).0 }
}
pub(crate) unsafe fn flag_overflow_try(
    index: *mut HostRel,
    seg_gen: u64,
    mask: u32,
    jmask: u32,
    ovf_known: &mut u32,
    jnull_known: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index, err) } {
        Ok(d) => d,
        Err(st) => return st,
    };
    let mut res = SiftStatus::Ok;
    for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
        if e.seg_gen == seg_gen {
            if (mask & !e.reserved) != 0 || (jmask & !(e.sum_dl as u32)) != 0 {
                let mut arg = OvfArgC {
                    seg_gen,
                    mask,
                    jmask,
                };
                res = unsafe { pg::raw::lane_update(index.cast(), (&raw mut arg).cast(), err).0 };
                if res != SiftStatus::Ok {
                    break;
                }
                let heapoid = unsafe { sift_cpg_rel_indrelid(index) };
                res = unsafe { sift_rs_cwbuf_invalidate_plans(heapoid, &mut *err) };
                if res != SiftStatus::Ok {
                    break;
                }
                #[cfg(feature = "testing")]
                {
                    let _ = unsafe { pg::raw::test_inval(index.cast(), err).0 };
                }
            }
            *ovf_known = e.reserved | mask;
            *jnull_known = (e.sum_dl as u32) | jmask;
        }
    }
    unsafe { sift_cpg_dir_free(snap.cast()) };
    res
}
pub(crate) unsafe fn flag_ref_try(
    index: *mut HostRel,
    seg_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { cpg_dir_read(index, err) } {
        Ok(d) => d,
        Err(st) => return st,
    };
    let mut res = SiftStatus::Ok;
    let mut g = seg_gen;
    for e in unsafe { sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize) } {
        if e.seg_gen == seg_gen && u16::from(e.format) < SIFT_COL_FORMAT_REFBUF {
            res = unsafe { pg::raw::lane_publish(index.cast(), (&raw mut g).cast(), err).0 };
            if res != SiftStatus::Ok {
                break;
            }
        }
    }
    unsafe { sift_cpg_dir_free(snap.cast()) };
    res
}
pub(crate) unsafe fn lane_refresh_try(
    index: *mut HostRel,
    schema_hash: u32,
    hs: usize,
    format: u16,
    h: *mut SiftCWbufHintC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let hr = &mut *h;
        sift_rs_f1_lane_refresh(SiftRsF1LaneRefreshArgs {
            index: index,
            hash: schema_hash,
            what: c"column definitions".as_ptr(),
            hdrsize: hs,
            format: format,
            flags: if crate::leaf::scan_visibility::test_no_roots() {
                0
            } else {
                WBUF_SEG_ROOTS_NOW
            },
            make_room: (sift_col_maint_make_room as *const u8).cast(),
            gen_out: &mut hr.seg_gen,
            hdr_blk_out: &mut hr.hdr,
            seg_format_out: &mut hr.format,
            tail_out: hr.tail.as_mut_ptr(),
            err: &mut *err,
        })
    }
}
pub(crate) unsafe fn lane_lock_tail_try(
    index: *mut HostRel,
    seg_gen: u64,
    tails: *const u32,
    lane_out: *mut c_int,
    buf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::lane_lock_tail(index.cast(), seg_gen, tails.cast_mut().cast(), err);
        if st == SiftStatus::Ok {
            *lane_out = c.1 as c_int;
            *buf_out = c.0 as i64 as c_int;
        }
        st
    }
}
pub(crate) struct WriteRowTryArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) h: *const SiftCWbufHintC,
    pub(crate) lane: c_int,
    pub(crate) cur_buf: c_int,
    pub(crate) tid: *const CItemPointerData,
    pub(crate) flags: u16,
    pub(crate) payload: *const u8,
    pub(crate) len: usize,
    pub(crate) key: *const WbufKeyC,
    pub(crate) limit: u32,
    pub(crate) tail_out: *mut u32,
    pub(crate) crossed_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn write_row_try(
    WriteRowTryArgs {
        index,
        h,
        lane,
        mut cur_buf,
        tid,
        flags,
        payload,
        len,
        key,
        limit,
        tail_out,
        crossed_out,
        err,
    }: WriteRowTryArgs,
) -> SiftStatus {
    unsafe {
        let hr = &*h;
        let hs = wbuf_hs(hr.format);
        let (mut crossed, mut first, mut done) = (false, true, 0usize);
        let recsize = (SIFT_COL_REC_HEAD_BYTES + len + 3) & !3;
        loop {
            let rem = len - done;
            let room = pend_page_room(cur_buf);
            let avail = room & !3;
            let n = if avail > SIFT_COL_REC_HEAD_BYTES {
                rem.min(avail - SIFT_COL_REC_HEAD_BYTES)
            } else {
                0
            };
            if n == rem {
                let mut pa = PieceArgC {
                    tid,
                    flags: if first { flags } else { SIFT_COLR_CONT },
                    _pad: [0; 6],
                    payload: payload.add(done),
                    len: n,
                    key: if first { key } else { ptr::null() },
                    spans: false,
                    _pad2: [0; 7],
                };
                let c = crate::pg_value!(pg::raw::page_edit_begin(
                    i64::from(cur_buf),
                    hs as u64,
                    false,
                    (&raw mut pa).cast(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    0,
                    false,
                    index.cast(),
                    err,
                ));
                *tail_out = c as u32;
                *crossed_out = crossed;
                return SiftStatus::Ok;
            }
            let place = n > 0 && !(first && recsize <= wbuf_room(hs));
            let mut pa = PieceArgC {
                tid,
                flags: if first { flags } else { SIFT_COLR_CONT },
                _pad: [0; 6],
                payload: payload.add(done),
                len: n,
                key: if first { key } else { ptr::null() },
                spans: done + n < len,
                _pad2: [0; 7],
            };
            let c = crate::pg_value!(pg::raw::lane_grow(
                index.cast(),
                hr.seg_gen,
                u64::from(hr.hdr),
                i64::from(lane),
                i64::from(cur_buf),
                hs as u64,
                u64::from(limit),
                place,
                (&raw mut pa).cast(),
                err,
            ));
            cur_buf = c.0 as i64 as c_int;
            crossed |= c.1;
            if place {
                first = false;
                done += n;
            }
        }
    }
}
#[inline]
pub(crate) fn pend_page_room(buf: c_int) -> usize {
    unsafe { pg::lane_room(i64::from(buf)) as usize }
}
pub(crate) struct PendWriteBatchTryArgs {
    pub(crate) index: *mut HostRel,
    pub(crate) buf: c_int,
    pub(crate) hs: usize,
    pub(crate) tids: *const CItemPointerData,
    pub(crate) flags: *const u16,
    pub(crate) payloads: *const *const u8,
    pub(crate) lens: *const usize,
    pub(crate) keys: *const WbufKeyC,
    pub(crate) has_keys: bool,
    pub(crate) n: c_int,
}
pub(crate) unsafe fn pend_write_batch_try(
    PendWriteBatchTryArgs {
        index,
        buf,
        hs,
        tids,
        flags,
        payloads,
        lens,
        keys,
        has_keys,
        n,
    }: PendWriteBatchTryArgs,
) -> Result<u32, sift_host::SiftError> {
    let c = unsafe {
        pg::page_edit_begin(
            i64::from(buf),
            hs as u64,
            true,
            tids.cast_mut().cast(),
            flags.cast_mut().cast(),
            payloads.cast_mut().cast(),
            lens.cast_mut().cast(),
            keys.cast_mut().cast(),
            i64::from(n),
            has_keys,
            index.cast(),
        )
    }?;
    Ok(c as u32)
}
#[inline]
pub(crate) unsafe fn def_has_kinds(def: *const SiftColDef) -> bool {
    unsafe {
        let d = &*def;
        d.store != 5 && !d.path.is_null() && *d.path != 0 && d.lane == 0 && (d.flags & 0x0060) == 0
    }
}
#[inline]
pub(crate) unsafe fn col_tag_valid(v: *const SiftColValueC) -> bool {
    let vr = unsafe { &*v };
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
pub(crate) unsafe fn ref_fetch_try(
    r: *mut SiftCWbufReaderC,
    ord: *const *mut RefRowC,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rr = &mut *r;
        let index = rr.cur.index;
        let mut env = B3RefFetchEnvC { raw: [0; 12] };
        let oc = crate::pg_value!(pg::raw::fetch_begin(
            index.cast(),
            (&raw mut env).cast(),
            err
        ));
        let schema = oc as usize as *const SiftColSchema;
        let mut res = SiftStatus::Ok;
        for i in 0..(n.max(0) as usize) {
            let x = &mut **ord.add(i);
            let mut row = SiftColRowC::default();
            let fc;
            res = {
                let (status, value) = pg::raw::fetch_tuple(
                    (&raw mut env).cast(),
                    (&raw const x.tid).cast_mut().cast(),
                    u64::from(x.xmin),
                    (&raw mut row).cast(),
                    err,
                );
                fc = value;
                status
            };
            if res != SiftStatus::Ok {
                break;
            }
            let what = fc as i64 as c_int;
            if what != 0 {
                x.gone = what == 1;
                if x.gone {
                    let mut put_out = 0;
                    let _ = crate::guard::run_ffi(err, || {
                        sift_rs_wbuf_arena_put(SiftRsWbufArenaPutArgs {
                            index,
                            seg_gen: rr.entry.r#gen,
                            tid: &x.tid,
                            xmin: x.xmin,
                            vals: ptr::null(),
                            len: ARENA_GONE,
                            limit: usize::MAX,
                            out: &mut put_out,
                        })
                    });
                }
                continue;
            }
            x.off = rr.refpay.len as usize;
            let (mut jnull, mut enc_out) = (0u32, 0u32);
            res = crate::guard::run_ffi(err, || {
                sift_rs_wbuf_encode_row(&mut rr.refpay, &*schema, &row, &mut jnull, &mut enc_out)
            });
            if res != SiftStatus::Ok {
                break;
            }
            x.len = (rr.refpay.len as usize) - x.off;
            x.live = true;
            let mut put_out = 0;
            res = crate::guard::run_ffi(err, || {
                sift_rs_wbuf_arena_put(SiftRsWbufArenaPutArgs {
                    index,
                    seg_gen: rr.entry.r#gen,
                    tid: &x.tid,
                    xmin: x.xmin,
                    vals: rr.refpay.data.add(x.off).cast(),
                    len: x.len,
                    limit: usize::MAX,
                    out: &mut put_out,
                })
            });
            if res != SiftStatus::Ok {
                break;
            }
            res = pg::raw::fetch_reset((&raw mut env).cast(), err).0;
            if res != SiftStatus::Ok {
                break;
            }
        }
        let cst = pg::raw::fetch_end((&raw mut env).cast(), err).0;
        if res != SiftStatus::Ok { res } else { cst }
    }
}
pub(crate) unsafe fn ref_rebuild_gate_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::test_gate(err).0 }
}
pub(crate) use crate::leaf::arena_sort::*;
