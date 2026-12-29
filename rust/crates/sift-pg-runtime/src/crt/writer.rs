use super::verify::CExtent;
use super::{
    MAX_BLOCK_NUMBER, cstr_or_empty, set_err, sift_r3_host_check_interrupts, sift_r3_host_rel_name,
};
pub use crate::abi::consts::{
    SIFT_WRITE_BULK, SIFT_WRITE_INIT, SIFT_WRITE_LAYOUT, SIFT_WRITE_SHARED,
};
pub(crate) use crate::crt::host::cache_prog::sift_r3_host_pfree;
use crate::crt::host::io_stream::{
    sift_r3_host_wt_bulk_take, sift_r3_host_wt_expect, sift_r3_host_wt_index,
    sift_r3_host_wt_is_bulk, sift_r3_host_wt_spare_take,
};
use crate::crt::host::leaf::op_io;
use crate::crt::host::{outputs, pg, return_value};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
const RUN_MIN: u32 = 16;
const RUN_MAX: u32 = 1024;
const RUN_BIG: u32 = 8192;
const EXTENT_TARGET: u64 = 256;
use crate::abi::consts::SIFT_PT_DATA;
pub use sift_pg_base::abi::engine::{CExtentList, CStreamWriter, CWriteBytesFn, SW_BATCH_PAGES};
pub(crate) unsafe fn sift_rs_r3_extents_subtract(
    wt: *mut sift_abi::HostWriteTarget,
    a: *mut CExtent,
    na: &mut i32,
    b: *mut CExtent,
    nb: i32,
    out_ptr: &mut *mut CExtent,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (n_a, n_b) = ((*na).max(0) as usize, nb.max(0) as usize);
        let mut va = Vec::with_capacity(n_a);
        for i in 0..n_a {
            va.push(*a.add(i));
        }
        let mut vb = Vec::with_capacity(n_b);
        for i in 0..n_b {
            vb.push(*b.add(i));
        }
        sift_host::sort::sort_unstable_by_key(&mut va[..], |e| e.start);
        sift_host::sort::sort_unstable_by_key(&mut vb[..], |e| e.start);
        let mut result = Vec::with_capacity(n_a + n_b);
        let mut j = 0usize;
        for ext in &va {
            let mut s = u64::from(ext.start);
            let e = s + u64::from(ext.nblocks);
            while j < vb.len() && u64::from(vb[j].start) + u64::from(vb[j].nblocks) <= s {
                j += 1;
            }
            let mut k = j;
            while k < vb.len() && u64::from(vb[k].start) < e {
                let bs = u64::from(vb[k].start);
                let be = bs + u64::from(vb[k].nblocks);
                if bs > s {
                    result.push(CExtent {
                        start: s as u32,
                        nblocks: (bs - s) as u32,
                    });
                }
                s = s.max(be);
                k += 1;
            }
            if s < e {
                result.push(CExtent {
                    start: s as u32,
                    nblocks: (e - s) as u32,
                });
            }
        }
        let alloc_count = result.len().max(1);
        let mut raw = core::ptr::null_mut::<u8>();
        st_try!(return_value(&mut raw, |res| {
            pg::sift_crt_pg_alloc_owner(
                wt,
                (alloc_count * core::mem::size_of::<CExtent>()) as u64,
                res,
                err,
            )
        }));
        let dst = raw.cast::<CExtent>();
        for (i, &ext) in result.iter().enumerate() {
            *dst.add(i) = ext;
        }
        if !a.is_null() {
            sift_r3_host_pfree(a.cast());
        }
        *na = result.len() as i32;
        *out_ptr = dst;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_bulk_trim_spare(
    spare: *mut CExtent,
    nspare: *mut i32,
    next_blk: *mut u32,
) {
    unsafe {
        let n = (*nspare).max(0) as usize;
        if n == 0 {
            return;
        }
        let slice = sift_pg_base::guard::opt_slice_mut(spare, n);
        sift_host::sort::sort_unstable_by_key(&mut slice[..], |e| e.start);
        let (mut len, mut nxt) = (n, *next_blk);
        while len > 0 && slice[len - 1].start + slice[len - 1].nblocks == nxt {
            len -= 1;
            nxt = slice[len].start;
        }
        *nspare = len as i32;
        *next_blk = nxt;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_tell(sw: *const CStreamWriter) -> u64 {
    unsafe { (*sw).pos }
}
fn wt_take(
    wt: *mut sift_abi::HostWriteTarget,
    want: u32,
    min: u32,
    got: &mut u32,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let mut start = 0u32;
        if sift_r3_host_wt_spare_take(wt, want, min, &mut start, got) {
            return Ok(start);
        }
        if sift_r3_host_wt_is_bulk(wt) {
            let mut overflow = false;
            sift_r3_host_wt_bulk_take(wt, want, &mut start, &mut overflow);
            if overflow {
                let name = cstr_or_empty(sift_r3_host_rel_name(sift_r3_host_wt_index(wt).cast()));
                let msg =
                    format!("sift index \"{name}\" cannot grow past {MAX_BLOCK_NUMBER} blocks");
                return Err(set_err(
                    err,
                    SiftStatus::ErrLimit,
                    &msg,
                    None,
                    Some(
                        "A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.",
                    ),
                ));
            }
            *got = want;
            return Ok(start);
        }
        let (s, g) = outputs(|(u2, u3)| {
            op_io::wt_shared_take(wt, u64::from(want), u64::from(min), u2, u3, err)
        })?;
        *got = g as u32;
        Ok(s as u32)
    }
}
pub(crate) unsafe fn sift_rs_r3_wt_reserve(
    wt: *mut sift_abi::HostWriteTarget,
    nblocks: u32,
    out_blk: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut got = 0u32;
    match wt_take(wt, nblocks, nblocks, &mut got, err) {
        Ok(blk) => {
            unsafe { *out_blk = blk };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
#[inline]
fn run_cap(sw: &CStreamWriter) -> u32 {
    let share = ((sw.pos / (SIFT_PAGE_PAYLOAD as u64)) / 16) as u32;
    let (expect, is_bulk) = unsafe {
        (
            sift_r3_host_wt_expect(sw.wt.cast()),
            sift_r3_host_wt_is_bulk(sw.wt.cast()),
        )
    };
    if expect == 0 && !is_bulk {
        RUN_BIG.min(RUN_MIN.max(share))
    } else {
        RUN_MAX.max(RUN_BIG.min(share))
    }
}
#[inline]
fn run_min(sw: &CStreamWriter) -> u32 {
    let expect = unsafe { sift_r3_host_wt_expect(sw.wt.cast()) };
    if expect == 0 {
        return RUN_MIN.max(sw.grow / 4);
    }
    if expect < u64::from(RUN_MIN) {
        return if expect > sw.blocks {
            (expect - sw.blocks) as u32
        } else {
            1
        };
    }
    RUN_MIN.max(sw.grow.min((expect / EXTENT_TARGET) as u32))
}
#[inline]
fn run_want(sw: &CStreamWriter, min: u32) -> u32 {
    let raw_expect = unsafe { sift_r3_host_wt_expect(sw.wt.cast()) };
    if raw_expect == 0 {
        return sw.grow;
    }
    let expect = raw_expect + raw_expect / 16 + u64::from(RUN_MIN);
    let rem = if expect > sw.blocks {
        (expect - sw.blocks).min(u64::from(u32::MAX)) as u32
    } else {
        0
    };
    min.max(sw.grow.min(rem))
}
fn sw_log_local(sw: &mut CStreamWriter, err: &mut SiftErrBuf) -> SiftStatus {
    let n = sw.nlocal;
    if n <= 0 {
        return SiftStatus::Ok;
    }
    st_try!(unsafe {
        op_io::wt_log_batch(
            sw.wt.cast(),
            sw.local_blk.as_ptr().cast_mut().cast(),
            sw.local.cast(),
            i64::from(n),
            err,
        )
    });
    sw.nlocal = 0;
    SiftStatus::Ok
}
fn sw_flush(sw: &mut CStreamWriter, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if sw.page.is_null() {
            return SiftStatus::Ok;
        }
        crate::crt::host::pg_syms::sift_page_set_used(sw.page.cast(), sw.used as u16);
        if sift_r3_host_wt_is_bulk(sw.wt.cast()) {
            st_try!(op_io::wt_put_bulk(
                sw.wt.cast(),
                sw.page.cast(),
                u64::from(sw.blk),
                err
            ));
        } else {
            if sw.nlocal as usize >= SW_BATCH_PAGES {
                st_try!(sw_log_local(sw, err));
            }
            let idx = sw.nlocal as usize;
            sw.local_blk[idx] = sw.blk;
            sw.nlocal += 1;
            if sw.nlocal as usize == SW_BATCH_PAGES {
                st_try!(sw_log_local(sw, err));
            }
        }
        sw.page = core::ptr::null_mut();
        sift_r3_host_check_interrupts(err)
    }
}
fn sw_start_page(sw: &mut CStreamWriter, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if sw.run_next == sw.run_end {
            let min = run_min(sw);
            let want = run_want(sw, min);
            let mut got = 0u32;
            let start =
                sift_pg_base::try_status!(value, wt_take(sw.wt.cast(), want, min, &mut got, err));
            sw.run_next = start;
            sw.run_end = start + got;
            sw.blocks += u64::from(got);
            sw.grow = (sw.grow * 2).min(run_cap(sw));
        }
        sw.blk = sw.run_next;
        sw.run_next += 1;
        st_try!(pg::sift_crt_pg_extent_add(
            (&raw mut sw.ext).cast(),
            u64::from(sw.blk),
            err
        ));
        let local_slot = if sw.local.is_null() {
            core::ptr::null_mut()
        } else {
            sw.local.add((sw.nlocal as usize) * 8192)
        };
        let mut page = core::ptr::null_mut::<u8>();
        st_try!(return_value(&mut page, |res| op_io::wt_get_page(
            sw.wt.cast(),
            local_slot.cast(),
            res,
            err
        )));
        sw.page = page;
        crate::crt::host::pg_syms::sift_page_init_data(
            sw.page.cast(),
            SIFT_PT_DATA as u16,
            sw.gen_id,
        );
        sw.used = 0;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_r3_sw_write(
    sw_ptr: *mut CStreamWriter,
    data: *const u8,
    mut len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sw = &mut *sw_ptr;
        if let Some(emit_fn) = sw.emit {
            let st = pg::sift_crt_pg_write_bytes(
                (emit_fn as *mut u8).cast(),
                sw.emit_arg.cast(),
                data.cast_mut().cast(),
                len as u64,
                &mut *err,
            );
            if st == SiftStatus::Ok {
                sw.pos += len as u64;
            }
            return st;
        }
        if !sw.spool.is_null() {
            let st = pg::sift_crt_pg_spool_write(
                sw.spool.cast(),
                data.cast_mut().cast(),
                len as u64,
                &mut *err,
            );
            if st == SiftStatus::Ok {
                sw.pos += len as u64;
            }
            return st;
        }
        let mut p = data.cast::<u8>();
        while len > 0 {
            if sw.page.is_null() || sw.used == SIFT_PAGE_PAYLOAD {
                st_try!(sw_flush(sw, &mut *err));
                st_try!(sw_start_page(sw, &mut *err));
            }
            let n = len.min(SIFT_PAGE_PAYLOAD - sw.used);
            let dst = sw.page.cast::<u8>().add(24 + sw.used);
            core::ptr::copy_nonoverlapping(p, dst, n);
            p = p.add(n);
            sw.used += n;
            sw.pos += n as u64;
            len -= n;
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_r3_sw_finish(
    sw_ptr: *mut CStreamWriter,
    out_nextents: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sw = &mut *sw_ptr;
        st_try!(sw_flush(sw, &mut *err));
        if sw.nlocal > 0 {
            st_try!(sw_log_local(sw, &mut *err));
        }
        let rem = sw.run_end - sw.run_next;
        if rem > 0 {
            st_try!(op_io::wt_spare_push(
                sw.wt.cast(),
                u64::from(sw.run_next),
                u64::from(rem),
                &mut *err
            ));
        }
        sw.run_next = sw.run_end;
        *out_nextents = sw.ext.n;
        *out_ext = sw.ext.ext;
        SiftStatus::Ok
    }
}
