use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::bm25::consts::{SIFT_SEG_DIRTY, SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED};
use crate::c::sift_host_check_interrupts;
use crate::col::pg_prim::sift_cpg_cstr_to_text;
use crate::common::{cstr_ptr_datum, host_out, put_row};
use crate::consts::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_KEYED, SIFT_SEG_TOMB};
use crate::leaf::pg;
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::core::cseg_unit;
use crate::seg::core_exports::live_rows;
use crate::seg::dict::cseg_dict;
use crate::seg::maint_exports::reap_overflow;
use crate::seg::pagg::pagg_bytes;
use crate::seg::prune::preagg_units;
use crate::seg::vers_live::{live_audit, live_repair};
use crate::seg::with_open_seg;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftCDictC;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::ReturnSetInfo;
const SIFT_COL_FORMAT_M1: u8 = 52;
fn cstr_datum(s: &str) -> Result<usize, SiftError> {
    host_out(0usize, |output, err| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast::<c_char>(), s.len() as i32, output, err)
    })
}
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
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
    out: &mut SiftIndexStatsC,
) -> Result<(), SiftError> {
    let (index, mcxt) = (index.as_ptr(), mcxt.as_ptr());
    unsafe {
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
                let mut live = 0u64;
                with_open_seg(
                    {
                        let _h: *const sift_abi::HostRel = index;
                        _h.as_ref()
                    },
                    e,
                    sift_pg_base::pg::context(mcxt),
                    |seg| {
                        live = live_rows(seg)?;
                        Ok(())
                    },
                )?;
                out.segments += 1;
                out.rows += e.ndocs as i64;
                out.dead_rows += (e.ndocs.saturating_sub(live)) as i64;
            } else if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                sift_rs_cwbuf_summary(index, ptr::from_ref(e).cast(), &mut nr, &mut np)?;
                out.buffered_rows += nr as i64;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_reap_overflow_scan(
    index: &HostRel,
    scx: &HostMemCtx,
    segs: *const SiftSegEntry,
    ord: *const c_int,
    n: c_int,
    dead_fn: *const c_void,
    dead_arg: *mut c_void,
) -> Result<(), SiftError> {
    let (index, scx) = (index.as_ptr(), scx.as_ptr());
    unsafe {
        let ord_sl = opt_slice(ord, n.max(0) as usize);
        let max_idx = ord_sl.iter().copied().max().unwrap_or(-1);
        let segs_sl = if max_idx >= 0 { opt_slice(segs, max_idx as usize + 1) } else { &[] };
        for &idx in ord_sl {
            let e = &segs_sl[idx as usize];
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            with_open_seg(
                {
                    let _h: *const sift_abi::HostRel = index;
                    _h.as_ref()
                },
                e,
                sift_pg_base::pg::context(scx),
                |seg| {
                    let _ = reap_overflow(seg, dead_fn, dead_arg)?;
                    Ok(())
                },
            )?;
            host_mcxt_reset(scx)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_repair_scan(
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
    dry: bool,
    rsi: PgRef<'_, ReturnSetInfo>,
) -> Result<(), SiftError> {
    let (index, mcxt) = (index.as_ptr(), mcxt.as_ptr());
    unsafe {
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            host_result!(sift_host_check_interrupts())?;
            pg::run(|eb| pg::raw::repair_gate(15, eb))?;
            let mut a = None;
            with_open_seg(
                {
                    let _h: *const sift_abi::HostRel = index;
                    _h.as_ref()
                },
                e,
                sift_pg_base::pg::context(mcxt),
                |seg| {
                    a = Some(if dry { live_audit(seg)? } else { live_repair(seg)? });
                    Ok(())
                },
            )?;
            pg::run(|eb| pg::raw::repair_gate(16, eb))?;
            let Some(a) = a else {
                continue;
            };
            if a.pages_damaged == 0 && a.units_lost == 0 && a.ndead_header == a.cleared {
                continue;
            }
            put_row(
                rsi.as_ptr(),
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_index_info_scan(
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
    plain_sl: &mut [SiftSegEntry],
    nplain_out: &mut c_int,
    rows_out: &mut i64,
    bytes_out: &mut i64,
    units_out: &mut i64,
    pb_out: &mut i64,
    pu_out: &mut i64,
    nwbuf_out: &mut c_int,
) -> Result<(), SiftError> {
    let (index, mcxt) = (index.as_ptr(), mcxt.as_ptr());
    unsafe {
        let (mut rows, mut bytes, mut units, mut pb, mut pu) = (0i64, 0i64, 0i64, 0i64, 0i64);
        let (mut nwbuf, mut nplain): (c_int, c_int) = (0, 0);
        for e in segs {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let (mut s_pb, mut s_pu, mut nsb) = (0u64, 0u32, 0u32);
                with_open_seg(
                    {
                        let _h: *const sift_abi::HostRel = index;
                        _h.as_ref()
                    },
                    e,
                    sift_pg_base::pg::context(mcxt),
                    |seg| {
                        nsb = seg.nsb;
                        s_pb = pagg_bytes(seg)?.rest;
                        s_pu = preagg_units(seg)?;
                        Ok(())
                    },
                )?;
                if (e.flags & SIFT_SEG_SCOPE) == 0 {
                    rows += e.ndocs as i64;
                }
                bytes += e.bytes as i64;
                pb += s_pb as i64;
                pu += i64::from(s_pu);
                if (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED {
                    units += i64::from(nsb);
                } else {
                    plain_sl[nplain as usize] = *e;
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_maint_leaves_scan(
    index: &HostRel,
    mcxt: &HostMemCtx,
    sc: &SiftColSchema,
    segs: &[SiftSegEntry],
    ch: &mut [i64],
    by: &mut [i64],
    dn_sl: &mut [i64],
    db_sl: &mut [i64],
) -> Result<(), SiftError> {
    let (index, mcxt) = (index.as_ptr(), mcxt.as_ptr());
    unsafe {
        let ncols = sc.ncols();
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            with_open_seg(
                {
                    let _h: *const sift_abi::HostRel = index;
                    _h.as_ref()
                },
                e,
                sift_pg_base::pg::context(mcxt),
                |seg| {
                    for u in 0..seg.nsb {
                        let record = cseg_unit(seg, u)?;
                        let (rec, len) = record.address();
                        if !crate::maint::ops::sift_cpg_mnt_leaves_unit_cb(opt_slice(rec, len as usize), sc, ch, by) {
                            return Err(SiftError::corrupt_index(format!(
                                "Unit {u} of segment {} does not parse.",
                                e.seg_gen
                            )));
                        }
                    }
                    for c in 0..ncols {
                        let d: *mut SiftCDictC = cseg_dict(seg, c as i32)?;
                        if let Some(dr) = d.as_ref() {
                            dn_sl[c] += i64::from(dr.n);
                            db_sl[c] += (dr.nbytes as i64) + i64::from(dr.n + 1) * 4;
                        }
                    }
                    Ok(())
                },
            )?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_buf_rows(
    index: &HostRel,
    segs: &[SiftSegEntry],
    buf_out: &mut u64,
) -> Result<(), SiftError> {
    let index = index.as_ptr();
    unsafe {
        let mut buf = 0u64;
        for e in segs {
            if e.kind == SIFT_SEG_WBUF_OPEN || e.kind == SIFT_SEG_WBUF_SEALED {
                let (mut nr, mut np) = (0u64, 0u64);
                sift_rs_cwbuf_summary(index, ptr::from_ref(e).cast(), &mut nr, &mut np)?;
                buf += nr;
            }
        }
        *buf_out = buf;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_segments_sql(
    rsi: PgRef<'_, ReturnSetInfo>,
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
    tomb_entries: i64,
) -> Result<(), SiftError> {
    let (index, mcxt) = (index.as_ptr(), mcxt.as_ptr());
    unsafe {
        for e in segs {
            let (mut v, mut nl) = ([0usize; 12], [false; 12]);
            v[0] = e.seg_gen as usize;
            v[1] = cstr_datum(match e.kind {
                SIFT_SEG_IMMUTABLE => "immutable",
                SIFT_SEG_TOMB => "tombstones",
                SIFT_SEG_WBUF_OPEN => "buffer",
                _ => "sealed buffer",
            })?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                let (mut live, mut pb, mut nsb, mut nextents) = (0u64, 0u64, 0u32, 0u32);
                with_open_seg(
                    {
                        let _h: *const sift_abi::HostRel = index;
                        _h.as_ref()
                    },
                    e,
                    sift_pg_base::pg::context(mcxt),
                    |seg| {
                        nsb = seg.nsb;
                        nextents = (&*seg.hdr).nextents;
                        live = live_rows(seg)?;
                        pb = pagg_bytes(seg)?.rest;
                        Ok(())
                    },
                )?;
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
                sift_rs_cwbuf_summary(index, ptr::from_ref(e).cast(), &mut nr, &mut np)?;
                v[2] = nr as usize;
                v[3] = (np * (BLCKSZ as u64)) as usize;
                for k in [4, 5, 6, 7, 8, 9, 11] {
                    nl[k] = true;
                }
                v[10] = usize::from(e.format);
                nl[10] = e.format < SIFT_COL_FORMAT_M1;
            }
            put_row(rsi.as_ptr(), v, nl)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_maint_leaves_emit(
    rsi: PgRef<'_, ReturnSetInfo>,
    sc_r: &SiftColSchema,
    paths_sl: &[*const c_char],
    types_sl: &[*const c_char],
    ch_sl: &[i64],
    by_sl: &[i64],
    db_sl: &[i64],
) -> Result<(), SiftError> {
    unsafe {
        let defs = sc_r.cols();
        for (c, def) in defs.iter().enumerate() {
            let mut v = [0usize; 11];
            v[0] = c;
            v[1] = cstr_ptr_datum(paths_sl[c])?;
            v[2] = cstr_datum(if def.kind == SIFT_COLK_GROUP { "group" } else { "scalar" })?;
            v[3] = cstr_ptr_datum(types_sl[c])?;
            for e in 0..5 {
                v[4 + e] = ch_sl[c * 5 + e] as usize;
            }
            v[9] = by_sl[c] as usize;
            v[10] = db_sl[c] as usize;
            put_row(rsi.as_ptr(), v, [false; 11])?;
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
    rsi: PgRef<'_, ReturnSetInfo>,
    slice: &mut [ExtRowC],
) -> Result<(), SiftError> {
    unsafe {
        if !slice.is_empty() {
            sift_host::sort::sort_by_key(&mut slice[..], |r| r.start);
            for r in slice.iter() {
                let is_free = sift_pg_base::cstr::cstr_bytes(r.what) == b"free extent";
                let wd = cstr_ptr_datum(r.what)?;
                put_row(
                    rsi.as_ptr(),
                    [wd, r.seg_gen as usize, r.start as usize, r.nblocks as usize, usize::from(r.pending)],
                    [false, r.seg_gen == 0, false, false, !is_free],
                )?;
            }
        }
        Ok(())
    }
}
