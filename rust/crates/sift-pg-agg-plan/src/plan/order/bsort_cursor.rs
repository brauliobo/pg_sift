use super::bsort::{
    BSORT_PHASE_READ_RANDOM_ROW, BsRandHdr, BsRandPos, CSiftBlockSort, sift_apc_bsort_buffile_tell,
    sift_apc_bsort_clear_slot, sift_apc_bsort_phase_visit, sift_apc_bsort_store_slot,
};
use super::bsort_merge::{
    bsort_heap_free_runs, heap_init_runs, heap_next_row, read_pod, row_buffer, tape_rewind,
};
use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_check_interrupts};
use crate::plan::consts::SEEK_SET;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::st_try;
use sift_planner::sort_layout::BSORT_LEN_MASK;
unsafe fn read_random_row(s: &mut CSiftBlockSort) -> Result<(*const u8, u32), SiftError> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_READ_RANDOM_ROW);
        let (lfn, loff) = (s.rpos.last_fileno, s.rpos.last_offset);
        host_result!(sift_host_buffile_seek(s.rand_file, lfn, loff, SEEK_SET))?;
        let mut hdr = BsRandHdr::default();
        read_pod(s.rand_file, &mut hdr)?;
        s.rpos.prev_fileno = hdr.prev_fileno;
        s.rpos.prev_offset = hdr.prev_offset;
        let (mut out_cap, old_buf) = (s.out_cap, s.out_buf);
        let out_buf = row_buffer(s, old_buf, &mut out_cap, hdr.len)?;
        s.out_buf = out_buf;
        s.out_cap = out_cap;
        if hdr.len > 0 {
            host_result!(sift_host_buffile_read_exact(
                s.rand_file,
                out_buf,
                hdr.len as usize,
            ))?;
        }
        s.stats.read += (size_of::<BsRandHdr>() as u64) + u64::from(hdr.len);
        sift_apc_bsort_buffile_tell(
            s.rand_file,
            &mut s.rpos.next_fileno,
            &mut s.rpos.next_offset,
        );
        Ok((out_buf as *const u8, hdr.len))
    }
}
unsafe fn next_row_dir(
    s: &mut CSiftBlockSort,
    forward: bool,
) -> Result<Option<(*const u8, u32)>, SiftError> {
    unsafe {
        if s.bound == 0 || s.total_rows == 0 {
            return Ok(None);
        }
        if s.tape.nruns == 0 {
            if forward {
                if s.rpos.idx >= s.nrows {
                    s.rpos.eof = true;
                    return Ok(None);
                }
                let e = sift_pg_base::guard::opt_slice(s.entries, s.nrows as usize)
                    [s.rpos.idx as usize];
                s.rpos.idx += 1;
                return Ok(Some((
                    s.arena.add(e.off as usize) as *const u8,
                    e.len_flags & BSORT_LEN_MASK,
                )));
            }
            if s.rpos.idx == 0 {
                return Ok(None);
            }
            if s.rpos.eof {
                s.rpos.eof = false;
            } else {
                s.rpos.idx -= 1;
                if s.rpos.idx == 0 {
                    return Ok(None);
                }
            }
            let e = sift_pg_base::guard::opt_slice(s.entries, s.nrows as usize)
                [(s.rpos.idx - 1) as usize];
            return Ok(Some((
                s.arena.add(e.off as usize) as *const u8,
                e.len_flags & BSORT_LEN_MASK,
            )));
        }
        if !s.rand_file.is_null() {
            if forward {
                if s.rpos.idx >= s.total_rows {
                    s.rpos.eof = true;
                    return Ok(None);
                }
                s.rpos.last_fileno = s.rpos.next_fileno;
                s.rpos.last_offset = s.rpos.next_offset;
                s.rpos.idx += 1;
            } else if s.rpos.idx == 0 {
                return Ok(None);
            } else if s.rpos.eof {
                s.rpos.eof = false;
            } else {
                s.rpos.idx -= 1;
                if s.rpos.idx == 0 {
                    s.rpos.next_fileno = 0;
                    s.rpos.next_offset = 0;
                    return Ok(None);
                }
                s.rpos.last_fileno = s.rpos.prev_fileno;
                s.rpos.last_offset = s.rpos.prev_offset;
            }
            let row = read_random_row(s)?;
            return Ok(Some(row));
        }
        if s.bound > 0 && s.emitted >= (s.bound as u64) {
            return Ok(None);
        }
        let Some((row, lf, _k0)) = heap_next_row(s)? else {
            return Ok(None);
        };
        s.emitted += 1;
        Ok(Some((row, lf & BSORT_LEN_MASK)))
    }
}
pub unsafe fn sift_rs_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
    has_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        match next_row_dir(sr, true) {
            Ok(Some((ptr, len))) => {
                *out = ptr;
                *out_len = len;
                *has_row_out = true;
                SiftStatus::Ok
            }
            Ok(None) => {
                *has_row_out = false;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe fn sift_rs_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut HostSlot,
    has_row_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_apc_bsort_clear_slot(slot);
        let sr = &mut *s;
        let (mut row, len) = match next_row_dir(sr, forward) {
            Ok(Some(v)) => v,
            Ok(None) => {
                *has_row_out = false;
                return SiftStatus::Ok;
            }
            Err(e) => return write_error(err, &e),
        };
        if !ptr::eq(row, sr.out_buf) {
            let (mut cap, old) = (sr.out_cap, sr.out_buf);
            let buf = match row_buffer(sr, old, &mut cap, len) {
                Ok(b) => b,
                Err(e) => return write_error(err, &e),
            };
            sr.out_buf = buf;
            sr.out_cap = cap;
            if len > 0 {
                sift_pg_base::guard::copy_opt(row, buf, len as usize);
            }
            row = buf as *const u8;
        }
        sift_apc_bsort_store_slot(slot, row);
        *has_row_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_bsort_skip(
    s: *mut CSiftBlockSort,
    n: i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n <= 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let sr = &mut *s;
        if sr.tape.nruns == 0 {
            if sr.rpos.idx.saturating_add(n as u64) > sr.nrows {
                sr.rpos.idx = sr.nrows;
                sr.rpos.eof = true;
                *ok_out = false;
                return SiftStatus::Ok;
            }
            sr.rpos.idx += n as u64;
            *ok_out = true;
            return SiftStatus::Ok;
        }
        for _ in 0..n {
            st_try!(sift_host_check_interrupts(err));
            match next_row_dir(sr, true) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                Err(e) => return write_error(err, &e),
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_bsort_rescan(s: *mut CSiftBlockSort, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        sr.emitted = 0;
        sr.rpos = BsRandPos::default();
        if sr.tape.nruns == 0 || !sr.rand_file.is_null() {
            return SiftStatus::Ok;
        }
        bsort_heap_free_runs(sr);
        if let Err(e) = tape_rewind(&sr.tape) {
            return write_error(err, &e);
        }
        match heap_init_runs(sr, sr.tape.nruns as u32) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}
pub unsafe extern "C" fn sift_bsort_mark(s: *mut CSiftBlockSort) {
    let sr = unsafe { &mut *s };
    sr.rmark = sr.rpos;
}
pub unsafe extern "C" fn sift_bsort_restore(s: *mut CSiftBlockSort) {
    let sr = unsafe { &mut *s };
    sr.rpos = sr.rmark;
}
pub unsafe extern "C" fn sift_bsort_begin_raw(
    parent: *mut sift_abi::HostMemCtx,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<super::bsort::SiftBsRawCmp>,
    cmp_arg: *mut c_void,
) -> *mut CSiftBlockSort {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            super::bsort::sift_rs_bsort_begin_raw(super::bsort::SiftRsBsortBeginRawArgs {
                parent: parent.cast(),
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                cmp_arg: cmp_arg.cast(),
                out: &mut out,
                err: eb,
            })
        });
    }
    out
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_bsort_begin_tuple(
    parent: *mut sift_abi::HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
) -> *mut CSiftBlockSort {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            super::bsort::sift_rs_bsort_begin_tuple(
                parent.cast(),
                desc.cast(),
                nkeys,
                attnos,
                sortops,
                collations,
                nulls_first,
                budget,
                bound,
                random_access,
                &mut out,
                eb,
            )
        });
    }
    out
}
pub unsafe extern "C" fn sift_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const u8,
    len: u32,
) {
    unsafe {
        pg_global::call(|eb| {
            super::bsort::sift_rs_bsort_put_raw(s, k0, data.cast::<u8>(), len, eb)
        });
    }
}
pub unsafe extern "C" fn sift_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut HostSlot) {
    unsafe {
        pg_global::call(|eb| super::bsort::sift_rs_bsort_put_slot(s, slot, eb));
    }
}
pub unsafe extern "C" fn sift_bsort_finish(s: *mut CSiftBlockSort) {
    unsafe {
        pg_global::call(|eb| super::bsort::sift_rs_bsort_finish(s, eb));
    }
}
pub unsafe extern "C" fn sift_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
) -> bool {
    let mut has = false;
    unsafe {
        pg_global::call(|eb| sift_rs_bsort_next_raw(s, out, out_len, &mut has, eb));
    }
    has
}
pub unsafe extern "C" fn sift_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut HostSlot,
) -> bool {
    let mut has = false;
    unsafe {
        pg_global::call(|eb| sift_rs_bsort_get_slot(s, forward, slot, &mut has, eb));
    }
    has
}
pub unsafe extern "C" fn sift_bsort_skip(s: *mut CSiftBlockSort, n: i64) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| sift_rs_bsort_skip(s, n, &mut ok, eb));
    }
    ok
}
pub unsafe extern "C" fn sift_bsort_rescan(s: *mut CSiftBlockSort) {
    unsafe {
        pg_global::call(|eb| sift_rs_bsort_rescan(s, eb));
    }
}
