//! runtime, IO, writer, stream-reader, parbuild, and init orchestration in Rust.

use crate::crt::host::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::crt::host::cb_sql::sr_stream_cb;
use crate::crt::host::pg_syms::CSiftExtent;
use crate::crt::host::pg_syms::CSiftStreamReader;
use crate::crt::host::pg_syms::CSiftWriteTarget;
use crate::crt::host::pg_syms::INVALID_BUFFER;
use crate::crt::host::pg_syms::ReleaseBuffer;
use crate::crt::host::pg_syms::UnlockReleaseBuffer;
use crate::crt::host::pg_syms::read_stream_end;
use crate::crt::host::pg_syms::sift_maint_ring;
use crate::crt::host::pg_syms::sift_page_init_data;
use crate::crt::host::pg_syms::sift_page_set_used;
use crate::crt::host::set_pg_err;
use crate::crt::reader::CSrRange;

use crate::crt::host::CastPtrExt;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

unsafe fn wt_push_extent(
    owner: *mut sift_abi::HostWriteTarget,
    arr: &mut *mut CSiftExtent,
    n: &mut c_int,
    cap: &mut c_int,
    ext: CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: grows extent array in `owner`'s context and appends `ext`.
    unsafe {
        if *n >= *cap {
            let ncap = (*cap * 2).max(16);
            let ra_p0;
            let mut ra_ret: u64 = 0;
            let ra_u0: u64 = (ncap as u64) * 8;
            if arr.is_null() {
                ra_p0 = owner;
                st_try!(pg::sift_crt_pg_alloc_owner(ra_p0, ra_u0, &mut ra_ret, err));
            } else {
                ra_p0 = (*arr).cast();
                st_try!(pg::sift_crt_pg_resize(ra_p0, ra_u0, &mut ra_ret, err));
            }
            *arr = ra_ret as usize as *mut CSiftExtent;
            *cap = ncap;
        }
        *(*arr).add(*n as usize) = ext;
        *n += 1;
        SiftStatus::Ok
    }
}

unsafe fn wt_bulk_write_buf(
    bulk: *mut c_void,
    blk: u64,
    page: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    st_try!(unsafe { pg::sift_crt_pg_bulk_write(bulk, page, blk, err) });
    crate::crt::progress_ops::sift_progress_build_pages(1);
    SiftStatus::Ok
}

