use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use sift_pg_base::zero::FromZeros;
pub mod exports;
pub use self::exports::sift_r3_part_write_joined;
use super::read_exports::{part_granule_dir, part_read_granule};
use super::read_tids::read_tids;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{corrupt_err, scope_free};
use crate::f2::storage::granule::part::write::{part_add_tstride_section_impl, sift_part_add_section};
use crate::f2::storage::granule::part::write_abi::*;
use crate::f2::storage::granule::part::{CTStrideHeader, CTimeStride};
use crate::f2::storage::part::base::api::open_part;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
struct JoinFill<'a> {
    rel: &'a HostRel,
    src: &'a [PartViewRef<'a>],
    first: &'a [u32],
    dir: &'a [CGranuleDesc],
    at: usize,
    part_idx: usize,
    rec: Option<*mut [u8]>,
    held_max: u64,
}
impl JoinFill<'_> {
    fn release(&mut self) {
        if let Some(rec) = self.rec.take() {
            unsafe { scope_free(rec.cast::<u8>()) };
        }
    }
}
#[inline]
pub(crate) fn inline_sec_bytes(secs: &[CSecInput], nsec: usize) -> u64 {
    let mut b = 0u64;
    for s in &secs[..nsec] {
        if s.tag != SEC_GRANULES && s.tag != SEC_DICTS {
            b += s.len;
        }
    }
    b
}
fn read_sec(rel: &HostRel, p: PartViewRef<'_>, tag: u16, len: &mut u64) -> Result<*mut u8, SiftError> {
    let Some(sec) = p.section(tag) else { return Ok(ptr::null_mut()) };
    let bytes = sec.read(rel)?;
    *len = bytes.len() as u64;
    Ok(bytes.cast())
}
fn join_section(rel: &HostRel, p: PartViewRef<'_>, tag: u16, need: u64) -> Result<*mut u8, SiftError> {
    let mut len = 0u64;
    let sec = read_sec(rel, p, tag, &mut len)?;
    if sec.is_null() || len < need {
        return Err(corrupt_err(format!(
            "Section 0x{tag:04x} of the part lacks the {need} bytes a join of parts copies."
        )));
    }
    Ok(sec)
}
fn join_tstride(rel: &HostRel, p: PartViewRef<'_>) -> Result<*const c_char, SiftError> {
    let mut len = 0u64;
    let pts = read_sec(rel, p, SEC_GRANULE_TSTRIDE, &mut len)?.cast::<c_char>();
    if pts.is_null() {
        return Err(corrupt_err("The part lacks the time stride index a join of parts copies."));
    }
    let wrong = unsafe { sift_r3_gpw_tstride_check(pts, len, p.ngranules()) };
    if !wrong.is_null() {
        let msg = unsafe { CStr::from_ptr(wrong) }.to_string_lossy();
        return Err(corrupt_err(format!("The time stride index of the part does not hold its granules: {msg}.")));
    }
    Ok(pts)
}
fn joined_built(src: &[CSiftPartDesc], level: u16) -> u32 {
    if level >= 2 || level > 0 && src.iter().all(|d| u32::from(d.flags) & SIFT_PART_FLAG_BUILT != 0) {
        SIFT_PART_FLAG_BUILT
    } else {
        0
    }
}
fn joined_time_bounds(
    src: &[CSiftPartDesc],
    tmin: &mut [i64; SIFT_MANIFEST_TIME_COLS],
    tmax: &mut [i64; SIFT_MANIFEST_TIME_COLS],
) -> u32 {
    let mut flags = (src[0].flags as u32) & (SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_TIME_COLD);
    for s in 0..SIFT_MANIFEST_TIME_COLS {
        let has = if s == 0 { SIFT_PART_FLAG_HAS_TIME0 } else { SIFT_PART_FLAG_HAS_TIME1 };
        let mut all = true;
        tmin[s] = i64::MAX;
        tmax[s] = i64::MIN;
        for d in src {
            all &= (d.flags as u32 & has) != 0;
            tmin[s] = tmin[s].min(d.time_min[s]);
            tmax[s] = tmax[s].max(d.time_max[s]);
        }
        if all {
            flags |= has;
        } else {
            tmin[s] = 0;
            tmax[s] = 0;
        }
    }
    flags
}
fn join_tid_hash(
    rel: &HostRel,
    sources: &[PartViewRef<'_>],
    dir: &[CGranuleDesc],
    nrows: u64,
    len: &mut u64,
) -> Result<*mut c_char, SiftError> {
    unsafe {
        let ng = dir.len() as u32;
        let mut b = <CTidHashBuild as FromZeros>::new_zeroed();
        sift_pg_base::host_result!(sift_r3_gpw_tid_hash_begin_try(&mut b, nrows, ng, len))?;
        let mut tids = Vec::new();
        for &p in sources {
            let pdir = part_granule_dir(rel, p)?;
            let entries = &*pdir;
            for (g, gd) in entries.iter().enumerate() {
                tids.resize(usize::from(gd.nrows), 0u64);
                read_tids(rel, p, entries, g as u32, &mut tids)?;
                sift_pg_base::host_result!(sift_r3_gpw_tid_hash_add_try(&mut b, tids.as_ptr(), gd.nrows))?;
            }
            scope_free(pdir.cast::<CGranuleDesc>());
        }
        let mut out = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_gpw_tid_hash_end_try(&mut b, dir.as_ptr(), ng, &mut out))?;
        Ok(out)
    }
}
pub(crate) unsafe fn sift_r3_parts_joinable(
    rel: *mut HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    freeze: bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        const SHARED_SECTIONS: [u16; 2] = [SEC_SCHEMA, SEC_DICTS];
        const NEVER: [u16; 9] = [
            SEC_VERS,
            SEC_PREAGG_SUPER,
            SEC_PREAGG_ROLLUP,
            SEC_PREAGG_EXCEPT,
            SEC_SETS,
            SEC_HLL,
            SEC_KTAB,
            SEC_RUNS,
            SEC_ROW_PACK,
        ];
        let mut base = [ptr::null_mut(); 2];
        let mut blen = [0u64; 2];
        let mut ok = true;
        let rel = &*rel;
        let sources = sift_pg_base::guard::opt_slice(src, n as usize);
        let s0 = open_part(sources[0])?;
        if n > 1 {
            for t in 0..SHARED_SECTIONS.len() {
                base[t] = read_sec(rel, s0, SHARED_SECTIONS[t], &mut blen[t])?;
            }
        }
        for (i, &raw) in sources.iter().enumerate() {
            if !ok {
                break;
            }
            let si = open_part(raw)?;
            if si.ncols() != s0.ncols()
                || (!freeze && si.hdr().flags & SIFT_PART_FLAG_UNFROZEN != 0)
                || [SEC_GRANULE_TSTRIDE, SEC_PREAGG, SEC_KLL].iter().any(|&tag| si.has(tag) != s0.has(tag))
                || NEVER.iter().any(|&tag| si.has(tag))
            {
                ok = false;
                break;
            }
            if i > 0 {
                for t in 0..SHARED_SECTIONS.len() {
                    if !ok {
                        break;
                    }
                    let mut b = 0u64;
                    let y = read_sec(rel, si, SHARED_SECTIONS[t], &mut b)?;
                    ok = base[t].is_null() == y.is_null()
                        && blen[t] == b
                        && (y.is_null()
                            || sift_pg_base::guard::opt_slice(base[t].cast::<u8>(), b as usize)
                                == sift_pg_base::guard::opt_slice(y.cast::<u8>(), b as usize));
                    if !y.is_null() {
                        scope_free(y);
                    }
                }
            }
        }
        for p in base {
            if !p.is_null() {
                scope_free(p);
            }
        }
        *out = ok;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_r3_join_fill(
    arg: *mut c_void,
    mut off: u64,
    mut n: u64,
    mut out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let f = &mut *arg.cast::<JoinFill<'_>>();
            if off < f.dir[f.at].data_off {
                f.release();
                f.at = 0;
                f.part_idx = 0;
            }
            while n > 0 {
                while f.at + 1 < f.dir.len() {
                    let gd = &f.dir[f.at];
                    if gd.data_off + typealign8(u64::from(gd.data_len)) > off {
                        break;
                    }
                    f.at += 1;
                    f.release();
                }
                let gd = &f.dir[f.at];
                let doff = gd.data_off;
                let dlen = u64::from(gd.data_len);
                let end = doff + typealign8(dlen);
                let take = n.min(end - off);
                if off < doff + dlen {
                    let in_rec = off - doff;
                    let real = take.min(dlen - in_rec);
                    let rec = match f.rec {
                        Some(rec) => rec,
                        None => {
                            while f.first[f.part_idx + 1] <= f.at as u32 {
                                f.part_idx += 1;
                            }
                            let g = f.at as u32 - f.first[f.part_idx];
                            let (_, rec) = part_read_granule(f.rel, f.src[f.part_idx], g, None)?;
                            f.held_max = f.held_max.max(rec.len() as u64);
                            f.rec = Some(rec);
                            rec
                        }
                    };
                    let bytes = &(&*rec)[in_rec as usize..(in_rec + real) as usize];
                    sift_pg_base::guard::write_slice(out.cast::<u8>(), bytes);
                    sift_pg_base::guard::opt_slice_mut(out.add(real as usize).cast::<u8>(), (take - real) as usize)
                        .fill(0);
                } else {
                    sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), take as usize).fill(0);
                }
                out = out.add(take as usize);
                off += take;
                n -= take;
            }
            Ok(())
        })
    }
}
