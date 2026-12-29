use crate::leaf::cd_disk::*;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/* ---- CDDIR page helpers (`cd_dir_cov.rs`) ---- */
pub unsafe fn cdd_page_layout_info(
    pg: *const c_char,
    lok: *mut bool,
    pt: *mut u8,
    pf: *mut u8,
    used: &mut u32,
    sok: *mut bool,
    dp: &mut *const u8,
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
pub unsafe fn cdd_page_init(pg: *mut c_char, gen_id: u64, pid: u32) {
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
pub unsafe fn cdd_page_data_mut(pg: *mut c_char) -> *mut u8 {
    unsafe { pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE) }
}
pub unsafe fn cdd_page_set_used_and_seal(pg: *mut c_char, used: u32) {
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
pub const fn cdd_page_payload_cap() -> usize {
    SIFT_PAGE_PAYLOAD
}
pub unsafe fn cdd_read_page_try(
    fn_ptr: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::leaf::cd_cb_read_try((fn_ptr as *mut u8).cast(), ctx, blk, dst, why, err) }
}
pub unsafe fn cdd_extract_blk_try(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    ord: u16,
    tmp: *mut CSiftCdCoverage,
    cap: u32,
    k: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
        let n = sift_cddir_cov_extract_page(page.cast(), ord, opt_slice_mut(tmp, cap as usize));
        sift_f2_pg_buf_unlock_release(buf);
        *k = n;
        Ok(())
    }
}
pub fn cdd_inc_v2_neg_hits() {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 0,
            ..Default::default()
        },
    );
}
/* ---- Disk writer (`SiftColDeltaDiskChain`) ---- */
fn disk_release_blks_quiet(rel: *mut sift_abi::HostRel, blks: &[u32]) {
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
    unsafe { sift_fsm_release_quiet(rel, ext.as_ptr(), ext.len() as i32, 0) };
}
pub unsafe fn cd_disk_release_and_free(d_p: *mut DiskChainRs, is_abort: bool) {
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
    rel: *mut sift_abi::HostRel,
    page: *mut u8,
    blk: u32,
    ptype: u16,
    pid: u32,
    kind: &str,
) -> Result<u32, SiftError> {
    unsafe { sift_f2_pg_page_expect_try(rel, page, blk, ptype, 0, pid) }?;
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
    rel: *mut sift_abi::HostRel,
    blk: u32,
    pid: u32,
    lm: c_int,
) -> Result<(i32, *mut u8), SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel, blk, lm, &mut buf, &mut page))?;
        let res = expect_cd_page(
            rel,
            page,
            blk,
            SIFT_PT_COL_DELTA_DIR,
            pid,
            "column delta directory",
        );
        if let Err(e) = res {
            sift_f2_pg_buf_unlock_release(buf);
            return Err(e);
        }
        Ok((buf, page))
    }
}
pub(super) fn cddir_newest_data_rs(
    rel: *mut sift_abi::HostRel,
    pid: u32,
    dh: u32,
) -> Result<u32, SiftError> {
    unsafe {
        let (buf, page) = dir_buf_read(rel, dh, pid, BUFFER_LOCK_SHARE)?;
        let nent = page
            .add(SIFT_PAGE_HDR_SIZE + 16)
            .cast::<u32>()
            .read_unaligned();
        let ent_base = page
            .add(SIFT_PAGE_HDR_SIZE + 48)
            .cast::<CSiftColDeltaDirEntry>();
        let blk = (*ent_base.add((nent - 1) as usize)).blkno;
        sift_f2_pg_buf_unlock_release(buf);
        Ok(blk)
    }
}
pub(super) fn append_in_place_rs(
    d: &mut DiskChainRs,
    head: u32,
    dir_head: u32,
    b: *mut CSiftColDeltaBatch,
    next: u64,
    whole: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let (rel, pid) = (d.rel, (*d.entry).part_id as u32);
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel, head, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page))?;
        let (mut dbuf, mut part) = (0i32, CSiftColDeltaBatch::default());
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
            let h_flags = page
                .add(SIFT_PAGE_HDR_SIZE + 4)
                .cast::<u16>()
                .read_unaligned();
            let h_mask = page
                .add(SIFT_PAGE_HDR_SIZE + 20)
                .cast::<u32>()
                .read_unaligned();
            d.chain_mask = if (h_flags & SIFT_CDPG_CHAIN_MASK) != 0 {
                h_mask
            } else {
                u32::MAX
            };
            let room = sift_rs_cd_page_append_room(h_flags, used);
            if !whole && (*b).nbytes > room {
                sift_col_delta_batch_split(b, room, next, ptr::from_mut(&mut part));
                batch = &part;
            }
            let bre = &*batch;
            if bre.nentries == 0 || bre.nbytes > room {
                return Ok(false);
            }
            if dir_head != INVALID_BLOCK_NUMBER {
                let mut dpage = ptr::null_mut();
                (sift_f2_pg_blk_read_try(
                    rel,
                    dir_head,
                    BUFFER_LOCK_EXCLUSIVE,
                    &mut dbuf,
                    &mut dpage,
                ))?;
                if !sift_rs_cddir_cov_can_widen_last(
                    dpage.cast(),
                    opt_slice(bre.bytes, bre.nbytes as usize),
                ) {
                    if ptr::eq(batch, &part) {
                        sift_col_delta_batch_free(ptr::from_mut(&mut part));
                    }
                    return Ok(false);
                }
            }
            sift_col_delta_xlog_append(rel.cast(), buf, dbuf, batch);
            d.chain_mask |= cd_chain_mask(bre.attnum_bloom);
            let _ = cd_op(
                7,
                &mut CSiftF2PgIo {
                    a: 9,
                    p0: rel.cast(),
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
                sift_col_delta_batch_free(to_free);
            }
            Ok(true)
        })();
        if dbuf != 0 {
            sift_f2_pg_buf_unlock_release(dbuf);
        }
        sift_f2_pg_buf_unlock_release(buf);
        res
    }
}
pub(super) struct DirPageGenSpec {
    pub(super) rel: *mut sift_abi::HostRel,
    pub(super) blk: u32,
    pub(super) gen_id: u64,
    pub(super) pid: u32,
    pub(super) next: u32,
    pub(super) pb: u32,
    pub(super) pfx: u32,
    pub(super) f: *const CSiftColDeltaDirEntry,
    pub(super) nf: c_int,
    pub(super) v2: bool,
    pub(super) c: *const CSiftCdCoverage,
    pub(super) nc: u32,
    pub(super) lo: u64,
    pub(super) hi: u64,
}
pub(super) fn fmt_dir_pg_gen(
    DirPageGenSpec {
        rel,
        blk,
        gen_id,
        pid,
        next,
        pb,
        pfx,
        f,
        nf,
        v2,
        c,
        nc,
        lo,
        hi,
    }: DirPageGenSpec,
) -> Result<(), SiftError> {
    unsafe {
        let _ = cd_op(
            2,
            &mut CSiftF2PgIo {
                a: 4,
                b: 10,
                ..Default::default()
            },
        );
        if v2 {
            sift_cddir_cov_format_page_gen(CddirCovPageGenSpec {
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
                lo: CFullTransactionId { value: lo },
                hi: CFullTransactionId { value: hi },
            });
            return Ok(());
        }
        let mut xlog = [0u8; 96];
        let p = xlog_start_new_dir_page(rel, blk, &mut xlog)?;
        sift_cddir_page_init(p, gen_id, pid, next, pb);
        let fp = p.byte_add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>();
        fp.write_unaligned(fp.read_unaligned() | SIFT_CDDIR_CHAIN_MASK);
        p.byte_add(SIFT_PAGE_HDR_SIZE + 28)
            .cast::<u32>()
            .write_unaligned(pfx);
        sift_cddir_page_append_batch(p, f, nf, pb, lo, hi);
        cd_op(
            7,
            &mut CSiftF2PgIo {
                a: 1,
                p1: xlog.as_mut_ptr().cast(),
                ..Default::default()
            },
        )
    }
}
pub fn xlog_start_new_dir_page(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    xlog: &mut [u8; 96],
) -> Result<*mut c_char, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        p0: rel.cast(),
        p1: xlog.as_mut_ptr().cast(),
        b: blk,
        b0: true,
        ..Default::default()
    };
    cd_op(7, &mut io)?;
    Ok(io.p2.cast())
}
fn lock_tail_buf_rs(rel: *mut sift_abi::HostRel, tb: u32, pid: u32) -> Result<i32, SiftError> {
    unsafe {
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        (sift_f2_pg_blk_read_try(rel, tb, BUFFER_LOCK_EXCLUSIVE, &mut buf, &mut page))?;
        let w = sift_part_tail_page_check(rel, page.cast(), tb, pid, 0);
        if !w.is_null() {
            sift_f2_pg_buf_unlock_release(buf);
            let ws = core::ffi::CStr::from_ptr(w).to_string_lossy();
            return Err(cd_corrupt_err(
                rel,
                &format!("Block {tb}: {ws} (partition {pid})."),
            ));
        }
        Ok(buf)
    }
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
pub(super) unsafe fn dd_op_rs(
    ctx: *mut c_void,
    op: c_int,
    a_p: *mut CDiskOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let x = &mut *ctx.cast::<DiskDirCtx>();
        let (d, a) = (&mut *x.d, &mut *a_p);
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
                let sl = core::slice::from_raw_parts(a.blks, a.i32_a as usize);
                disk_release_blks_quiet(d.rel, sl);
            }
            let mut loc = CRelFileLocator::default();
            sift_f2_pg_rel_info(
                d.rel,
                &mut loc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            sift_fsm_note_orphans(ptr::from_ref(&loc));
            return SiftStatus::Ok;
        }
        {
            let _f = || {
                match op {
                    1 => {
                        let lm = if a.flag_a {
                            BUFFER_LOCK_SHARE
                        } else {
                            BUFFER_LOCK_EXCLUSIVE
                        };
                        let (b, pg) = dir_buf_read(d.rel, a.blk, x.pid, lm)?;
                        let why = sift_cddir_page_check(pg.cast());
                        if !why.is_null() {
                            sift_f2_pg_buf_unlock_release(b);
                            let ws = core::ffi::CStr::from_ptr(why).to_string_lossy();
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
                        crate::leaf::cd_check_dsm_fail(pat)?;
                        if a.i32_a == 0 {
                            crate::leaf::cd_check_dsm_fail(c"manifest_held")?;
                        }
                    }
                    4 => {
                        let tbf = lock_tail_buf_rs(d.rel, d.tail_blk, x.pid)?;
                        sift_cddir_xlog_append(
                            d.rel.cast(),
                            (x.hbuf, tbf),
                            a.xl,
                            ptr::null(),
                            a.ents.cast(),
                            (a.cov.cast(), a.u32_a),
                        );
                        sift_f2_pg_buf_unlock_release(tbf);
                        sift_f2_pg_buf_unlock_release(x.hbuf);
                        x.hbuf = 0;
                    }
                    5 => {
                        let mut xlog = [0u8; 96];
                        let mut io = CSiftF2PgIo {
                            a: 0,
                            p0: d.rel.cast(),
                            p1: xlog.as_mut_ptr().cast(),
                            b: x.hbuf as u32,
                            b0: false,
                            ..Default::default()
                        };
                        cd_op(7, &mut io)?;
                        let p: *mut c_char = io.p2.cast();
                        if a.flag_a {
                            sift_cddir_cov_page_append(
                                p,
                                sift_pg_base::guard::opt_slice(a.ents, a.i32_a.max(0) as usize),
                                sift_pg_base::guard::opt_slice(a.cov, a.u32_a as usize),
                                a.u32_b,
                                (
                                    CFullTransactionId { value: a.u64_a },
                                    CFullTransactionId { value: a.u64_b },
                                ),
                            );
                        } else {
                            sift_cddir_page_append_batch(
                                p, a.ents, a.i32_a, a.u32_b, a.u64_a, a.u64_b,
                            );
                        }
                        let mut lio = CSiftF2PgIo {
                            a: 2,
                            cp0: c"legacy_delta_header".as_ptr().cast(),
                            ..Default::default()
                        };
                        let _ = cd_op(2, &mut lio);
                        if lio.b0 {
                            let fp = p.byte_add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>();
                            fp.write_unaligned(fp.read_unaligned() & !SIFT_CDDIR_CHAIN_MASK);
                            p.byte_add(SIFT_PAGE_HDR_SIZE + 28)
                                .cast::<u32>()
                                .write_unaligned(INVALID_BLOCK_NUMBER);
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
                    6 => a.blk = sift_fsm_alloc_meta_page(d.rel),
                    7 => a.u64_a = sift_manifest_new_gen(d.rel, a.u32_a),
                    8 => x.tbuf = lock_tail_buf_rs(d.rel, d.tail_blk, x.pid)?,
                    10 => {
                        let mut bio = CSiftF2PgIo {
                            a: 8,
                            p0: d.rel.cast(),
                            b: a.blk,
                            ..Default::default()
                        };
                        cd_op(7, &mut bio)?;
                        let obuf = bio.i0 as i32;
                        sift_cddir_xlog_append(
                            d.rel.cast(),
                            (obuf, x.tbuf),
                            a.xl,
                            a.nh,
                            a.ents.cast(),
                            (a.cov.cast(), a.u32_a),
                        );
                        if x.tbuf != 0 {
                            sift_f2_pg_buf_unlock_release(x.tbuf);
                            x.tbuf = 0;
                        }
                        sift_f2_pg_buf_unlock_release(obuf);
                    }
                    11 => fmt_dir_pg_gen(DirPageGenSpec {
                        rel: d.rel,
                        blk: a.blk,
                        gen_id: a.u64_a,
                        pid: x.pid,
                        next: a.next_blk,
                        pb: a.u32_b,
                        pfx: a.blks as usize as u32,
                        f: a.ents,
                        nf: a.i32_a,
                        v2: a.flag_a,
                        c: a.cov,
                        nc: a.u32_a,
                        lo: a.u64_b,
                        hi: a.u64_c,
                    })?,
                    13 => {
                        d.tail_committed = a.flag_a;
                        if a.flag_b && a.blk != INVALID_BLOCK_NUMBER {
                            d.replace_blks.push(a.blk);
                        }
                        if !a.blks.is_null() && a.i32_a > 0 {
                            for &b in opt_slice(a.blks, a.i32_a as usize) {
                                if b != INVALID_BLOCK_NUMBER {
                                    d.alloc_blks.push(b);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
