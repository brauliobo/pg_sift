//! SQL test harnesses for `format`, `vis`, `zone`, `tid_offsets`, and `point_dir`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::{ptr, slice};

use sift_abi::SiftErrBuf;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_wire::caps::{SIFT_F24_PLANNER_COST_SYNOPSIS, SIFT_KNOWN_COMPAT_MASK};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2::manifest::core_ext_vis::{sift_rs_vis_f2_granule_filter, sift_rs_vis_f2_part};
use crate::f2::storage::abi::base::{
    CColDef, CPartDesc, CVariantExcSummary, SEC_TID_INDEX, SEC_VARIANT_EXC, SIFT_GDESC_SINGLE_XACT,
    pg_free,
};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_dv_granule, sift_r3_dv_mask64, sift_r3_dv_read_stream,
};
use crate::f2::storage::root::pg_prims::sift_f2_pg_mf_commit_update_try;
use crate::f2::storage::test_sql::common::{
    col_meta_read, dir_rows_vec, find_gen_rs, find_parts_rs, for_each_part_rs,
    open_idx_share_nolock, part_granule_dir_rs, part_open_desc_rs, part_open_rs, part_read_sec_rs,
    part_read_tids_rs, part_section_rs,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, F2tCall, LOCK_ACCESS_SHARE, LOCK_NO, LOCK_ROW_EXCL, REL_CLOSE_TABLE,
    REL_OPEN_PG_TABLE, RelGuard, SqlRet, TEST_SHARE_UPDATE_EXCLUSIVE_LOCK, arg_bool, arg_i32,
    arg_i64, arg_oid, check_st, d_bool, d_i32, d_i64, datum_record, err_msg, err_param, host_call,
    pg_xact_ctx, srf_begin, srf_put,
};
use crate::host::sift_meta_memo_inval;
use crate::host::{sift_rs_vis_begin, sift_vis_end};

const F2T_PART_DESC_F21_FORMAT21: u32 = 1 << 8;
const F2T_EXC_CLS_VALID: u16 = 1 << 15;
use crate::f2::storage::abi::consts::{F2T_DV_MASK_WORDS, F2T_SOURCE_PAGE_PARTS};

#[repr(C)]
pub(crate) struct CF2tSourcePage {
    pub first: u32,
    pub n: u32,
    pub parts: [CSiftPartDesc; F2T_SOURCE_PAGE_PARTS],
}

#[repr(C)]
struct CF2tTidIndexEntry {
    tid_min: u64,
    tid_max: u64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CF2tColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub _pad: [u8; 2],
    pub cols: *const CColDef,
}

#[repr(C)]
struct CF2tMetaCommonHead {
    _magic: u32,
    _format_major: u16,
    _format_minor: u16,
    _am_kind: u16,
    struct_size: u16,
    _crc32c: u32,
    compat_flags: u64,
    ro_compat_flags: u64,
}

/* ---- format ---- */

pub fn sql_source_pages(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let mut sr = F2tCall::default().with_ptrs([rel.raw()]);
    host_call(61, &mut sr)?;
    let sr_ptr = sr.p[1];

    let res = (|| -> Result<(i32, i32, i32), SiftError> {
        let (entry, expected) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
        let mut sc = F2tCall::default().with_ptrs([(&raw const entry).cast_mut().cast()]);
        host_call(64, &mut sc)?;
        let cur = sc.p[1];

        let mut count = 0usize;
        let mut pages = 0i32;
        let mut depth;
        // SAFETY: `CF2tSourcePage` is a C POD struct.
        let mut page: CF2tSourcePage = unsafe { zeroed() };
        loop {
            let mut nc = F2tCall::default().with_ptrs([
                rel.raw(),
                (&raw const entry).cast_mut().cast(),
                cur,
                (&raw mut page).cast(),
            ]);
            host_call(65, &mut nc)?;
            depth = nc.i[0] as i32;
            if !nc.b[0] {
                break;
            }
            let pn = page.n as usize;
            if page.first as usize != count
                || pn == 0
                || pn > F2T_SOURCE_PAGE_PARTS
                || count + pn > expected.len()
            {
                return Err(err_msg("match the captured part list"));
            }
            // SAFETY: compare raw bytes of `pn` `CSiftPartDesc` entries.
            let eq = unsafe {
                let a = slice::from_raw_parts(
                    expected[count..].as_ptr().cast::<u8>(),
                    pn * size_of::<CSiftPartDesc>(),
                );
                let b = slice::from_raw_parts(
                    page.parts.as_ptr().cast::<u8>(),
                    pn * size_of::<CSiftPartDesc>(),
                );
                a == b
            };
            if !eq {
                return Err(err_msg("match the captured part list"));
            }
            count += pn;
            pages += 1;
        }
        if count != expected.len() {
            return Err(err_msg("read all live descriptors"));
        }
        Ok((count as i32, pages, depth))
    })();

    let mut end_c = F2tCall::default().with_ptrs([sr_ptr]);
    let _ = host_call(62, &mut end_c);
    let (count, pages, depth) = res?;
    let v = [d_i32(count), d_i32(pages), d_i32(depth)];
    let n = [false; 3];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &n)?))
}

