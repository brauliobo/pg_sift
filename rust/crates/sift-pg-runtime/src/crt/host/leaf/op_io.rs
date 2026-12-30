use crate::common;
use crate::crt::host::cb_sql::sr_stream_cb;
use crate::crt::host::io_stream;
use crate::crt::host::leaf::op_io;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    CSiftExtent, CSiftStreamReader, CSiftWriteTarget, INVALID_BUFFER, ReleaseBuffer,
    UnlockReleaseBuffer, read_stream_end, sift_maint_ring, sift_page_init_data, sift_page_set_used,
};
#[cfg(feature = "testing")]
use crate::crt::host::set_pg_err;
use crate::crt::host::{CastPtrExt, ret_val, try_status};
use crate::crt::progress_ops;
use crate::crt::reader::CSrRange;
use crate::f1::store::{dirchain_memo, store};
use crate::maint::pace_crash;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic;
use core::{mem, ptr};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "testing")]
use sift_f1_store::wire;
#[cfg(feature = "testing")]
use sift_pg_f1::store::entry;
unsafe fn wt_push_extent(
    owner: *mut sift_abi::HostWriteTarget,
    arr: &mut *mut CSiftExtent,
    n: &mut c_int,
    cap: &mut c_int,
    ext: CSiftExtent,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        if *n >= *cap {
            let ncap = (*cap * 2).max(16);
            let bytes = (ncap as u64) * 8;
            *arr = if arr.is_null() {
                ret_val(|r| pg::sift_crt_pg_alloc_owner(owner, bytes, r, err))?
            } else {
                ret_val(|r| pg::sift_crt_pg_resize((*arr).cast(), bytes, r, err))?
            };
            *cap = ncap;
        }
        *(*arr).add(*n as usize) = ext;
        *n += 1;
        Ok(())
    })
}
unsafe fn wt_bulk_write_buf(
    bulk: *mut u8,
    blk: u64,
    page: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe { pg::sift_crt_pg_bulk_write(bulk.cast(), page.cast(), blk, err) });
    progress_ops::sift_progress_build_pages(1);
    SiftStatus::Ok
}
unsafe fn wt_fill_layout_pages(wt: &CSiftWriteTarget, meta_pg: *mut u8, dir_pg: *mut u8) {
    unsafe {
        sift_page_init_data(meta_pg.cast(), 1, 0);
        let extended = wt.meta[64..].iter().any(|&b| b != 0);
        let used = if extended { wt.meta.len() } else { 64 };
        sift_pg_base::guard::copy_opt(wt.meta.as_ptr(), meta_pg.add(24), used);
        sift_page_set_used(meta_pg.cast(), used as u16);
        sift_page_init_data(dir_pg.cast(), 2, 0);
        sift_page_set_used(dir_pg.cast(), 8);
    }
}
#[repr(C)]
struct CRangeStream {
    sr: *const CSiftStreamReader,
    page: u32,
    end: u32,
    cur: c_int,
}
unsafe extern "C" fn sr_range_cb(
    _stream: *mut c_void,
    private_data: *mut c_void,
    _per_buffer_data: *mut c_void,
) -> u32 {
    unsafe {
        let r = &mut *private_data.cast::<CRangeStream>();
        if r.page >= r.end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        let p = r.page;
        r.page = p + 1;
        io_stream::sift_crt_sr_page_block(r.sr.cast(), p, &raw mut r.cur)
    }
}
unsafe fn sr_walk_range(
    sr: &mut CSiftStreamReader,
    first: u32,
    end: u32,
    err: &mut SiftErrBuf,
    mut on_buf: impl FnMut(c_int, &mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    try_status(|| unsafe {
        let mut st_r = CRangeStream {
            sr: sr as *const CSiftStreamReader,
            page: first,
            end,
            cur: sr.cur,
        };
        let s: *mut u8 = ret_val(|r| {
            pg::sift_crt_pg_begin_stream(
                sr.index.cast(),
                sr.bas.cast(),
                (sr_range_cb as *mut u8).cast(),
                (&raw mut st_r).cast(),
                1, // READ_STREAM_FULL
                0,
                r,
                err,
            )
        })?;
        loop {
            let (mut na_u1, mut na_i0) = (0u64, 0i64);
            let st = pg::sift_crt_pg_next_buffer(s.cast(), 0, &mut na_u1, &mut na_i0, err);
            if st != SiftStatus::Ok {
                read_stream_end(s.cast());
                return Err(st);
            }
            let buf = na_i0 as i32;
            if buf == INVALID_BUFFER {
                break;
            }
            let st2 = on_buf(buf, &mut *err);
            if st2 != SiftStatus::Ok {
                read_stream_end(s.cast());
                return Err(st2);
            }
        }
        read_stream_end(s.cast());
        sr.cur = st_r.cur;
        Ok(())
    })
}
pub(crate) unsafe fn wt_begin(
    a_p0: *mut u8,
    a_i0: i64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let (index, mode) = (a_p0, a_i0 as i32);
        let pa_ret: u64 = ret_val(|r| {
            pg::sift_crt_pg_alloc_zero(
                ptr::null_mut(),
                mem::size_of::<CSiftWriteTarget>() as u64,
                r,
                err,
            )
        })?;
        let wt = &mut *pa_ret.cast_ptr::<CSiftWriteTarget>();
        wt.index = index.cast();
        wt.mode = mode;
        if mode != 1 {
            let fork = if mode == 2 { 3 } else { 0 }; // INIT_FORKNUM=3, MAIN_FORKNUM=0
            if mode != 3 {
                wt.bulk = ret_val(|r| pg::sift_crt_pg_bulk_start(index.cast(), fork, r, err))?;
            }
            wt.next = 2; // FIRST_DATA_BLKNO
        }
        *out_ret = (wt as *mut CSiftWriteTarget) as usize as u64;
        Ok(())
    })
}
pub(crate) unsafe fn wt_init_meta(
    target: *mut sift_abi::HostWriteTarget,
    k1: f32,
    b: f32,
    hash: u32,
    flags: u32,
    cfg: *const c_char,
) {
    unsafe {
        let wt = &mut *target.cast::<CSiftWriteTarget>();
        store::sift_dir_memo_drop(wt.index);
        dirchain_memo::sift_dirchain_memo_drop(wt.index);
        let meta = &mut wt.meta;
        meta.fill(0);
        meta[..4].copy_from_slice(&0x5349_4654_u32.to_ne_bytes());
        meta[4..6].copy_from_slice(&1_u16.to_ne_bytes());
        meta[6..8].copy_from_slice(&2_u16.to_ne_bytes());
        meta[8..12].copy_from_slice(&k1.to_ne_bytes());
        meta[12..16].copy_from_slice(&b.to_ne_bytes());
        meta[16..20].copy_from_slice(&hash.to_ne_bytes());
        meta[20..24].copy_from_slice(&flags.to_ne_bytes());
        meta[24..32].copy_from_slice(&1_u64.to_ne_bytes());
        meta[48..52].copy_from_slice(&u32::MAX.to_ne_bytes());
        if !cfg.is_null() {
            let bytes = core::ffi::CStr::from_ptr(cfg).to_bytes();
            if !bytes.is_empty() {
                let n = bytes.len().min(127);
                meta[268..268 + n].copy_from_slice(&bytes[..n]);
                meta[6..8].copy_from_slice(&5_u16.to_ne_bytes());
            }
        }
        wt.have_meta = true;
    }
}
pub(crate) unsafe fn wt_shared_take(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_u0: u64,
    a_u1: u64,
    out_u2: &mut u64,
    out_u3: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let mut ba_u3: u64 = 0;
        let mut ba_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_reserve_below(
            wt.index.cast(),
            a_u0,
            a_u1,
            0,
            0,
            &mut ba_u3,
            &mut ba_ret,
            err
        ));
        let (start, got) = (ba_ret as u32, ba_u3 as u32);
        let owner = wt.index;
        st_try!(wt_push_extent(
            owner.cast(),
            &mut wt.taken,
            &mut wt.ntaken,
            &mut wt.maxtaken,
            CSiftExtent {
                start,
                nblocks: got
            },
            err
        ));
        #[cfg(feature = "testing")]
        if sift_pg_f1::store::upd::sift_test_run_gap.load(atomic::Ordering::Relaxed) {
            let page = entry::sift_alloc_page(owner.cast(), wire::SiftPageType::Free as u32, 0);
            UnlockReleaseBuffer(page);
        }
        *out_u2 = u64::from(start);
        *out_u3 = u64::from(got);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn wt_reserve_below(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    out_ret: &mut u64,
    out_u3: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        pg::sift_crt_pg_reserve_below(wt.index.cast(), a_u0, a_u1, a_u2, 1, out_u3, out_ret, err)
    }
}
pub(crate) unsafe fn wt_spare_push(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let owner = ptr::from_mut(wt).cast();
        wt_push_extent(
            owner,
            &mut wt.spare,
            &mut wt.nspare,
            &mut wt.maxspare,
            CSiftExtent {
                start: a_u0 as u32,
                nblocks: a_u1 as u32,
            },
            err,
        )
    }
}
pub(crate) unsafe fn wt_log_batch(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_p1: *mut u8,
    a_p2: *mut u8,
    a_i0: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let blknos = {
            let ptr: *const u32 = a_p1.cast();
            sift_pg_base::guard::opt_slice(ptr, a_i0.max(0) as usize)
        };
        let pages_base = a_p2.cast::<u8>();
        let n = blknos.len();
        if wt.paced {
            pace_crash::sift_f2_pace_pages(n as u64);
        }
        #[cfg(feature = "testing")]
        {
            let limit = crate::f1::store::upd::sift_test_fail_pages.load(atomic::Ordering::Relaxed);
            if limit > 0 {
                wt.npages += n as i32;
                if wt.npages > limit {
                    return set_pg_err(
                        err,
                        crate::crt::host::pg_sqlstate(b"XX000"),
                        &format!("sift test: injected failure after {limit} pages"),
                        None,
                        None,
                    );
                }
            }
        }
        let mut bufs = [0i32; 16];
        let mut srcs = [ptr::null_mut::<c_char>(); 16];
        for i in 0..n {
            bufs[i] = match ret_val(|r| {
                pg::sift_crt_pg_new_locked(wt.index.cast(), u64::from(blknos[i]), r, err)
            }) {
                Ok(b) => b,
                Err(st) => return st,
            };
            srcs[i] = pages_base.add(i * 8192).cast();
        }
        let st = pg::sift_crt_pg_log_pages(
            wt.index.cast(),
            bufs.as_mut_ptr().cast(),
            srcs.as_mut_ptr().cast(),
            n as i64,
            err,
        );
        for &b in &bufs[..n] {
            UnlockReleaseBuffer(b);
        }
        st
    }
}
pub(crate) unsafe fn wt_put_bulk(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        wt_bulk_write_buf(wt.bulk.cast(), a_u0, a_p1, err)
    }
}
pub(crate) unsafe fn wt_get_page(
    a_p0: *mut u8,
    a_p1: *mut u8,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            pg::sift_crt_pg_bulk_buffer(wt.bulk.cast(), out_ret, err)
        } else {
            *out_ret = a_p1 as usize as u64;
            SiftStatus::Ok
        }
    }
}
pub(crate) unsafe fn wt_put_page(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_p1: *mut u8,
    a_u0: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            let dst: *mut u8 = ret_val(|r| pg::sift_crt_pg_bulk_buffer(wt.bulk.cast(), r, err))?;
            sift_pg_base::guard::copy_opt(a_p1.cast::<u8>(), dst, 8192);
            wt_bulk_write_buf(wt.bulk.cast(), a_u0, dst.cast(), err).into_result()
        } else {
            let blk = a_u0 as u32;
            op_io::wt_log_batch(a_p0, (&raw const blk).cast_mut().cast(), a_p1, 1, err)
                .into_result()
        }
    })
}
pub(crate) unsafe fn wt_finish_layout(
    a_p0: *mut sift_abi::HostWriteTarget,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        wt.meta
            .as_mut_ptr()
            .add(52)
            .cast::<u32>()
            .write_unaligned(wt.next);
        let mut meta_pg = common::AlignedPage::zero();
        let mut dir_pg = common::AlignedPage::zero();
        wt_fill_layout_pages(wt, meta_pg.0.as_mut_ptr(), dir_pg.0.as_mut_ptr());
        pg::sift_crt_pg_reserve_blocks(
            wt.index.cast(),
            meta_pg.0.as_mut_ptr().cast(),
            dir_pg.0.as_mut_ptr().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn wt_finish_bulk(
    a_p0: *mut sift_abi::HostWriteTarget,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            if wt.nspare > 0 && !wt.spare.is_null() {
                const FL_CAP: usize = 509;
                let nsp = wt.nspare as usize;
                let k = nsp.div_ceil(FL_CAP);
                let first_fl = wt.next;
                wt.next = wt.next.wrapping_add(k as u32);
                for i in 0..k {
                    let fp: *mut u8 =
                        ret_val(|r| pg::sift_crt_pg_bulk_buffer(wt.bulk.cast(), r, err))?;
                    sift_page_init_data(fp.cast(), 8, 0); // SIFT_PT_FREELIST=8
                    let start_idx = i * FL_CAP;
                    let cnt = (nsp - start_idx).min(FL_CAP);
                    let next_blk = if i + 1 < k {
                        first_fl + (i as u32) + 1
                    } else {
                        0xFFFF_FFFF
                    };
                    fp.add(24).cast::<u32>().write_unaligned(next_blk);
                    fp.add(28).cast::<u32>().write_unaligned(cnt as u32);
                    for j in 0..cnt {
                        let e = *wt.spare.add(start_idx + j);
                        let dst = fp.add(32 + j * 16);
                        dst.cast::<u32>().write_unaligned(e.start);
                        dst.add(4).cast::<u32>().write_unaligned(e.nblocks);
                        dst.add(8).cast::<u64>().write_unaligned(0); // freed_xid = Invalid
                    }
                    sift_page_set_used(fp.cast(), (8 + cnt * 16) as u16);
                    wt_bulk_write_buf(
                        wt.bulk.cast(),
                        u64::from(first_fl + i as u32),
                        fp.cast(),
                        err,
                    )
                    .into_result()?;
                }
                wt.meta
                    .as_mut_ptr()
                    .add(48)
                    .cast::<u32>()
                    .write_unaligned(first_fl);
                wt.nspare = 0;
            }
            wt.meta
                .as_mut_ptr()
                .add(52)
                .cast::<u32>()
                .write_unaligned(wt.next);
            let mp: *mut u8 = ret_val(|r| pg::sift_crt_pg_bulk_buffer(wt.bulk.cast(), r, err))?;
            let dp: *mut u8 = ret_val(|r| pg::sift_crt_pg_bulk_buffer(wt.bulk.cast(), r, err))?;
            wt_fill_layout_pages(wt, mp, dp);
            wt_bulk_write_buf(wt.bulk.cast(), 0, mp.cast(), err).into_result()?;
            wt_bulk_write_buf(wt.bulk.cast(), 1, dp.cast(), err).into_result()?;
            pg::sift_crt_pg_bulk_finish(wt.bulk.cast(), err).into_result()?;
            wt.bulk = ptr::null_mut();
        }
        Ok(())
    })
}
pub(crate) unsafe fn wt_store_update_rel(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_p1: *mut u8,
    a_i0: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let (ptr_e, n_e) = if !a_p1.is_null() {
            (a_p1, a_i0 as i32)
        } else {
            (wt.taken.cast(), wt.ntaken)
        };
        if n_e > 0 && !ptr_e.is_null() {
            st_try!(pg::sift_crt_pg_store_release(
                wt.index.cast(),
                ptr_e.cast(),
                i64::from(n_e),
                err
            ));
        }
        if a_p1.is_null() {
            wt.ntaken = 0;
            wt.nspare = 0;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sr_init_env(
    a_i0: i64,
    out_p0: &mut *mut u8,
    out_p1: &mut *mut u8,
    out_p2: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let mcxt = crate::crt::host::pg_syms::CurrentMemoryContext;
        *out_p2 = ret_val(|r| {
            pg::sift_crt_pg_alloc(mcxt.cast(), ((a_i0 as usize + 1) * 4) as u64, r, err)
        })?;
        *out_p0 = mcxt.cast();
        *out_p1 = sift_maint_ring.cast();
        Ok(())
    })
}
pub(crate) unsafe fn sr_stream_begin(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    try_status(|| unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        if !sr.stream.is_null() {
            read_stream_end(sr.stream.cast());
            sr.stream = ptr::null_mut();
        }
        sr.pf_page = a_u0 as u32;
        sr.pf_end = a_u1 as u32;
        let old_cx =
            pg::sift_crt_pg_switch_context(sr.mcxt.cast()) as usize as *mut sift_abi::HostMemCtx;
        let res = ret_val(|r| {
            pg::sift_crt_pg_begin_stream(
                sr.index.cast(),
                sr.bas.cast(),
                (sr_stream_cb as *mut u8).cast(),
                ptr::from_mut(sr).cast(),
                u64::from(a_u2 != 0), // READ_STREAM_FULL vs DEFAULT
                4,                    // sizeof(uint32) per_buffer_data
                r,
                err,
            )
        });
        let _ = pg::sift_crt_pg_switch_context(old_cx.cast());
        sr.stream = res?;
        Ok(())
    })
}
pub(crate) unsafe fn sr_stream_next(
    a_p0: *mut u8,
    out_i0: &mut i64,
    out_u0: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        pg::sift_crt_pg_next_buffer(sr.stream.cast(), 1, out_u0, out_i0, err)
    }
}
pub(crate) unsafe fn sr_read_range(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        sr_walk_range(sr, a_u0 as u32, a_u1 as u32, err, |buf, _| {
            ReleaseBuffer(buf);
            SiftStatus::Ok
        })
    }
}
pub(crate) unsafe fn sr_copy_stream(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    a_u3: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let dst = a_p1.cast::<u8>();
        let mut in_off = a_u2 as usize;
        let mut left = a_u3 as usize;
        let mut out_off = 0usize;
        let (index, gen_id) = (sr.index, sr.seg_gen);
        sr_walk_range(sr, a_u0 as u32, a_u1 as u32, err, |buf, eb| {
            let take = left.min(SIFT_PAGE_PAYLOAD - in_off);
            let mut data = ptr::null();
            let st =
                pg::sift_crt_pg_page_data(index, gen_id, true, buf, in_off + take, &mut data, eb);
            if st != SiftStatus::Ok {
                UnlockReleaseBuffer(buf);
                return st;
            }
            sift_pg_base::guard::copy_opt(data.add(in_off), dst.add(out_off), take);
            UnlockReleaseBuffer(buf);
            out_off += take;
            left -= take;
            in_off = 0;
            SiftStatus::Ok
        })
    }
}
pub(crate) unsafe fn sr_lock_check(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let in_off = a_u0 as usize;
        let len = a_u1 as usize;
        let mut data = ptr::null();
        st_try!(pg::sift_crt_pg_page_data(
            sr.index,
            sr.seg_gen,
            !sr.locked,
            sr.buf,
            in_off + len,
            &mut data,
            err
        ));
        sr.locked = true;
        *out_ret = (data.add(in_off).cast_mut().cast::<c_void>()) as usize as u64;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sr_read_ranges(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_i0: i64,
    out_ret: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let ranges = {
            let ptr: *const CSrRange = a_p1.cast();
            sift_pg_base::guard::opt_slice(ptr, a_i0.max(0) as usize)
        };
        let mut reads = 0u64;
        for r in ranges {
            let first = (r.off / SIFT_PAGE_PAYLOAD as u64) as u32;
            let end = (r
                .off
                .saturating_add(r.len)
                .div_ceil(SIFT_PAGE_PAYLOAD as u64)) as u32;
            let mut p = first;
            while p < end {
                let mut cur = 0i32;
                let blk = io_stream::sift_crt_sr_page_block(ptr::from_ref(sr).cast(), p, &mut cur);
                st_try!(prefetch_block(sr.index, blk, &mut reads, err));
                p += 1;
            }
        }
        *out_ret = reads;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sr_multi_wave(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_i0: i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let blks = {
            let ptr: *const u32 = a_p1.cast();
            sift_pg_base::guard::opt_slice(ptr, a_i0.max(0) as usize)
        };
        for &blk in blks {
            st_try!(prefetch_block(sr.index, blk, &mut 0, err));
        }
        SiftStatus::Ok
    }
}
unsafe fn prefetch_block(
    index: *mut sift_abi::HostRel,
    blk: u32,
    reads: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut buf = 0;
        st_try!(pg::sift_crt_pg_read_buffer(
            index, blk, false, &mut 0, &mut buf, err
        ));
        if buf != INVALID_BUFFER {
            ReleaseBuffer(buf);
            *reads += 1
        }
        SiftStatus::Ok
    }
}