unsafe fn wt_fill_layout_pages(wt: &CSiftWriteTarget, meta_pg: *mut u8, dir_pg: *mut u8) {
    // SAFETY: initializes block 0 (`SIFT_PT_META`) and block 1 (`SIFT_PT_DIRECTORY`).
    unsafe {
        sift_page_init_data(meta_pg.cast(), 1, 0);
        let extended = wt.meta[64..].iter().any(|&b| b != 0);
        let used = if extended { wt.meta.len() } else { 64 };
        ptr::copy_nonoverlapping(wt.meta.as_ptr(), meta_pg.add(24), used);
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
    // SAFETY: reads next block in `[page, end)` using local cursor without touching `sr.stream`.
    unsafe {
        let r = &mut *private_data.cast::<CRangeStream>();
        if r.page >= r.end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        let p = r.page;
        r.page = p + 1;
        crate::crt::host::io_stream::sift_crt_sr_page_block(r.sr.cast(), p, &raw mut r.cur)
    }
}

unsafe fn sr_walk_range(
    sr: &mut CSiftStreamReader,
    first: u32,
    end: u32,
    err: *mut SiftErrBuf,
    mut on_buf: impl FnMut(c_int, *mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    let mut st_r = CRangeStream {
        sr: sr as *const CSiftStreamReader,
        page: first,
        end,
        cur: sr.cur,
    };
    let mut ba_ret: u64 = 0;
    let ba_p0: *mut c_void = sr.index.cast();
    let ba_p1: *mut c_void = sr.bas;
    let ba_p2: *mut c_void = sr_range_cb as *mut c_void;
    let ba_p3: *mut c_void = (&raw mut st_r).cast();
    let ba_u0: u64 = 1; // READ_STREAM_FULL
    let ba_u1: u64 = 0;
    unsafe {
        st_try!(pg::sift_crt_pg_begin_stream(
            ba_p0,
            ba_p1,
            ba_p2,
            ba_p3,
            ba_u0,
            ba_u1,
            &mut ba_ret,
            err
        ));
        let s = ba_ret as usize as *mut c_void;
        loop {
            let mut na_u1: u64 = 0;
            let mut na_i0: i64 = 0;
            let st = pg::sift_crt_pg_next_buffer(s, 0, &mut na_u1, &mut na_i0, err);
            if st != SiftStatus::Ok {
                read_stream_end(s);
                return st;
            }
            let buf = na_i0 as c_int;
            if buf == INVALID_BUFFER {
                break;
            }
            let st2 = on_buf(buf, err);
            if st2 != SiftStatus::Ok {
                read_stream_end(s);
                return st2;
            }
        }
        read_stream_end(s);
        sr.cur = st_r.cur;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn wt_begin(
    a_p0: *mut c_void,
    a_i0: i64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let index = a_p0;
        let mode = a_i0 as c_int;
        let mut pa_ret: u64 = 0;
        // palloc0

        st_try!(pg::sift_crt_pg_alloc_zero(
            core::ptr::null_mut(),
            core::mem::size_of::<CSiftWriteTarget>() as u64,
            &mut pa_ret,
            err
        ));
        let wt = &mut *pa_ret.cast_ptr::<CSiftWriteTarget>();
        wt.index = index.cast();
        wt.mode = mode;
        if mode != 1 {
            // BULK (0), INIT (2), or LAYOUT (3)
            let fork = if mode == 2 { 3 } else { 0 }; // INIT_FORKNUM=3, MAIN_FORKNUM=0
            if mode != 3 {
                let mut ba_ret: u64 = 0;
                st_try!(pg::sift_crt_pg_bulk_start(index, fork, &mut ba_ret, err));
                wt.bulk = ba_ret as usize as *mut c_void;
            }
            wt.next = 2; // FIRST_DATA_BLKNO
        }
        *out_ret = (wt as *mut CSiftWriteTarget) as usize as u64;
        SiftStatus::Ok
    }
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
        crate::f1::store::store::sift_dir_memo_drop(wt.index);
        crate::f1::store::dirchain_memo::sift_dirchain_memo_drop(wt.index);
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
    err: *mut SiftErrBuf,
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
        if sift_pg_f1::store::upd::sift_test_run_gap.load(core::sync::atomic::Ordering::Relaxed) {
            let page = sift_pg_f1::store::entry::sift_alloc_page(
                owner.cast(),
                sift_f1_store::wire::SiftPageType::Free as u32,
                0,
            );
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let mut ba_u3: u64 = 0;
        let mut ba_ret: u64 = 0;

        st_try!(pg::sift_crt_pg_reserve_below(
            wt.index.cast(),
            a_u0,
            a_u1,
            a_u2,
            1,
            &mut ba_u3,
            &mut ba_ret,
            err
        ));
        *out_ret = ba_ret;
        *out_u3 = ba_u3;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn wt_spare_push(
    a_p0: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let owner = core::ptr::from_mut(wt).cast();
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
    a_p1: *mut c_void,
    a_p2: *mut c_void,
    a_i0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let blknos = core::slice::from_raw_parts(a_p1.cast::<u32>(), a_i0 as usize);
        let pages_base = a_p2.cast::<u8>();
        let n = blknos.len();
        if wt.paced {
            crate::maint::pace_crash::sift_f2_pace_pages(n as u64);
        }
        #[cfg(feature = "testing")]
        {
            let limit = crate::f1::store::upd::sift_test_fail_pages
                .load(core::sync::atomic::Ordering::Relaxed);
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
            let mut na_ret: u64 = 0;

            st_try!(pg::sift_crt_pg_new_locked(
                wt.index.cast(),
                u64::from(blknos[i]),
                &mut na_ret,
                err
            ));
            bufs[i] = na_ret as i32;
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
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_u0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        wt_bulk_write_buf(wt.bulk, a_u0, a_p1, err)
    }
}

pub(crate) unsafe fn wt_get_page(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            let mut ba_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_bulk_buffer(wt.bulk, &mut ba_ret, err));
            *out_ret = ba_ret;
        } else {
            *out_ret = a_p1 as usize as u64;
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn wt_put_page(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_p1: *mut c_void,
    a_u0: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &*a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            let mut ba_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_bulk_buffer(wt.bulk, &mut ba_ret, err));
            let dst = ba_ret as usize as *mut u8;
            ptr::copy_nonoverlapping(a_p1.cast::<u8>(), dst, 8192);
            wt_bulk_write_buf(wt.bulk, a_u0, dst.cast(), err)
        } else {
            let blk = a_u0 as u32;

            crate::crt::host::leaf::op_io::wt_log_batch(
                a_p0,
                (&raw const blk).cast_mut().cast(),
                a_p1,
                1,
                err,
            )
        }
    }
}

pub(crate) unsafe fn wt_finish_layout(
    a_p0: *mut sift_abi::HostWriteTarget,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        *wt.meta.as_mut_ptr().add(52).cast::<u32>() = wt.next;
        let mut meta_pg = crate::common::AlignedPage::zeroed();
        let mut dir_pg = crate::common::AlignedPage::zeroed();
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        if !wt.bulk.is_null() {
            if wt.nspare > 0 && !wt.spare.is_null() {
                const FL_CAP: usize = 509;
                let nsp = wt.nspare as usize;
                let k = nsp.div_ceil(FL_CAP);
                let first_fl = wt.next;
                wt.next = wt.next.wrapping_add(k as u32);
                for i in 0..k {
                    let mut fb_ret: u64 = 0;
                    st_try!(pg::sift_crt_pg_bulk_buffer(wt.bulk, &mut fb_ret, err));
                    let fp = fb_ret as usize as *mut u8;
                    sift_page_init_data(fp.cast(), 8, 0); // SIFT_PT_FREELIST=8
                    let start_idx = i * FL_CAP;
                    let cnt = (nsp - start_idx).min(FL_CAP);
                    let next_blk = if i + 1 < k {
                        first_fl + (i as u32) + 1
                    } else {
                        0xFFFF_FFFF
                    };
                    *fp.add(24).cast::<u32>() = next_blk;
                    *fp.add(28).cast::<u32>() = cnt as u32;
                    for j in 0..cnt {
                        let e = *wt.spare.add(start_idx + j);
                        let dst = fp.add(32 + j * 16);
                        *dst.cast::<u32>() = e.start;
                        *dst.add(4).cast::<u32>() = e.nblocks;
                        *dst.add(8).cast::<u64>() = 0; // freed_xid = Invalid
                    }
                    sift_page_set_used(fp.cast(), (8 + cnt * 16) as u16);
                    st_try!(wt_bulk_write_buf(
                        wt.bulk,
                        u64::from(first_fl + i as u32),
                        fp.cast(),
                        err
                    ));
                }
                *wt.meta.as_mut_ptr().add(48).cast::<u32>() = first_fl;
                wt.nspare = 0;
            }
            *wt.meta.as_mut_ptr().add(52).cast::<u32>() = wt.next;
            let mut mb_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_bulk_buffer(wt.bulk, &mut mb_ret, err));
            let mp = mb_ret as usize as *mut u8;
            let mut db_ret: u64 = 0;
            st_try!(pg::sift_crt_pg_bulk_buffer(wt.bulk, &mut db_ret, err));
            let dp = db_ret as usize as *mut u8;
            wt_fill_layout_pages(wt, mp, dp);
            st_try!(wt_bulk_write_buf(wt.bulk, 0, mp.cast(), err));
            st_try!(wt_bulk_write_buf(wt.bulk, 1, dp.cast(), err));

            st_try!(pg::sift_crt_pg_bulk_finish(wt.bulk, err));
            wt.bulk = ptr::null_mut();
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn wt_store_update_rel(
    a_p0: *mut sift_abi::HostWriteTarget,
    a_p1: *mut c_void,
    a_i0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let wt = &mut *a_p0.cast::<CSiftWriteTarget>();
        let (ptr_e, n_e) = if !a_p1.is_null() {
            (a_p1, a_i0 as c_int)
        } else {
            (wt.taken.cast(), wt.ntaken)
        };
        if n_e > 0 && !ptr_e.is_null() {
            st_try!(pg::sift_crt_pg_store_release(
                wt.index.cast(),
                ptr_e,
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
    out_p0: &mut *mut c_void,
    out_p1: &mut *mut c_void,
    out_p2: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let nextents = a_i0 as usize;
        let mcxt = crate::crt::host::pg_syms::CurrentMemoryContext;
        let mut pa_ret: u64 = 0;
        let pa_u0: u64 = ((nextents + 1) * 4) as u64;
        st_try!(pg::sift_crt_pg_alloc(mcxt.cast(), pa_u0, &mut pa_ret, err));
        *out_p0 = mcxt.cast();
        *out_p1 = sift_maint_ring;
        *out_p2 = pa_ret as usize as *mut c_void;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sr_stream_begin(
    a_p0: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        if !sr.stream.is_null() {
            read_stream_end(sr.stream);
            sr.stream = ptr::null_mut();
        }
        sr.pf_page = a_u0 as u32;
        sr.pf_end = a_u1 as u32;
        let full = a_u2 != 0;
        let old_cx =
            pg::sift_crt_pg_switch_context(sr.mcxt.cast()) as usize as *mut sift_abi::HostMemCtx;

        let mut ba_ret: u64 = 0;
        let ba_p0: *mut c_void = sr.index.cast();
        let ba_p1: *mut c_void = sr.bas;
        let ba_p2: *mut c_void = sr_stream_cb as *mut c_void;
        let ba_p3: *mut c_void = core::ptr::from_mut(sr).cast();
        let ba_u0 = u64::from(full); // READ_STREAM_FULL vs DEFAULT
        let ba_u1 = 4; // sizeof(uint32) per_buffer_data
        let st = pg::sift_crt_pg_begin_stream(
            ba_p0,
            ba_p1,
            ba_p2,
            ba_p3,
            ba_u0,
            ba_u1,
            &mut ba_ret,
            err,
        );
        let _ = pg::sift_crt_pg_switch_context(old_cx.cast());
        st_try!(st);
        sr.stream = ba_ret as usize as *mut c_void;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sr_stream_next(
    a_p0: *mut c_void,
    out_i0: &mut i64,
    out_u0: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &mut *a_p0.cast::<CSiftStreamReader>();
        let mut na_u1: u64 = 0;
        let mut na_i0: i64 = 0;
        st_try!(pg::sift_crt_pg_next_buffer(
            sr.stream, 1, &mut na_u1, &mut na_i0, err
        ));
        *out_i0 = na_i0;
        *out_u0 = na_u1;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sr_read_range(
    a_p0: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    err: *mut SiftErrBuf,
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
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    a_u2: u64,
    a_u3: u64,
    err: *mut SiftErrBuf,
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
            ptr::copy_nonoverlapping(data.add(in_off), dst.add(out_off), take);
            UnlockReleaseBuffer(buf);
            out_off += take;
            left -= take;
            in_off = 0;
            SiftStatus::Ok
        })
    }
}

pub(crate) unsafe fn sr_lock_check(
    a_p0: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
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
        *out_ret = data.add(in_off) as usize as u64;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sr_read_ranges(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_i0: i64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let ranges = core::slice::from_raw_parts(a_p1.cast::<CSrRange>(), a_i0 as usize);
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
                let blk = crate::crt::host::io_stream::sift_crt_sr_page_block(
                    core::ptr::from_ref(sr).cast(),
                    p,
                    &mut cur,
                );
                st_try!(prefetch_block(sr.index, blk, &mut reads, err));
                p += 1;
            }
        }
        *out_ret = reads;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sr_multi_wave(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_i0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = &*a_p0.cast::<CSiftStreamReader>();
        let blks = core::slice::from_raw_parts(a_p1.cast::<u32>(), a_i0 as usize);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = 0;
    st_try!(unsafe { pg::sift_crt_pg_read_buffer(index, blk, false, &mut 0, &mut buf, err) });
    if buf != INVALID_BUFFER {
        unsafe { ReleaseBuffer(buf) };
        *reads += 1
    }
    SiftStatus::Ok
}