pub fn sql_upgrade_format(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(
        fcinfo,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
    )?;
    let target_minor = arg_i32(fcinfo, 1)?;
    let add_flags = arg_i64(fcinfo, 2)? as u64;
    if !(0..=i32::from(u16::MAX)).contains(&target_minor) {
        return Err(err_param(format!(
            "sift: invalid target_minor {target_minor}"
        )));
    }
    let mut c = F2tCall::default()
        .with_ptrs([rel.raw()])
        .with_i([i64::from(target_minor)])
        .with_u([add_flags]);
    host_call(42, &mut c)?;
    let m = col_meta_read(rel.raw())?;
    SqlRet::text(&format!(
        "{}.{}",
        m.common.format_major, m.common.format_minor
    ))
}

pub fn sql_meta_caps(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let m = col_meta_read(rel.raw())?;
    drop(rel);
    let v = [
        d_i32(i32::from(m.common.format_major)),
        d_i32(i32::from(m.common.format_minor)),
        d_i64(m.common.compat_flags as i64),
        d_i64(m.common.ro_compat_flags as i64),
    ];
    let n = [false; 4];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &n)?))
}

pub fn sql_unallocated_compat_bit(_fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let free_bits = !SIFT_KNOWN_COMPAT_MASK;
    Ok(SqlRet::i64((free_bits & free_bits.wrapping_neg()) as i64))
}

pub fn sql_part_versions(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.raw(), |e, d| {
        let p = part_open_desc_rs(rel.raw(), d, e.part_id as u32)?;
        // SAFETY: `p` is a valid opened `CSiftPart`.
        let (ver, f21) = unsafe { ((*p).hdr.version, (*p).hdr.fmt21_flags) };
        let v = [
            d_i64(d.part_gen as i64),
            d_i32(i32::from(ver)),
            d_i32(f21 as i32),
            d_bool((d.section_flags & F2T_PART_DESC_F21_FORMAT21) != 0),
        ];
        srf_put(rsi, &v, &[false; 4])
    })?;
    Ok(SqlRet::Void)
}

pub fn sql_f23_section_known(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let tag = arg_i32(fcinfo, 0)?;
    if !(0..=i32::from(u16::MAX)).contains(&tag) {
        return Ok(SqlRet::bool(false));
    }
    Ok(SqlRet::bool(SiftSectionTag::from_u16(tag as u16).is_some()))
}

