use crate::crt::host::pg;
use crate::crt::host::pg_err;
use crate::crt::host::pg_syms::{
    ACCESS_SHARE_LOCK, RELATION_RELATION_ID, index_close, sift_catalog, table_close,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;
pub(crate) unsafe fn rescan_one_body(relid: u32, is_derived: *mut bool) -> Result<(), SiftError> {
    unsafe {
        let rel = pg::sift_crt_pg_try_relation(u64::from(relid), i64::from(ACCESS_SHARE_LOCK))?;
        if rel.is_null() {
            return Ok(());
        }
        if sift_pg_agg_plan_cold::plan::maint::entry::sift_quarantine_needs_mark(rel.cast()) {
            use crate::shm::maint::types::{
                CMaintReq, SIFT_MAINT_TIER_DEFAULT, SIFT_MK_QUARANTINE_MARK,
            };
            crate::maint::runtime::sift_maint_enqueue_here(&CMaintReq {
                db: crate::maint::my_db_id(),
                rel: relid,
                kind: SIFT_MK_QUARANTINE_MARK,
                tier: SIFT_MAINT_TIER_DEFAULT,
                ..Default::default()
            });
            crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
            return Ok(());
        }
        if crate::crt::host::pg_syms::sift_am_oid_is_derived(
            crate::crt::host::leaf::q_sql::sql_rel_am(rel.cast_const().cast()) as u32,
        ) {
            sift_pg_base::guard::write_opt(is_derived, true);
            let mut restart = false;
            let res = pg::sift_crt_pg_derived_wants_restart(rel.cast(), &mut restart);
            if res.is_ok() && restart {
                let _ = pg::sift_crt_pg_derived_request(rel.cast());
            }
            crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
            return res;
        }
        let mut peek = crate::crt::meta_peek::CMetaPeek::default();
        let res = match meta_peek_blk0(rel.cast(), &raw mut peek) {
            Ok(()) => {
                if peek.major == crate::crt::meta_peek::SIFT_FORMAT2_MAJOR {
                    pg::sift_crt_pg_rescan(rel.cast())
                } else {
                    Ok(())
                }
            }
            Err(e) => Err(e),
        };
        crate::crt::host::pg_syms::relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        res
    }
}
unsafe fn verify_read_checked_page(
    rel: *mut sift_abi::HostRel,
    seg: &crate::crt::verify::CSegEntry,
    ptype: i32,
    buf: &mut [u8; SIFT_PAGE_PAYLOAD],
) -> Result<usize, SiftError> {
    let mut used = 0u32;
    unsafe {
        pg::sift_crt_pg_read_page(
            rel,
            buf.as_mut_ptr(),
            seg.header_blk,
            seg.gen_id,
            ptype,
            &mut used,
        )?;
    }
    Ok(used as usize)
}
pub(crate) unsafe fn scan_pg_class(
    mut on_row: impl FnMut(&[u8; 144]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let pg_class = crate::crt::host::open_table(RELATION_RELATION_ID, ACCESS_SHARE_LOCK)?;
        let scan = pg::sift_crt_pg_scan_begin(pg_class.cast())?;
        let mut row_buf = [0u8; 144];
        let res = (|| -> Result<(), SiftError> {
            loop {
                let has = pg::sift_crt_pg_scan_next(scan.cast(), row_buf.as_mut_ptr().cast())?;
                if has == 0 {
                    break;
                }
                on_row(&row_buf)?;
            }
            Ok(())
        })();
        let end_res = pg::sift_crt_pg_scan_end(scan.cast());
        table_close(pg_class.cast(), ACCESS_SHARE_LOCK);
        res?;
        end_res
    }
}
pub(crate) unsafe fn open_index_lock(indexoid: u32, lock: c_int) -> Result<*mut u8, SiftError> {
    Ok(unsafe { pg::sift_crt_pg_open_index(u64::from(indexoid), i64::from(lock))? }.cast())
}
pub(crate) unsafe fn palloc(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc(ptr::null_mut(), a_u0) }
}
pub(crate) unsafe fn palloc0(a_u0: u64) -> Result<*mut u8, SiftError> {
    unsafe { pg::sift_crt_pg_alloc_zero(ptr::null_mut(), a_u0) }
}
pub(crate) unsafe fn mcxt_create_slab(
    a_u0: u64,
) -> Result<(*mut sift_abi::HostMemCtx, u64), SiftError> {
    let mut u1 = 0u64;
    let ret = unsafe { pg::sift_crt_pg_create_slab(a_u0, &mut u1)? };
    Ok((ret, u1))
}
pub(crate) unsafe fn prog_phase_inputs(a_p0: *mut u8, a_p1: *mut u8) -> Result<(), SiftError> {
    unsafe {
        pg::sift_crt_pg_phase_inputs(a_p0.cast())?;
        if !a_p1.is_null() {
            sift_pg_base::guard::copy_opt(a_p0.cast::<u8>(), a_p1.cast::<u8>(), 656);
        }
        Ok(())
    }
}
pub(crate) unsafe fn prog_res_bound(
    a_p0: *mut u8,
    a_p1: *mut u8,
    a_i0: i64,
) -> Result<(), SiftError> {
    unsafe { pg::sift_crt_pg_resource_bound(a_p0.cast(), a_p1.cast(), a_i0) }
}
pub(crate) unsafe fn explain_index_stats(a_p0: *mut u8, a_u0: u64) -> Result<bool, SiftError> {
    unsafe {
        let idx = open_index_lock(a_u0 as u32, ACCESS_SHARE_LOCK)?;
        let am = crate::crt::host::leaf::q_sql::sql_rel_am(idx) as u32;
        let cat = &*sift_catalog();
        let res = if am == cat.am {
            pg::sift_crt_pg_bm25_stats(idx.cast(), a_p0.cast())
        } else if am == cat.col_am {
            if crate::crt::host::io_meta::sift_meta_is_f2(idx.cast()) {
                pg::sift_crt_pg_f2_stats(idx.cast(), a_p0.cast())
            } else {
                pg::sift_crt_pg_col_stats(idx.cast(), a_p0.cast())
            }
        } else {
            index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return Ok(false);
        };
        index_close(idx.cast(), ACCESS_SHARE_LOCK);
        res?;
        Ok(true)
    }
}
pub(crate) unsafe fn verify_hwm(a_p0: *mut u8) -> Result<u64, SiftError> {
    unsafe { pg::sift_crt_pg_walk_freelist(a_p0.cast(), ptr::null_mut(), ptr::null_mut()) }
}
pub(crate) unsafe fn verify_seg_ext(
    a_p0: *mut u8,
    a_p1: *mut crate::crt::verify::CSegEntry,
) -> Result<(*mut u8, u64, u64, u64), SiftError> {
    unsafe {
        let seg = &*a_p1;
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let used = verify_read_checked_page(a_p0.cast(), seg, 3, &mut page_buf)?;
        let n = page_buf.as_ptr().add(128).cast::<u32>().read_unaligned();
        let lf = page_buf.as_ptr().add(44).cast::<u32>().read_unaligned();
        let ln = page_buf.as_ptr().add(48).cast::<u32>().read_unaligned();
        let need = 132 + (n as usize) * 8;
        if n > 1000 || used < need {
            return Err(pg_err(
                crate::crt::host::pg_sqlstate(b"XX002"),
                &std::format!(
                    "Segment header block {} lists {} extents in {} bytes.",
                    seg.header_blk,
                    n,
                    used
                ),
                None,
                None,
            ));
        }
        let ext = crate::crt::host::palloc_copy_bytes(
            page_buf.as_ptr().add(132),
            (n.max(1) as usize) * 8,
        )?;
        Ok((ext, u64::from(n), u64::from(lf), u64::from(ln)))
    }
}
pub(crate) unsafe fn verify_wbuf_lanes(
    a_p0: *mut u8,
    a_p1: *mut crate::crt::verify::CSegEntry,
    a_p2: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let seg = &*a_p1;
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let used = verify_read_checked_page(a_p0.cast(), seg, 6, &mut page_buf)?;
        if used < 104 {
            return Err(pg_err(
                crate::crt::host::pg_sqlstate(b"XX002"),
                &std::format!("Write buffer header block {} is truncated.", seg.header_blk),
                None,
                None,
            ));
        }
        let heads = {
            let ptr: *mut u32 = a_p2.cast();
            sift_pg_base::guard::opt_slice_mut(ptr, 8)
        };
        for (l, h) in heads.iter_mut().enumerate() {
            *h = page_buf
                .as_ptr()
                .add(8 + l * 12)
                .cast::<u32>()
                .read_unaligned();
        }
        Ok(())
    }
}
pub(crate) unsafe fn verify_wbuf_next(
    a_p0: *mut u8,
    a_u0: u64,
    a_u1: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        pg::sift_crt_pg_read_page(
            a_p0.cast(),
            page_buf.as_mut_ptr(),
            a_u0 as u32,
            a_u1,
            7,
            &mut 0,
        )?;
        Ok(u64::from(page_buf.as_ptr().cast::<u32>().read_unaligned()))
    }
}
pub(crate) unsafe fn meta_peek_blk0(
    a_p0: *mut u8,
    a_p1: *mut crate::crt::meta_peek::CMetaPeek,
) -> Result<(), SiftError> {
    unsafe {
        let (rel, out_peek) = (a_p0, a_p1);
        let nblks = pg::sift_crt_pg_nblocks(rel.cast())?;
        if nblks == 0 {
            *out_peek = crate::crt::meta_peek::CMetaPeek {
                status: crate::crt::meta_peek::SIFT_FMT_EMPTY,
                ..Default::default()
            };
            return Ok(());
        }
        let held =
            sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read::sift_struct_read_meta(rel.cast());
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let (mut is_new, mut valid, mut kind, mut used) = (false, false, 0, 0);
        pg::sift_crt_pg_peek_meta(
            rel.cast(),
            held,
            page_buf.as_mut_ptr(),
            &mut is_new,
            &mut valid,
            &mut kind,
            &mut used,
        )?;
        let peek = crate::crt::meta_peek::sift_rs_r3_meta_peek_page(
            is_new,
            valid,
            kind,
            used,
            page_buf.as_ptr(),
        );
        *out_peek = peek;
        if held == 0 {
            let mut o = [0u32; 5];
            pg::sift_crt_pg_locator(rel.cast(), o.as_mut_ptr().cast());
            let loc = sift_abi::ffi::CRelFileLocator {
                spc_oid: o[1],
                db_oid: o[2],
                rel_number: o[3],
            };
            let plan_peek: sift_pg_f2_storage::storage::meta::plan::CMetaPeek =
                ptr::read(&raw const peek);
            sift_pg_f2_storage::storage::meta::plan::sift_col_meta_plan_cache_put_peek(
                &raw const loc,
                plan_peek,
            );
        }
        Ok(())
    }
}
pub(crate) unsafe fn rescan_begin_scan() -> Result<(*mut u8, u64), SiftError> {
    unsafe {
        pg::sift_crt_pg_start_tx()?;
        let cat = &*sift_catalog();
        let mut oids = std::vec::Vec::<u32>::new();
        scan_pg_class(|row_buf| {
            let oid = row_buf.as_ptr().cast::<u32>().read_unaligned();
            let relam = row_buf.as_ptr().add(84).cast::<u32>().read_unaligned();
            let rk = *row_buf
                .as_ptr()
                .add(sift_pg_base::sys::pg_layout().class_relkind);
            if (rk == b'i'
                && (relam == cat.col_am
                    || relam == cat.am
                    || crate::crt::host::pg_syms::sift_am_oid_is_derived(relam)))
                || ((rk == b'r' || rk == b'm') && relam == cat.tbl_am)
            {
                oids.push(oid);
            }
            Ok(())
        })?;
        let n = oids.len();
        let ptr = crate::crt::host::palloc_copy_bytes(oids.as_ptr().cast(), n * 4)?;
        Ok((ptr, n as u64))
    }
}
