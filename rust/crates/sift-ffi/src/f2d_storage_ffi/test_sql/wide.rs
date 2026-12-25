//! SQL test harnesses for `wide` (Format 2.1 wide parts, SEC_DYN_JSONB, blocked sections).

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_f2_part::wide::SiftWideMeta;
use sift_f2_wire::tags::part_hdr::{SiftSecBlockDesc, SiftSecBlockHdr};
use sift_host::SiftError;
use sift_table_f2::row::pack::{SiftRowPackBlockEntryV2, SiftRowPackCol, SiftRowPackHdr};

use crate::f2d_storage_ffi::abi::{
    CPartDesc, CSecDirEntry, SEC_DERIVED_LIST, SEC_DYN_JSONB, SEC_PREAGG, SEC_PREAGG_ROLLUP,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPart;
use crate::f2d_storage_ffi::part_pin_scan_ffi::{sift_rs_f2_pin_dyn, sift_rs_f2_scan_pin};
use crate::f2d_storage_ffi::part_sec_comp_ffi::{
    sift_blocked_sec_stats, sift_blocked_sec_stats_reset, sift_rs_part_decoded_size,
};
use crate::f2d_storage_ffi::test_sql::common::{
    col_meta_read, for_each_part_rs, part_open_desc_rs, part_read_bytes_rs,
    part_read_phys_bytes_rs, part_read_sec_bytes_rs, part_section_rs, read_all_partitions,
    read_parts_vec,
};
use crate::f2d_storage_ffi::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, F2tCall, LOCK_ACCESS_SHARE, RelGuard, SqlRet, arg_bool, arg_bytes,
    arg_i64, arg_string, check_st, d_bool, d_i32, d_i64, err_msg, host_call, srf_begin, srf_put,
};
use crate::flip3_f2_storage::shred_dyn_ffi::{
    sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
    sift_rs_dyn_find_subcol, sift_rs_dyn_part_stats, sift_rs_dyn_reconstruct_jsonb,
    sift_rs_dyn_subcol_zone,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_page_block;
use crate::r3_f2_gp_ffi::f2_part_ffi::wide::sift_wide_disk_bytes;

const F2T_PART_EXT_REMOTE: u8 = 1 << 0;
const F2T_PART_DESC_F21_WIDE: u32 = 1 << 9;
const SEC_WIDE_STREAMS: u16 = sift_f2_wire::tags::SiftSectionTag::SecWideStreams as u16;
const SEC_ROW_PACK: u16 = sift_f2_wire::tags::SiftSectionTag::SecRowPack as u16;

#[repr(C)]
struct CWideIoStats {
    blocks_read: u64,
    disk_bytes_read: u64,
    raw_bytes_served: u64,
    streams_opened: u64,
    cache_hits: u64,
    cache_misses: u64,
}

#[repr(C)]
struct CWideIdxHdr {
    magic: u32,
    version: u16,
    pad: u16,
    ngranules: u32,
    nstreams: u32,
    n_nongran: u32,
    n_chunks: u32,
    n_marks: u32,
    crc32c: u32,
}

#[repr(C)]
struct CWideStreamLoc {
    phys_off: u64,
    phys_len: u64,
}

#[repr(C)]
struct CWideStreamHdr {
    magic: u32,
    version: u16,
    pad: u16,
    stream_id: u32,
    block_size: u32,
    nblocks: u32,
    crc32c: u32,
    raw_bytes: u64,
    disk_bytes: u64,
}

#[repr(C)]
struct CWideBlockDesc {
    file_off: u64,
    comp_len: u32,
    raw_len: u32,
    crc32c: u32,
    alg: u16,
    flags: u16,
}

unsafe extern "C" {
    fn sift_ios_wide_stats() -> *const CWideIoStats;
    fn sift_ios_wide_stats_reset();
}

pub fn sql_wide_io_stats(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let rsi = srf_begin(fcinfo)?;
    // SAFETY: `sift_ios_wide_stats` returns a valid pointer to backend-local counters.
    let st = unsafe { &*sift_ios_wide_stats() };
    let v = [
        d_i64(st.blocks_read as i64),
        d_i64(st.disk_bytes_read as i64),
        d_i64(st.raw_bytes_served as i64),
        d_i64(st.streams_opened as i64),
        d_i64(st.cache_hits as i64),
        d_i64(st.cache_misses as i64),
    ];
    if reset {
        // SAFETY: backend-local stats reset.
        unsafe { sift_ios_wide_stats_reset() };
    }
    srf_put(rsi, &v, &[false; 6])?;
    Ok(SqlRet::Void)
}

pub fn sql_wide_part_bytes(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let mut total = 0u64;
    for_each_part_rs(rel.raw(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0
            || (pd.section_flags & F2T_PART_DESC_F21_WIDE) == 0
        {
            return Ok(());
        }
        let p = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
        // SAFETY: `p` is a valid opened wide `CSiftPart`; `sift_wide_disk_bytes` is non-throwing.
        total += unsafe { sift_wide_disk_bytes((*p).wide.cast()) };
        Ok(())
    })?;
    Ok(SqlRet::i64(total as i64))
}

pub fn sql_meta_compat_flags(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let m = col_meta_read(rel.raw())?;
    Ok(SqlRet::i64(m.common.compat_flags as i64))
}

pub fn sql_part_dyn_inspect(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let key = arg_bytes(fcinfo, 1)?;
    let probe_lo = arg_i64(fcinfo, 2)?;
    let probe_hi = arg_i64(fcinfo, 3)?;
    let probe_val = arg_i64(fcinfo, 4)?;
    let sval = arg_bytes(fcinfo, 5)?;
    let rsi = srf_begin(fcinfo)?;

    let mut n_dyn_parts = 0i32;
    let mut total_rows = 0i32;
    let mut max_subcols = 0i32;
    let mut max_distinct = 0i32;
    let mut mixed_subcols = 0i32;
    let mut blob_values = 0i32;
    let mut zone_pruned = 0i32;
    let mut skip_i64_pruned = 0i32;
    let mut skip_str_pruned = 0i32;
    let mut subcol_bytes = 0i64;
    let mut residual_bytes = 0i64;
    let mut recon_ok = true;

    for_each_part_rs(rel.raw(), |e, pd| {
        let mut raw_pin = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_rs_f2_scan_pin` returns `SiftStatus`.
        let st = unsafe {
            sift_rs_f2_scan_pin(
                rel.raw(),
                (&raw const *pd).cast::<CPartDesc>(),
                e.part_id as u32,
                &mut raw_pin,
                &mut eb,
            )
        };
        check_st(st, &eb)?;
        let mut hc = F2tCall::default();
        hc.p[2] = raw_pin;
        host_call(132, &mut hc)?;
        let pin = hc.p[3];

        let inner = (|| -> Result<(), SiftError> {
            let mut dp = ptr::null();
            let mut deb = SiftErrBuf::zeroed();
            // SAFETY: `sift_rs_f2_pin_dyn` returns `SiftStatus`.
            let dst = unsafe { sift_rs_f2_pin_dyn(rel.raw(), pin, &mut dp, &mut deb) };
            check_st(dst, &deb)?;
            if !dp.is_null() {
                // SAFETY: `dp` is a valid `SiftDynPart`; `sift_rs_dyn_*` are pure Rust.
                let st_dyn = unsafe { sift_rs_dyn_part_stats(dp.cast()) };
                let sc = unsafe {
                    sift_rs_dyn_find_subcol(dp.cast(), key.as_ptr().cast(), key.len() as u32)
                };
                n_dyn_parts += 1;
                total_rows += st_dyn.nrows as i32;
                max_subcols = max_subcols.max(st_dyn.n_subcols as i32);
                max_distinct = max_distinct.max(st_dyn.n_distinct_keys as i32);
                mixed_subcols += st_dyn.mixed_type_subcols as i32;
                blob_values += st_dyn.blob_values as i32;
                subcol_bytes += st_dyn.subcol_bytes as i64;
                residual_bytes += st_dyn.residual_bytes as i64;
                if sc >= 0 {
                    for g in 0..st_dyn.ngranules {
                        // SAFETY: `sc` and `g` are in bounds for `dp`.
                        let z = unsafe { sift_rs_dyn_subcol_zone(dp.cast(), sc, g) };
                        // SAFETY: `z` is valid for `dp`.
                        unsafe {
                            if !sift_dyn_zone_may_match_i64(z, probe_lo, probe_hi) {
                                zone_pruned += 1;
                            }
                            if !sift_dyn_skip_may_match_i64(z, probe_val) {
                                skip_i64_pruned += 1;
                            }
                            if !sift_dyn_skip_may_match_str(
                                z,
                                sval.as_ptr().cast(),
                                sval.len() as u32,
                            ) {
                                skip_str_pruned += 1;
                            }
                        }
                    }
                }
                if st_dyn.nrows > 0 {
                    let mut found = false;
                    let mut out_ptr = ptr::null_mut();
                    let mut out_len = 0usize;
                    let mut out_cap = 0usize;
                    let mut reb = SiftErrBuf::zeroed();
                    // SAFETY: `sift_rs_dyn_reconstruct_jsonb` returns `SiftStatus`.
                    let rst = unsafe {
                        sift_rs_dyn_reconstruct_jsonb(
                            dp.cast(),
                            0,
                            &mut found,
                            &mut out_ptr,
                            &mut out_len,
                            &mut out_cap,
                            &mut reb,
                        )
                    };
                    if !out_ptr.is_null() {
                        // SAFETY: free reconstructed buffer.
                        unsafe { crate::f2d_storage_ffi::abi::pg_free(out_ptr.cast()) };
                    }
                    check_st(rst, &reb)?;
                    if !found {
                        recon_ok = false;
                    }
                }
            }
            Ok(())
        })();

        let mut uc = F2tCall::default();
        uc.p[0] = pin;
        let _ = host_call(134, &mut uc);
        inner
    })?;

    let v = [
        d_i32(n_dyn_parts),
        d_i32(total_rows),
        d_i32(max_subcols),
        d_i32(max_distinct),
        d_i32(mixed_subcols),
        d_i32(blob_values),
        d_i64(subcol_bytes),
        d_i64(residual_bytes),
        d_i32(zone_pruned),
        d_i32(skip_i64_pruned),
        d_i32(skip_str_pruned),
        d_bool(recon_ok && n_dyn_parts > 0),
    ];
    srf_put(rsi, &v, &[false; 12])?;
    Ok(SqlRet::Void)
}

pub fn sql_part_desc_flags(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.raw(), |_e, pd| {
        let v = [
            d_i64(pd.part_gen as i64),
            d_bool((pd.ext_flags & F2T_PART_EXT_REMOTE) != 0),
            d_i32(pd.section_flags as i32),
        ];
        srf_put(rsi, &v, &[false; 3])
    })?;
    Ok(SqlRet::Void)
}

fn wide_target_phys(rel: *mut c_void, p: *const CSiftPart, mode: &str) -> Result<u64, SiftError> {
    let Some(sec) = part_section_rs(p, SEC_WIDE_STREAMS) else {
        return Err(err_msg("missing SEC_WIDE_STREAMS"));
    };
    // SAFETY: `p.inline_payload + sec.off` holds `SiftWideMeta`.
    let m = unsafe {
        ptr::read_unaligned(
            (*p).inline_payload
                .cast::<u8>()
                .add(sec.off as usize)
                .cast::<SiftWideMeta>(),
        )
    };
    if mode == "wide_footer_hdr" {
        return Ok(m.idx_phys_off + offset_of!(CWideIdxHdr, pad) as u64);
    }
    let mut loc_buf = [0u8; size_of::<CWideStreamLoc>()];
    part_read_phys_bytes_rs(
        rel,
        p,
        m.idx_phys_off
            + size_of::<CWideIdxHdr>() as u64
            + u64::from(m.nstreams) * size_of::<CWideStreamLoc>() as u64,
        &mut loc_buf,
    )?;
    // SAFETY: `CWideStreamLoc` is POD.
    let loc = unsafe { ptr::read_unaligned(loc_buf.as_ptr().cast::<CWideStreamLoc>()) };
    if mode == "wide_dir" {
        return Ok(loc.phys_off
            + size_of::<CWideStreamHdr>() as u64
            + offset_of!(CWideBlockDesc, flags) as u64);
    }
    let mut bd_buf = [0u8; size_of::<CWideBlockDesc>()];
    part_read_phys_bytes_rs(
        rel,
        p,
        loc.phys_off + size_of::<CWideStreamHdr>() as u64,
        &mut bd_buf,
    )?;
    // SAFETY: `CWideBlockDesc` is POD.
    let bd = unsafe { ptr::read_unaligned(bd_buf.as_ptr().cast::<CWideBlockDesc>()) };
    Ok(loc.phys_off + bd.file_off + u64::from(bd.comp_len / 2))
}

fn flip_wal_byte(rel: *mut c_void, blk: u32, off: usize) -> Result<(), SiftError> {
    let pin = BufPin::read(rel, 1, blk, BUF_LOCK_EXCL)?;
    // SAFETY: `off < SIFT_PAGE_PAYLOAD` inside locked buffer page payload.
    unsafe { *pin.data.add(off) ^= 0x5A };
    pin.finish(true, false, None, true)
}

fn corrupt_sec_offset(
    rel: *mut c_void,
    p: *const CSiftPart,
    sec: &CSecDirEntry,
    rel_off: u64,
) -> Result<bool, SiftError> {
    if rel_off >= sec.len {
        return Ok(false);
    }
    // SAFETY: `p` is a valid opened `CSiftPart`.
    let (is_packed, header_blk) = unsafe { ((*p).is_packed, (*p).header_blk) };
    if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        if is_packed {
            return Ok(false);
        }
        flip_wal_byte(rel, header_blk, (sec.off + rel_off) as usize)?;
        return Ok(true);
    }
    let phys = sec.off + rel_off;
    let page_no = phys / (SIFT_PAGE_PAYLOAD as u64);
    let page_off = (phys % (SIFT_PAGE_PAYLOAD as u64)) as usize;
    // SAFETY: `sift_part_page_block` is non-throwing Rust.
    let blk = unsafe { sift_part_page_block(p.cast(), page_no) };
    flip_wal_byte(rel, blk, page_off)?;
    Ok(true)
}

fn find_blocked_sec(p: *const CSiftPart) -> Option<CSecDirEntry> {
    // SAFETY: `p` is a valid opened `CSiftPart`.
    let (nsec, secdir) = unsafe { ((*p).hdr.nsec as usize, (*p).secdir) };
    if nsec == 0 || secdir.is_null() {
        return None;
    }
    // SAFETY: `secdir` has `nsec` entries.
    let secs = unsafe { slice::from_raw_parts(secdir, nsec) };
    secs.iter()
        .copied()
        .find(|s| (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0)
}

fn read_sec_pod<T: Copy>(
    rel: *mut c_void,
    p: *const CSiftPart,
    sec: &CSecDirEntry,
    rel_off: usize,
) -> Result<T, SiftError> {
    let mut buf = vec![0u8; size_of::<T>()];
    if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        // SAFETY: inline payload holds `T` at `sec.off + rel_off`.
        unsafe {
            ptr::copy_nonoverlapping(
                (*p).inline_payload
                    .cast::<u8>()
                    .add(sec.off as usize + rel_off),
                buf.as_mut_ptr(),
                buf.len(),
            );
        }
    } else {
        part_read_bytes_rs(rel, p, sec.off + rel_off as u64, &mut buf)?;
    }
    // SAFETY: `T` is a POD struct and `buf` has exact size.
    Ok(unsafe { ptr::read_unaligned(buf.as_ptr().cast::<T>()) })
}

pub fn sql_part_corrupt(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let mode = arg_string(fcinfo, 1)?;
    let is_wide = matches!(mode.as_str(), "wide" | "wide_dir" | "wide_footer_hdr");
    let is_blocked = matches!(mode.as_str(), "blocked_dir" | "blocked_block");
    let is_rpack = matches!(mode.as_str(), "rowpack_meta" | "rowpack_block");
    let (_, entries) = read_all_partitions(rel.raw())?;

    for e in &entries {
        let parts = read_parts_vec(rel.raw(), e)?;
        for pd in &parts {
            if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
                continue;
            }
            let p = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
            // SAFETY: `p` is a valid opened `CSiftPart`.
            let has_wide = unsafe { !(*p).wide.is_null() };
            if is_blocked {
                let Some(bsec) = find_blocked_sec(p) else {
                    continue;
                };
                if has_wide {
                    continue;
                }
                let rel_off = if mode == "blocked_dir" {
                    size_of::<SiftSecBlockHdr>() as u64 + offset_of!(SiftSecBlockDesc, flags) as u64
                } else {
                    let bd: SiftSecBlockDesc =
                        read_sec_pod(rel.raw(), p, &bsec, size_of::<SiftSecBlockHdr>())?;
                    bd.off + u64::from(bd.comp_len / 2)
                };
                if corrupt_sec_offset(rel.raw(), p, &bsec, rel_off)? {
                    return Ok(SqlRet::i64(pd.part_gen as i64));
                }
                continue;
            }
            if is_rpack {
                let Some(rsec) = part_section_rs(p, SEC_ROW_PACK) else {
                    continue;
                };
                if has_wide {
                    continue;
                }
                let rel_off = if mode == "rowpack_meta" {
                    size_of::<SiftRowPackHdr>() as u64 + offset_of!(SiftRowPackCol, pad16) as u64
                } else {
                    let mut rhb = [0u8; size_of::<SiftRowPackHdr>()];
                    let mut ev2b = [0u8; size_of::<SiftRowPackBlockEntryV2>()];
                    part_read_sec_bytes_rs(rel.raw(), p, &rsec, 0, &mut rhb)?;
                    // SAFETY: `SiftRowPackHdr` is POD.
                    let rh = unsafe { ptr::read_unaligned(rhb.as_ptr().cast::<SiftRowPackHdr>()) };
                    part_read_sec_bytes_rs(rel.raw(), p, &rsec, u64::from(rh.dir_off), &mut ev2b)?;
                    // SAFETY: `SiftRowPackBlockEntryV2` is POD.
                    let ev2 = unsafe {
                        ptr::read_unaligned(ev2b.as_ptr().cast::<SiftRowPackBlockEntryV2>())
                    };
                    u64::from(rh.data_off)
                        + u64::from(ev2.base.off_qwords) * 8
                        + u64::from(ev2.base.comp_len / 2)
                };
                if corrupt_sec_offset(rel.raw(), p, &rsec, rel_off)? {
                    return Ok(SqlRet::i64(pd.part_gen as i64));
                }
                continue;
            }
            let dyn_sec = part_section_rs(p, SEC_DYN_JSONB);
            let skip = if is_wide {
                !has_wide
            } else {
                has_wide
                    || dyn_sec.is_none()
                    || dyn_sec.is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0)
            };
            if skip {
                continue;
            }
            let phys = if is_wide {
                wide_target_phys(rel.raw(), p, &mode)?
            } else if let Some(ds) = dyn_sec {
                ds.off + ds.len / 2
            } else {
                continue;
            };
            let page_no = phys / (SIFT_PAGE_PAYLOAD as u64);
            let page_off = (phys % (SIFT_PAGE_PAYLOAD as u64)) as usize;
            // SAFETY: `sift_part_page_block` is non-throwing Rust.
            let blk = unsafe { sift_part_page_block(p.cast(), page_no) };
            flip_wal_byte(rel.raw(), blk, page_off)?;
            return Ok(SqlRet::i64(pd.part_gen as i64));
        }
    }
    Ok(SqlRet::Null)
}

pub fn sql_blocked_sec_stats(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let rsi = srf_begin(fcinfo)?;
    // SAFETY: `sift_blocked_sec_stats` returns valid backend-local stats pointer.
    let st = unsafe { &*sift_blocked_sec_stats() };
    let v = [
        d_i64(st.blocks_decoded as i64),
        d_i64(st.bytes_decoded as i64),
        d_i64(st.comp_bytes_read as i64),
        d_i64(st.dir_opens as i64),
        d_i64(st.cache_hits as i64),
    ];
    if reset {
        sift_blocked_sec_stats_reset();
    }
    srf_put(rsi, &v, &[false; 5])?;
    Ok(SqlRet::Void)
}

pub fn sql_blocked_sec_info(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.raw(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
            return Ok(());
        }
        let p = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
        // SAFETY: `p` is a valid opened `CSiftPart` with `hdr.nsec` entries.
        let secs = unsafe { slice::from_raw_parts((*p).secdir, (*p).hdr.nsec as usize) };
        for se in secs {
            if se.tag != SEC_PREAGG && se.tag != SEC_PREAGG_ROLLUP && se.tag != SEC_DERIVED_LIST {
                continue;
            }
            let mut raw_len = se.len;
            let mut nblocks = 0i32;
            let mut blk_sz = 0i32;
            if (se.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                let bh: SiftSecBlockHdr = read_sec_pod(rel.raw(), p, se, 0)?;
                raw_len = bh.raw_len;
                nblocks = bh.nblocks as i32;
                blk_sz = bh.block_size as i32;
            } else if (se.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `sift_rs_part_decoded_size` returns `SiftStatus`.
                let st = unsafe {
                    sift_rs_part_decoded_size(rel.raw(), p.cast(), se, &mut raw_len, &mut eb)
                };
                check_st(st, &eb)?;
            }
            let v = [
                d_i64(pd.part_gen as i64),
                d_i32(i32::from(se.tag)),
                d_i32(i32::from(se.flags)),
                d_i64(se.len as i64),
                d_i64(raw_len as i64),
                d_i32(nblocks),
                d_i32(blk_sz),
            ];
            srf_put(rsi, &v, &[false; 7])?;
        }
        Ok(())
    })?;
    Ok(SqlRet::Void)
}