pub fn sql_f23_part_meta(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.raw(), |e, d| {
        let p = part_open_desc_rs(rel.raw(), d, e.part_id as u32)?;
        // SAFETY: `p` is a valid opened `CSiftPart`.
        let ver = unsafe { (*p).hdr.version };
        let mut nex = 0i32;
        let mut nvalid = 0i32;
        if let Some((ptr, len)) = part_read_sec_rs(rel.raw(), p, SEC_VARIANT_EXC)? {
            let cnt = (len as usize) / size_of::<CVariantExcSummary>();
            nex = cnt as i32;
            if cnt > 0 {
                // SAFETY: `ptr` holds `cnt` valid `CVariantExcSummary` entries.
                let exs = unsafe { slice::from_raw_parts(ptr.cast::<CVariantExcSummary>(), cnt) };
                for ex in exs {
                    if (ex.class_flags & F2T_EXC_CLS_VALID) != 0 {
                        nvalid += 1;
                    }
                }
            }
            // SAFETY: `ptr` was allocated by `sift_part_read_section`.
            unsafe { pg_free(ptr.cast()) };
        }
        let v = [
            d_i64(d.part_gen as i64),
            d_i32(i32::from(ver)),
            d_i32(d.section_flags as i32),
            d_i64(d.variant_exact_mask as i64),
            d_i64(d.dv_nrows as i64),
            d_i64(d.dv_time_min),
            d_i64(d.dv_time_max),
            d_i32(nvalid),
            d_i32(nex),
        ];
        srf_put(rsi, &v, &[false; 9])
    })?;
    Ok(SqlRet::Void)
}

fn meta_flags_edit(
    rel: *mut c_void,
    compat_or: u64,
    compat_clear: u64,
    ro_or: u64,
    ro_clear: u64,
) -> Result<(), SiftError> {
    let pin = BufPin::read(rel, 2, 0, BUF_LOCK_EXCL)?;
    let mut xc = F2tCall::default()
        .with_ptrs([rel])
        .with_i([0, pin.into_buf()]);
    host_call(24, &mut xc)?;
    // SAFETY: `xc.p[3]` points to the WAL-registered `SiftMetaCommon` on block 0.
    let struct_size = unsafe {
        let hdr = &mut *xc.p[3].cast::<CF2tMetaCommonHead>();
        hdr.compat_flags = (hdr.compat_flags | compat_or) & !compat_clear;
        hdr.ro_compat_flags = (hdr.ro_compat_flags | ro_or) & !ro_clear;
        u64::from(hdr.struct_size)
    };
    xc.i[0] = 1;
    xc.b[1] = true;
    xc.u[0] = struct_size;
    host_call(24, &mut xc)?;
    // SAFETY: `sift_meta_memo_inval` is non-throwing Rust.
    unsafe { sift_meta_memo_inval(rel) };
    Ok(())
}

pub fn sql_set_meta_flags(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(
        fcinfo,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
    )?;
    meta_flags_edit(
        rel.raw(),
        arg_i64(fcinfo, 1)? as u64,
        0,
        arg_i64(fcinfo, 2)? as u64,
        0,
    )?;
    Ok(SqlRet::Void)
}

pub fn sql_clear_meta_flags(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(
        fcinfo,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
    )?;
    meta_flags_edit(
        rel.raw(),
        0,
        arg_i64(fcinfo, 1)? as u64,
        0,
        arg_i64(fcinfo, 2)? as u64,
    )?;
    Ok(SqlRet::Void)
}

pub fn sql_corrupt_cost_synopsis(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(
        fcinfo,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
        TEST_SHARE_UPDATE_EXCLUSIVE_LOCK,
    )?;
    let off = arg_i32(fcinfo, 1)?;
    let pin = BufPin::read(rel.raw(), 2, 0, BUF_LOCK_EXCL)?;
    let mut xc = F2tCall::default()
        .with_ptrs([rel.raw()])
        .with_i([0, pin.into_buf()]);
    host_call(24, &mut xc)?;
    let base_end = xc.u[0] as usize;
    // SAFETY: `xc.p[3]` points to the WAL-registered block-0 metapage payload.
    let (done, seal_sz) = unsafe {
        let hdr = &*xc.p[3].cast::<CF2tMetaCommonHead>();
        let ss = hdr.struct_size as usize;
        if (hdr.compat_flags & SIFT_F24_PLANNER_COST_SYNOPSIS) != 0
            && off >= 0
            && base_end + (off as usize) < ss
        {
            let b = xc.p[3].cast::<u8>().add(base_end + off as usize);
            *b ^= 0xFF;
            (true, Some(ss as u64))
        } else {
            (false, None)
        }
    };
    xc.i[0] = 1;
    xc.b[1] = seal_sz.is_some();
    xc.u[0] = seal_sz.unwrap_or(0);
    host_call(24, &mut xc)?;
    // SAFETY: `sift_meta_memo_inval` is non-throwing Rust.
    unsafe { sift_meta_memo_inval(rel.raw()) };
    Ok(SqlRet::bool(done))
}

