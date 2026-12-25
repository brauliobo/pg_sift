use super::*;

/* ---- CDDIR page helpers (`cd_dir_cov.rs`) ---- */

pub(crate) unsafe fn cdd_page_layout_info(
    pg: *const c_char,
    lok: *mut bool,
    pt: *mut u8,
    pf: *mut u8,
    used: *mut u32,
    sok: *mut bool,
    dp: *mut *const u8,
) {
    let mut io = CSiftF2PgIo {
        a: 4,
        cp0: pg.cast(),
        ..Default::default()
    };
    let _ = cd_op(7, &mut io);
    unsafe {
        *lok = io.b0;
        *pt = (io.b & 0xFF) as u8;
        *pf = ((io.b >> 8) & 0xFF) as u8;
        *used = io.c;
        *sok = io.b1;
        *dp = pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE);
    }
}

pub(crate) unsafe fn cdd_page_init(pg: *mut c_char, gen_id: u64, pid: u32) {
    let _ = cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 5,
            p1: pg.cast(),
            u0: gen_id,
            b: u32::from(SIFT_PT_COL_DELTA_DIR),
            c: pid,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn cdd_page_data_mut(pg: *mut c_char) -> *mut u8 {
    unsafe { pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE) }
}

pub(crate) unsafe fn cdd_page_set_used_and_seal(pg: *mut c_char, used: u32) {
    let _ = cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 6,
            p1: pg.cast(),
            b: used,
            ..Default::default()
        },
    );
}

pub(crate) const fn cdd_page_payload_cap() -> usize {
    SIFT_PAGE_PAYLOAD
}

pub(crate) unsafe fn cdd_read_page_try(
    fn_ptr: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_cb_read_try(fn_ptr as *mut c_void, ctx, blk, dst, why, err)
    }
}

pub(crate) unsafe fn cdd_extract_blk_try(
    rel: *mut c_void,
    blk: u32,
    ord: u16,
    tmp: *mut CSiftCdCoverage,
    cap: u32,
    k: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut buf = 0i32;
        let mut page = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page, eb)
        })?;
        let n = unsafe { sift_cddir_cov_extract_page(page.cast(), ord, tmp, cap) };
        unsafe {
            sift_f2_pg_buf_unlock_release(buf);
            *k = n;
        }
        Ok(())
    })
}

pub(crate) fn cdd_inc_v2_neg_hits() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 0,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn cdd_visit_entry_try(
    fn_ptr: unsafe extern "C" fn(*mut c_void, c_int, *const CSiftColDeltaDirEntry) -> *const c_char,
    arg: *mut c_void,
    idx: c_int,
    e: *const CSiftColDeltaDirEntry,
    why: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        a: 7,
        p1: fn_ptr as *mut c_void,
        p2: arg,
        cp0: e.cast(),
        i0: i64::from(idx),
        ..Default::default()
    };
    let st = unsafe { crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(3, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *why = io.cp1.cast() };
    }
    st
}

/* ---- Disk writer (`SiftColDeltaDiskChain`) ---- */

fn disk_release_blks_quiet(rel: *mut c_void, blks: &[u32]) {
    if rel.is_null() || blks.is_empty() {
        return;
    }
    let ext: Vec<CSiftExtent> = blks
        .iter()
        .map(|&b| CSiftExtent {
            start: b,
            nblocks: 1,
        })
        .collect();
    unsafe { sift_fsm_release_quiet(rel, ext.as_ptr().cast(), ext.len() as c_int, 0) };
}

pub(crate) unsafe fn cd_disk_release_and_free(d_p: *mut c_void, is_abort: bool) {
    let d = unsafe { &mut *d_p.cast::<DiskChainRs>() };
    if is_abort {
        if !d.committed {
            disk_release_blks_quiet(d.rel, &d.alloc_blks);
        }
    } else {
        disk_release_blks_quiet(d.rel, &d.replace_blks);
    }
    d.alloc_blks.clear();
    d.replace_blks.clear();
}

fn expect_cd_page(
    rel: *mut c_void,
    page: *mut u8,
    blk: u32,
    ptype: u16,
    pid: u32,
    kind: &str,
) -> Result<u32, SiftError> {
    host_try(|eb| unsafe { sift_f2_pg_page_expect_try(rel, page, blk, ptype, 0, pid, eb) })?;
    let mut sio = CSiftF2PgIo {
        a: 4,
        cp0: page.cast(),
        ..Default::default()
    };
    cd_op(7, &mut sio)?;
    if !sio.b1 {
        return Err(cd_corrupt_err(
            rel,
            &format!("Block {blk} of the {kind} does not match its checksum."),
        ));
    }
    Ok(sio.c)
}

