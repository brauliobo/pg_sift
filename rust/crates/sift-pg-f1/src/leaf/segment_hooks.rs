use crate::abi::bm::{SIFT_PAGE_PAYLOAD, SiftSegHeaderDataC};
use crate::bm25::SiftSegEntry;
use crate::col::compress::{sift_colz_available, sift_colz_decompress};
use crate::core::SiftCUnitViewC;
use crate::core::unit_read::sift_rs_cunit_row_keys;
use crate::host::{
    sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_read_ranges, sift_sr_point,
    sift_sr_release, sift_sr_unlock,
};
use crate::lane::live::{
    CSiftLiveBridge, live_byte_kept_rs, live_byte_rs, live_clear_rs, live_start,
    seg_read_header_used_rs,
};
use crate::lane::live_repair::{sift_rs_f1_live_audit, sift_rs_f1_live_repair};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::*;
use crate::seg::core::SiftSrRangeC;
use crate::seg::{DictLookC, SiftColSegmentC, SiftLiveAuditC, SiftLiveUnitC};
use crate::store::abi::dir_read_segs_rs;
use crate::store::ops::{CSiftDirSnapshot, dir_read_rs};
use crate::table::col::dict::SiftCDictC;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
#[inline]
pub(crate) unsafe fn sift_r3_sr_point(seg: *mut SiftColSegmentC) {
    unsafe { sift_sr_point((&raw mut (*seg).sr).cast()) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_f1bm_colz_decompress(
    alg: u8,
    what: *const c_char,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    dlen: usize,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !sift_colz_available(c_int::from(alg)) {
            let name = if what.is_null() {
                "segment"
            } else {
                core::ffi::CStr::from_ptr(what)
                    .to_str()
                    .unwrap_or("segment")
            };
            let msg = format!("codec {alg} unavailable for {name}");
            let bytes = msg.as_bytes();
            let n = bytes.len().min(255);
            err.status = SiftStatus::ErrUnsupported as u32;
            err.msg_len = n as u32;
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), err.msg.as_mut_ptr(), n);
            err.msg[n] = 0;
            return SiftStatus::ErrUnsupported;
        }
        *ok_out = sift_colz_decompress(c_int::from(alg), src.cast(), slen, dst.cast(), dlen);
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_live_audit(
    seg: *mut SiftColSegmentC,
    units: *const SiftLiveUnitC,
    nunits: u32,
    a: *mut SiftLiveAuditC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f1_live_audit(
            (*seg).priv_ptr.cast(),
            opt_slice(units.cast(), nunits as usize),
            a.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_live_repair(
    seg: *mut SiftColSegmentC,
    units: *const SiftLiveUnitC,
    nunits: u32,
    a: *mut SiftLiveAuditC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f1_live_repair(
            (*seg).priv_ptr.cast(),
            opt_slice(units.cast(), nunits as usize),
            a.cast(),
        )
    }
}
pub(crate) unsafe fn sift_r3_live_corrupt_report(
    seg: *mut SiftColSegmentC,
    detail: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::damage_index(seg.cast(), detail.cast_mut().cast()) }
}
pub(crate) unsafe fn sift_r3_colk_zone_range(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    out: *mut u64,
) {
    unsafe {
        pg::zone_range(
            mn.cast_mut().cast(),
            mx.cast_mut().cast(),
            u64::from(n),
            lo,
            hi,
            out.cast(),
        )
    };
}
pub(crate) unsafe fn sift_r3_colk_zone_notnull(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
) {
    unsafe {
        pg::zone_notnull(
            nnull.cast_mut().cast(),
            nvals.cast_mut().cast(),
            u64::from(n),
            keep.cast(),
        )
    };
}
pub(crate) unsafe fn sift_r3_colk_zone_set(
    set: *const [u64; 4],
    n: u32,
    fold: *const u64,
    keep: *mut u64,
) {
    unsafe {
        pg::zone_set(
            set.cast_mut().cast(),
            u64::from(n),
            fold.cast_mut().cast(),
            keep.cast(),
        )
    };
}
pub(crate) fn sift_r3_make_stringinfo() -> Result<*mut StringInfoDataC, sift_host::SiftError> {
    let c = unsafe { pg::make_string_info() }?;
    Ok(c as *mut StringInfoDataC)
}
pub(crate) fn sift_r3_unit_cache_init() -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let c = unsafe { pg::unit_cache_create() }?;
    Ok(c as *mut HostMemCtx)
}
pub(crate) fn sift_r3_dead_cache_init() -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let c = unsafe { pg::dead_cache_create() }?;
    Ok(c as *mut HostMemCtx)
}
pub(crate) unsafe fn sift_r3_dead_entry_alloc(
    parent: *mut HostMemCtx,
    n: u32,
) -> Result<(*mut HostMemCtx, *mut u64), sift_host::SiftError> {
    // SAFETY: caller passes valid parent memory context.
    let (cx, buf) = unsafe { pg::dead_entry_create(parent.cast(), u64::from(n)) }?;
    Ok((cx as usize as *mut HostMemCtx, buf.cast()))
}
pub(crate) unsafe fn sift_r3_live_ndead(
    seg: *mut SiftColSegmentC,
) -> Result<u64, sift_host::SiftError> {
    let c = unsafe { pg::live_ndead(seg.cast()) }?;
    Ok(c)
}
#[inline]
pub(crate) fn sift_r3_work_mem_kb() -> u64 {
    unsafe { work_mem as u64 }
}
pub(crate) unsafe fn sift_r3_rel_locator(
    seg: *const SiftColSegmentC,
    db_out: &mut u32,
    rel_out: &mut u32,
) {
    let (db, c) = {
        let value = unsafe { pg::rd_locator(seg.cast_mut().cast()) };
        (value.0, value)
    };
    *db_out = db as u32;
    *rel_out = c.1 as u32;
}
#[inline]
pub(crate) unsafe fn sift_r3_dv_bits(seg: *const SiftColSegmentC, u: u32) -> *const u64 {
    unsafe { pg::unit(seg.cast_mut().cast(), u64::from(u)) as *const u64 }
}
#[inline]
pub(crate) unsafe fn sift_r3_dv_has_unit(seg: *const SiftColSegmentC, u: u32) -> bool {
    !unsafe { sift_r3_dv_bits(seg, u) }.is_null()
}
pub(crate) use crate::seg::core_exports::sift_rs_cseg_unit_view as sift_r3_cseg_unit_view;
pub(crate) unsafe fn sift_r3_cunit_row_keys(
    v: &SiftCUnitViewC,
    sb: u32,
    ords: *const u32,
    n: u32,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid unit view, ordinal slice, and output buffer.
    unsafe { sift_pg_base::host_result!(sift_rs_cunit_row_keys(v, sb, ords, n, out)) }
}
pub(crate) unsafe fn sift_r3_probe_check_heap(
    index: *mut HostRel,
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
            pg::relation_close(c.1.cast())?;
        }
        Ok((hatt, hrel, ok))
    }
}
pub(crate) unsafe fn sift_r3_probe_open_rel(
    hrel: u32,
) -> Result<(*mut HostRel, u32), sift_host::SiftError> {
    // SAFETY: opens heap relation `hrel`.
    let c = unsafe { pg::relation_get(u64::from(hrel), 0) }?;
    Ok((c.1.cast(), c.0 as u32))
}
pub(crate) use pg::relation_close as sift_r3_probe_close_rel;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_probe_read_key(
    rel: *mut HostRel,
    blk: u32,
    off: u16,
    att: i16,
    wide: bool,
    two: bool,
    key_out: *mut i64,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller passes valid relation and key output pointer.
    unsafe {
        let c = pg::read_buffer(
            rel.cast(),
            u64::from(off),
            u64::from(blk),
            i64::from(att),
            wide,
            two,
        )?;
        let ok = c.0 != 0;
        if ok {
            *key_out = c.1;
        }
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_r3_sr_get_copy(
    seg: *mut SiftColSegmentC,
    mut off: u64,
    len: usize,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid segment and writable destination buffer of `len` bytes.
    unsafe {
        let (mut p, mut rem) = (dst, len);
        let sr = (&raw mut (*seg).sr).cast();
        while rem > 0 {
            let n = rem.min(SIFT_PAGE_PAYLOAD * 8);
            let mut src = ptr::null();
            sift_pg_base::host_result!(sift_rs_r3_sr_get(sr, off, n, p.cast(), &mut src))?;
            if src != p.cast() {
                sift_pg_base::guard::copy_opt(src.cast::<u8>(), p, n);
            }
            p = p.add(n);
            off += n as u64;
            rem -= n;
        }
        sift_sr_unlock(sr);
        Ok(())
    }
}
pub(crate) unsafe fn sift_r3_sr_init(
    seg: *mut SiftColSegmentC,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid segment with initialized header.
    unsafe {
        let s = &mut *seg;
        let hdr = s.hdr;
        let exts = hdr.cast::<u8>().add(crate::abi::bm::SEG_HDR_EXTENTS_OFF);
        sift_pg_base::host_result!(sift_rs_r3_sr_init(
            (&raw mut s.sr).cast(),
            s.index,
            exts.cast(),
            (*hdr).nextents as i32,
            s.entry.seg_gen,
        ))
    }
}
pub(crate) unsafe fn sift_r3_sr_release(seg: *mut SiftColSegmentC) {
    // SAFETY: caller passes valid segment.
    unsafe { sift_sr_release((&raw mut (*seg).sr).cast()) };
}
pub(crate) unsafe fn sift_r3_sr_read_ranges(
    seg: *mut SiftColSegmentC,
    r: *const SiftSrRangeC,
    n: c_int,
) -> Result<u64, sift_host::SiftError> {
    // SAFETY: caller passes valid segment and `n` ranges.
    sift_pg_base::guard::host_out(0u64, |out, err| unsafe {
        sift_rs_r3_sr_read_ranges((&raw mut (*seg).sr).cast(), r.cast(), n, out, err)
    })
}
pub(crate) unsafe fn sift_r3_format_error(
    index: *mut HostRel,
    fmt: c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid index relation.
    unsafe { pg::segment_error(index.cast(), i64::from(fmt)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_seg_read_header_used(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
) -> Result<(*mut SiftSegHeaderDataC, u32), sift_host::SiftError> {
    let (mut h, mut u) = (ptr::null_mut(), 0u32);
    // SAFETY: caller passes valid index and entry pointers.
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            seg_read_header_used_rs(index, &*entry.cast(), &mut u, &mut h, err)
        })?;
    }
    Ok((h.cast(), u))
}
pub(crate) unsafe fn sift_r3_set_unit_view_fill(
    v: *mut SiftCUnitViewC,
    seg: *mut SiftColSegmentC,
    u: u32,
) {
    // SAFETY: caller passes valid unit view and segment pointers.
    unsafe { pg::fill_u(v.cast(), seg.cast(), u64::from(u)) };
}
pub(crate) unsafe fn sift_r3_live_byte_kept(
    seg: *mut SiftColSegmentC,
    byte_off: u32,
) -> Result<u8, sift_host::SiftError> {
    // SAFETY: caller passes valid segment with initialized `priv_ptr`.
    let mut out = 0u8;
    unsafe {
        let pv = &mut *(*seg).priv_ptr;
        let l = &*(pv.live.as_ptr().cast::<CSiftLiveBridge>());
        sift_pg_base::guard::call_host(|err| {
            live_byte_kept_rs(
                l,
                SIFT_LIVE_HDR_BYTES + u64::from(byte_off),
                &mut pv.live_pin,
                &mut out,
                err,
            )
        })?;
    }
    Ok(out)
}
pub(crate) unsafe fn sift_r3_live_dirty_scan(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    bits_out: *mut u64,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: caller passes valid segment and optional output bitset buffer.
    unsafe {
        let (mut buf, mut any) = (0i32, false);
        if !bits_out.is_null() {
            sift_pg_base::zero::zero_slice(bits_out, (n as usize).div_ceil(64));
        }
        let (sbdir, sb_lo, live) = {
            let s = &*seg;
            let pv = &*s.priv_ptr;
            (
                s.sbdir,
                (*s.hdr).sb_lo,
                *(pv.live.as_ptr().cast::<CSiftLiveBridge>()),
            )
        };
        let mut u = first;
        while u < first + n && (!bits_out.is_null() || !any) {
            let i = (*sbdir.add(u as usize)).id - sb_lo;
            let mut d = !sift_r3_dv_bits(seg, u).is_null();
            if !d {
                let mut byte = 0u8;
                let res = sift_pg_base::guard::call_host(|err| {
                    live_byte_rs(
                        &live,
                        SIFT_LIVE_HDR_BYTES + u64::from(i / 8),
                        &mut buf,
                        &mut byte,
                        err,
                    )
                });
                if let Err(e) = res {
                    if buf != 0 {
                        let _ = pg::unlock_release_buffer(i64::from(buf));
                    }
                    return Err(e);
                }
                d = ((byte >> (i % 8)) & 1) != 0;
            }
            if d {
                any = true;
                if !bits_out.is_null() {
                    *bits_out.add((u / 64) as usize) |= 1u64 << (u % 64);
                }
            }
            u += 1;
        }
        if buf != 0 {
            pg::unlock_release_buffer(i64::from(buf))?;
        }
        Ok(any)
    }
}
pub(crate) unsafe fn sift_r3_live_bits(
    seg: *mut SiftColSegmentC,
    rank_base: u64,
    nrows: u32,
    bits: *mut u64,
    nw: u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid segment and bitset buffer.
    unsafe {
        pg::live_bits(
            seg.cast(),
            rank_base,
            u64::from(nrows),
            bits.cast(),
            u64::from(nw),
        )
    }
}
pub(crate) fn sift_r3_dir_read(
    index: *mut HostRel,
    kind: c_int,
    keys: *const c_void,
) -> Result<*mut c_void, sift_host::SiftError> {
    let mut snap = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| match kind {
        0 => dir_read_rs(index, true, ptr::null(), &mut snap, err),
        1 => dir_read_segs_rs(index, &mut snap, err),
        _ => dir_read_rs(index, true, keys, &mut snap, err),
    })?;
    Ok(snap.cast())
}
pub(crate) unsafe fn sift_r3_dir_copy(
    snap: *const sift_abi::HostSnap,
) -> Result<*mut c_void, sift_host::SiftError> {
    // SAFETY: caller passes valid directory snapshot pointer.
    Ok(unsafe { pg::dir_copy(snap.cast_mut().cast()) }?.cast())
}
#[inline]
pub(crate) unsafe fn sift_r3_dir_segs(
    snap: *const CSiftDirSnapshot,
    nsegs_out: &mut c_int,
) -> *mut SiftSegEntry {
    unsafe {
        *nsegs_out = (*snap).nsegs;
        snap.cast_mut()
            .byte_add(core::mem::size_of::<CSiftDirSnapshot>())
            .cast()
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_dir_set_nsegs(snap: *mut CSiftDirSnapshot, nsegs: c_int) {
    unsafe { (*snap).nsegs = nsegs };
}
pub(crate) unsafe fn sift_r3_dict_cached(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*mut SiftCDictC, sift_host::SiftError> {
    let c = unsafe { pg::cseg_dict_cached(seg.cast(), i64::from(col)) }?;
    Ok(c as *mut SiftCDictC)
}
pub(crate) unsafe fn sift_r3_set_dict_look(l: *mut DictLookC, kind: c_int) {
    unsafe { pg::look(l.cast(), i64::from(kind)) };
}
pub(crate) unsafe fn sift_r3_set_lazy_view(
    l: *mut DictLookC,
    view: *mut crate::table::col::dict::SiftColDictC,
) {
    unsafe { pg::dict_count(view.cast(), l.cast()) };
}
pub(crate) unsafe fn sift_r3_call_freeze_cb(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    xmin: u32,
    cmin: u32,
) -> Result<bool, sift_host::SiftError> {
    let c =
        unsafe { pg::call_freeze_cb(fn_ptr.cast_mut(), arg, u64::from(xmin), u64::from(cmin)) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn sift_r3_call_dead_cb(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    key: u64,
) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::key_to_tid(key, fn_ptr.cast_mut(), arg) }?;
    Ok(c != 0)
}
pub(crate) unsafe fn sift_r3_call_found_cb(
    fn_ptr: *const c_void,
    u: u32,
    rows: *const u32,
    at: *const u64,
    nl: u32,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::call_found_cb(
            fn_ptr.cast_mut(),
            u64::from(u),
            rows.cast_mut().cast(),
            at.cast_mut().cast(),
            u64::from(nl),
            arg,
        )
    }
}
pub(crate) unsafe fn sift_r3_mark_dirty_clear(
    seg: *mut SiftColSegmentC,
    sbidx: u32,
    gone: *const u64,
    nd: c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller passes valid segment and `gone` word slice.
    unsafe {
        pg::seg_mark_dirty(seg.cast())?;
        let l = &*((*(*seg).priv_ptr).live.as_ptr().cast::<CSiftLiveBridge>());
        let bits = crate::guard::opt_slice(gone, nd.max(0) as usize);
        sift_pg_base::guard::call_host(|err| {
            live_clear_rs(
                l,
                SIFT_LIVE_HDR_BYTES + u64::from(sbidx / 8),
                1u8 << (sbidx % 8),
                live_start(l.nsb) * 8,
                bits,
                None,
                err,
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bulkdelete_stats_add(
    stats: *mut sift_abi::handles::IndexBulkDeleteResult,
    num_tuples: i64,
    removed: i64,
) {
    unsafe {
        let p = stats.cast::<u8>();
        let t_ptr = p.add(8).cast::<f64>();
        let r_ptr = p.add(16).cast::<f64>();
        ptr::write_unaligned(t_ptr, ptr::read_unaligned(t_ptr) + num_tuples as f64);
        ptr::write_unaligned(r_ptr, ptr::read_unaligned(r_ptr) + removed as f64);
    }
}