/* ---- vis ---- */

pub fn sql_f2_seal(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let mut d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let mut sc = F2tCall::default();
    sc.p[0] = rel.raw();
    sc.u[0] = entry.part_id;
    sc.p[1] = (&raw mut d).cast();
    host_call(99, &mut sc)?;
    let sealed = sc.b[0];
    if sealed {
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2_pg_mf_commit_update_try` uses `SIFT_HOST_TRY`.
        let st2 = unsafe {
            sift_f2_pg_mf_commit_update_try(
                rel.raw(),
                entry.part_id,
                entry.key_lo.as_ptr(),
                (&raw const d).cast::<CPartDesc>(),
                ptr::null(),
                1,
                ptr::null(),
                0,
                &mut eb2,
            )
        };
        check_st(st2, &eb2)?;
    }
    let v = [d_bool(sealed), d_i32(i32::from(d.flags))];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 2])?))
}

pub fn sql_f2_part_xids(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (_, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let v = [d_i64(d.min_xid as i64), d_i64(d.max_xid as i64)];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 2])?))
}

pub fn sql_f2_vers(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let part = part_open_rs(rel.raw(), d.header_blk, d.part_gen, entry.part_id as u32)?;
    let dir = part_granule_dir_rs(rel.raw(), part)?;
    let vs = part_section_rs(part, SiftSectionTag::SecVers as u16);
    // SAFETY: `part` is valid and `dir` has `ngranules` entries.
    let ng = unsafe { (*part).hdr.ngranules as usize };
    let mut single = 0i32;
    if ng > 0 && !dir.is_null() {
        // SAFETY: `dir` has `ng` valid `CGranuleDesc` entries.
        let ds = unsafe { slice::from_raw_parts(dir, ng) };
        for g in ds {
            if (g.flags & SIFT_GDESC_SINGLE_XACT) != 0 {
                single += 1;
            }
        }
    }
    let v = [
        d_i32(ng as i32),
        d_i32(single),
        d_i64(vs.map_or(0, |s| s.len as i64)),
    ];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 3])?))
}

pub fn sql_f2_vis_count(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let heap = RelGuard::open(
        arg_oid(fcinfo, 1)?,
        LOCK_ACCESS_SHARE,
        REL_OPEN_PG_TABLE,
        REL_CLOSE_TABLE,
        LOCK_NO,
    )?;
    let stale = arg_bool(fcinfo, 2)?;
    let snap = pg_xact_ctx(8)?.snap;
    let (mr_ver, entries) = crate::f2::storage::test_sql::common::read_all_partitions(rel.raw())?;

    let mut vc = F2tCall::default().with_ptrs([rel.raw()]);
    vc.u[0] = if stale {
        mr_ver.wrapping_sub(1)
    } else {
        mr_ver
    };
    host_call(106, &mut vc)?;
    let guard_ptr = vc.p[1];
    let vis_ptr = vc.p[2];
    let heap_pages_off = vc.u[1] as usize;

    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `vis_ptr` is zeroed `SiftVis`; `sift_rs_vis_begin` returns `SiftStatus`.
    let st = unsafe {
        sift_rs_vis_begin(
            vis_ptr.cast(),
            heap.raw(),
            snap,
            ptr::null_mut(),
            0,
            &mut eb,
        )
    };
    check_st(st, &eb)?;

    let res = (|| -> Result<u64, SiftError> {
        let mut visible = 0u64;
        for e in &entries {
            let parts = crate::f2::storage::test_sql::common::read_parts_vec(rel.raw(), e)?;
            for d in &parts {
                let part = part_open_rs(rel.raw(), d.header_blk, d.part_gen, e.part_id as u32)?;
                let dir = part_granule_dir_rs(rel.raw(), part)?;
                let dv = if d.dv_blk != INVALID_BLOCK_NUMBER {
                    let rows = dir_rows_vec(rel.raw(), part)?;
                    let mut dv_out = ptr::null_mut();
                    let mut slen = 0u32;
                    let mut deb = SiftErrBuf::zeroed();
                    // SAFETY: `sift_r3_dv_read_stream` returns `SiftStatus`.
                    let dst = unsafe {
                        sift_r3_dv_read_stream(
                            rel.raw(),
                            (&raw const *d).cast::<CPartDesc>(),
                            rows.as_ptr(),
                            &mut slen,
                            &mut dv_out,
                            &mut deb,
                        )
                    };
                    check_st(dst, &deb)?;
                    dv_out
                } else {
                    ptr::null_mut()
                };
                let tix_ptr = part_read_sec_rs(rel.raw(), part, SEC_TID_INDEX)?
                    .map_or(ptr::null(), |(p, _)| p.cast::<CF2tTidIndexEntry>());
                let mut seen = *d;
                if stale && d.dv_blk != INVALID_BLOCK_NUMBER {
                    seen.dv_gen = d.dv_gen.wrapping_sub(1);
                }
                let mut peb = SiftErrBuf::zeroed();
                // SAFETY: `sift_rs_vis_f2_part` returns `SiftStatus`.
                let pst = unsafe {
                    sift_rs_vis_f2_part(
                        guard_ptr.cast(),
                        (&raw const *e).cast(),
                        (&raw const seen).cast(),
                        &mut peb,
                    )
                };
                check_st(pst, &peb)?;
                // SAFETY: `part` is a valid opened `CSiftPart`.
                let ng = unsafe { (*part).hdr.ngranules };
                for g in 0..ng {
                    let tids = part_read_tids_rs(rel.raw(), part, dir, g)?;
                    // SAFETY: `dir` has `ng` valid entries.
                    let nrows = unsafe { (*dir.add(g as usize)).nrows };
                    let dg = if !dv.is_null() && !stale {
                        // SAFETY: `sift_dv_granule` is non-throwing Rust.
                        unsafe { sift_dv_granule(dv, g) }
                    } else {
                        ptr::null()
                    };
                    let mut sel = [0u64; F2T_DV_MASK_WORDS];
                    for r in 0..nrows as usize {
                        sel[r >> 6] |= 1u64 << (r & 63);
                    }
                    if !dg.is_null() {
                        let mut dead = [0u64; F2T_DV_MASK_WORDS];
                        let mut nd = 0u16;
                        let mut meb = SiftErrBuf::zeroed();
                        // SAFETY: `sift_r3_dv_mask64` returns `SiftStatus`.
                        let mst = unsafe {
                            sift_r3_dv_mask64(dg, snap, dead.as_mut_ptr(), &mut nd, &mut meb)
                        };
                        check_st(mst, &meb)?;
                        if nd > 0 {
                            for w in 0..F2T_DV_MASK_WORDS {
                                sel[w] &= !dead[w];
                            }
                        }
                    }
                    // SAFETY: `tix_ptr` has `ng` entries.
                    let (tid_min, tid_max) = unsafe {
                        let ti = &*tix_ptr.add(g as usize);
                        (ti.tid_min, ti.tid_max)
                    };
                    let mut out_vis = 0u16;
                    let mut feb = SiftErrBuf::zeroed();
                    // SAFETY: `sift_rs_vis_f2_granule_filter` returns `SiftStatus`.
                    let fst = unsafe {
                        sift_rs_vis_f2_granule_filter(
                            vis_ptr.cast(),
                            guard_ptr.cast(),
                            tid_min,
                            tid_max,
                            tids,
                            nrows,
                            sel.as_mut_ptr(),
                            &mut out_vis,
                            &mut feb,
                        )
                    };
                    check_st(fst, &feb)?;
                    visible += u64::from(out_vis);
                }
            }
        }
        Ok(visible)
    })();

    // SAFETY: `heap_pages` is a `u64` at `heap_pages_off` inside `SiftVis`.
    let heap_pages = unsafe { *vis_ptr.cast::<u8>().add(heap_pages_off).cast::<u64>() };
    // SAFETY: `sift_vis_end` cleans up `SiftVis`.
    unsafe { sift_vis_end(vis_ptr.cast()) };
    let visible = res?;
    let v = [d_i64(visible as i64), d_i64(heap_pages as i64)];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 2])?))
}

pub use super::zone_point::*;
