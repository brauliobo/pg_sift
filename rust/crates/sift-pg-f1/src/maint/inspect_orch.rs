use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::col::pg_prim::sift_cpg_cstr_to_text;
use crate::common::{cstr_ptr_datum, host_out};
use crate::consts::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED, SIFT_SEG_TOMB};
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::SiftLiveAuditC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl, cseg_unit_impl};
use crate::seg::core_exports::cseg_live_rows;
use crate::seg::core_exports::sift_rs_cseg_live_rows;
use crate::seg::dict_exports::sift_rs_cseg_dict;
use crate::seg::maint_exports::sift_rs_cseg_reap_overflow;
use crate::seg::pagg::sift_rs_cseg_preagg_bytes;
use crate::seg::prune::sift_rs_cseg_preagg_units;
use crate::seg::vers_live::{sift_rs_cseg_live_audit, sift_rs_cseg_live_repair};
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftCDictC;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
const SIFT_COL_FORMAT_M1: u8 = 52;
fn cstr_datum(s: &str) -> Result<usize, SiftError> {
    host_out(0usize, |output, err| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast::<c_char>(), s.len() as i32, output, err)
    })
}
use crate::common::put_row;
/// C-ABI mirror of `SiftIndexStats` (`src/core/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftIndexStatsC {
    pub segments: i64,
    pub buffered_rows: i64,
    pub rows: i64,
    pub dead_rows: i64,
}
pub(crate) unsafe fn sift_rs_maint_stats_scan(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: &[SiftSegEntry],

    out: &mut SiftIndexStatsC,
) -> Result<(), SiftError> {
    unsafe {
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
                let seg = cseg_open_impl(index, e, mcxt)?;
                let mut live = 0u64;
                let r = sift_rs_cseg_live_rows(seg, &mut live);
                let cl = cseg_close_impl(seg);
                r?;
                cl?;
                out.segments += 1;
                out.rows += e.ndocs as i64;
                out.dead_rows += (e.ndocs.saturating_sub(live)) as i64;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                (sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np))?;
                out.buffered_rows += nr as i64;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_reap_overflow_scan(
    index: *mut HostRel,
    scx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    ord: *const c_int,
    n: c_int,
    dead_fn: *const c_void,
    dead_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        for k in 0..(n.max(0) as usize) {
            let idx = (*ord.add(k)) as usize;
            let e = &*segs.add(idx);
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg = cseg_open_impl(index, e, scx)?;
            let mut dummy = 0i64;
            let r = sift_rs_cseg_reap_overflow(seg, dead_fn, dead_arg, &mut dummy);
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            host_mcxt_reset(scx)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_repair_scan(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: &[SiftSegEntry],

    dry: bool,
    gate_cb: unsafe fn(gate: c_int),
    rsi: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            gate_cb(15);
            let seg = cseg_open_impl(index, e, mcxt)?;
            let mut a = SiftLiveAuditC::default();
            let r = if dry {
                sift_rs_cseg_live_audit(seg, &mut a)
            } else {
                sift_rs_cseg_live_repair(seg, &mut a)
            };
            let cl = cseg_close_impl(seg);
            r?;
            cl?;
            gate_cb(16);
            if a.pages_damaged == 0 && a.units_lost == 0 && a.ndead_header == a.cleared {
                continue;
            }
            put_row(
                rsi.cast(),
                [
                    e.seg_gen as usize,
                    a.pages_damaged as usize,
                    a.units_lost as usize,
                    a.ndead_header as usize,
                    a.cleared as usize,
                ],
                [false; 5],
            )?;
        }
        Ok(())
    }
}
pub(crate) struct SiftRsMaintIndexInfoScanArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(crate) index: *mut HostRel,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) segs: &'a0 [SiftSegEntry],
    pub(crate) plain_segs: *mut SiftSegEntry,
    pub(crate) nplain_out: *mut c_int,
    pub(crate) rows_out: &'a1 mut i64,
    pub(crate) bytes_out: &'a2 mut i64,
    pub(crate) units_out: &'a3 mut i64,
    pub(crate) pb_out: &'a4 mut i64,
    pub(crate) pu_out: &'a5 mut i64,
    pub(crate) nwbuf_out: &'a6 mut c_int,
}
pub(crate) unsafe fn sift_rs_maint_index_info_scan(
    SiftRsMaintIndexInfoScanArgs {
        index,
        mcxt,
        segs,
        plain_segs,
        nplain_out,
        rows_out,
        bytes_out,
        units_out,
        pb_out,
        pu_out,
        nwbuf_out,
    }: SiftRsMaintIndexInfoScanArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let (mut rows, mut bytes, mut units, mut pb, mut pu) = (0i64, 0i64, 0i64, 0i64, 0i64);
        let mut nwbuf: c_int = 0;
        let mut nplain: c_int = 0;
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = cseg_open_impl(index, e, mcxt)?;
                let (mut s_pb, mut s_pu) = (0u64, 0u32);
                let step = (|| -> Result<(), SiftError> {
                    (sift_rs_cseg_preagg_bytes(seg, &mut s_pb))?;
                    sift_rs_cseg_preagg_units(seg, &mut s_pu)
                })();
                let nsb = (*seg).nsb;
                let cl = cseg_close_impl(seg);
                step?;
                cl?;
                if (e.flags & SIFT_SEG_SCOPE) == 0 {
                    rows += e.ndocs as i64;
                }
                bytes += e.bytes as i64;
                pb += s_pb as i64;
                pu += i64::from(s_pu);
                let keyed = (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED;
                if keyed {
                    units += i64::from(nsb);
                } else {
                    *plain_segs.add(nplain as usize) = *e;
                    nplain += 1;
                }
            } else if e.kind != SIFT_SEG_TOMB {
                nwbuf += 1;
            }
        }
        *nplain_out = nplain;
        *rows_out = rows;
        *bytes_out = bytes;
        *units_out = units;
        *pb_out = pb;
        *pu_out = pu;
        *nwbuf_out = nwbuf;
        Ok(())
    }
}
pub(crate) struct SiftRsMaintLeavesScanArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) sc: *const SiftColSchema,
    pub(crate) segs: &'a0 [SiftSegEntry],
    pub(crate) unit_tally_cb: unsafe fn(
        rec: *const u8,
        len: u32,
        sc: *const SiftColSchema,
        ch: *mut i64,
        by: *mut i64,
        ok_out: *mut bool,
    ),
    pub(crate) ch: *mut i64,
    pub(crate) by: *mut i64,
    pub(crate) dn: *mut i64,
    pub(crate) db: *mut i64,
}
pub(crate) unsafe fn sift_rs_maint_leaves_scan(
    SiftRsMaintLeavesScanArgs {
        index,
        mcxt,
        sc,
        segs,
        unit_tally_cb,
        ch,
        by,
        dn,
        db,
    }: SiftRsMaintLeavesScanArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = (*sc).ncols.max(0) as usize;
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            crate::seg::with_open_seg(index, e, mcxt, |seg| {
                let nsb = (*seg).nsb;
                for u in 0..nsb {
                    let mut len = 0u32;
                    let rec = cseg_unit_impl(seg, u, &mut len)?;
                    let mut ok = false;
                    unit_tally_cb(rec, len, sc, ch, by, &mut ok);
                    if !ok {
                        return Err(SiftError::corrupt_index(format!(
                            "Unit {u} of segment {} does not parse.",
                            e.seg_gen
                        )));
                    }
                }
                for c in 0..ncols {
                    let d: *mut SiftCDictC = host_out(ptr::null_mut(), |output, err| {
                        sift_rs_cseg_dict(seg, c as i32, output, err)
                    })?;
                    if !d.is_null() {
                        let dr = &*d;
                        *dn.add(c) += i64::from(dr.n);
                        *db.add(c) += (dr.nbytes as i64) + i64::from(dr.n + 1) * 4;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_buf_rows(
    index: *mut HostRel,
    segs: &[SiftSegEntry],

    buf_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut buf = 0u64;
        for e in segs {
            if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                (sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np))?;
                buf += nr;
            }
        }
        *buf_out = buf;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_segments_sql(
    rsi: *mut c_void,
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: &[SiftSegEntry],

    tomb_entries: i64,
) -> Result<(), SiftError> {
    unsafe {
        for e in segs {
            let mut v = [0usize; 12];
            let mut nl = [false; 12];
            v[0] = e.seg_gen as usize;
            let kind_s = match e.kind {
                SIFT_SEG_IMMUTABLE => "immutable",
                SIFT_SEG_TOMB => "tombstones",
                SIFT_SEG_WBUF_OPEN => "buffer",
                _ => "sealed buffer",
            };
            v[1] = cstr_datum(kind_s)?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = cseg_open_impl(index, e, mcxt)?;
                let (mut live, mut pb) = (0u64, 0u64);
                let step = (|| -> Result<(), SiftError> {
                    live = cseg_live_rows(seg)?;
                    sift_rs_cseg_preagg_bytes(seg, &mut pb)
                })();
                let (nsb, nextents) = ((*seg).nsb, (*(*seg).hdr).nextents);
                let cl = cseg_close_impl(seg);
                step?;
                cl?;
                v[2] = e.ndocs as usize;
                v[3] = e.bytes as usize;
                v[4] = e.sb_lo as usize;
                v[5] = e.sb_hi as usize;
                v[6] = nsb as usize;
                v[7] = usize::from((e.flags & SIFT_SEG_DIRTY) != 0);
                v[8] = e.ndocs.saturating_sub(live) as usize;
                v[9] = nextents as usize;
                v[10] = usize::from(e.format);
                v[11] = pb as usize;
            } else if e.kind == SIFT_SEG_TOMB {
                v[2] = tomb_entries as usize;
                for k in [3, 4, 5, 6, 7, 8, 9, 11] {
                    nl[k] = true;
                }
                v[10] = usize::from(e.format);
                nl[10] = e.format < SIFT_COL_FORMAT_M1;
            } else {
                let (mut nr, mut np) = (0u64, 0u64);
                (sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np))?;
                v[2] = nr as usize;
                v[3] = (np * (BLCKSZ as u64)) as usize;
                for k in [4, 5, 6, 7, 8, 9, 11] {
                    nl[k] = true;
                }
                v[10] = usize::from(e.format);
                nl[10] = e.format < SIFT_COL_FORMAT_M1;
            }
            put_row(rsi.cast(), v, nl)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_leaves_emit(
    rsi: *mut c_void,
    sc: *const SiftColSchema,
    paths: *const *const c_char,
    types: *const *const c_char,
    ch: *const i64,
    by: *const i64,
    db: *const i64,
) -> Result<(), SiftError> {
    unsafe {
        let ncols = (*sc).ncols.max(0) as usize;
        for c in 0..ncols {
            let def = &*(*sc).cols.add(c);
            let mut v = [0usize; 11];
            v[0] = c;
            v[1] = cstr_ptr_datum(*paths.add(c))?;
            v[2] = cstr_datum(if def.kind == SIFT_COLK_GROUP {
                "group"
            } else {
                "scalar"
            })?;
            v[3] = cstr_ptr_datum(*types.add(c))?;
            for e in 0..5 {
                v[4 + e] = (*ch.add(c * 5 + e)) as usize;
            }
            v[9] = (*by.add(c)) as usize;
            v[10] = (*db.add(c)) as usize;
            put_row(rsi.cast(), v, [false; 11])?;
        }
        Ok(())
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ExtRowC {
    pub what: *const c_char,
    pub seg_gen: u64,
    pub start: u32,
    pub _pad0: u32,
    pub nblocks: u64,
    pub pending: bool,
    pub _pad1: [u8; 7],
}
pub(crate) unsafe fn sift_rs_maint_extents_emit(
    rsi: *mut c_void,
    rows: *mut ExtRowC,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        if nu > 0 {
            let slice = core::slice::from_raw_parts_mut(rows, nu);
            sift_host::sort::sort_by_key(&mut slice[..], |r| r.start);
            for r in slice.iter() {
                let what_s = CStr::from_ptr(r.what).to_bytes();
                let is_free = what_s == b"free extent";
                let wd = cstr_ptr_datum(r.what)?;
                put_row(
                    rsi.cast(),
                    [
                        wd,
                        r.seg_gen as usize,
                        r.start as usize,
                        r.nblocks as usize,
                        usize::from(r.pending),
                    ],
                    [false, r.seg_gen == 0, false, false, !is_free],
                )?;
            }
        }
        Ok(())
    }
}
