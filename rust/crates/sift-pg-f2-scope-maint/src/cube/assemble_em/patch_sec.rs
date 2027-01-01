use super::*;
use crate::cube::abi::Record;
use crate::cube::abi::Section;
use crate::cube::native_v3::v3_route_hdr;
use crate::cube::out::ScopeOut;
pub(super) unsafe fn read_sec_footer(
    sec: Section<'_>,
    rec_size: u32,
    nrec_out: &mut u32,
    recs_off_out: &mut u64,
    pool_out: &mut u64,
    off64_out: Option<&mut bool>,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok_out = false;
    let slen = sec.len();
    if slen < 16 {
        return Ok(());
    }
    let mut f = [0u32; 2];
    let mut pool = 0u64;
    sec.read_slice(slen - 16, &mut f)?;
    sec.read(slen - 8).map(|v| pool = v)?;
    let is_off64 = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
    let extra = if is_off64 { u64::from(f[0]) * 4 } else { 0 };
    let rbytes = u64::from(f[0]) * u64::from(rec_size);
    if rbytes > slen - 16 || extra > slen - 16 - rbytes || pool > slen - 16 - extra - rbytes {
        return Ok(());
    }
    *nrec_out = f[0];
    *recs_off_out = slen - 16 - extra - rbytes;
    *pool_out = pool;
    if let Some(o64) = off64_out {
        *o64 = is_off64;
    }
    *ok_out = true;
    Ok(())
}
unsafe fn sec_key_bound(
    sec: Section<'_>,
    recs_off: u64,
    mut lo: u32,
    nrec: u32,
    rec_size: u32,
    key_ord: u32,
    upper: bool,
) -> Result<u32, sift_host::SiftError> {
    let (hi, rsz) = (nrec, u64::from(rec_size));
    let read_ko = |idx: u32| -> Result<u32, sift_host::SiftError> { sec.read(recs_off + u64::from(idx) * rsz) };
    if lo < nrec {
        let ko = read_ko(lo)?;
        if (!upper && ko >= key_ord) || (upper && ko > key_ord) {
            return Ok(lo);
        }
        if upper && ko == key_ord {
            let scan_end = nrec.min(lo + 8);
            for p in lo + 1..scan_end {
                let ko = read_ko(p)?;
                if ko > key_ord {
                    return Ok(p);
                }
            }
            lo = scan_end;
        }
    }
    Ok(sift_host::sort::try_partition_point_usize(lo as usize, hi as usize, |mid| {
        let ko = read_ko(mid as u32)?;
        Ok(ko < key_ord || (upper && ko == key_ord))
    })? as u32)
}
pub(super) unsafe fn patch_desc_section(
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    old_sec: Section<'_>,
    pat_sec: Section<'_>,
    snap: &SiftRefreshJobSnapC,
    rec_size: u32,
    is_year: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut old_nrec, mut pat_nrec, mut old_roff, mut old_pool) = (0u32, 0u32, 0u64, 0u64);
        let (mut pat_roff, mut pat_pool, mut ok1, mut ok2) = (0u64, 0u64, false, false);
        read_sec_footer(old_sec, rec_size, &mut old_nrec, &mut old_roff, &mut old_pool, None, &mut ok1)?;
        read_sec_footer(pat_sec, rec_size, &mut pat_nrec, &mut pat_roff, &mut pat_pool, None, &mut ok2)?;
        if !ok1 || !ok2 {
            return Err(crate::err_of(
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: malformed descriptor section footer",
            ));
        }
        let mut s = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s)?;
        let (mut delta, mut pool) = (0u64, 0u64);
        emit_concat_pool(out, s, old_sec, old_pool, pat_sec, pat_pool, &mut delta, &mut pool)?;
        let rsz = u64::from(rec_size);
        let (mut new_nrec, mut cur, mut pi) = (0u32, 0u32, 0u32);
        let stream_old_recs =
            |out: &mut dyn ScopeOut, from: u32, count: u32, out_n: &mut u32| -> Result<(), sift_host::SiftError> {
                if count == 0 {
                    return Ok(());
                }
                sift_rs_f2a_scope_stream_range(out, old_sec, old_roff + u64::from(from) * rsz, u64::from(count) * rsz)?;
                *out_n += count;
                Ok(())
            };
        let plans_s = sift_pg_base::guard::opt_slice(snap.plans, (snap.nplans) as usize);
        for ip in 0..snap.nplans {
            let ord = plans_s[ip as usize].old_ord;
            let lo = sec_key_bound(old_sec, old_roff, cur, old_nrec, rec_size, ord, false)?;
            let hi = sec_key_bound(old_sec, old_roff, lo, old_nrec, rec_size, ord, true)?;
            stream_old_recs(&mut *out, cur, lo.saturating_sub(cur), &mut new_nrec)?;
            for idx in pi..pat_nrec {
                let ko: u32 = pat_sec.read(pat_roff + u64::from(idx) * rsz)?;
                if ko < ip {
                    pi = idx + 1;
                    continue;
                }
                if ko > ip {
                    break;
                }
                if is_year {
                    patch_copy_rec::<SiftScopeYearCellC>(pat_sec, pat_roff, idx, &mut *out, |c| {
                        c.key_ord = ord;
                        c.cube_off += delta;
                    })?;
                } else {
                    patch_copy_rec::<SiftScopeDayBlockEntryC>(pat_sec, pat_roff, idx, &mut *out, |e| {
                        e.key_ord = ord;
                        e.off += delta;
                    })?;
                }
                new_nrec += 1;
                pi = idx + 1;
            }
            cur = hi;
        }
        stream_old_recs(&mut *out, cur, old_nrec.saturating_sub(cur), &mut new_nrec)?;
        crate::f2::cube::common::write_sec_footer(out, new_nrec, 0, pool)?;
        sift_emit_end_section(out, dir, nsec, s);
        Ok(())
    }
}
fn patch_copy_rec<T: Record>(
    pat_sec: Section<'_>,
    pat_roff: u64,
    pi: u32,
    out: &mut dyn ScopeOut,
    patch: impl FnOnce(&mut T),
) -> Result<(), sift_host::SiftError> {
    let sz = size_of::<T>() as u64;
    let mut rec: T = pat_sec.read(pat_roff + u64::from(pi) * sz)?;
    patch(&mut rec);
    out.put(&rec)
}
#[inline]
pub(super) unsafe fn begin_concat_sec(
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    tag: u16,
    a: Section<'_>,
    a_len: u64,
    b: Section<'_>,
    b_len: u64,
    start_out: &mut u64,
    delta_out: &mut u64,
    pool_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, start_out)?;
        emit_concat_pool(out, *start_out, a, a_len, b, b_len, delta_out, pool_out)
    }
}
pub(super) unsafe fn build_patched_pcontrib_pool(
    old: &SiftScopeMetaC,
    pat_sec: Section<'_>,
    snap: &SiftRefreshJobSnapC,
    pc_pool: *mut SiftScopePoolC,
) -> Result<Section<'static>, sift_host::SiftError> {
    unsafe {
        let oldr = old;
        let (old_blob_len, old_dir_off, old_nentries) = v3_route_hdr(old)?
            .filter(|h| h.nentries > 0)
            .map_or((0, 0, 0), |h| (h.payload_bytes, h.entries_off, h.nentries));
        let (pat_dir_off, pat_nentries) =
            pcontrib_hdr(pat_sec)?.filter(|h| h.nentries > 0).map_or((0, 0), |h| (h.dir_off, h.nentries));
        if old_nentries == 0 && pat_nentries == 0 {
            return Ok(Section::EMPTY);
        }
        let append_or_borrow = |sec: Section<'_>, off: u64, len: u64| -> Result<(), sift_host::SiftError> {
            if len == 0 { Ok(()) } else { pool_take(pc_pool, sec, off, len) }
        };
        append_or_borrow(oldr.part_cubes.get(), 0, old_blob_len)?;
        let pc_delta = (&*pc_pool).len;
        append_or_borrow(pat_sec, 0, pat_dir_off)?;
        let dir_off = (&*pc_pool).len;
        let esz = size_of::<SiftScopePartContribEntryC>() as u64;
        let (mut out_n, mut cur, mut pi) = (0u32, 0u32, 0u32);
        let append_old_entries = |from: u32, count: u32, out_n: &mut u32| -> Result<(), sift_host::SiftError> {
            if count == 0 {
                return Ok(());
            }
            append_or_borrow(oldr.key_part_route.get(), old_dir_off + u64::from(from) * esz, u64::from(count) * esz)?;
            *out_n += count;
            Ok(())
        };
        let plans_s = sift_pg_base::guard::opt_slice(snap.plans, (snap.nplans) as usize);
        for ip in 0..snap.nplans {
            let ord = plans_s[ip as usize].old_ord;
            if old_nentries > 0 {
                let lo =
                    sec_key_bound(oldr.key_part_route.get(), old_dir_off, cur, old_nentries, esz as u32, ord, false)?;
                let hi =
                    sec_key_bound(oldr.key_part_route.get(), old_dir_off, lo, old_nentries, esz as u32, ord, true)?;
                append_old_entries(cur, lo.saturating_sub(cur), &mut out_n)?;
                cur = hi;
            }
            for idx in pi..pat_nentries {
                let mut pe: SiftScopePartContribEntryC = pat_sec.read(pat_dir_off + u64::from(idx) * esz)?;
                if pe.key_ord < ord {
                    pi = idx + 1;
                    continue;
                }
                if pe.key_ord > ord {
                    break;
                }
                pe.cube_off += pc_delta;
                sift_rs_f2a_scpool_append(pc_pool, ptr::from_ref(&pe).cast(), esz)?;
                out_n += 1;
                pi = idx + 1;
            }
        }
        append_old_entries(cur, old_nentries.saturating_sub(cur), &mut out_n)?;
        if out_n > 0 {
            let hdr = SiftScopePartContribHdrC { magic: SIFT_PART_CONTRIB_MAGIC, nentries: out_n, dir_off };
            sift_rs_f2a_scpool_append(
                pc_pool,
                ptr::from_ref(&hdr).cast(),
                size_of::<SiftScopePartContribHdrC>() as u64,
            )?;
            sift_rs_f2a_scpool_seal(pc_pool)?;
            return Ok(sift_scpool_section(pc_pool));
        }
        Ok(Section::EMPTY)
    }
}
pub(super) fn emit_concat_pool(
    out: &mut dyn ScopeOut,
    sec_start: u64,
    a: Section<'_>,
    a_len: u64,
    b: Section<'_>,
    b_len: u64,
    delta_out: &mut u64,
    pool_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    if a_len > 0 {
        sift_rs_f2a_scope_stream_range(out, a, 0, a_len)?;
    }
    out.pad()?;
    *delta_out = out.len() - sec_start;
    if b_len > 0 {
        sift_rs_f2a_scope_stream_range(out, b, 0, b_len)?;
    }
    *pool_out = out.len() - sec_start;
    out.pad()
}
