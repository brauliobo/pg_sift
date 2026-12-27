use super::bsort::{
    BSORT_PHASE_READ_RANDOM_ROW, BsRandHdr, BsRandPos, CSiftBlockSort, sift_apc_bsort_buffile_tell,
    sift_apc_bsort_clear_slot, sift_apc_bsort_phase_visit, sift_apc_bsort_store_slot,
};
use super::bsort_merge::{
    bsort_heap_free_runs, heap_init_runs, heap_next_row, read_pod, row_buffer, tape_rewind,
};
use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek, sift_host_check_interrupts};
use crate::hooks::check_status;
use crate::plan::consts::SEEK_SET;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_core::st_try;
use sift_planner::sort_layout::BSORT_LEN_MASK;
unsafe fn read_random_row(
    s: &mut CSiftBlockSort,
    err: *mut SiftErrBuf,
) -> Result<(*const u8, u32), SiftStatus> {
    unsafe {
        sift_apc_bsort_phase_visit(BSORT_PHASE_READ_RANDOM_ROW);
        let (lfn, loff) = (s.rpos.last_fileno, s.rpos.last_offset);
        check_status(sift_host_buffile_seek(
            s.rand_file,
            lfn,
            loff,
            SEEK_SET,
            err,
        ))?;
        let mut hdr = BsRandHdr::default();
        (read_pod(s.rand_file, &mut hdr, err))?;
        s.rpos.prev_fileno = hdr.prev_fileno;
        s.rpos.prev_offset = hdr.prev_offset;
        let (mut out_cap, old_buf) = (s.out_cap, s.out_buf);
        let out_buf = (row_buffer(s, old_buf, &mut out_cap, hdr.len, err))?;
        s.out_buf = out_buf;
        s.out_cap = out_cap;
        if hdr.len > 0 {
            check_status(sift_host_buffile_read_exact(
                s.rand_file,
                out_buf,
                hdr.len as usize,
                err,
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
    err: *mut SiftErrBuf,
) -> Result<Option<(*const u8, u32)>, SiftStatus> {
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
                let e = *s.entries.add(s.rpos.idx as usize);
                s.rpos.idx += 1;
                return Ok(Some((
                    { s.arena.add(e.off as usize) as *const u8 },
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
            let e = *s.entries.add((s.rpos.idx - 1) as usize);
            return Ok(Some((
                { s.arena.add(e.off as usize) as *const u8 },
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
            let row = read_random_row(s, err)?;
            return Ok(Some(row));
        }
        if s.bound > 0 && s.emitted >= (s.bound as u64) {
            return Ok(None);
        }
        let Some((row, lf, _k0)) = heap_next_row(s, err)? else {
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
        match next_row_dir(sr, true, err) {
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
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut HostSlot,
    has_row_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_apc_bsort_clear_slot(slot);
        let sr = &mut *s;
        let (mut row, len) = match next_row_dir(sr, forward, err) {
            Ok(Some(v)) => v,
            Ok(None) => {
                *has_row_out = false;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        };
        if !ptr::eq(row, sr.out_buf) {
            let (mut cap, old) = (sr.out_cap, sr.out_buf);
            let buf = match row_buffer(sr, old, &mut cap, len, err) {
                Ok(b) => b,
                Err(st) => return st,
            };
            sr.out_buf = buf;
            sr.out_cap = cap;
            if len > 0 {
                ptr::copy_nonoverlapping(row, buf, len as usize);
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
    err: *mut SiftErrBuf,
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
            match next_row_dir(sr, true, err) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_bsort_rescan(s: *mut CSiftBlockSort, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let sr = &mut *s;
        sr.emitted = 0;
        sr.rpos = BsRandPos::default();
        if sr.tape.nruns == 0 || !sr.rand_file.is_null() {
            return SiftStatus::Ok;
        }
        bsort_heap_free_runs(sr);
        if let Err(st) = tape_rewind(&sr.tape, err) {
            return st;
        }
        match heap_init_runs(sr, sr.tape.nruns as u32, err) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_mark(s: *mut CSiftBlockSort) {
    let sr = unsafe { &mut *s };
    sr.rmark = sr.rpos;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_restore(s: *mut CSiftBlockSort) {
    let sr = unsafe { &mut *s };
    sr.rpos = sr.rmark;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_begin_raw(
    parent: *mut c_void,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<super::bsort::SiftBsRawCmp>,
    cmp_arg: *mut c_void,
) -> *mut CSiftBlockSort {
    let mut out = ptr::null_mut();
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_begin_raw(
                parent,
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                cmp_arg,
                &mut out,
                eb,
            )
        });
    }
    out
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_bsort_begin_tuple(
    parent: *mut c_void,
    desc: *mut c_void,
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
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_begin_tuple(
                parent,
                desc,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_put_raw(
    s: *mut CSiftBlockSort,
    k0: u64,
    data: *const c_void,
    len: u32,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_put_raw(s, k0, data.cast::<u8>(), len, eb)
        });
    }
}
pub unsafe extern "C" fn sift_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut HostSlot) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_put_slot(s, slot, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_finish(s: *mut CSiftBlockSort) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            super::bsort::sift_rs_bsort_finish(s, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
) -> bool {
    let mut has = false;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_next_raw(s, out, out_len, &mut has, eb)
        });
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
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_get_slot(s, forward, slot, &mut has, eb)
        });
    }
    has
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_skip(s: *mut CSiftBlockSort, n: i64) -> bool {
    let mut ok = false;
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_bsort_skip(s, n, &mut ok, eb)
        });
    }
    ok
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bsort_rescan(s: *mut CSiftBlockSort) {
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| sift_rs_bsort_rescan(s, eb));
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_order_bsort_cursor: sift_pg_base::FnTable<3> =
    sift_pg_base::FnTable([
        sift_bsort_begin_tuple as *const ::core::ffi::c_void,
        sift_bsort_get_slot as *const ::core::ffi::c_void,
        sift_bsort_put_slot as *const ::core::ffi::c_void,
    ]);
