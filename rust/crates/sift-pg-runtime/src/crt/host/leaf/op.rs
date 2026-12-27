use crate::crt::host::pg;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::crt::host::pg_syms::ACCESS_SHARE_LOCK;
use crate::crt::host::pg_syms::RELATION_RELATION_ID;
use crate::crt::host::pg_syms::index_close;
use crate::crt::host::pg_syms::sift_catalog;
use crate::crt::host::pg_syms::table_close;
use crate::crt::host::set_pg_err;

use sift_abi::format::SIFT_PAGE_PAYLOAD;

pub(crate) unsafe fn rescan_one_body(
    relid: u32,
    is_derived: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut oa_ret: u64 = 0;
    let oa_u0: u64 = u64::from(relid);
    let oa_i1: i64 = i64::from(ACCESS_SHARE_LOCK);
    // SAFETY: opens relation, peeks format (skipping empty/F1 tables), invokes rescan, closes.
    unsafe {
        st_try!(pg::sift_crt_pg_try_relation(oa_u0, oa_i1, &mut oa_ret, err));
        let rel = oa_ret as usize as *mut c_void;
        if rel.is_null() {
            return SiftStatus::Ok;
        }
        if sift_pg_agg_plan::plan::maint::entry::sift_quarantine_needs_mark(rel.cast()) {
            use crate::shm::maint::types::CMaintReq;
            use crate::shm::maint::types::SIFT_MAINT_TIER_DEFAULT;
            use crate::shm::maint::types::SIFT_MK_QUARANTINE_MARK;
            crate::maint::runtime::sift_maint_enqueue_here(&CMaintReq {
                db: crate::maint::my_db_id(),
                rel: relid,
                kind: SIFT_MK_QUARANTINE_MARK,
                tier: SIFT_MAINT_TIER_DEFAULT,
                ..Default::default()
            });
            crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
            return SiftStatus::Ok;
        }
        if crate::crt::host::pg_syms::sift_am_oid_is_derived(
            crate::crt::host::leaf::q_sql::sql_rel_am(rel) as u32,
        ) {
            if !is_derived.is_null() {
                *is_derived = true;
            }
            let mut restart = false;
            let st = pg::sift_crt_pg_derived_wants_restart(rel.cast(), &mut restart, err);
            if st == SiftStatus::Ok && restart {
                let _ = pg::sift_crt_pg_derived_request(rel.cast(), err);
            }
            crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
            return st;
        }
        let mut peek = crate::crt::meta_peek::CMetaPeek::default();

        let st = match crate::crt::host::leaf::op::meta_peek_blk0(rel, (&raw mut peek).cast(), err)
        {
            SiftStatus::Ok => {
                if peek.major == crate::crt::meta_peek::SIFT_FORMAT2_MAJOR {
                    // sift_f2_rescan_rel

                    pg::sift_crt_pg_rescan(rel, err)
                } else {
                    SiftStatus::Ok
                }
            }
            err_st => err_st,
        };
        crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        st
    }
}

unsafe fn verify_read_checked_page(
    rel: *mut sift_abi::HostRel,
    seg: &crate::crt::verify::CSegEntry,
    ptype: i32,
    buf: &mut [u8; SIFT_PAGE_PAYLOAD],
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let used = crate::crt::host::outputs(|used| unsafe {
        pg::sift_crt_pg_read_page(
            rel,
            buf.as_mut_ptr(),
            seg.header_blk,
            seg.gen_id,
            ptype,
            used,
            err,
        )
    })?;
    Ok(used as usize)
}

