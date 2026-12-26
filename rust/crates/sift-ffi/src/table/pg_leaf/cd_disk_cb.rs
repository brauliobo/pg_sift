use super::*;

unsafe extern "C" fn disk_append_head_cb(
    ctx: *mut c_void,
    h: u32,
    dh: u32,
    b: *mut CSiftColDeltaBatch,
    n: CFullTransactionId,
) -> bool {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    if !d.capture.is_null() && d.alloc_blks.is_empty() {
        d.chain_mask = u32::MAX;
        return false;
    }
    unsafe {
        crate::table::common::tbl_pg_val(d.rel, || append_in_place_rs(d, h, dh, b, n.value, false))
    }
}

unsafe extern "C" fn disk_dir_data_head_cb(ctx: *mut c_void, dh: u32) -> u32 {
    let d = unsafe { &*ctx.cast::<DiskChainRs>() };
    let pid = unsafe { (*d.entry).part_id as u32 };
    unsafe { crate::table::common::tbl_pg_val(d.rel, || cddir_newest_data_rs(d.rel, pid, dh)) }
}

fn flush_new_pages(d: &mut DiskChainRs) -> Result<(), SiftError> {
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 11,
            p1: d.new_pages.as_mut_ptr().cast(),
            ..Default::default()
        },
    )
}

unsafe extern "C" fn disk_dir_promote_cb(ctx: *mut c_void, dh: u32, np: c_int) -> u32 {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    let pid = unsafe { (*d.entry).part_id as u32 };
    let rel = d.rel;
    unsafe {
        crate::table::common::tbl_pg_val(rel, || {
            flush_new_pages(d)?;
            let mut ent: [CSiftColDeltaDirEntry; SIFT_CDDIR_FLAT_PAGES as usize] = zeroed();
            let mut cov: *mut CSiftCdCoverage = ptr::null_mut();
            let mut ncov = 0u32;
            let mut dr = CSiftColDeltaDiskReader {
                rel,
                part_id: pid,
                snap_manifest_ver: 0,
                head_mask: ptr::null_mut(),
            };
            let r = sift_col_delta_disk_reader(&mut dr);
            let mut lo = CFullTransactionId { value: 0 };
            let mut hi = CFullTransactionId { value: 0 };
            let why = sift_cddir_cov_promote_entries(
                dh,
                np,
                &r,
                ent.as_mut_ptr(),
                &mut cov,
                &mut ncov,
                &mut lo,
                &mut hi,
            );
            if !why.is_null() {
                let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
                return Err(cd_corrupt_err(rel, &format!("{ws} (partition {pid}).")));
            }
            let blk = sift_fsm_alloc_meta_page(rel);
            let gen_id = sift_manifest_new_gen(rel, 1);
            let v2 = sift_rs_cddir_promote_fits_v2(np, ncov);
            fmt_dir_pg_gen(
                rel,
                blk,
                gen_id,
                pid,
                INVALID_BLOCK_NUMBER,
                0,
                0,
                ent.as_ptr(),
                np,
                v2,
                cov,
                ncov,
                lo.value,
                hi.value,
            )?;
            if !cov.is_null() {
                sift_host_free(cov.cast());
            }
            if blk != INVALID_BLOCK_NUMBER {
                d.alloc_blks.push(blk);
            }
            Ok(blk)
        })
    }
}

unsafe extern "C" fn disk_dir_add_cb(
    ctx: *mut c_void,
    dh: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
) -> u32 {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    let rel = d.rel;
    let pid = unsafe { (*d.entry).part_id as u32 };
    let is_idx = crate::table::pg_leaf::rel_is_index(rel);
    let mut dc = DiskDirCtx {
        d,
        pid,
        hbuf: 0,
        tbuf: 0,
    };
    let mut head = dh;
    unsafe {
        crate::table::common::tbl_pg_val(rel, || {
            let _ = cd_op(
                2,
                &mut CSiftF2PgIo {
                    a: 4,
                    b: 11,
                    ..Default::default()
                },
            );
            cd_op(
                7,
                &mut CSiftF2PgIo {
                    a: 11,
                    p1: d.new_pages.as_mut_ptr().cast(),
                    ..Default::default()
                },
            )?;
            d.tail_committed = false;
            host_try(|eb| {
                sift_rs_disk_dir_add(
                    ptr::from_mut(&mut dc).cast(),
                    rel,
                    dd_op_rs,
                    pid,
                    is_idx,
                    dh,
                    blks,
                    parts.cast(),
                    n,
                    d.alloc_blks.as_ptr(),
                    d.alloc_blks.len() as c_int,
                    !d.capture.is_null(),
                    d.tail_blk,
                    &mut head,
                    eb,
                )
            })?;
            Ok(head)
        })
    }
}

unsafe extern "C" fn disk_reserve_gens_cb(ctx: *mut c_void, n: u32) -> u64 {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    if d.gen_left < n {
        return unsafe { sift_manifest_new_gen(d.rel, n) };
    }
    let f = d.gen_next;
    d.gen_next += u64::from(n);
    d.gen_left -= n;
    f
}

