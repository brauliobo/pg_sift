use crate::c::sift_host_colz_available;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::CChunkRef;
use crate::f2::storage::abi::granule_gp::{
    SIFT_CC_ALG_ZSTD, SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_SHIFT,
};
use crate::f2::storage::common::{
    corrupt_err, maxalign_u64, scope_alloc, scope_free, unsupported_err,
};
use crate::f2::storage::granule::part::{
    CDictsEntry, CLazyGranule, CPartAux, CPartDict, CPartDicts, MIN_ZSTD_DICTIONARY_BYTES,
    SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULES, SEC_TID_OFFSETS, SIFT_DICT_KIND_FSST,
    SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD, SIFT_DICTS_CHUNK, SIFT_GRANULE_MAGIC,
    SIFT_GRANULE_ROWS, SIFT_IOS_SELECTIVE, SIFT_PAGE_PAYLOAD, SIFT_ZSTD_DICT_MAX_BYTES,
    gd_data_len, gd_data_off, gd_nrows, part_aux_slot, part_dicts_slot, part_granule_hdrlen,
    part_ncols, part_ngranules, part_pin, part_remote, part_wide, sec_len, sec_off,
    sift_r3_gp_cache_stats_dict, sift_r3_gp_cc_decode_strs_into_try, sift_r3_gp_cc_strs_bytes_try,
    sift_r3_gp_chunk_context, sift_r3_gp_fsst_read_table, sift_r3_gp_part_read_bytes_try,
    sift_r3_gp_part_read_ranges_try, sift_r3_gp_part_read_sec_kept_try, sift_r3_gp_phase_visit,
    sift_r3_gp_zstd_create_ddict_try,
};
use crate::f2::storage::l0::del::delete::{
    sift_r3_del_part_read_sec_bytes_try, sift_r3_del_part_section,
};
use crate::f2::storage::l0::gbuf::{
    CByteRange, CPinPtr, sift_r3_gb_cache_commit, sift_r3_gb_cache_resync_cx,
    sift_r3_gb_cache_room, sift_r3_gb_pin_uncache,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
pub(super) const GRANULE_BATCH_BYTES: usize = 64 << 20;
pub(super) use sift_abi::bytes::range_within;
pub(super) fn alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut u8, SiftError> {
    unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, huge).map(|p| p.cast()) }
}
fn str_chunks(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    e: &CDictsEntry,
    d: *mut CPartDict,
    capacity: usize,
) -> Result<usize, SiftError> {
    unsafe {
        sift_r3_gp_phase_visit(0);
        let sec = sift_r3_del_part_section(part, SEC_DICTS);
        let nchunks = (e.nchunks & 0x0FFF) as u32;
        let (mut pos, mut total, mut used) = (0u64, 0u32, 0usize);
        for _ in 0..nchunks {
            if e.len - pos < 8 {
                return Err(corrupt_err(
                    "A dictionary of the part is cut short.".to_string(),
                ));
            }
            let mut head = [0u32; 2];
            sift_pg_base::host_result!(sift_r3_del_part_read_sec_bytes_try(
                rel,
                part,
                sec,
                e.off + pos,
                8,
                head.as_mut_ptr().cast()
            ))?;
            pos += 8;
            let blen = head[0];
            let nstr = head[1];
            if maxalign_u64(blen as u64) > e.len - pos || nstr > SIFT_DICTS_CHUNK.min(e.n - total) {
                return Err(corrupt_err(
                    "A chunk of a dictionary of the part does not fit it.".to_string(),
                ));
            }
            let mut blob = vec![0u8; (blen as usize).max(1)];
            sift_pg_base::host_result!(sift_r3_del_part_read_sec_bytes_try(
                rel,
                part,
                sec,
                e.off + pos,
                blen as u64,
                blob.as_mut_ptr().cast()
            ))?;
            let mut len = 0usize;
            sift_pg_base::host_result!(sift_r3_gp_cc_strs_bytes_try(
                blob.as_ptr(),
                blen,
                nstr,
                &mut len
            ))?;
            if len > capacity - used {
                return Err(corrupt_err(
                    "A dictionary of the part exceeds the maximum allocation size.".to_string(),
                ));
            }
            if !d.is_null() {
                let dr = &mut *d;
                sift_pg_base::host_result!(sift_r3_gp_cc_decode_strs_into_try(
                    blob.as_ptr(),
                    blen,
                    nstr,
                    dr.off.add(total as usize),
                    dr.bytes.add(used),
                    len + 1
                ))?;
                for j in 0..=nstr as usize {
                    *dr.off.add(total as usize + j) += used as u32;
                }
            }
            total += nstr;
            used += len;
            pos += maxalign_u64(blen as u64);
        }
        if total == 0 || total != e.n {
            return Err(corrupt_err(format!(
                "A dictionary of the part holds {total} strings, its table says {}.",
                e.n
            )));
        }
        Ok(used)
    }
}
pub(super) fn read_str_dict(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dst: *mut HostMemCtx,
    e: &CDictsEntry,
    d: &mut CPartDict,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_gp_phase_visit(1);
        let len = str_chunks(rel, part, e, ptr::null_mut(), u32::MAX as usize)?;
        let offsets = (e.n as usize + 1) * 4;
        let bytes = offsets + len + 1;
        let pin = part_pin(part);
        if !pin.is_null() && dst == CPinPtr(pin.cast()).cx().cast() && !sift_r3_gb_cache_room(bytes)
        {
            sift_r3_gb_pin_uncache(pin.cast());
        }
        let buf = alloc_in(dst, bytes, false, true)?.cast::<c_char>();
        d.off = buf.cast::<u32>();
        d.bytes = buf.add(offsets);
        d.n = e.n;
        let _ = str_chunks(rel, part, e, d, len)?;
        Ok(())
    }
}
pub(super) fn read_fsst_dict(
    dst: *mut HostMemCtx,
    sec: *const u8,
    e: &CDictsEntry,
    d: &mut CPartDict,
) -> Result<(), SiftError> {
    if e.len > u32::MAX as u64 {
        return Err(corrupt_err(
            "The table of symbols of a column of the part is damaged.".to_string(),
        ));
    }
    let mut fsst = ptr::null_mut();
    let nsym = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
        sift_r3_gp_fsst_read_table(dst.cast(), sec, e.len as u32, &mut fsst, output, eb)
    })?;
    if fsst.is_null() {
        return Err(corrupt_err(
            "The table of symbols of a column of the part is damaged.".to_string(),
        ));
    }
    d.fsst = fsst;
    d.n = nsym;
    Ok(())
}
pub(super) fn read_zstd_dict(
    dst: *mut HostMemCtx,
    sec: *const u8,
    e: &CDictsEntry,
    d: &mut CPartDict,
) -> Result<(), SiftError> {
    unsafe {
        if e.len != e.n as u64
            || e.len < MIN_ZSTD_DICTIONARY_BYTES
            || e.len > SIFT_ZSTD_DICT_MAX_BYTES as u64
        {
            return Err(corrupt_err(format!(
                "The zstd dictionary of a column of the part has a length of {}.",
                e.len
            )));
        }
        let zbytes = alloc_in(dst, e.len as usize, false, true)?.cast::<c_char>();
        sift_pg_base::guard::copy_opt(sec, zbytes.cast::<u8>(), e.len as usize);
        let mut ddict = ptr::null_mut();
        let st = sift_pg_base::host_result!(sift_r3_gp_zstd_create_ddict_try(
            dst.cast(),
            zbytes,
            e.len,
            &mut ddict
        ));
        if let Err(error) = st {
            scope_free(zbytes);
            return Err(error);
        }
        if ddict.is_null() {
            scope_free(zbytes);
            if sift_host_colz_available(SIFT_CC_ALG_ZSTD) {
                return Err(corrupt_err(
                    "The zstd dictionary of a column of the part does not load.".to_string(),
                ));
            }
            return Err(unsupported_err(
                "sift part requires zstd dictionary support",
                "Install, on every node that reads the index, the pg_sift release that wrote it (built with zstd).",
            ));
        }
        d.zstd_ddict = ddict;
        d.bytes = zbytes;
        d.n = e.n;
        Ok(())
    }
}
pub(crate) fn part_dicts_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*const CPartDicts, SiftError> {
    unsafe {
        let slot = part_dicts_slot(part);
        let existing = *slot;
        let sec = sift_r3_del_part_section(part, SEC_DICTS);
        if sec.is_null() || !existing.is_null() {
            return Ok(existing);
        }
        let slen = sec_len(sec);
        if slen < 8 {
            return Err(corrupt_err(
                "The dictionaries of the part are shorter than their table.".to_string(),
            ));
        }
        let mut hdr = [0u32; 2];
        sift_pg_base::host_result!(sift_r3_del_part_read_sec_bytes_try(
            rel,
            part,
            sec,
            0,
            8,
            hdr.as_mut_ptr().cast()
        ))?;
        let ncols = part_ncols(part) as u32;
        let len = (hdr[0] as u64) * (core::mem::size_of::<CDictsEntry>() as u64);
        if hdr[0] > ncols || len > slen - 8 {
            return Err(corrupt_err(
                "The dictionaries of the part are shorter than their table.".to_string(),
            ));
        }
        let cx = sift_r3_gp_chunk_context(part.cast());
        let out = alloc_in(cx.cast(), core::mem::size_of::<CPartDicts>(), true, false)?
            .cast::<CPartDicts>();
        let dir = alloc_in(cx.cast(), (len as usize).max(1), false, false)?.cast::<CDictsEntry>();
        let d = alloc_in(
            cx.cast(),
            (hdr[0].max(1) as usize) * core::mem::size_of::<CPartDict>(),
            true,
            false,
        )?
        .cast::<CPartDict>();
        sift_pg_base::host_result!(sift_r3_del_part_read_sec_bytes_try(
            rel,
            part,
            sec,
            8,
            len,
            dir.cast()
        ))?;
        let entries = sift_pg_base::guard::opt_slice(dir, hdr[0] as usize);
        let dictionaries = sift_pg_base::guard::opt_slice_mut(d, entries.len());
        for (e, dictionary) in entries.iter().zip(dictionaries) {
            if (e.col as u32) >= ncols || e.off < 8 + len || e.off > slen || e.len > slen - e.off {
                return Err(corrupt_err(
                    "A dictionary of the part lies outside its section.".to_string(),
                ));
            }
            let kind = e.nchunks >> 12;
            if kind > SIFT_DICT_KIND_ZSTD {
                return Err(corrupt_err(format!(
                    "A dictionary of the part is of the kind {kind}, which this release does not know."
                )));
            }
            dictionary.col = e.col;
            dictionary.kind = kind as u8;
        }
        let dicts = &mut *out;
        dicts.n = hdr[0] as i32;
        dicts.dir = dir;
        dicts.d = d;
        *slot = out;
        Ok(out)
    }
}
pub(super) fn part_dict_load_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    col: c_int,
    kind: u16,
) -> Result<*const CPartDict, SiftError> {
    unsafe {
        let ds = part_dicts_impl(rel, part)?;
        if ds.is_null() {
            return Ok(ptr::null());
        }
        let dsr = &*ds;
        for i in 0..dsr.n as usize {
            let (d, e) = (&mut *dsr.d.add(i), &*dsr.dir.add(i));
            if i32::from(d.col) != col || u16::from(d.kind) != kind {
                continue;
            }
            if d.n != 0 {
                sift_r3_gp_cache_stats_dict(true);
                return Ok(d);
            }
            sift_r3_gp_cache_stats_dict(false);
            let sec = sift_r3_del_part_section(part, SEC_DICTS);
            let part_cx = sift_r3_gp_chunk_context(part.cast());
            let mut bytes = Vec::new();
            if kind != SIFT_DICT_KIND_STR {
                bytes.resize((e.len as usize).max(1), 0u8);
                crate::f2::storage::part::base::read::part_read_section_bytes_impl(
                    rel,
                    part,
                    sec.cast(),
                    e.off,
                    e.len,
                    bytes.as_mut_ptr().cast(),
                )?;
            }
            let mut decoded = *d;
            match kind {
                SIFT_DICT_KIND_STR => read_str_dict(rel, part, part_cx.cast(), e, &mut decoded)?,
                SIFT_DICT_KIND_FSST => {
                    read_fsst_dict(part_cx.cast(), bytes.as_ptr(), e, &mut decoded)?
                }
                SIFT_DICT_KIND_ZSTD => {
                    read_zstd_dict(part_cx.cast(), bytes.as_ptr(), e, &mut decoded)?
                }
                _ => {}
            }
            d.off = decoded.off;
            d.bytes = decoded.bytes;
            d.fsst = decoded.fsst;
            d.zstd_ddict = decoded.zstd_ddict;
            d.n = decoded.n;
            sift_r3_gb_cache_resync_cx(part_cx.cast());
            let pin = part_pin(part);
            if !sift_r3_gb_cache_commit() && !pin.is_null() {
                sift_r3_gb_pin_uncache(pin.cast());
            }
            return Ok(d);
        }
        Ok(ptr::null())
    }
}
#[inline]
fn granule_prefix_len(base: u64, hdrlen: u32, len: u32) -> u32 {
    let rem =
        (SIFT_PAGE_PAYLOAD as u64) - ((base + hdrlen as u64 - 1) % (SIFT_PAGE_PAYLOAD as u64)) - 1;
    hdrlen + ((len - hdrlen) as u64).min(rem) as u32
}
pub(super) fn read_granule_ranges(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ranges: &mut [CByteRange],
    rec: *mut c_char,
) -> Result<(), SiftError> {
    if ranges.len() > 1 {
        sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.off);
    }
    let coalesce_page = part_wide(part).is_null() && part_remote(part).is_null();
    let mut nr = 0usize;
    for i in 0..ranges.len() {
        let cur = ranges[i];
        if nr > 0 {
            let prev = &mut ranges[nr - 1];
            let prev_end = prev.off + prev.len as u64;
            if cur.off <= prev_end
                || (coalesce_page
                    && (cur.off / (SIFT_PAGE_PAYLOAD as u64))
                        == ((prev_end - 1) / (SIFT_PAGE_PAYLOAD as u64)))
            {
                let new_end = prev_end.max(cur.off + cur.len as u64);
                prev.len = (new_end - prev.off) as u32;
                continue;
            }
        }
        ranges[nr] = cur;
        nr += 1;
    }
    if nr > 0 {
        unsafe {
            host_result!(sift_r3_gp_part_read_ranges_try(
                rel,
                part,
                ranges.as_ptr(),
                nr as i32,
                rec.cast(),
                SIFT_IOS_SELECTIVE
            ))
        }?;
    }
    Ok(())
}
pub(crate) fn part_aux(
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*mut CPartAux, SiftError> {
    unsafe {
        let slot = part_aux_slot(part);
        let mut a = *slot;
        if a.is_null() {
            let cx = sift_r3_gp_chunk_context(part.cast());
            a = alloc_in(cx.cast(), core::mem::size_of::<CPartAux>(), true, false)?
                .cast::<CPartAux>();
            let aux = &mut *a;
            aux.cx = cx.cast();
            *slot = a;
        }
        Ok(a)
    }
}
pub(crate) fn part_tid_ends_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*const u32, SiftError> {
    unsafe {
        let a = &mut *part_aux(part)?;
        if !a.tid_end.is_null() {
            return Ok(a.tid_end);
        }
        let sec = sift_r3_del_part_section(part, SEC_TID_OFFSETS);
        let ng = part_ngranules(part) as u64;
        if sec.is_null() || sec_len(sec) != ng * 4 {
            return Err(corrupt_err(
                "The part has no _tid offset for each of its granules.".to_string(),
            ));
        }
        let mut kept = ptr::null_mut();
        sift_r3_gp_part_read_sec_kept_try(rel, part, sec, 0, sec_len(sec), a.cx, &mut kept)?;
        a.tid_end = kept.cast();
        Ok(a.tid_end)
    }
}
pub(super) fn part_read_gdesc_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
) -> Result<CGranuleDesc, SiftError> {
    unsafe {
        let ds = sift_r3_del_part_section(part, SEC_GRANULE_DIR);
        let ng = part_ngranules(part);
        if ds.is_null() || sec_len(ds) != (ng as u64) * 64 || g >= ng {
            return Err(corrupt_err(format!(
                "The granule directory of the part does not hold granule {g}."
            )));
        }
        let mut d = <CGranuleDesc as FromZeros>::new_zeroed();
        crate::f2::storage::part::base::read::part_read_section_bytes_impl(
            rel,
            part,
            ds.cast(),
            (g as u64) * 64,
            64,
            (&raw mut d).cast(),
        )?;
        Ok(d)
    }
}
pub(super) fn lazy_granule_init(
    part: *const sift_pg_col::host::types::CSiftPart,
    gs: *const crate::storage::part::base::CSecDirEntry,
    g: u32,
    gd: *const CGranuleDesc,
    lg: &mut CLazyGranule,
) -> Result<(), SiftError> {
    unsafe {
        if !sift_part_granule_fits(part, gs.cast(), gd) {
            return Err(corrupt_err(format!(
                "Granule {g} of the part is outside its section."
            )));
        }
        let nchunks = part_ncols(part) as u32 + 1;
        let hdrlen = part_granule_hdrlen(part);
        let data_len = gd_data_len(gd);
        let base = sec_off(gs.cast()) + gd_data_off(gd);
        let prefix_len = if !part_remote(part).is_null() || !part_wide(part).is_null() {
            hdrlen
        } else if (data_len as u64) <= (SIFT_PAGE_PAYLOAD as u64) * 2 {
            data_len
        } else {
            granule_prefix_len(base, hdrlen, data_len)
        };
        lg.part = part.cast();
        lg.gd = *gd;
        lg.base = base;
        lg.prefix_len = prefix_len;
        lg.nchunks = nchunks;
        lg.loaded = scope_alloc(nchunks as usize, true)?.cast();
        Ok(())
    }
}
pub(super) fn lazy_chunk_ref(
    lg: &CLazyGranule,
    chunks_arr: *const CChunkRef,
    hdrlen: u32,
    chunk: c_int,
) -> Result<Option<(CChunkRef, u64)>, SiftError> {
    unsafe {
        if chunk < 0 || (chunk as u32) >= lg.nchunks {
            return Err(corrupt_err(format!(
                "Chunk {chunk} is not in a granule of {} chunks.",
                lg.nchunks
            )));
        }
        if sift_pg_base::guard::opt_slice(lg.loaded, lg.nchunks as usize)[chunk as usize] {
            return Ok(None);
        }
        let r = sift_pg_base::guard::opt_slice(chunks_arr, lg.nchunks as usize)[chunk as usize];
        let end = (r.off as u64) + (r.len as u64);
        if end > gd_data_len(&lg.gd) as u64 || r.off < hdrlen {
            return Err(corrupt_err(format!(
                "Chunk {chunk} of a granule lies outside it."
            )));
        }
        Ok(Some((r, end)))
    }
}
pub(super) fn lazy_load_impl(
    rel: *mut HostRel,
    lg: &mut CLazyGranule,
    chunks: *const c_int,
    n: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        let hdrlen = 16 + lg.nchunks * 16;
        let chunks_arr = lg.rec.add(16).cast::<CChunkRef>();
        let mut ranges = Vec::with_capacity(n.max(1) as usize);
        let mut bytes = 0u64;
        for &ci in sift_pg_base::guard::opt_slice(chunks, n.max(0) as usize) {
            let Some((r, end)) = lazy_chunk_ref(lg, chunks_arr, hdrlen, ci)? else {
                continue;
            };
            sift_pg_base::guard::opt_slice_mut(lg.loaded, lg.nchunks as usize)[ci as usize] = true;
            let from = r.off.max(lg.prefix_len);
            if (from as u64) < end {
                ranges.push(CByteRange {
                    off: lg.base + from as u64,
                    len: (end - from as u64) as u32,
                    dst_off: from,
                });
                bytes += end - from as u64;
            }
        }
        read_granule_ranges(rel, lg.part.cast(), &mut ranges, lg.rec)?;
        Ok(bytes)
    }
}
pub(super) fn read_granule_into_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
) -> Result<(), SiftError> {
    let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
    if !sift_part_granule_fits(part, gs, d) {
        return Err(corrupt_err(format!(
            "Granule {g} of the part is outside its section."
        )));
    }
    let nchunks = part_ncols(part) as u32 + 1;
    let hdrlen = part_granule_hdrlen(part);
    let data_len = gd_data_len(d);
    let base = sec_off(gs) + gd_data_off(d);
    let is_sec_inline = (unsafe { (*gs.cast::<crate::storage::part::base::CSecDirEntry>()).flags }
        & crate::storage::part::base::SIFT_SEC_FLAG_INLINE)
        != 0;
    let prefix = if want.is_null() || is_sec_inline {
        data_len
    } else if part_remote(part).is_null() && part_wide(part).is_null() {
        granule_prefix_len(base, hdrlen, data_len)
    } else {
        hdrlen
    };
    unsafe {
        if is_sec_inline {
            sift_pg_base::host_result!(sift_r3_del_part_read_sec_bytes_try(
                rel,
                part,
                gs,
                gd_data_off(d),
                prefix as u64,
                rec.cast(),
            ))?;
        } else {
            sift_r3_gp_part_read_bytes_try(rel, part, base, prefix as u64, rec.cast())?;
        }
    }
    if !want.is_null() {
        unsafe {
            if !sift_part_granule_head_ok(part, rec, d) {
                return Err(corrupt_err(format!(
                    "Granule {g} of the part does not start with its header."
                )));
            }
            let chunks_arr = rec.add(16).cast::<CChunkRef>();
            let chunks = sift_pg_base::guard::opt_slice(chunks_arr, nchunks as usize);
            let wanted = sift_pg_base::guard::opt_slice(want, nchunks as usize - 1);
            let mut take = vec![false; nchunks as usize];
            take[0] = true;
            for c in 1..nchunks as usize {
                if wanted[c - 1] {
                    take[c] = true;
                    let fl = chunks[c].flags;
                    let grp = ((fl >> SIFT_CHUNK_GROUP_SHIFT) as usize) + 1;
                    if (fl & SIFT_CHUNK_ELEMS) != 0 && grp < nchunks as usize {
                        take[grp] = true;
                    }
                }
            }
            let mut ranges = Vec::with_capacity(nchunks as usize);
            for (c, &should_take) in take.iter().enumerate().take(nchunks as usize) {
                if !should_take {
                    continue;
                }
                let r = chunks[c];
                let end = (r.off as u64) + (r.len as u64);
                if end > data_len as u64 || r.off < hdrlen {
                    return Err(corrupt_err(format!(
                        "Chunk {c} of granule {g} lies outside it."
                    )));
                }
                let from = r.off.max(prefix);
                if (from as u64) < end {
                    ranges.push(CByteRange {
                        off: base + from as u64,
                        len: (end - from as u64) as u32,
                        dst_off: from,
                    });
                }
            }
            read_granule_ranges(rel, part, &mut ranges, rec)?;
        }
    }
    Ok(())
}
pub fn sift_part_granule_fits(
    part: *const sift_pg_col::host::types::CSiftPart,
    gs: *const c_void,
    gd: *const CGranuleDesc,
) -> bool {
    if gs.is_null() {
        return false;
    }
    let off = gd_data_off(gd);
    let len = gd_data_len(gd);
    let nr = gd_nrows(gd);
    range_within(off, len as u64, sec_len(gs))
        && part_granule_hdrlen(part) <= len
        && nr > 0
        && (nr as u32) <= (SIFT_GRANULE_ROWS as u32)
}
pub unsafe fn sift_part_granule_head_ok(
    part: *const sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    gd: *const CGranuleDesc,
) -> bool {
    let (magic, nrows, nchunks) = unsafe {
        (
            rec.cast::<u32>().read_unaligned(),
            rec.add(4).cast::<u16>().read_unaligned(),
            rec.add(6).cast::<u16>().read_unaligned(),
        )
    };
    magic == SIFT_GRANULE_MAGIC && nchunks == part_ncols(part) + 1 && nrows == gd_nrows(gd)
}