fn dir_buf_read(
    rel: *mut c_void,
    blk: u32,
    pid: u32,
    lm: c_int,
) -> Result<(i32, *mut u8), SiftError> {
    let mut buf = 0i32;
    let mut page = ptr::null_mut();
    host_try(|eb| unsafe { sift_f2_pg_blk_read_try(rel, blk, lm, &mut buf, &mut page, eb) })?;
    let res = expect_cd_page(
        rel,
        page,
        blk,
        SIFT_PT_COL_DELTA_DIR,
        pid,
        "column delta directory",
    );
    if let Err(e) = res {
        unsafe { sift_f2_pg_buf_unlock_release(buf) };
        return Err(e);
    }
    Ok((buf, page))
}

pub(super) fn cddir_newest_data_rs(rel: *mut c_void, pid: u32, dh: u32) -> Result<u32, SiftError> {
    let (buf, page) = dir_buf_read(rel, dh, pid, BUFFER_LOCK_SHARE)?;
    let nent = unsafe { *page.add(SIFT_PAGE_HDR_SIZE + 16).cast::<u32>() };
    let ent_base = unsafe {
        page.add(SIFT_PAGE_HDR_SIZE + 48)
            .cast::<CSiftColDeltaDirEntry>()
    };
    let blk = unsafe { (*ent_base.add((nent - 1) as usize)).blkno };
    unsafe { sift_f2_pg_buf_unlock_release(buf) };
    Ok(blk)
}

pub(super) fn append_in_place_rs(
    d: &mut DiskChainRs,
    head: u32,
    dir_head: u32,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    whole: bool,
) -> Result<bool, SiftError> {
    let rel = d.rel;
    let pid = unsafe { (*d.entry).part_id as u32 };
    let mut buf = 0i32;
    let mut page = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_blk_read_try(rel, head, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page, eb)
    })?;
    let mut dbuf = 0i32;
    let mut part = CSiftColDeltaBatch::default();
    let mut batch: *const CSiftColDeltaBatch = b;
    let res = (|| -> Result<bool, SiftError> {
        let used = expect_cd_page(
            rel,
            page,
            head,
            SIFT_PT_COL_DELTA,
            pid,
            "column delta chain",
        )?;
        let h_flags = unsafe { *page.add(SIFT_PAGE_HDR_SIZE + 4).cast::<u16>() };
        let h_mask = unsafe { *page.add(SIFT_PAGE_HDR_SIZE + 20).cast::<u32>() };
        d.chain_mask = if (h_flags & SIFT_CDPG_CHAIN_MASK) != 0 {
            h_mask
        } else {
            u32::MAX
        };
        let room = sift_rs_cd_page_append_room(h_flags, used);
        if !whole && unsafe { (*b).nbytes } > room {
            unsafe {
                sift_col_delta_batch_split(b.cast(), room, next, ptr::from_mut(&mut part).cast())
            };
            batch = &part;
        }
        let bre = unsafe { &*batch };
        if bre.nentries == 0 || bre.nbytes > room {
            return Ok(false);
        }
        if dir_head != INVALID_BLOCK_NUMBER {
            let mut dpage = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_f2_pg_blk_read_try(
                    rel,
                    dir_head,
                    BUFFER_LOCK_EXCLUSIVE,
                    &mut dbuf,
                    &mut dpage,
                    eb,
                )
            })?;
            if !unsafe { sift_rs_cddir_cov_can_widen_last(dpage.cast(), bre.bytes, bre.nbytes) } {
                if ptr::eq(batch, &part) {
                    unsafe { sift_col_delta_batch_free(ptr::from_mut(&mut part).cast()) };
                }
                return Ok(false);
            }
        }
        unsafe { sift_col_delta_xlog_append(rel, buf, dbuf, batch) };
        d.chain_mask |= cd_chain_mask(bre.attnum_bloom);
        let _ = cd_op(
            7,
            &mut CSiftF2PgIo {
                a: 9,
                p0: rel,
                b: pid,
                ..Default::default()
            },
        );
        if !whole {
            let to_free = if ptr::eq(batch, b) {
                b
            } else {
                ptr::from_mut(&mut part)
            };
            unsafe { sift_col_delta_batch_free(to_free.cast()) };
        }
        Ok(true)
    })();
    if dbuf != 0 {
        unsafe { sift_f2_pg_buf_unlock_release(dbuf) };
    }
    unsafe { sift_f2_pg_buf_unlock_release(buf) };
    res
}

