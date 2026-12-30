mod tail;
#[cfg(feature = "testing")]
pub use self::tail::sift_r3_part_tid_ends;
pub use self::tail::{
    sift_r3_part_read_nonnull_rows, sift_r3_part_read_tstride, sift_r3_part_read_vers,
};
use super::read::*;
use super::*;
use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CHUNK_ALL_NULL, SIFT_CHUNK_ALL_VALID, SIFT_CHUNK_COMPRESSED, SIFT_CHUNK_ELEMS,
    sift_r3_mcxt_current,
};
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, maxalign_u64, scope_alloc, status_from_eb,
};
use crate::f2::storage::granule::dec::{
    sift_r3_chunk_nonnull_rows, sift_r3_chunk_validity_len, sift_r3_granule_nonnull_rows,
};
use crate::f2::storage::l0::del::delete::{
    sift_r3_del_part_read_sec_try, sift_r3_del_part_section,
};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::l0::rowbuf::{sift_r3_rb_ctx_create, sift_r3_rb_ctx_delete};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
pub unsafe fn sift_r3_part_dicts(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut *const CPartDicts,
) -> Result<(), SiftError> {
    unsafe { *out = part_dicts_impl(rel, part)? };
    Ok(())
}
pub unsafe fn sift_r3_part_dict_strings(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: &mut *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let ds = part_dicts_impl(rel, part)?;
        if ds.is_null() {
            *out = ptr::null_mut();
            return Ok(());
        }
        let dsr = &*ds;
        let nc = (part_ncols(part) as usize).max(1);
        let n = scope_alloc(nc * 4, true)?.cast::<u32>();
        for (i, d) in sift_pg_base::guard::opt_slice(dsr.d, dsr.n.max(0) as usize)
            .iter()
            .enumerate()
        {
            let e = &*dsr.dir.add(i);
            if u16::from(d.kind) == SIFT_DICT_KIND_STR {
                *n.add(e.col as usize) = e.n;
            }
        }
        *out = n;
        Ok(())
    }
}
pub unsafe fn sift_r3_part_dicts_verify(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<(), SiftError> {
    unsafe {
        let ds = part_dicts_impl(rel, part)?;
        if ds.is_null() {
            return Ok(());
        }
        let sec = sift_r3_del_part_section(part, SEC_DICTS);
        let dsr = &*ds;
        let mut eb = SiftErrBuf::default();
        for i in 0..dsr.n as usize {
            let st_i = sift_host_check_interrupts(&mut eb);
            sift_pg_base::pg::error::check_status(st_i, &eb)?;
            let e = &*dsr.dir.add(i);
            let kind = u16::from((*dsr.d.add(i)).kind);
            let parent = sift_r3_mcxt_current();
            let cx = sift_r3_rb_ctx_create(parent, c"sift f2 check dictionary".as_ptr(), &mut eb);
            if cx.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let res = (|| -> Result<(), SiftError> {
                let mut d = CPartDict {
                    _pad: 0,
                    col: e.col,
                    kind: kind as u8,
                    n: 0,
                    off: ptr::null_mut(),
                    bytes: ptr::null_mut(),
                    fsst: ptr::null_mut(),
                    zstd_ddict: ptr::null_mut(),
                };
                if kind == SIFT_DICT_KIND_STR {
                    read_str_dict(rel, part, cx, e, &mut d)?;
                    for s_i in 1..d.n as usize {
                        let o0 = (*d.off.add(s_i - 1)) as usize;
                        let o1 = (*d.off.add(s_i)) as usize;
                        let o2 = (*d.off.add(s_i + 1)) as usize;
                        let a =
                            sift_pg_base::guard::opt_slice(d.bytes.add(o0).cast::<u8>(), o1 - o0);
                        let b =
                            sift_pg_base::guard::opt_slice(d.bytes.add(o1).cast::<u8>(), o2 - o1);
                        if a >= b {
                            return Err(corrupt_err(format!(
                                "The strings of the dictionary of column {} of the part do not ascend at string {s_i}.",
                                d.col
                            )));
                        }
                    }
                } else {
                    let mut bytes = vec![0u8; (e.len as usize).max(1)];
                    crate::f2::storage::part::base::read::part_read_section_bytes_impl(
                        rel,
                        part,
                        sec.cast(),
                        e.off,
                        e.len,
                        bytes.as_mut_ptr().cast(),
                    )?;
                    if kind == SIFT_DICT_KIND_FSST {
                        read_fsst_dict(cx, bytes.as_ptr(), e, &mut d)?;
                    } else if kind == SIFT_DICT_KIND_ZSTD {
                        read_zstd_dict(cx, bytes.as_ptr(), e, &mut d)?;
                    }
                }
                Ok(())
            })();
            drop(_mcxt);
            sift_r3_rb_ctx_delete(cx);
            res?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_part_dict_load(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    col: c_int,
    kind: u16,
    out: *mut *const CPartDict,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = part_dict_load_impl(rel, part, col, kind)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_part_codec_dicts(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut *const CPartDicts,
) -> Result<(), SiftError> {
    unsafe {
        let ds = part_dicts_impl(rel, part)?;
        if !ds.is_null() {
            let dsr = &*ds;
            for d in sift_pg_base::guard::opt_slice(dsr.d, dsr.n.max(0) as usize) {
                let _ = part_dict_load_impl(rel, part, i32::from(d.col), d.kind.into())?;
            }
        }
        *out = ds;
        Ok(())
    }
}
pub unsafe fn sift_r3_part_granule_dir(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut len = 0u64;
            let dir = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_del_part_read_sec_try(rel, part, SEC_GRANULE_DIR, &mut len, output, eb)
            })?;
            sift_r3_gp_count_gdir_load();
            let ng = part_ngranules(part);
            if dir.is_null() || len != (ng as u64) * 64 {
                return Err(corrupt_err(format!(
                    "The granule directory of the part holds {len} bytes for {ng} granules."
                )));
            }
            *out = dir.cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_part_read_gdesc(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    out: *mut CGranuleDesc,
) -> Result<(), SiftError> {
    unsafe { *out = part_read_gdesc_impl(rel, part, g)? };
    Ok(())
}
pub unsafe fn sift_r3_part_read_granule_into(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
) -> Result<(), SiftError> {
    read_granule_into_impl(rel, part, g, want, d, rec)
}
pub unsafe fn sift_r3_part_read_granule_cols(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    desc: *mut CGranuleDesc,
    out: *mut *mut c_char,
) -> Result<(), SiftError> {
    unsafe {
        let d = part_read_gdesc_impl(rel, part, g)?;
        let gs = sift_r3_del_part_section(part, SEC_GRANULES);
        if !sift_part_granule_fits(part, gs, &d) {
            return Err(corrupt_err(format!(
                "Granule {g} of the part is outside its section."
            )));
        }
        let cx = sift_r3_mcxt_current();
        let rec = alloc_in(cx, gd_data_len(&d) as usize, false, true)?.cast::<c_char>();
        read_granule_into_impl(rel, part, g, want, &d, rec)?;
        *desc = d;
        *out = rec;
        Ok(())
    }
}
pub unsafe fn sift_r3_lazy_granule_open_desc(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut CLazyGranule,
) -> Result<(), SiftError> {
    unsafe {
        let lg = &mut *lg;
        let gs = sift_r3_del_part_section(part, SEC_GRANULES);
        lazy_granule_init(part, gs, g, gd, lg)?;
        let cx = sift_r3_mcxt_current();
        lg.rec = alloc_in(cx, gd_data_len(gd) as usize, false, true)?.cast::<c_char>();
        sift_r3_gp_part_read_bytes_try(rel, part, lg.base, lg.prefix_len as u64, lg.rec.cast())?;
        if !sift_part_granule_head_ok(lg.part.cast(), lg.rec, &lg.gd) {
            return Err(corrupt_err(format!(
                "Granule {g} of the part does not start with its header."
            )));
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_lazy_granule_open_batch(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    granules: *const u32,
    n: c_int,
    batch: *mut CLazyGranule,
) -> Result<(), SiftError> {
    unsafe {
        let gs = sift_r3_del_part_section(part, SEC_GRANULES);
        let nu = n as usize;
        for (i, &g) in sift_pg_base::guard::opt_slice(granules, nu)
            .iter()
            .enumerate()
        {
            lazy_granule_init(part, gs, g, dir.add(g as usize), &mut *batch.add(i))?;
        }
        let cx = sift_r3_mcxt_current();
        let mut from = 0usize;
        while nu > from {
            let g0 = *granules.add(from);
            let first_sz = maxalign_u64(gd_data_len(dir.add(g0 as usize)) as u64) as usize;
            if first_sz > GRANULE_BATCH_BYTES {
                let b = &mut *batch.add(from);
                b.rec =
                    alloc_in(cx, gd_data_len(dir.add(g0 as usize)) as usize, false, true)?.cast();
                let r = CByteRange {
                    off: b.base,
                    len: b.prefix_len,
                    dst_off: 0,
                };
                host_result!(sift_r3_gp_part_read_ranges_try(
                    rel,
                    part,
                    &r,
                    1,
                    b.rec.cast(),
                    SIFT_IOS_SELECTIVE
                ))?;
                if !sift_part_granule_head_ok(b.part.cast(), b.rec, &b.gd) {
                    return Err(corrupt_err(format!(
                        "Granule {g0} of the part does not start with its header."
                    )));
                }
                from += 1;
            } else {
                let (mut total, mut to) = (0usize, from);
                let mut prefixes = Vec::with_capacity(nu - from);
                for idx in from..nu {
                    let g = *granules.add(idx);
                    let sz = maxalign_u64(gd_data_len(dir.add(g as usize)) as u64) as usize;
                    if (idx > from && total + sz > GRANULE_BATCH_BYTES) || sz > GRANULE_BATCH_BYTES
                    {
                        break;
                    }
                    let b = &*batch.add(idx);
                    prefixes.push(CByteRange {
                        off: b.base,
                        len: b.prefix_len,
                        dst_off: total as u32,
                    });
                    total += sz;
                    to = idx + 1;
                }
                let records = scope_alloc(total.max(1), false)?.cast::<c_char>();
                host_result!(sift_r3_gp_part_read_ranges_try(
                    rel,
                    part,
                    prefixes.as_ptr(),
                    prefixes.len() as i32,
                    records.cast(),
                    SIFT_IOS_SELECTIVE
                ))?;
                for j in from..to {
                    let b = &mut *batch.add(j);
                    b.rec = records.add(prefixes[j - from].dst_off as usize);
                    if !sift_part_granule_head_ok(b.part.cast(), b.rec, &b.gd) {
                        let g = *granules.add(j);
                        return Err(corrupt_err(format!(
                            "Granule {g} of the part does not start with its header."
                        )));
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
    unsafe { *out = lazy_load_impl(rel, &mut *lg, chunks, n)? };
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
        let lg = &mut *lg;
        if rows.is_null() || nrows <= 0 || n <= 0 {
            *out = lazy_load_impl(rel, lg, chunks, n)?;
            return Ok(());
        }
        let hdrlen = 16 + lg.nchunks * 16;
        let chunks_arr = lg.rec.add(16).cast::<CChunkRef>();
        let mut ranges: Vec<CByteRange> = Vec::with_capacity((n as usize * 4).max(32));
        let mut bytes = 0u64;
        for &ci in sift_pg_base::guard::opt_slice(chunks, n.max(0) as usize) {
            let Some((r, end)) = lazy_chunk_ref(lg, chunks_arr, hdrlen, ci)? else {
                continue;
            };
            let mut partial = false;
            if let Some((nframes, table_sz)) = sift_granule::part::chunk_partial_frame_table(
                r.enc, r.flags, r.len, r.nnonnull, 8192,
            ) {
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
                        let tr = CByteRange {
                            off: lg.base + tfrom as u64,
                            len: (r.off + table) - tfrom,
                            dst_off: tfrom,
                        };
                        let mut one = vec![tr];
                        read_granule_ranges(rel, lg.part.cast(), &mut one, lg.rec)?;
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
        read_granule_ranges(rel, lg.part.cast(), &mut ranges, lg.rec)?;
        *out = bytes;
        Ok(())
    }
}