pub(crate) unsafe fn scan_pg_class(
    err: *mut SiftErrBuf,
    mut on_row: impl FnMut(&[u8; 144]) -> Result<(), SiftStatus>,
) -> SiftStatus {
    // SAFETY: scans `pg_class` via `table_open`/`table_beginscan_catalog`/`heap_getnext`/`table_endscan`.
    unsafe {
        let pg_class =
            match crate::crt::host::open_table(RELATION_RELATION_ID, ACCESS_SHARE_LOCK, err) {
                Ok(r) => r,
                Err(st) => return st,
            };
        let mut ba_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_scan_begin(pg_class, &mut ba_ret, err));
        let scan = ba_ret as usize as *mut c_void;
        let mut row_buf = [0u8; 144];
        loop {
            let mut na_ret: u64 = 0;
            let st = pg::sift_crt_pg_scan_next(scan, row_buf.as_mut_ptr().cast(), &mut na_ret, err);
            if st != SiftStatus::Ok {
                let _ = pg::sift_crt_pg_scan_end(scan, err);
                table_close(pg_class.cast(), ACCESS_SHARE_LOCK);
                return st;
            }
            if na_ret == 0 {
                break;
            }
            if let Err(st2) = on_row(&row_buf) {
                let _ = pg::sift_crt_pg_scan_end(scan, err);
                table_close(pg_class.cast(), ACCESS_SHARE_LOCK);
                return st2;
            }
        }

        st_try!(pg::sift_crt_pg_scan_end(scan, err));
        table_close(pg_class.cast(), ACCESS_SHARE_LOCK);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn open_index_lock(
    indexoid: u32,
    lock: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut oa_ret: u64 = 0;
    let oa_u0: u64 = u64::from(indexoid);
    let oa_i1: i64 = i64::from(lock);

    let st = unsafe { pg::sift_crt_pg_open_index(oa_u0, oa_i1, &mut oa_ret, err) };
    if st == SiftStatus::Ok {
        Ok(oa_ret as usize as *mut c_void)
    } else {
        Err(st)
    }
}

///
/// # Safety
/// Caller must populate `a` according to `op`'s contract and provide valid `err`.

pub(crate) unsafe fn palloc(a_u0: u64, out_ret: &mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_alloc(ptr::null_mut(), a_u0, out_ret, err) }
}

pub(crate) unsafe fn palloc0(a_u0: u64, out_ret: &mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::sift_crt_pg_alloc_zero(ptr::null_mut(), a_u0, out_ret, err) }
}

pub(crate) unsafe fn mcxt_create_slab(
    a_u0: u64,
    out_ret: &mut u64,
    out_u1: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_create_slab(a_u0, out_u1, out_ret, err) }
}

pub(crate) unsafe fn prog_phase_inputs(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        st_try!(pg::sift_crt_pg_phase_inputs(a_p0, err));
        if !a_p1.is_null() {
            ptr::copy_nonoverlapping(a_p0.cast::<u8>(), a_p1.cast::<u8>(), 656);
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn prog_res_bound(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_i0: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res_id = a_i0;

        pg::sift_crt_pg_resource_bound(a_p0, a_p1, res_id, err)
    }
}

pub(crate) unsafe fn explain_index_stats(
    a_p0: *mut c_void,
    a_u0: u64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st_ptr = a_p0;
        let idx = match open_index_lock(a_u0 as u32, ACCESS_SHARE_LOCK, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let am = crate::crt::host::leaf::q_sql::sql_rel_am(idx) as u32;
        let cat = &*sift_catalog();

        let sa_p0: *mut c_void = idx;
        let sa_p1: *mut c_void = st_ptr;
        let st = if am == cat.am {
            pg::sift_crt_pg_bm25_stats(sa_p0, sa_p1, err)
        } else if am == cat.col_am {
            if crate::crt::host::io_meta::sift_meta_is_f2(idx.cast()) {
                pg::sift_crt_pg_f2_stats(sa_p0, sa_p1, err)
            } else {
                pg::sift_crt_pg_col_stats(sa_p0, sa_p1, err)
            }
        } else {
            *out_ret = 0;
            index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return SiftStatus::Ok;
        };
        index_close(idx.cast(), ACCESS_SHARE_LOCK);
        if st == SiftStatus::Ok {
            *out_ret = 1;
        }
        st
    }
}

pub(crate) unsafe fn verify_hwm(
    a_p0: *mut c_void,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_walk_freelist(a_p0, ptr::null_mut(), core::ptr::null_mut(), out_ret, err)
    }
}