pub(super) fn fmt_dir_pg_gen(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    pid: u32,
    next: u32,
    pb: u32,
    pfx: u32,
    f: *const CSiftColDeltaDirEntry,
    nf: c_int,
    v2: bool,
    c: *const CSiftCdCoverage,
    nc: u32,
    lo: u64,
    hi: u64,
) -> Result<(), SiftError> {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 10,
            ..Default::default()
        },
    );
    if v2 {
        unsafe {
            sift_cddir_cov_format_page_gen(
                rel,
                blk,
                gen_id,
                pid,
                next,
                pb,
                pfx,
                f,
                nf,
                c,
                nc,
                CFullTransactionId { value: lo },
                CFullTransactionId { value: hi },
            );
        }
        return Ok(());
    }
    let mut xlog = [0u8; 96];
    let p = xlog_start_new_dir_page(rel, blk, &mut xlog)?;
    unsafe {
        sift_cddir_page_init(p, gen_id, pid, next, pb);
        *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() |= SIFT_CDDIR_CHAIN_MASK;
        *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() = pfx;
        sift_cddir_page_append_batch(p, f, nf, pb, lo, hi);
    }
    cd_op(
        7,
        &mut CSiftF2PgIo {
            a: 1,
            p1: xlog.as_mut_ptr().cast(),
            ..Default::default()
        },
    )
}

pub(crate) fn xlog_start_new_dir_page(
    rel: *mut c_void,
    blk: u32,
    xlog: &mut [u8; 96],
) -> Result<*mut c_char, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        p0: rel,
        p1: xlog.as_mut_ptr().cast(),
        b: blk,
        b0: true,
        ..Default::default()
    };
    cd_op(7, &mut io)?;
    Ok(io.p2.cast())
}

fn lock_tail_buf_rs(rel: *mut c_void, tb: u32, pid: u32) -> Result<i32, SiftError> {
    let mut buf = 0i32;
    let mut page = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_blk_read_try(rel, tb, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page, eb)
    })?;
    let w = unsafe { sift_part_tail_page_check(rel, page.cast(), tb, pid, 0) };
    if !w.is_null() {
        unsafe { sift_f2_pg_buf_unlock_release(buf) };
        let ws = unsafe { core::ffi::CStr::from_ptr(w).to_string_lossy() };
        return Err(cd_corrupt_err(
            rel,
            &format!("Block {tb}: {ws} (partition {pid})."),
        ));
    }
    Ok(buf)
}

pub(super) struct DiskDirCtx {
    pub(super) d: *mut DiskChainRs,
    pub(super) pid: u32,
    pub(super) hbuf: i32,
    pub(super) tbuf: i32,
}

#[inline]
fn unlock_buf_opt(buf: &mut i32) {
    if *buf != 0 {
        unsafe { sift_f2_pg_buf_unlock_release(*buf) };
        *buf = 0;
    }
}