unsafe extern "C" fn disk_new_page_cb(
    ctx: *mut c_void,
    b: *const CSiftColDeltaBatch,
    prev: u32,
    depth: u16,
    gen_id: u64,
) -> u32 {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    let rel = d.rel;
    let e = unsafe { &*d.entry };
    let pid = e.part_id as u32;
    let mut flags = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
        )
    };
    let is_idx = (flags & (1 << 4)) != 0;
    unsafe {
        crate::table::common::tbl_pg_val(rel, || {
            let dp = sift_rs_disk_new_page_data_alloc(
                is_idx,
                e.total_bytes,
                depth,
                sift_fsm_meta_has_spare(rel),
            );
            let blk = if dp {
                sift_fsm_alloc(rel, 1).start
            } else {
                sift_fsm_alloc_meta_page(rel)
            };
            if blk != INVALID_BLOCK_NUMBER {
                d.alloc_blks.push(blk);
            }
            let mut nio = CSiftF2PgIo {
                a: 10,
                p1: d.new_pages.as_mut_ptr().cast(),
                b: blk,
                ..Default::default()
            };
            cd_op(7, &mut nio)?;
            let page: *mut u8 = nio.p2.cast();
            sift_col_delta_page_init(page.cast(), gen_id, pid, prev, depth);
            let h_flags = page.add(SIFT_PAGE_HDR_SIZE + 4).cast::<u16>();
            let h_mask = page.add(SIFT_PAGE_HDR_SIZE + 20).cast::<u32>();
            *h_flags |= SIFT_CDPG_CHAIN_MASK;
            *h_mask = if depth == 1 { 0 } else { d.chain_mask };
            if !sift_col_delta_page_append(page.cast(), b.cast()) {
                return Err(SiftError::invariant(
                    "a column delta batch of one page did not fit an empty page",
                ));
            }
            d.chain_mask = *h_mask;
            let mut lio = CSiftF2PgIo {
                a: 2,
                cp0: c"legacy_delta_header".as_ptr().cast(),
                ..Default::default()
            };
            let _ = cd_op(2, &mut lio);
            if lio.b0 {
                *h_flags &= !SIFT_CDPG_CHAIN_MASK;
                *h_mask = 0;
                let _ = cd_op(
                    7,
                    &mut CSiftF2PgIo {
                        a: 7,
                        p1: page.cast(),
                        ..Default::default()
                    },
                );
            }
            Ok(blk)
        })
    }
}

unsafe extern "C" fn disk_commit_anchor_cb(ctx: *mut c_void, a: *const CSiftColDeltaAnchor) {
    let d = unsafe { &mut *ctx.cast::<DiskChainRs>() };
    let rel = d.rel;
    unsafe {
        crate::table::common::tbl_pg_void(rel, || {
            flush_new_pages(d)?;
            if !d.capture.is_null() {
                *d.capture = *a;
                return Ok(());
            }
            if d.tail_committed {
                d.tail_committed = false;
                d.committed = true;
                d.alloc_blks.clear();
                d.replace_blks.clear();
                cd_op(
                    2,
                    &mut CSiftF2PgIo {
                        a: 3,
                        ..Default::default()
                    },
                )?;
                return Ok(());
            }
            let mut tv: CSiftPartTailView = zeroed();
            tv.tail_blk = d.tail_blk;
            if d.tail_blk != INVALID_BLOCK_NUMBER {
                part_tail_read_inner(
                    rel,
                    &*d.entry.cast::<SiftPartitionEntry>(),
                    &mut *ptr::from_mut(&mut tv).cast(),
                )?;
            }
            crate::table::pg_leaf::cd_check_dsm_fail(c"col_delta_dir_commit")?;
            let rel_ext: Vec<CSiftExtent> = d
                .replace_blks
                .iter()
                .map(|&b| CSiftExtent {
                    start: b,
                    nblocks: 1,
                })
                .collect();
            d.committed = false;
            let mut edit: crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit = zeroed();
            edit.part_id = (*d.entry).part_id;
            edit.key_lo = (*d.entry).key_lo.as_ptr();
            edit.set_col_delta = true;
            edit.new_col_delta = core::ptr::read(a.cast());
            edit.release = if rel_ext.is_empty() {
                ptr::null()
            } else {
                rel_ext.as_ptr().cast()
            };
            edit.nrelease = rel_ext.len() as c_int;
            edit.committed = ptr::from_mut(&mut d.committed);
            sift_part_tail_commit_heads(
                rel,
                d.entry.cast(),
                ptr::from_ref(&tv).cast(),
                ptr::from_ref(&edit).cast(),
            );
            d.alloc_blks.clear();
            d.replace_blks.clear();
            d.committed = false;
            Ok(())
        });
    }
}

pub(crate) unsafe fn cdio_append_in_place_try(
    d_p: *mut c_void,
    h: u32,
    dh: u32,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    whole: bool,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let d = unsafe { &mut *d_p.cast::<DiskChainRs>() };
        let res = append_in_place_rs(d, h, dh, b, next, whole)?;
        unsafe { *ok = res };
        Ok(())
    })
}

pub(crate) unsafe fn cdio_dir_newest_data_try(
    d_p: *mut c_void,
    dh: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let d = unsafe { &*d_p.cast::<DiskChainRs>() };
        let pid = unsafe { (*d.entry).part_id as u32 };
        let blk = cddir_newest_data_rs(d.rel, pid, dh)?;
        unsafe { *out = blk };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_disk_writer(d_p: *mut c_void) -> CSiftColDeltaWriter {
    let d = unsafe { &mut *d_p.cast::<DiskChainRs>() };
    let _ = cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 12,
            p0: d.rel,
            p1: d.new_pages.as_mut_ptr().cast(),
            ..Default::default()
        },
    );
    d.tail_blk = if d.capture.is_null() {
        partentry_disk_tail_blk(unsafe { &*d.entry })
    } else {
        INVALID_BLOCK_NUMBER
    };
    d.tail_committed = false;
    CSiftColDeltaWriter {
        ctx: d_p,
        append_head: disk_append_head_cb,
        dir_data_head: disk_dir_data_head_cb,
        dir_promote: disk_dir_promote_cb,
        dir_add: disk_dir_add_cb,
        reserve_gens: disk_reserve_gens_cb,
        new_page: disk_new_page_cb,
        commit_anchor: disk_commit_anchor_cb,
    }
}