pub(crate) unsafe fn verify_seg_ext(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    out_p2: &mut *mut c_void,
    out_u0: &mut u64,
    out_u1: &mut u64,
    out_u2: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let seg = &*a_p1.cast::<crate::crt::verify::CSegEntry>();
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let used = match verify_read_checked_page(a_p0.cast(), seg, 3, &mut page_buf, err) {
            Ok(u) => u,
            Err(st) => return st,
        };

        let n = page_buf.as_ptr().add(128).cast::<u32>().read_unaligned();
        let lf = page_buf.as_ptr().add(44).cast::<u32>().read_unaligned();
        let ln = page_buf.as_ptr().add(48).cast::<u32>().read_unaligned();
        let need = 132 + (n as usize) * 8;
        if n > 1000 || used < need {
            return set_pg_err(
                err,
                crate::crt::host::pg_sqlstate(b"XX002"),
                &std::format!(
                    "Segment header block {} lists {} extents in {} bytes.",
                    seg.header_blk,
                    n,
                    used
                ),
                None,
                None,
            );
        }
        let ext = match crate::crt::host::palloc_copy_bytes(
            page_buf.as_ptr().add(132),
            (n.max(1) as usize) * 8,
            err,
        ) {
            Ok(p) => p,
            Err(st) => return st,
        };
        *out_p2 = ext;
        *out_u0 = u64::from(n);
        *out_u1 = u64::from(lf);
        *out_u2 = u64::from(ln);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn verify_wbuf_lanes(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    a_p2: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let seg = &*a_p1.cast::<crate::crt::verify::CSegEntry>();
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let used = match verify_read_checked_page(a_p0.cast(), seg, 6, &mut page_buf, err) {
            Ok(u) => u,
            Err(st) => return st,
        };
        if used < 104 {
            return set_pg_err(
                err,
                crate::crt::host::pg_sqlstate(b"XX002"),
                &std::format!("Write buffer header block {} is truncated.", seg.header_blk),
                None,
                None,
            );
        }
        let heads = core::slice::from_raw_parts_mut(a_p2.cast::<u32>(), 8);
        for (l, h) in heads.iter_mut().enumerate() {
            *h = page_buf
                .as_ptr()
                .add(8 + l * 12)
                .cast::<u32>()
                .read_unaligned();
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn verify_wbuf_next(
    a_p0: *mut c_void,
    a_u0: u64,
    a_u1: u64,
    out_ret: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        st_try!(pg::sift_crt_pg_read_page(
            a_p0.cast(),
            page_buf.as_mut_ptr(),
            a_u0 as u32,
            a_u1,
            7,
            &mut 0,
            err
        ));
        *out_ret = u64::from(page_buf.as_ptr().cast::<u32>().read_unaligned());
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn meta_peek_blk0(
    a_p0: *mut c_void,
    a_p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rel = a_p0;
        let out_peek = a_p1.cast::<crate::crt::meta_peek::CMetaPeek>();
        let mut nblks_a_ret: u64 = 0;
        st_try!(pg::sift_crt_pg_nblocks(rel, &mut nblks_a_ret, err));
        if nblks_a_ret == 0 {
            *out_peek = crate::crt::meta_peek::CMetaPeek {
                status: crate::crt::meta_peek::SIFT_FMT_EMPTY,
                ..Default::default()
            };
            return SiftStatus::Ok;
        }
        let held =
            sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read::sift_struct_read_meta(rel.cast());
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let (mut is_new, mut valid, mut kind, mut used) = (false, false, 0, 0);
        st_try!(pg::sift_crt_pg_peek_meta(
            rel.cast(),
            held,
            page_buf.as_mut_ptr(),
            &mut is_new,
            &mut valid,
            &mut kind,
            &mut used,
            err
        ));
        let peek = crate::crt::host::io_meta::sift_crt_meta_peek_page(
            is_new,
            valid,
            kind,
            used,
            page_buf.as_ptr(),
        );
        *out_peek = peek;
        if held == 0 {
            let mut o = [0u32; 5];
            pg::sift_crt_pg_locator(rel, o.as_mut_ptr().cast());
            let loc = sift_abi::ffi::CRelFileLocator {
                spc_oid: o[1],
                db_oid: o[2],
                rel_number: o[3],
            };
            let plan_peek: sift_pg_f2_storage::storage::meta::plan::CMetaPeek =
                ptr::read((&raw const peek));
            sift_pg_f2_storage::storage::meta::plan::sift_col_meta_plan_cache_put_peek(
                (&raw const loc),
                plan_peek,
            );
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn rescan_begin_scan(
    out_p0: &mut *mut c_void,
    out_u0: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        st_try!(pg::sift_crt_pg_start_tx(err));
        let cat = &*sift_catalog();
        let mut oids = std::vec::Vec::<u32>::new();
        st_try!(scan_pg_class(err, |row_buf| {
            let oid = *row_buf.as_ptr().cast::<u32>();
            let relam = *row_buf.as_ptr().add(84).cast::<u32>();
            let rk = *row_buf
                .as_ptr()
                .add(crate::table::leaf::dispatch::pg_off::get(
                    crate::table::leaf::dispatch::pg_off::CLASS_RELKIND,
                ));
            if (rk == b'i'
                && (relam == cat.col_am
                    || relam == cat.am
                    || crate::crt::host::pg_syms::sift_am_oid_is_derived(relam)))
                || ((rk == b'r' || rk == b'm') && relam == cat.tbl_am)
            {
                oids.push(oid);
            }
            Ok(())
        }));
        let n = oids.len();
        *out_p0 = match crate::crt::host::palloc_copy_bytes(oids.as_ptr().cast(), n * 4, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        *out_u0 = n as u64;
        SiftStatus::Ok
    }
}
