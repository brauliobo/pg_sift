//! Format 2 SQL maintenance dispatchers, `sift_f2_part_chunk_refs`,
//! `sift_f2_check_relation`, `sift_f2_check`, and `sift_col_v2_sql`
//! (replaces `src/host_pg/f2_root_pg_maint.c`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::ffi::CByteRange;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::{LeafCensusC, census_granule_hdrs, plan_granule_hdr_ranges_gdir};
use sift_f2_part::tid_locate::GranuleDescC;
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftManifestRead, CSiftPart};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::sift_f2s3_tail_part_open_desc_try;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_mf_read_range_try;
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_f2_gp_ffi::granule_part_ffi::SIFT_GRANULE_MAGIC;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

const SIFT_GRANULE_HEADER_BASE: u32 = 16;
const SIFT_CHUNK_REF_SIZE: u32 = 16;

const SIFT_SQL_LEAVES: c_int = 5;
const SIFT_SQL_SECTIONS: c_int = 6;
const SIFT_SQL_VERIFY: c_int = 7;

use super::prims::{
    sift_f2s3_maint_check_close, sift_f2s3_maint_check_open_try, sift_f2s3_maint_check_step_try,
    sift_f2s3_maint_gran_meta_try, sift_f2s3_maint_leaves_begin_try,
    sift_f2s3_maint_leaves_emit_close_try, sift_f2s3_maint_leaves_part_stats_try,
    sift_f2s3_maint_read_ranges_try, sift_f2s3_maint_seg_corrupt_try,
    sift_f2s3_maint_sql_dispatch_try, sift_f2s3_maint_verify_try,
};

unsafe extern "C" {
    fn sift_f2_sections(fcinfo: *mut c_void) -> usize;
}

unsafe fn read_granule_hdr_buf(
    index: *mut c_void,
    part: *const CSiftPart,
) -> Result<Option<(Vec<u8>, u32, u32, u32, u64)>, SiftError> {
    let mut ng = 0u32;
    let mut ncols = 0u32;
    let mut part_gen = 0u64;
    let mut has_sec = false;
    let mut sec_off = 0u64;
    let mut sec_len = 0u64;
    let mut gdir = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_f2s3_maint_gran_meta_try(
            index,
            part,
            &mut ng,
            &mut ncols,
            &mut part_gen,
            &mut has_sec,
            &mut sec_off,
            &mut sec_len,
            &mut gdir,
            &mut eb,
        )
    };
    check_eb(st, &eb)?;
    let nchunks = ncols + 1;
    let hdrlen = SIFT_GRANULE_HEADER_BASE + nchunks * SIFT_CHUNK_REF_SIZE;
    if ng == 0 {
        if !gdir.is_null() {
            unsafe { sift_host_free(gdir.cast()) };
        }
        return Ok(None);
    }
    let gslice = unsafe { opt_slice(gdir, ng as usize) };
    let ranges = match plan_granule_hdr_ranges_gdir(gslice, has_sec, sec_off, sec_len, hdrlen) {
        Ok(rs) => {
            unsafe { sift_host_free(gdir.cast()) };
            rs
        }
        Err(bad_g) => {
            unsafe { sift_host_free(gdir.cast()) };
            let st =
                unsafe { sift_f2s3_maint_seg_corrupt_try(index, part_gen, bad_g, true, &mut eb) };
            return Err(err_from_buf(st, &eb));
        }
    };
    let cranges: Vec<CByteRange> = ranges
        .iter()
        .map(|r| CByteRange {
            off: r.off,
            len: r.len,
            dst_off: r.dst_off,
        })
        .collect();
    let mut buf = vec![0u8; (ng as usize) * (hdrlen as usize)];
    let st = unsafe {
        sift_f2s3_maint_read_ranges_try(
            index,
            part,
            cranges.as_ptr(),
            ng as c_int,
            buf.as_mut_ptr(),
            &mut eb,
        )
    };
    check_eb(st, &eb)?;
    Ok(Some((buf, ng, nchunks, hdrlen, part_gen)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_chunk_refs(
    index: *mut c_void,
    part: *const CSiftPart,
    cb: unsafe extern "C" fn(c_int, *const c_void, *mut c_void),
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            run_ffi(eb, || {
                let Some((buf, ng, nchunks, hdrlen, part_gen)) = read_granule_hdr_buf(index, part)?
                else {
                    return Ok(());
                };
                let mut ceb = SiftErrBuf::zeroed();
                for g in 0..ng {
                    let base = (g as usize) * (hdrlen as usize);
                    let magic =
                        u32::from_ne_bytes(buf[base..base + 4].try_into().unwrap_or([0; 4]));
                    let nc =
                        u16::from_ne_bytes(buf[base + 6..base + 8].try_into().unwrap_or([0; 2]));
                    if magic != SIFT_GRANULE_MAGIC || u32::from(nc) != nchunks {
                        let st =
                            sift_f2s3_maint_seg_corrupt_try(index, part_gen, g, false, &mut ceb);
                        return Err(err_from_buf(st, &ceb));
                    }
                    let chunks_off = base + (SIFT_GRANULE_HEADER_BASE as usize);
                    for c in 0..(usize::from(nc).saturating_sub(1)) {
                        let ref_ptr = buf
                            .as_ptr()
                            .add(chunks_off + (c + 1) * (SIFT_CHUNK_REF_SIZE as usize));
                        cb(c as c_int, ref_ptr.cast(), arg);
                    }
                }
                let _ = size_of::<LeafCensusC>();
                Ok(())
            })
        });
    }
}

