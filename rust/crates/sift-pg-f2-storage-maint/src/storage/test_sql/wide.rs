use crate::f2::storage::abi::base::{
    CPartDesc, CSecDirEntry, SEC_DERIVED_LIST, SEC_DYN_JSONB, SEC_PREAGG, SEC_PREAGG_ROLLUP,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE,
};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleHeader};
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::codec::core::sift_rs_cc_buf_free;
use crate::f2::storage::codec::shred_dyn::{
    sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
    sift_rs_dyn_find_subcol, sift_rs_dyn_part_stats, sift_rs_dyn_reconstruct_jsonb,
    sift_rs_dyn_subcol_zone,
};
use crate::f2::storage::part::base::read::sift_part_page_block;
use crate::f2::storage::part::base::wide::sift_wide_disk_bytes;
use crate::f2::storage::part::pin_scan::{sift_rs_f2_pin_dyn, sift_rs_f2_scan_pin};
use crate::f2::storage::part::sec_comp::{
    sift_blocked_sec_stats, sift_blocked_sec_stats_reset, sift_rs_part_decoded_size,
};
use crate::f2::storage::test_sql::common::{
    col_meta_read, for_each_part_rs, part_open_desc_rs, part_read_bytes_rs,
    part_read_granule_rs, part_read_phys_bytes_rs, part_read_sec_bytes_rs, part_section_rs, read_all_partitions,
    read_parts_vec,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, LOCK_ACCESS_SHARE, RelGuard, SqlRet, arg_bool, arg_bytes, arg_i64,
    arg_string, d_bool, d_i32, d_i64, err_msg, srf_begin, srf_put,
};
use crate::f2::storage::test_sql::requests;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_f2_part::wide::SiftWideMeta;
use sift_f2_wire::tags::part_hdr::{SiftSecBlockDesc, SiftSecBlockHdr};
use sift_host::SiftError;
use sift_table_f2::row::pack::{SiftRowPackBlockEntryV2, SiftRowPackCol, SiftRowPackHdr};
const F2T_PART_EXT_REMOTE: u8 = 1 << 0;
const F2T_PART_DESC_F21_WIDE: u32 = 1 << 9;
use crate::abi::consts::{SEC_GRANULES, SEC_ROW_PACK};
use crate::f2::consts::SEC_WIDE_STREAMS;
use crate::f2::manifest::wide_cache_rt::{sift_ios_wide_stats, sift_ios_wide_stats_reset};
use crate::f2::storage::part::base::{CWideBlockDesc, CWideIdxHdr, CWideStreamHdr, CWideStreamLoc};
fn stats_row<const N: usize>(
    fcinfo: *mut sift_abi::HostCallInfo,
    snapshot: impl FnOnce() -> [u64; N],
    reset: impl FnOnce(),
) -> Result<SqlRet, SiftError> {
    let clear = arg_bool(fcinfo, 0)?;
    let rsi = srf_begin(fcinfo)?;
    let values = snapshot().map(|value| d_i64(value as i64));
    if clear {
        reset();
    }
    srf_put(rsi.cast(), &values, &[false; N])?;
    Ok(SqlRet::Void)
}
pub fn sql_wide_io_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    stats_row(
        fcinfo,
        || {
            let st = sift_ios_wide_stats();
            [
                st.blocks_read,
                st.disk_bytes_read,
                st.raw_bytes_served,
                st.streams_opened,
                st.cache_hits,
                st.cache_misses,
            ]
        },
        sift_ios_wide_stats_reset,
    )
}
pub fn sql_wide_part_bytes(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let mut total = 0u64;
    for_each_part_rs(rel.raw(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0
            || (pd.section_flags & F2T_PART_DESC_F21_WIDE) == 0
        {
            return Ok(());
        }
        let p = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
        total += unsafe { sift_wide_disk_bytes((&*p).wide.cast()) };
        Ok(())
    })?;
    Ok(SqlRet::i64(total as i64))
}
pub fn sql_meta_compat_flags(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let m = col_meta_read(rel.raw())?;
    Ok(SqlRet::i64(m.common.compat_flags as i64))
}
pub fn sql_part_dyn_inspect(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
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
            let raw_pin = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
                sift_rs_f2_scan_pin(
                    rel.raw(),
                    (&raw const *pd).cast::<CPartDesc>(),
                    e.part_id as u32,
                    out,
                    eb,
                )
            })?;
            let mut hc = requests::HoldPin::default();
            hc.part = raw_pin.cast();
            hc.call()?;
            let pin = hc.pin;
            let inner = (|| -> Result<(), SiftError> {
                let mut dp = ptr::null();
                { sift_rs_f2_pin_dyn(rel.raw(), pin.cast(), &mut dp) }?;
                if !dp.is_null() {
                    let dp = crate::f2::storage::root::api::handle_rs(dp.cast());
                    let st_dyn = sift_rs_dyn_part_stats(dp.cast());
                    let sc =
                        sift_rs_dyn_find_subcol(dp.cast(), key.as_ptr().cast(), key.len() as u32);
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
                            let z = sift_rs_dyn_subcol_zone(dp.cast(), sc, g);
                            {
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
                        let res = sift_rs_dyn_reconstruct_jsonb(
                            dp.cast(),
                            0,
                            &mut found,
                            &mut out_ptr,
                            &mut out_len,
                            &mut out_cap,
                        );
                        if !out_ptr.is_null() {
                            sift_rs_cc_buf_free(out_ptr, out_len, out_cap);
                        }
                        res?;
                        if !found {
                            recon_ok = false;
                        }
                    }
                }
                Ok(())
            })();
            let mut uc = requests::Unhold {
                handle: (pin).cast(),
                ..Default::default()
            };
            let _ = uc.call();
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
        srf_put(rsi.cast(), &v, &[false; 12])?;
        Ok(SqlRet::Void)
    }
}
pub fn sql_part_desc_flags(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.raw(), |_e, pd| {
        let v = [
            d_i64(pd.part_gen as i64),
            d_bool((pd.ext_flags & F2T_PART_EXT_REMOTE) != 0),
            d_i32(pd.section_flags as i32),
        ];
        srf_put(rsi.cast(), &v, &[false; 3])
    })?;
    Ok(SqlRet::Void)
}
fn wide_target_phys(rel: *mut HostRel, p: *const CSiftPart, mode: &str) -> Result<u64, SiftError> {
    unsafe {
        let Some(sec) = part_section_rs(p, SEC_WIDE_STREAMS) else {
            return Err(err_msg("missing SEC_WIDE_STREAMS"));
        };
        let m = ptr::read_unaligned(
            (&*p)
                .inline_payload
                .byte_add(sec.off as usize)
                .cast::<SiftWideMeta>(),
        );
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
        let loc = ptr::read_unaligned(loc_buf.as_ptr().cast::<CWideStreamLoc>());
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
        let bd = ptr::read_unaligned(bd_buf.as_ptr().cast::<CWideBlockDesc>());
        Ok(loc.phys_off + bd.file_off + u64::from(bd.comp_len / 2))
    }
}
fn corrupt_wal_byte(rel: *mut HostRel, blk: u32, off: usize) -> Result<(), SiftError> {
    let pin = BufPin::read(rel, 1, blk, BUF_LOCK_EXCL)?;
    unsafe {
        let data = sift_pg_base::guard::opt_slice_mut(pin.data, SIFT_PAGE_PAYLOAD);
        data[off] ^= 0x5A;
    }
    pin.finish(true, false, None, true)
}
fn corrupt_sec_offset(
    rel: *mut HostRel,
    p: *const CSiftPart,
    sec: &CSecDirEntry,
    rel_off: u64,
) -> Result<bool, SiftError> {
    unsafe {
        if rel_off >= sec.len {
            return Ok(false);
        }
        let pr = &*p;
        if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            if pr.is_packed {
                return Ok(false);
            }
            corrupt_wal_byte(rel, pr.header_blk, (sec.off + rel_off) as usize)?;
            return Ok(true);
        }
        let phys = sec.off + rel_off;
        let page_no = phys / (SIFT_PAGE_PAYLOAD as u64);
        let page_off = (phys % (SIFT_PAGE_PAYLOAD as u64)) as usize;
        let blk = sift_part_page_block(p, page_no);
        corrupt_wal_byte(rel, blk, page_off)?;
        Ok(true)
    }
}
fn find_blocked_sec(p: *const CSiftPart) -> Option<CSecDirEntry> {
    let pr = unsafe { &*p };
    let secs = unsafe { sift_pg_base::guard::opt_slice(pr.secdir, pr.hdr.nsec as usize) };
    secs.iter()
        .copied()
        .find(|s| (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0)
}
fn read_sec_pod<T: Copy>(
    rel: *mut HostRel,
    p: *const CSiftPart,
    sec: &CSecDirEntry,
    rel_off: usize,
) -> Result<T, SiftError> {
    let mut buf = vec![0u8; size_of::<T>()];
    if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        unsafe {
            let pr = &*p;
            sift_pg_base::guard::copy_opt(
                pr.inline_payload
                    .cast::<u8>()
                    .byte_add(sec.off as usize + rel_off),
                buf.as_mut_ptr(),
                buf.len(),
            );
        }
    } else {
        part_read_bytes_rs(rel, p, sec.off + rel_off as u64, &mut buf)?;
    }
    Ok(unsafe { ptr::read_unaligned(buf.as_ptr().cast::<T>()) })
}
pub fn sql_part_corrupt(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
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
                let has_wide = !(&*p).wide.is_null();
                if mode == "granule_tids" {
                    let Some(gsec) = part_section_rs(p, SEC_GRANULES) else {
                        continue;
                    };
                    let (rec, gd) = part_read_granule_rs(rel.raw(), p, pd.ngranules.saturating_sub(1))?;
                    let tid_chunk: CChunkRef =
                        ptr::read_unaligned(rec.byte_add(size_of::<CGranuleHeader>()).cast());
                    let rel_off = gd.data_off + u64::from(tid_chunk.off);
                    if corrupt_sec_offset(rel.raw(), p, &gsec, rel_off)? {
                        return Ok(SqlRet::i64(pd.part_gen as i64));
                    }
                    continue;
                }
                if is_blocked {
                    let Some(bsec) = find_blocked_sec(p) else {
                        continue;
                    };
                    if has_wide {
                        continue;
                    }
                    let rel_off = if mode == "blocked_dir" {
                        size_of::<SiftSecBlockHdr>() as u64
                            + offset_of!(SiftSecBlockDesc, flags) as u64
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
                        size_of::<SiftRowPackHdr>() as u64
                            + offset_of!(SiftRowPackCol, pad16) as u64
                    } else {
                        let mut rhb = [0u8; size_of::<SiftRowPackHdr>()];
                        let mut ev2b = [0u8; size_of::<SiftRowPackBlockEntryV2>()];
                        part_read_sec_bytes_rs(rel.raw(), p, &rsec, 0, &mut rhb)?;
                        let rh = ptr::read_unaligned(rhb.as_ptr().cast::<SiftRowPackHdr>());
                        part_read_sec_bytes_rs(
                            rel.raw(),
                            p,
                            &rsec,
                            u64::from(rh.dir_off),
                            &mut ev2b,
                        )?;
                        let ev2 =
                            ptr::read_unaligned(ev2b.as_ptr().cast::<SiftRowPackBlockEntryV2>());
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
                let blk = sift_part_page_block(p, page_no);
                corrupt_wal_byte(rel.raw(), blk, page_off)?;
                return Ok(SqlRet::i64(pd.part_gen as i64));
            }
        }
        Ok(SqlRet::Null)
    }
}
pub fn sql_blocked_sec_stats(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    stats_row(
        fcinfo,
        || {
            let st = sift_blocked_sec_stats();
            [
                st.blocks_decoded,
                st.bytes_decoded,
                st.comp_bytes_read,
                st.dir_opens,
                st.cache_hits,
            ]
        },
        sift_blocked_sec_stats_reset,
    )
}
pub fn sql_blocked_sec_info(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
        let rsi = srf_begin(fcinfo)?;
        for_each_part_rs(rel.raw(), |e, pd| {
            if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
                return Ok(());
            }
            let p = part_open_desc_rs(rel.raw(), pd, e.part_id as u32)?;
            let pr = &*p;
            let secs = sift_pg_base::guard::opt_slice(pr.secdir, pr.hdr.nsec as usize);
            for se in secs {
                if se.tag != SEC_PREAGG && se.tag != SEC_PREAGG_ROLLUP && se.tag != SEC_DERIVED_LIST
                {
                    continue;
                }
                let mut raw_len = se.len;
                let (mut nblocks, mut blk_sz) = (0i32, 0i32);
                if (se.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                    let bh: SiftSecBlockHdr = read_sec_pod(rel.raw(), p, se, 0)?;
                    raw_len = bh.raw_len;
                    nblocks = bh.nblocks as i32;
                    blk_sz = bh.block_size as i32;
                } else if (se.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                    (sift_rs_part_decoded_size(rel.raw(), p, &*se, &mut raw_len))?;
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
                srf_put(rsi.cast(), &v, &[false; 7])?;
            }
            Ok(())
        })?;
        Ok(SqlRet::Void)
    }
}