pub(super) unsafe extern "C" fn dd_op_rs(
    ctx: *mut c_void,
    op: c_int,
    a_p: *mut CDiskOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let x = unsafe { &mut *ctx.cast::<DiskDirCtx>() };
    let d = unsafe { &mut *x.d };
    let a = unsafe { &mut *a_p };
    if op == 2 {
        unlock_buf_opt(&mut x.hbuf);
        return SiftStatus::Ok;
    }
    if op == 9 {
        unlock_buf_opt(&mut x.tbuf);
        return SiftStatus::Ok;
    }
    if op == 12 {
        unlock_buf_opt(&mut x.tbuf);
        unlock_buf_opt(&mut x.hbuf);
        if !a.blks.is_null() && a.i32_a > 0 {
            let sl = unsafe { core::slice::from_raw_parts(a.blks, a.i32_a as usize) };
            disk_release_blks_quiet(d.rel, sl);
        }
        let mut loc = CRelFileLocator::default();
        unsafe {
            sift_f2_pg_rel_info(
                d.rel,
                &mut loc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            sift_fsm_note_orphans(ptr::from_ref(&loc).cast());
        }
        return SiftStatus::Ok;
    }
    ffi_guard!(err, {
        match op {
            1 => {
                let lm = if a.flag_a {
                    BUFFER_LOCK_SHARE
                } else {
                    BUFFER_LOCK_EXCLUSIVE
                };
                let (b, pg) = dir_buf_read(d.rel, a.blk, x.pid, lm)?;
                let why = unsafe { sift_cddir_page_check(pg.cast()) };
                if !why.is_null() {
                    unsafe { sift_f2_pg_buf_unlock_release(b) };
                    let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
                    return Err(cd_corrupt_err(
                        d.rel,
                        &format!("{ws} (partition {}).", x.pid),
                    ));
                }
                x.hbuf = b;
                a.page_out = pg.cast();
            }
            3 => {
                let pat = if a.i32_a == 1 {
                    c"cddir_ovf_split"
                } else {
                    c"col_delta_dir_commit"
                };
                crate::r3_tbl2_ffi::pg_leaf::cd_check_dsm_fail(pat)?;
                if a.i32_a == 0 {
                    crate::r3_tbl2_ffi::pg_leaf::cd_check_dsm_fail(c"manifest_held")?;
                }
            }
            4 => {
                let tbf = lock_tail_buf_rs(d.rel, d.tail_blk, x.pid)?;
                unsafe {
                    sift_cddir_xlog_append(
                        d.rel,
                        x.hbuf,
                        tbf,
                        a.xl.cast(),
                        ptr::null(),
                        a.ents.cast(),
                        a.cov.cast(),
                        a.u32_a,
                    );
                    sift_f2_pg_buf_unlock_release(tbf);
                    sift_f2_pg_buf_unlock_release(x.hbuf);
                }
                x.hbuf = 0;
            }
            5 => {
                let mut xlog = [0u8; 96];
                let mut io = CSiftF2PgIo {
                    a: 0,
                    p0: d.rel,
                    p1: xlog.as_mut_ptr().cast(),
                    b: x.hbuf as u32,
                    b0: false,
                    ..Default::default()
                };
                cd_op(7, &mut io)?;
                let p: *mut c_char = io.p2.cast();
                if a.flag_a {
                    unsafe {
                        sift_cddir_cov_page_append(
                            p,
                            a.ents.cast(),
                            a.i32_a,
                            a.cov.cast(),
                            a.u32_a,
                            a.u32_b,
                            CFullTransactionId { value: a.u64_a },
                            CFullTransactionId { value: a.u64_b },
                        );
                    }
                } else {
                    unsafe {
                        sift_cddir_page_append_batch(
                            p,
                            a.ents.cast(),
                            a.i32_a,
                            a.u32_b,
                            a.u64_a,
                            a.u64_b,
                        );
                    }
                }
                let mut lio = CSiftF2PgIo {
                    a: 2,
                    cp0: c"legacy_delta_header".as_ptr().cast(),
                    ..Default::default()
                };
                let _ = cd_op(2, &mut lio);
                if lio.b0 {
                    unsafe {
                        *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() &=
                            !SIFT_CDDIR_CHAIN_MASK;
                        *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() =
                            INVALID_BLOCK_NUMBER;
                    }
                    let _ = cd_op(
                        7,
                        &mut CSiftF2PgIo {
                            a: 7,
                            p1: p.cast(),
                            ..Default::default()
                        },
                    );
                }
                cd_op(
                    7,
                    &mut CSiftF2PgIo {
                        a: 1,
                        p1: xlog.as_mut_ptr().cast(),
                        ..Default::default()
                    },
                )?;
                x.hbuf = 0;
            }
            6 => a.blk = unsafe { sift_fsm_alloc_meta_page(d.rel) },
            7 => a.u64_a = unsafe { sift_manifest_new_gen(d.rel, a.u32_a) },
            8 => x.tbuf = lock_tail_buf_rs(d.rel, d.tail_blk, x.pid)?,
            10 => {
                let mut bio = CSiftF2PgIo {
                    a: 8,
                    p0: d.rel,
                    b: a.blk,
                    ..Default::default()
                };
                cd_op(7, &mut bio)?;
                let obuf = bio.i0 as i32;
                unsafe {
                    sift_cddir_xlog_append(
                        d.rel,
                        obuf,
                        x.tbuf,
                        a.xl.cast(),
                        a.nh.cast(),
                        a.ents.cast(),
                        a.cov.cast(),
                        a.u32_a,
                    );
                    if x.tbuf != 0 {
                        sift_f2_pg_buf_unlock_release(x.tbuf);
                        x.tbuf = 0;
                    }
                    sift_f2_pg_buf_unlock_release(obuf);
                }
            }
            11 => fmt_dir_pg_gen(
                d.rel,
                a.blk,
                a.u64_a,
                x.pid,
                a.next_blk,
                a.u32_b,
                a.blks as usize as u32,
                a.ents.cast(),
                a.i32_a,
                a.flag_a,
                a.cov.cast(),
                a.u32_a,
                a.u64_b,
                a.u64_c,
            )?,
            13 => {
                d.tail_committed = a.flag_a;
                if a.flag_b && a.blk != INVALID_BLOCK_NUMBER {
                    d.replace_blks.push(a.blk);
                }
                if !a.blks.is_null() && a.i32_a > 0 {
                    for i in 0..a.i32_a as usize {
                        let b = unsafe { *a.blks.add(i) };
                        if b != INVALID_BLOCK_NUMBER {
                            d.alloc_blks.push(b);
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    })
}
