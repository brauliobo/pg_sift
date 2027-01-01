use crate::f2::storage::abi::base::{
    CPartDesc, SEC_DERIVED_LIST, SEC_DYN_JSONB, SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE,
};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleHeader};
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::part::base::wide::{CWidePart, sift_wide_disk_bytes};
use crate::f2::storage::part::pin_scan::{pin_dyn_part, sift_rs_f2_scan_pin};
use crate::f2::storage::part::sec_comp::{section_decoded_size, sift_blocked_sec_stats, sift_blocked_sec_stats_reset};
use crate::f2::storage::root::pg_prims::mf_read_parts;
use crate::f2::storage::test_sql::common::{
    col_meta_read, for_each_part_rs, part_open_desc_rs, part_open_view_rs, part_read_granule_rs, part_section_data_rs,
    part_sections_rs, read_all_partitions,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, RelGuard, SqlRet, arg_bool, arg_bytes, arg_i64, arg_string, d_bool, d_i32, d_i64,
    datum_bytea, err_msg, srf_begin, srf_put,
};
use crate::f2::storage::test_sql::requests;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_f2_part::wide::SiftWideMeta;
use sift_f2_wire::tags::part_hdr::{SiftSecBlockDesc, SiftSecBlockHdr};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::abi::plain::Plain;
use sift_table_f2::row::pack::{SiftRowPackBlockEntryV2, SiftRowPackCol, SiftRowPackHdr};
const F2T_PART_EXT_REMOTE: u8 = 1 << 0;
const F2T_PART_DESC_F21_WIDE: u32 = 1 << 9;
use crate::abi::consts::{SEC_GRANULES, SEC_ROW_PACK};
use crate::f2::consts::SEC_WIDE_STREAMS;
use crate::f2::manifest::wide_cache_rt::{sift_ios_wide_stats, sift_ios_wide_stats_reset};
use crate::f2::storage::part::base::{CWideBlockDesc, CWideIdxHdr, CWideStreamHdr, CWideStreamLoc};
fn stats_row<const N: usize>(
    fcinfo: &sift_abi::HostCallInfo,
    snapshot: impl FnOnce() -> [u64; N],
    reset: impl FnOnce(),
) -> Result<SqlRet, SiftError> {
    let clear = arg_bool(fcinfo, 0)?;
    let rsi = srf_begin(fcinfo)?;
    let values = snapshot().map(|value| d_i64(value as i64));
    if clear {
        reset();
    }
    srf_put(rsi, &values, &[false; N])?;
    Ok(SqlRet::Void)
}
pub fn sql_wide_io_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    stats_row(
        fcinfo,
        || {
            let st = sift_ios_wide_stats();
            [st.blocks_read, st.disk_bytes_read, st.raw_bytes_served, st.streams_opened, st.cache_hits, st.cache_misses]
        },
        sift_ios_wide_stats_reset,
    )
}
pub fn sql_wide_part_bytes(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_raw(fcinfo)?;
    let mut total = 0u64;
    for_each_part_rs(rel.host(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 || (pd.section_flags & F2T_PART_DESC_F21_WIDE) == 0 {
            return Ok(());
        }
        let p = part_open_desc_rs(&rel, pd, e.part_id as u32)?;
        total += sift_wide_disk_bytes(unsafe { (&*p).wide.cast::<CWidePart>().as_ref() });
        Ok(())
    })?;
    Ok(SqlRet::i64(total as i64))
}
pub fn sql_meta_compat_flags(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_raw(fcinfo)?;
    let m = col_meta_read(rel.host())?;
    Ok(SqlRet::i64(m.common.compat_flags as i64))
}
pub fn sql_part_dyn_inspect(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::read_raw(fcinfo)?;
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
        for_each_part_rs(rel.host(), |e, pd| {
            let raw_pin = sift_rs_f2_scan_pin(rel.host(), &*(&raw const *pd).cast::<CPartDesc>(), e.part_id as u32)?;
            let mut hc = requests::HoldPin::default();
            hc.part = raw_pin.as_ptr().cast();
            hc.call()?;
            let pin = hc.pin;
            let inner = (|| -> Result<(), SiftError> {
                let Some(part) = pin_dyn_part(rel.host(), &mut *pin.cast())? else { return Ok(()) };
                let st_dyn = part.stats();
                n_dyn_parts += 1;
                total_rows += st_dyn.nrows as i32;
                max_subcols = max_subcols.max(st_dyn.n_subcols as i32);
                max_distinct = max_distinct.max(st_dyn.n_distinct_keys as i32);
                mixed_subcols += st_dyn.mixed_type_subcols as i32;
                blob_values += st_dyn.blob_values as i32;
                subcol_bytes += st_dyn.subcol_bytes as i64;
                residual_bytes += st_dyn.residual_bytes as i64;
                let subcol = part.find_subcol(&key);
                for zone in (0..st_dyn.ngranules).filter_map(|g| part.subcol_zone(subcol?, g)) {
                    zone_pruned += i32::from(!zone.may_hold_range(probe_lo, probe_hi));
                    skip_i64_pruned += i32::from(!zone.may_hold_i64(probe_val));
                    skip_str_pruned += i32::from(!zone.may_hold_str(&sval));
                }
                recon_ok &= st_dyn.nrows == 0 || part.reconstruct_jsonb(0)?.is_some();
                Ok(())
            })();
            let mut uc = requests::Unhold { handle: (pin).cast(), ..Default::default() };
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
        srf_put(rsi, &v, &[false; 12])?;
        Ok(SqlRet::Void)
    }
}
pub fn sql_part_desc_flags(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_raw(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.host(), |_e, pd| {
        let v = [
            d_i64(pd.part_gen as i64),
            d_bool((pd.ext_flags & F2T_PART_EXT_REMOTE) != 0),
            d_i32(pd.section_flags as i32),
        ];
        srf_put(rsi, &v, &[false; 3])
    })?;
    Ok(SqlRet::Void)
}
fn wide_target_phys(rel: &HostRel, part: PartViewRef<'_>, mode: &str) -> Result<u64, SiftError> {
    let sec = part.section(SEC_WIDE_STREAMS).ok_or_else(|| err_msg("missing SEC_WIDE_STREAMS"))?;
    let m = SiftWideMeta::decode(&part.inline_payload()[sec.entry().off as usize..][..size_of::<SiftWideMeta>()])?;
    if mode == "wide_footer_hdr" {
        return Ok(m.idx_phys_off + offset_of!(CWideIdxHdr, pad) as u64);
    }
    let mut loc = CWideStreamLoc::default();
    part.read_phys(
        rel,
        m.idx_phys_off + size_of::<CWideIdxHdr>() as u64 + u64::from(m.nstreams) * size_of::<CWideStreamLoc>() as u64,
        loc.as_bytes_mut(),
    )?;

    if mode == "wide_dir" {
        return Ok(loc.phys_off + size_of::<CWideStreamHdr>() as u64 + offset_of!(CWideBlockDesc, flags) as u64);
    }
    let mut bd = CWideBlockDesc::default();
    part.read_phys(rel, loc.phys_off + size_of::<CWideStreamHdr>() as u64, bd.as_bytes_mut())?;

    Ok(loc.phys_off + bd.file_off + u64::from(bd.comp_len / 2))
}
fn corrupt_wal_byte(rel: &HostRel, blk: u32, off: usize) -> Result<(), SiftError> {
    let pin = BufPin::read(rel, 1, blk, BUF_LOCK_EXCL)?;
    unsafe {
        let data = sift_pg_base::guard::opt_slice_mut(pin.data, SIFT_PAGE_PAYLOAD);
        data[off] ^= 0x5A;
    }
    pin.finish(true, false, None, true)
}
fn corrupt_stream_byte(rel: &HostRel, part: PartViewRef<'_>, phys: u64) -> Result<(), SiftError> {
    let payload = SIFT_PAGE_PAYLOAD as u64;
    corrupt_wal_byte(rel, part.page_block(phys / payload), (phys % payload) as usize)
}
fn corrupt_sec_offset(rel: &HostRel, sec: PartSection<'_>, rel_off: u64) -> Result<bool, SiftError> {
    let (part, entry) = (sec.part(), sec.entry());
    let inline = (entry.flags & SIFT_SEC_FLAG_INLINE) != 0;
    if rel_off >= entry.len || (inline && part.is_packed()) {
        return Ok(false);
    }
    if inline {
        corrupt_wal_byte(rel, part.header_blk(), (entry.off + rel_off) as usize)?;
    } else {
        corrupt_stream_byte(rel, part, entry.off + rel_off)?;
    }
    Ok(true)
}
fn find_blocked_sec(part: PartViewRef<'_>) -> Option<PartSection<'_>> {
    let blocked = part.secdir().iter().find(|s| (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0)?;
    part.section(blocked.tag)
}
fn read_sec_pod<T: Plain>(rel: &HostRel, sec: PartSection<'_>, rel_off: usize) -> Result<T, SiftError> {
    let (part, entry) = (sec.part(), sec.entry());
    let mut data = T::default();
    let buf = data.as_bytes_mut();
    if (entry.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        buf.copy_from_slice(&part.inline_payload()[entry.off as usize + rel_off..][..size_of::<T>()]);
    } else {
        part.read_bytes(rel, entry.off + rel_off as u64, buf)?;
    }
    Ok(data)
}
pub fn sql_part_corrupt(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::read_raw(fcinfo)?;
        let mode = arg_string(fcinfo, 1)?;
        let is_wide = matches!(mode.as_str(), "wide" | "wide_dir" | "wide_footer_hdr");
        let is_blocked = matches!(mode.as_str(), "blocked_dir" | "blocked_block");
        let is_rpack = matches!(mode.as_str(), "rowpack_meta" | "rowpack_block");
        let (_, entries) = read_all_partitions(rel.host())?;
        for e in &entries {
            let parts = mf_read_parts(rel.host(), e)?;
            for pd in &parts {
                if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
                    continue;
                }
                let p = part_open_view_rs(&rel, pd, e.part_id as u32)?;
                let has_wide = p.wide().is_some();
                if mode == "granule_tids" {
                    let Some(gsec) = p.section(SEC_GRANULES) else {
                        continue;
                    };
                    let (rec, gd) =
                        part_read_granule_rs(rel.host(), &*p.open().raw().as_ptr(), pd.ngranules.saturating_sub(1))?;
                    let tid_chunk: CChunkRef =
                        ptr::read_unaligned(rec.as_ptr().add(size_of::<CGranuleHeader>()).cast());
                    let rel_off = gd.data_off + u64::from(tid_chunk.off);
                    if corrupt_sec_offset(rel.host(), gsec, rel_off)? {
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
                        size_of::<SiftSecBlockHdr>() as u64 + offset_of!(SiftSecBlockDesc, flags) as u64
                    } else {
                        let bd: SiftSecBlockDesc = read_sec_pod(rel.host(), bsec, size_of::<SiftSecBlockHdr>())?;
                        bd.off + u64::from(bd.comp_len / 2)
                    };
                    if corrupt_sec_offset(rel.host(), bsec, rel_off)? {
                        return Ok(SqlRet::i64(pd.part_gen as i64));
                    }
                    continue;
                }
                if is_rpack {
                    let Some(rsec) = p.section(SEC_ROW_PACK) else {
                        continue;
                    };
                    if has_wide {
                        continue;
                    }
                    let rel_off = if mode == "rowpack_meta" {
                        size_of::<SiftRowPackHdr>() as u64 + offset_of!(SiftRowPackCol, pad16) as u64
                    } else {
                        let mut rh = SiftRowPackHdr::default();
                        let mut ev2 = SiftRowPackBlockEntryV2::default();
                        rsec.read_at(rel.host(), 0, rh.as_bytes_mut())?;
                        rsec.read_at(rel.host(), u64::from(rh.dir_off), ev2.as_bytes_mut())?;
                        u64::from(rh.data_off) + u64::from(ev2.base.off_qwords) * 8 + u64::from(ev2.base.comp_len / 2)
                    };
                    if corrupt_sec_offset(rel.host(), rsec, rel_off)? {
                        return Ok(SqlRet::i64(pd.part_gen as i64));
                    }
                    continue;
                }
                let dyn_sec = p.section(SEC_DYN_JSONB).map(|s| s.entry());
                let skip = if is_wide {
                    !has_wide
                } else {
                    has_wide || dyn_sec.is_none() || dyn_sec.is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0)
                };
                if skip {
                    continue;
                }
                let phys = if is_wide {
                    wide_target_phys(rel.host(), p, &mode)?
                } else if let Some(ds) = dyn_sec {
                    ds.off + ds.len / 2
                } else {
                    continue;
                };
                corrupt_stream_byte(rel.host(), p, phys)?;
                return Ok(SqlRet::i64(pd.part_gen as i64));
            }
        }
        Ok(SqlRet::Null)
    }
}
pub fn sql_blocked_sec_stats(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    stats_row(
        fcinfo,
        || {
            let st = sift_blocked_sec_stats();
            [st.blocks_decoded, st.bytes_decoded, st.comp_bytes_read, st.dir_opens, st.cache_hits]
        },
        sift_blocked_sec_stats_reset,
    )
}
pub fn sql_blocked_sec_info(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_raw(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.host(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
            return Ok(());
        }
        let part = part_open_view_rs(&rel, pd, e.part_id as u32)?;
        for sec in part.secdir().iter().filter_map(|se| part.section(se.tag)) {
            let se = sec.entry();
            if se.tag != SEC_PREAGG && se.tag != SEC_PREAGG_ROLLUP && se.tag != SEC_DERIVED_LIST {
                continue;
            }
            let mut raw_len = se.len;
            let (mut nblocks, mut blk_sz) = (0i32, 0i32);
            if (se.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                let bh: SiftSecBlockHdr = read_sec_pod(rel.host(), sec, 0)?;
                raw_len = bh.raw_len;
                nblocks = bh.nblocks as i32;
                blk_sz = bh.block_size as i32;
            } else if (se.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
                raw_len = section_decoded_size(rel.host(), sec)?;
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
/// Every section of every local part as the extension reads it, decompressed.
pub fn sql_part_sections(fcinfo: &mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::read_raw(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    for_each_part_rs(rel.host(), |e, pd| {
        if (pd.ext_flags & F2T_PART_EXT_REMOTE) != 0 {
            return Ok(());
        }
        let p = part_open_desc_rs(&rel, pd, e.part_id as u32)?;
        for se in part_sections_rs(p).to_vec() {
            let data = part_section_data_rs(&rel, p, se.tag)?;
            let row = [
                d_i64(pd.part_gen as i64),
                d_i64(e.part_id as i64),
                d_i64(i64::from(pd.header_blk)),
                d_i32(i32::from(se.tag)),
                d_i32(i32::from(se.flags)),
                d_i64(se.len as i64),
                datum_bytea(&data)?,
            ];
            srf_put(rsi, &row, &[false; 7])?;
        }
        Ok(())
    })?;
    Ok(SqlRet::Void)
}
