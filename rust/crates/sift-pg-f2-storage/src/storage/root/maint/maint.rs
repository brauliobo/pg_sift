use crate::c::sift_host_free;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::granule::part::SIFT_GRANULE_MAGIC;
use crate::f2::storage::root::pg_prims::mf_read_range;
use crate::f2::storage::root::tail::prims::sift_f2s3_tail_part_open_desc_try;
use crate::guard::{opt_slice, run_ffi};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CByteRange;
use sift_abi::handles::SiftCheck;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::rel_view::{LeafCensusC, census_granule_hdrs, plan_granule_hdr_ranges_gdir};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
const SIFT_GRANULE_HEADER_BASE: u32 = 16;
const CHUNK_REF_BYTES: u32 = 16;
const SIFT_SQL_LEAVES: c_int = 5;
const SIFT_SQL_SECTIONS: c_int = 6;
const SIFT_SQL_VERIFY: c_int = 7;
use super::prims::{
    maint_check_close, maint_check_open, maint_gran_meta, maint_leaves_begin, maint_read_ranges,
    maint_seg_corrupt, sift_f2s3_maint_leaves_emit_close_try,
    sift_f2s3_maint_leaves_part_stats_try, sift_f2s3_maint_sql_dispatch_try,
    sift_f2s3_maint_verify_try,
};
unsafe extern "C" {
    fn sift_f2_sections(fcinfo: *mut sift_abi::HostCallInfo) -> usize;
}
unsafe fn read_granule_hdr_buf(
    index: *mut HostRel,
    part: *const CSiftPart,
) -> Result<Option<(Vec<u8>, u32, u32, u32, u64)>, SiftError> {
    unsafe {
        let gm = maint_gran_meta(index, part)?;
        let nchunks = gm.ncols + 1;
        let hdrlen = SIFT_GRANULE_HEADER_BASE + nchunks * CHUNK_REF_BYTES;
        if gm.ng == 0 {
            sift_pg_base::guard::free_opt(gm.gdir);
            return Ok(None);
        }
        let gslice = opt_slice(gm.gdir, gm.ng as usize);
        let ranges = match plan_granule_hdr_ranges_gdir(
            gslice, gm.has_sec, gm.sec_off, gm.sec_len, hdrlen,
        ) {
            Ok(rs) => {
                sift_host_free(gm.gdir);
                rs
            }
            Err(bad_g) => {
                sift_host_free(gm.gdir);
                return Err(maint_seg_corrupt(gm.part_gen, bad_g, true));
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
        let mut buf = vec![0u8; (gm.ng as usize) * (hdrlen as usize)];
        maint_read_ranges(
            index,
            part,
            cranges.as_ptr(),
            gm.ng as i32,
            buf.as_mut_ptr(),
        )?;
        Ok(Some((buf, gm.ng, nchunks, hdrlen, gm.part_gen)))
    }
}
pub unsafe fn sift_f2_part_chunk_refs(
    index: *mut HostRel,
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
                for g in 0..ng {
                    let base = (g as usize) * (hdrlen as usize);
                    let magic =
                        u32::from_ne_bytes(buf[base..base + 4].try_into().unwrap_or([0; 4]));
                    let nc =
                        u16::from_ne_bytes(buf[base + 6..base + 8].try_into().unwrap_or([0; 2]));
                    if magic != SIFT_GRANULE_MAGIC || u32::from(nc) != nchunks {
                        return Err(maint_seg_corrupt(part_gen, g, false));
                    }
                    let chunks_off = base + (SIFT_GRANULE_HEADER_BASE as usize);
                    for c in 0..(usize::from(nc).saturating_sub(1)) {
                        let ref_ptr = buf
                            .as_ptr()
                            .add(chunks_off + (c + 1) * (CHUNK_REF_BYTES as usize));
                        cb(c as i32, ref_ptr.cast(), arg);
                    }
                }
                let _ = size_of::<LeafCensusC>();
                Ok(())
            })
        });
    }
}
unsafe fn check_rel_steps(ck: *mut c_void, rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { host_result!(f2e_check_relation(ck, rel)) }
}
pub unsafe extern "C" fn sift_f2_check_relation(ck: *mut SiftCheck, rel: *mut HostRel) {
    unsafe { pg_rs_call(rel, |eb| run_ffi(eb, || check_rel_steps(ck.cast(), rel))) };
}
pub unsafe extern "C" fn sift_f2_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    unsafe {
        pg_global::call(|eb| {
            run_ffi(eb, || {
                let mut errctx = [0u64; 64];
                let index = maint_check_open(indexoid, errctx.as_mut_ptr().cast())?;
                let res = (|| -> Result<(), SiftError> {
                    check_rel_steps(ck, index)?;
                    host_result!(f2e_check_journal(ck, index))?;
                    if heapallindexed {
                        host_result!(f2e_check_heap(ck, index))?;
                    }
                    Ok(())
                })();
                maint_check_close(index, errctx.as_mut_ptr().cast());
                res
            })
        });
    }
}
unsafe fn run_f2_leaves(fcinfo: *mut sift_abi::HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let (index, ncols) = maint_leaves_begin(fcinfo)?;
        let nc = usize::try_from(ncols).unwrap_or(0);
        let mut lc = vec![LeafCensusC::default(); nc.max(1)];
        let mr = mf_read_range(index, ptr::null(), ptr::null())?;
        let walk_res =
            super::walk_entry_parts(index, mr.entries, mr.n, c"sift leaves part", |e, d| {
                let part = host_out(ptr::null_mut(), |p, eb| {
                    sift_f2s3_tail_part_open_desc_try(index, d, e.part_id as u32, p, eb)
                })?;
                let mut has_cs = false;
                sift_f2s3_maint_leaves_part_stats_try(
                    index,
                    part,
                    lc.as_mut_ptr(),
                    ncols,
                    &mut has_cs,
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
                            return Err(maint_seg_corrupt(part_gen, bad_g, false));
                        }
                    }
                }
                Ok(())
            });
        sift_host_free(mr.entries);
        walk_res?;
        sift_f2s3_maint_leaves_emit_close_try(fcinfo, index, lc.as_ptr(), ncols)?;
        Ok(0)
    }
}
pub unsafe fn sift_col_v2_sql(fn_id: c_int, fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        if fn_id == SIFT_SQL_SECTIONS {
            return sift_f2_sections(fcinfo);
        }
        pg_global::call_out(0usize, |out, eb| {
            run_ffi(eb, || {
                if fn_id == SIFT_SQL_LEAVES {
                    *out = run_f2_leaves(fcinfo)?;
                    return Ok(());
                }
                if fn_id == SIFT_SQL_VERIFY {
                    sift_f2s3_maint_verify_try(fcinfo)?;
                    *out = 0;
                    return Ok(());
                }
                sift_f2s3_maint_sql_dispatch_try(fn_id, fcinfo, out)?;
                Ok(())
            })
        })
    }
}
sift_pg_base::pg_status! {
    fn f2e_check_relation(ck: *mut c_void, rel: *mut sift_abi::HostRel);
    fn f2e_check_journal(ck: *mut c_void, rel: *mut sift_abi::HostRel);
    fn f2e_check_heap(ck: *mut c_void, rel: *mut sift_abi::HostRel);
}