unsafe fn check_rel_steps(ck: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    for which in 0..6 {
        let mut ok = false;
        let st = unsafe { sift_f2s3_maint_check_step_try(ck, rel, which, &mut ok, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !ok {
            break;
        }
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_relation(ck: *mut c_void, rel: *mut c_void) {
    unsafe { pg_rs_call(rel, |eb| run_ffi(eb, || check_rel_steps(ck, rel))) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                let mut errctx = [0u64; 64];
                let mut index = ptr::null_mut();
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_maint_check_open_try(
                    indexoid,
                    errctx.as_mut_ptr().cast(),
                    &mut index,
                    &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let res = (|| -> Result<(), SiftError> {
                    check_rel_steps(ck, index)?;
                    let mut ok = false;
                    let st = sift_f2s3_maint_check_step_try(ck, index, 6, &mut ok, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    if heapallindexed {
                        let st = sift_f2s3_maint_check_step_try(ck, index, 7, &mut ok, &mut ceb);
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                    }
                    Ok(())
                })();
                sift_f2s3_maint_check_close(index, errctx.as_mut_ptr().cast());
                res
            })
        });
    }
}

unsafe fn run_f2_leaves(fcinfo: *mut c_void) -> Result<usize, SiftError> {
    let mut index = ptr::null_mut();
    let mut ncols: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_f2s3_maint_leaves_begin_try(fcinfo, &mut index, &mut ncols, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let nc = usize::try_from(ncols).unwrap_or(0);
    let mut lc = vec![LeafCensusC::default(); nc.max(1)];
    let mut mr: CSiftManifestRead = unsafe { zeroed() };
    let st =
        unsafe { sift_f2_pg_mf_read_range_try(index, ptr::null(), ptr::null(), &mut mr, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let ents = mr.entries;
    let nents = mr.n;
    let walk_res = unsafe {
        super::walk_entry_parts(index, ents, nents, c"sift leaves part", |e, d| {
            let mut part = ptr::null_mut();
            let mut ceb = SiftErrBuf::zeroed();
            check_eb(
                sift_f2s3_tail_part_open_desc_try(index, d, e.part_id as u32, &mut part, &mut ceb),
                &ceb,
            )?;
            let mut has_cs = false;
            check_eb(
                sift_f2s3_maint_leaves_part_stats_try(
                    index,
                    part,
                    lc.as_mut_ptr(),
                    ncols,
                    &mut has_cs,
                    &mut ceb,
                ),
                &ceb,
            )?;
            if !has_cs {
                if let Some((buf, ng, nchunks, hdrlen, part_gen)) =
                    read_granule_hdr_buf(index, part)?
                {
                    if let Err(bad_g) = census_granule_hdrs(
                        &buf,
                        ng as usize,
                        nchunks as u16,
                        hdrlen as usize,
                        &mut lc[..nc],
                    ) {
                        let st = sift_f2s3_maint_seg_corrupt_try(
                            index, part_gen, bad_g, false, &mut ceb,
                        );
                        return Err(err_from_buf(st, &ceb));
                    }
                }
            }
            Ok(())
        })
    };
    unsafe { sift_host_free(ents.cast()) };
    walk_res?;
    let st = unsafe {
        sift_f2s3_maint_leaves_emit_close_try(fcinfo, index, lc.as_ptr(), ncols, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_v2_sql(fn_id: c_int, fcinfo: *mut c_void) -> usize {
    if fn_id == SIFT_SQL_SECTIONS {
        return unsafe { sift_f2_sections(fcinfo) };
    }
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            run_ffi(eb, || {
                if fn_id == SIFT_SQL_LEAVES {
                    *out = run_f2_leaves(fcinfo)?;
                    return Ok(());
                }
                let mut ceb = SiftErrBuf::zeroed();
                if fn_id == SIFT_SQL_VERIFY {
                    let st = sift_f2s3_maint_verify_try(fcinfo, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    *out = 0;
                    return Ok(());
                }
                let st = sift_f2s3_maint_sql_dispatch_try(fn_id, fcinfo, out, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                Ok(())
            })
        })
    }
}
