mod tail;
pub use self::tail::{sift_r3_part_read_nonnull_rows, sift_r3_part_read_tstride, sift_r3_part_read_vers};
use super::read::*;
use super::*;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::base::sift_f2d_mcxt_create;
use crate::f2::storage::abi::granule::CGranuleView;
use crate::f2::storage::abi::granule_gp::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS, sift_r3_mcxt_current,
};
use crate::f2::storage::abi::plain::Plain;
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::common::{corrupt_err, maxalign_u64, scope_alloc};
use crate::f2::storage::granule::dec::{
    sift_r3_chunk_nonnull_rows, sift_r3_chunk_validity_len, sift_r3_granule_nonnull_rows,
};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::api::open_part;
use crate::f2::storage::part::base::read::{alloc_bytes, keep_records};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;
/// A copy of `records` for the caller, in the current memory context.
fn scope_records<T: Plain>(records: &[T]) -> Result<*mut [T], SiftError> {
    let out = scope_alloc(size_of_val(records), false)?.cast::<T>();
    // SAFETY: the memory was just allocated for these records.
    unsafe { write_slice(out, records) };
    Ok(ptr::slice_from_raw_parts_mut(out, records.len()))
}
pub unsafe fn sift_r3_part_dicts(
    rel: *mut HostRel,
    part: *const CSiftPart,
    out: *mut *const CPartDicts,
) -> Result<(), SiftError> {
    unsafe { *out = part_dicts(&*rel, open_part(part)?)?.map_or(ptr::null(), |dicts| dicts.as_ptr()) };
    Ok(())
}
/// The number of strings in the dictionary of each column; null when the part has no dictionaries.
pub fn part_dict_strings(rel: &HostRel, part: PartViewRef<'_>) -> Result<*mut u32, SiftError> {
    let Some(dicts) = part_dicts(rel, part)? else { return Ok(ptr::null_mut()) };
    let mut n = vec![0u32; usize::from(part.ncols()).max(1)];
    for e in dicts.entries().iter().filter(|e| e.nchunks >> 12 == SIFT_DICT_KIND_STR) {
        n[usize::from(e.col)] = e.n;
    }
    Ok(scope_records(&n)?.cast())
}
fn check_ascending(dict: StrDict<'_>, col: u16) -> Result<(), SiftError> {
    match dict.iter().zip(dict.iter().skip(1)).position(|(before, string)| before >= string) {
        None => Ok(()),
        Some(i) => Err(corrupt_err(format!(
            "The strings of the dictionary of column {col} of the part do not ascend at string {}.",
            i + 1
        ))),
    }
}
/// Decodes every dictionary of the part and checks the order of its strings.
pub fn part_dicts_verify(rel: &HostRel, part: PartViewRef<'_>) -> Result<(), SiftError> {
    let (Some(dicts), Some(sec)) = (part_dicts(rel, part)?, part.section(SEC_DICTS)) else { return Ok(()) };
    for (i, e) in dicts.entries().iter().enumerate() {
        sift_pg_base::pg::error::check_interrupts()?;
        let (col, kind) = (e.col, dicts.get(i).kind);
        // SAFETY: the context is made here, is the current one while a dictionary is decoded, and is deleted after the
        // last use of what lies in it.
        unsafe {
            let cx = sift_f2d_mcxt_create(sift_r3_mcxt_current(), c"sift f2 check dictionary".as_ptr())?;
            let mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let checked =
                read_dict(rel, sec, &*cx, e, CPartDict { col, kind, ..CPartDict::new_zeroed() }).and_then(|d| {
                    if u16::from(kind) == SIFT_DICT_KIND_STR { check_ascending(StrDict::new(&d), col) } else { Ok(()) }
                });
            drop(mcxt);
            pg_mcxt_delete(cx);
            checked?;
        }
    }
    Ok(())
}
pub unsafe fn sift_r3_part_dicts_verify(rel: *mut HostRel, part: *const CSiftPart) -> Result<(), SiftError> {
    unsafe { part_dicts_verify(&*rel, open_part(part)?) }
}
pub unsafe fn sift_r3_part_dict_load(
    rel: *mut HostRel,
    part: *const CSiftPart,
    col: c_int,
    kind: u16,
    out: *mut *const CPartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = part_dict_load(&*rel, open_part(part)?, col, kind)?;
            Ok(())
        })
    }
}
/// The dictionaries of the part with every one decoded.
pub(crate) fn part_codec_dicts<'a>(rel: &HostRel, part: PartViewRef<'a>) -> Result<Option<Dicts<'a>>, SiftError> {
    let dicts = part_dicts(rel, part)?;
    for e in dicts.iter().flat_map(|dicts| dicts.entries()) {
        part_dict_load(rel, part, c_int::from(e.col), e.nchunks >> 12)?;
    }
    Ok(dicts)
}
pub unsafe fn sift_r3_part_codec_dicts(
    rel: *mut HostRel,
    part: *const CSiftPart,
    out: *mut *const CPartDicts,
) -> Result<(), SiftError> {
    unsafe { *out = part_codec_dicts(&*rel, open_part(part)?)?.map_or(ptr::null(), |dicts| dicts.as_ptr()) };
    Ok(())
}
/// The descriptors of all granules, in the current memory context.
pub fn part_granule_dir(rel: &HostRel, part: PartViewRef<'_>) -> Result<*mut [CGranuleDesc], SiftError> {
    let ng = part.ngranules() as usize;
    let dir = part.section(SEC_GRANULE_DIR).map(|sec| sec.read(rel)).transpose()?;
    // SAFETY: the counter takes nothing.
    unsafe { sift_r3_gp_count_gdir_load() };
    match dir {
        Some(dir) if dir.len() == ng * size_of::<CGranuleDesc>() => {
            Ok(ptr::slice_from_raw_parts_mut(dir.cast::<CGranuleDesc>(), ng))
        }
        _ => {
            let len = dir.map_or(0, |dir| dir.len());
            Err(corrupt_err(format!("The granule directory of the part holds {len} bytes for {ng} granules.")))
        }
    }
}
pub unsafe fn sift_r3_part_granule_dir(
    rel: *mut HostRel,
    part: *const CSiftPart,
    out: *mut *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = part_granule_dir(&*rel, open_part(part)?)?.cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_part_read_gdesc(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    out: *mut CGranuleDesc,
) -> Result<(), SiftError> {
    unsafe { *out = part_read_gdesc(&*rel, open_part(part)?, g)? };
    Ok(())
}
/// The flags of the wanted columns; null wants all.
unsafe fn wanted<'a>(part: PartViewRef<'_>, want: *const bool) -> Option<&'a [bool]> {
    (!want.is_null()).then(|| unsafe { opt_slice(want, usize::from(part.ncols())) })
}
/// `rec` takes `d.data_len` bytes.
pub unsafe fn sift_r3_part_read_granule_into(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
) -> Result<(), SiftError> {
    unsafe {
        let (part, d) = (open_part(part)?, &*d);
        read_granule_into(&*rel, part, g, wanted(part, want), d, opt_slice_mut(rec.cast(), d.data_len as usize))
    }
}
/// Reads the granule `g` with its descriptor into the current memory context.
pub fn part_read_granule(
    rel: &HostRel,
    part: PartViewRef<'_>,
    g: u32,
    want: Option<&[bool]>,
) -> Result<(CGranuleDesc, *mut [u8]), SiftError> {
    let d = part_read_gdesc(rel, part, g)?;
    if granule_section(part, &d).is_none() {
        return Err(corrupt_err(format!("Granule {g} of the part is outside its section.")));
    }
    let rec = alloc_bytes(None, d.data_len as usize)?;
    // SAFETY: the memory was just allocated and nothing else names it.
    read_granule_into(rel, part, g, want, &d, unsafe { &mut *rec })?;
    Ok((d, rec))
}
pub unsafe fn sift_r3_part_read_granule_cols(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    desc: *mut CGranuleDesc,
    out: *mut *mut c_char,
) -> Result<(), SiftError> {
    unsafe {
        let part = open_part(part)?;
        let (d, rec) = part_read_granule(&*rel, part, g, wanted(part, want))?;
        (*desc, *out) = (d, rec.cast());
    }
    Ok(())
}
pub unsafe fn sift_r3_lazy_granule_open_desc(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut CLazyGranule,
) -> Result<(), SiftError> {
    unsafe {
        let lg = &mut *lg;
        let part = open_part(part)?;
        lazy_granule_init(part, g, &*gd, lg)?;
        lg.rec = alloc_bytes(None, lg.gd.data_len as usize)?.cast();
        let rec = lazy_rec(lg);
        part.read_bytes(&*rel, lg.base, &mut rec[..lg.prefix_len as usize])?;
        if !granule_head_ok(part, rec, &lg.gd) {
            return Err(corrupt_err(format!("Granule {g} of the part does not start with its header.")));
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_lazy_granule_open_batch(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    granules: *const u32,
    n: c_int,
    batch: *mut CLazyGranule,
) -> Result<(), SiftError> {
    unsafe {
        let (rel, part) = (&*rel, open_part(part)?);
        let nu = n as usize;
        let granules = sift_pg_base::guard::opt_slice(granules, nu);
        let batch = sift_pg_base::guard::opt_slice_mut(batch, nu);
        for (i, &g) in granules.iter().enumerate() {
            lazy_granule_init(part, g, &*dir.add(g as usize), &mut batch[i])?;
        }
        let mut from = 0usize;
        while nu > from {
            let g0 = granules[from];
            let first_sz = maxalign_u64(u64::from(batch[from].gd.data_len)) as usize;
            if first_sz > GRANULE_BATCH_BYTES {
                let b = &mut batch[from];
                b.rec = alloc_bytes(None, b.gd.data_len as usize)?.cast();
                let r = CByteRange { off: b.base, len: b.prefix_len, dst_off: 0 };
                let rec = lazy_rec(b);
                part.read_ranges(rel, &[r], rec, SIFT_IOS_SELECTIVE)?;
                if !granule_head_ok(part, rec, &b.gd) {
                    return Err(corrupt_err(format!("Granule {g0} of the part does not start with its header.")));
                }
                from += 1;
            } else {
                let (mut total, mut to) = (0usize, from);
                let mut prefixes = Vec::with_capacity(nu - from);
                for idx in from..nu {
                    let sz = maxalign_u64(u64::from(batch[idx].gd.data_len)) as usize;
                    if (idx > from && total + sz > GRANULE_BATCH_BYTES) || sz > GRANULE_BATCH_BYTES {
                        break;
                    }
                    let b = &batch[idx];
                    prefixes.push(CByteRange { off: b.base, len: b.prefix_len, dst_off: total as u32 });
                    total += sz;
                    to = idx + 1;
                }
                let records = scope_alloc(total.max(1), false)?.cast::<c_char>();
                part.read_ranges(rel, &prefixes, opt_slice_mut(records.cast(), total), SIFT_IOS_SELECTIVE)?;
                for j in from..to {
                    let b = &mut batch[j];
                    b.rec = records.add(prefixes[j - from].dst_off as usize);
                    if !granule_head_ok(part, lazy_rec(b), &b.gd) {
                        let g = granules[j];
                        return Err(corrupt_err(format!("Granule {g} of the part does not start with its header.")));
                    }
                }
                from = to;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_lazy_granule_load(
    rel: *mut HostRel,
    lg: *mut CLazyGranule,
    chunks: *const c_int,
    n: c_int,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe { *out = lazy_load_impl(&*rel, &mut *lg, chunks, n)? };
    Ok(())
}
#[derive(Debug)]
pub struct SiftR3LazyGranuleLoadFramedArgs {
    pub rel: *mut HostRel,
    pub lg: *mut CLazyGranule,
    pub chunks: *const c_int,
    pub n: c_int,
    pub rows: *const u16,
    pub nrows: c_int,
    pub sparse_decodes: *mut u64,
    pub out: *mut u64,
}
pub unsafe fn sift_r3_lazy_granule_load_framed(
    SiftR3LazyGranuleLoadFramedArgs {
        rel,
        lg,
        chunks,
        n,
        rows,
        nrows,
        sparse_decodes,
        out,
    }: SiftR3LazyGranuleLoadFramedArgs,
) -> Result<(), SiftError> {
    unsafe {
        let (rel, lg) = (&*rel, &mut *lg);
        if rows.is_null() || nrows <= 0 || n <= 0 {
            *out = lazy_load_impl(rel, lg, chunks, n)?;
            return Ok(());
        }
        let hdrlen = 16 + lg.nchunks * 16;
        let mut ranges: Vec<CByteRange> = Vec::with_capacity((n as usize * 4).max(32));
        let mut bytes = 0u64;
        for &ci in sift_pg_base::guard::opt_slice(chunks, n.max(0) as usize) {
            let Some((r, end)) = lazy_chunk_ref(lg, hdrlen, ci)? else {
                continue;
            };
            let mut partial = false;
            if let Some((nframes, table_sz)) =
                sift_granule::part::chunk_partial_frame_table(r.enc, r.flags, r.len, r.nnonnull, 8192)
            {
                let table = table_sz as u32;
                let mut need = [0u64; 4];
                let mut nf_need = 0u32;
                for j in 0..nrows as usize {
                    let f = ((*rows.add(j)) as u32) / GRANULE_FRAME_ROWS;
                    if f < nframes && ((need[(f >> 6) as usize] >> (f & 63)) & 1) == 0 {
                        need[(f >> 6) as usize] |= 1u64 << (f & 63);
                        nf_need += 1;
                    }
                }
                if nf_need > 0 && nf_need * 2 < nframes {
                    if r.off + table > lg.prefix_len {
                        let tfrom = r.off.max(lg.prefix_len);
                        let tr =
                            CByteRange { off: lg.base + tfrom as u64, len: (r.off + table) - tfrom, dst_off: tfrom };
                        let mut one = vec![tr];
                        read_granule_ranges(rel, open_part(lg.part.cast())?, &mut one, lazy_rec(lg))?;
                        bytes += tr.len as u64;
                    }
                    let mut fhdr = CChunkFrameHdr::default();
                    sift_pg_base::guard::copy_opt(
                        lg.rec.add(r.off as usize).cast::<u8>(),
                        (&raw mut fhdr).cast::<u8>(),
                        8,
                    );
                    if fhdr.frame_rows == GRANULE_FRAME_ROWS && fhdr.nframes == nframes {
                        let foff = lg.rec.add(r.off as usize + 8).cast::<u32>();
                        let mut run_start = nframes;
                        for f in 0..=nframes {
                            let w = f < nframes && ((need[(f >> 6) as usize] >> (f & 63)) & 1) != 0;
                            if w {
                                if run_start == nframes {
                                    run_start = f;
                                }
                            } else if run_start < nframes {
                                let (lo, hi) = (
                                    foff.add(run_start as usize).read_unaligned(),
                                    foff.add(f as usize).read_unaligned(),
                                );
                                if lo <= hi && hi <= r.len - table {
                                    let abs_lo = r.off + table + lo;
                                    let abs_hi = r.off + table + hi;
                                    let rfrom = abs_lo.max(lg.prefix_len);
                                    if rfrom < abs_hi {
                                        ranges.push(CByteRange {
                                            off: lg.base + rfrom as u64,
                                            len: abs_hi - rfrom,
                                            dst_off: rfrom,
                                        });
                                        bytes += (abs_hi - rfrom) as u64;
                                    }
                                }
                                run_start = nframes;
                            }
                        }
                        partial = true;
                        if !sparse_decodes.is_null() {
                            *sparse_decodes += 1;
                        }
                    }
                }
            }
            if !partial {
                *lg.loaded.add(ci as usize) = true;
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
        }
        read_granule_ranges(rel, open_part(lg.part.cast())?, &mut ranges, lazy_rec(lg))?;
        *out = bytes;
        Ok(())
    }
}
