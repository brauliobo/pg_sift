use crate::leaf::dispatch::*;

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPageInfo {
    pub layout_ok: bool,
    pub pt: u16,
    pub fl: u8,
    pub used: u32,
    pub sum_ok: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPageOpaqueLsn {
    pub part_id: u32,
    pub part_gen: u64,
    pub lsn: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdPartMapMeta {
    pub part_gen: u64,
    pub ndirty_granules: u32,
    pub bytes: usize,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CdAttrFlags {
    pub hot_blocking: bool,
    pub summarized: bool,
    pub protected: bool,
}

#[inline]
pub fn cd_env_io() -> Result<CSiftF2PgIo, SiftError> {
    let mut io = CSiftF2PgIo::default();
    unsafe {
        pg_call(231, &mut io)?;
        io.u0 = sift_r3_host_guc_work_mem() as u64;
        io.b = sift_r3_host_current_subxid();
        io.i1 = crate::c::sift_host_limit_get(c"col_delta_max_pages".as_ptr(), 16);
    }
    Ok(io)
}

#[inline]
pub fn cd_visit_id(id: u32) {
    let _ = pg_call(
        232,
        &mut CSiftF2PgIo {
            a: 4,
            b: id,
            ..Default::default()
        },
    );
}

#[inline]
pub fn cd_report_err(
    rel: *mut HostRel,
    code: u32,
    msg: *const core::ffi::c_char,
) -> Result<(), SiftError> {
    pg_call(
        232,
        &mut CSiftF2PgIo {
            a: 6,
            b: code,
            p0: rel.cast(),
            cp0: msg.cast(),
            ..Default::default()
        },
    )
}

#[inline]
pub fn cd_fail_inject_point() -> Result<(), SiftError> {
    pg_call(
        232,
        &mut CSiftF2PgIo {
            a: 3,
            ..Default::default()
        },
    )
}

#[inline]
pub fn cd_test_cddir_v2_neg_hit() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_cddir_v2_neg_hits += 1;
    }
}

#[inline]
pub fn cd_test_cddir_dsm_hit() {
    #[cfg(feature = "testing")]
    unsafe {
        sift_test_cddir_dsm_hits += 1;
    }
}

#[inline]
pub unsafe fn cd_delta_changes(p: *mut u8, b: u32) -> *const u8 {
    unsafe { sift_cd_pg_delta_changes(p.cast(), b).cast() }
}

#[inline]
pub unsafe fn cd_build_col_remap(
    store: *const CSiftF2Store,
    rel: *mut HostRel,
    part: *mut u8,
    mcxt: *mut u8,
) -> *mut u8 {
    unsafe {
        let host = &*(*store).host;
        let Some(build_col_remap) = host.build_col_remap else {
            return core::ptr::null_mut();
        };
        build_col_remap(store.cast(), rel.cast(), part.cast(), mcxt.cast())
            .cast_mut()
            .cast()
    }
}

#[inline]
pub unsafe fn cd_attr_flags(extra: *const CSiftTblF2ExtraPrefix, attnum: u32) -> CdAttrFlags {
    if attnum == 0 {
        return CdAttrFlags::default();
    }
    unsafe {
        let x = &*extra;
        let m = (attnum as i32) + 7;
        CdAttrFlags {
            hot_blocking: sift_pg_base::pg::externs::bms_is_member(m, x.hot_blocking_attrs.cast()),
            summarized: sift_pg_base::pg::externs::bms_is_member(m, x.summarized_attrs.cast()),
            protected: sift_pg_base::pg::externs::bms_is_member(m, x.protected_attrs.cast()),
        }
    }
}

#[inline]
pub unsafe fn cd_num64_varlena(val: i64, scale: u8) -> Result<(*const u8, u32), SiftError> {
    unsafe {
        let mut d = 0u64;
        sift_r3_rs_num64_datum(val, scale, &mut d)?;
        let p = d as usize as *const u8;
        Ok((p.cast(), varlena_size_any(p)))
    }
}

#[inline]
pub unsafe fn cd_slot_patch_datum(
    rel: *mut HostRel,
    attnum: u32,
    patch: *const u8,
    c_packed: u32,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<u64, SiftError> {
    unsafe {
        let mut a_io = CSiftF2PgIo {
            p0: rel.cast(),
            a: attnum,
            b: 8,
            ..Default::default()
        };
        pg_call(203, &mut a_io)?;
        let mut out = 0usize;
        sift_rs_f2_slot_patch_datum(
            patch.cast(),
            a_io.p1,
            (c_packed >> 8) as i32,
            (c_packed & 0xFF) as u8,
            p2.cast(),
            p3.cast(),
            &mut out,
        )?;
        Ok(out as u64)
    }
}

#[inline]
pub unsafe fn cd_xlog_start_reg(
    rel: *mut HostRel,
    x: *mut CSiftXlog,
    is_new: bool,
    blk_or_buf: u32,
) -> Result<*mut u8, SiftError> {
    unsafe {
        sift_f2_pg_xlog_start_try(rel, x)?;
        let buf = if is_new {
            blk_new_inner(rel, blk_or_buf)?
        } else {
            blk_or_buf as i32
        };
        let flags = if is_new { GENERIC_XLOG_FULL_IMAGE } else { 0 };
        let mut pg = ptr::null_mut();
        sift_f2_pg_xlog_register_try(x, buf, flags, &mut pg)?;
        Ok(pg.cast())
    }
}

#[inline]
pub unsafe fn cd_xlog_done(x: *mut CSiftXlog) -> Result<(), SiftError> {
    unsafe { xlog_done_inner(&mut *x) }
}

#[inline]
pub unsafe fn cd_newlog_catch_release(nl: *mut CSiftNewPageLog, b: u32) {
    unsafe { sift_xlog_catch_release(&mut (*nl).x, b, 0) }
}

#[inline]
pub unsafe fn cd_page_expect_snap(
    rel: *mut HostRel,
    pg: *mut u8,
    blk: u32,
    pt: u16,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_mf_pg_page_expect_snap_try(rel, pg.cast(), blk, pt, 0, part_id, snap_manifest_ver)
    }
}

#[inline]
pub unsafe fn cd_page_inspect(pg: *const u8) -> CdPageInfo {
    unsafe {
        let pg = pg.cast::<u8>();
        let lok = page_layout_ok(pg);
        let (pt, fl, _, _) = page_opaque(pg);
        let used = pg
            .add(12)
            .cast::<u16>()
            .read_unaligned()
            .saturating_sub(SIFT_PAGE_DATA_OFFSET as u16);
        CdPageInfo {
            layout_ok: lok,
            pt,
            fl: fl as u8,
            used: u32::from(used),
            sum_ok: lok && sift_page_sum_ok(pg),
        }
    }
}

#[inline]
pub unsafe fn cd_page_init_part(pg: *mut u8, pt: u32, part_id: u64, flags: u32) {
    unsafe { sift_page_init_part(pg.cast(), pt, part_id, flags) }
}

#[inline]
pub unsafe fn cd_page_seal_used(pg: *mut u8, used: u32) {
    unsafe {
        let pg = pg.cast::<u8>();
        pg.add(12)
            .cast::<u16>()
            .write_unaligned(SIFT_PAGE_DATA_OFFSET as u16 + (used as u16));
        sift_page_seal(pg);
    }
}

#[inline]
pub unsafe fn cd_page_seal(pg: *mut u8) {
    unsafe { sift_page_seal(pg.cast()) }
}

#[inline]
pub unsafe fn cd_blk_new(rel: *mut HostRel, flags: u32) -> Result<i32, SiftError> {
    blk_new_inner(rel, flags)
}

#[inline]
pub unsafe fn cd_bump_part_append_counters(rel: *mut HostRel, part_id: u32) {
    unsafe {
        let mut loc = CRelFileLocator::default();
        sift_f2_pg_rel_info(
            rel,
            &mut loc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let c1 = sift_part_append_counter(&loc, part_id);
        let c2 = sift_part_cd_append_counter(&loc, part_id);
        if !c1.is_null() {
            (*c1).fetch_add(1, Ordering::SeqCst);
            (*c2).fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[inline]
pub unsafe fn cd_newlog_page(nl: *mut CSiftNewPageLog, flags: u32) -> Result<*mut u8, SiftError> {
    unsafe { newlog_page_inner(&mut *nl, flags) }
}

#[inline]
pub unsafe fn cd_newlog_end(nl: *mut CSiftNewPageLog) -> Result<(), SiftError> {
    unsafe { newlog_end_inner(&mut *nl) }
}

#[inline]
pub unsafe fn cd_newlog_init(nl: *mut CSiftNewPageLog, rel: *mut HostRel) {
    unsafe {
        *nl = CSiftNewPageLog {
            index: rel,
            x: CSiftXlog::default(),
        };
    }
}

#[inline]
pub unsafe fn cd_page_opaque_lsn(pg: *const u8) -> CdPageOpaqueLsn {
    unsafe {
        let pg = pg.cast::<u8>();
        let (_, _, part_id, part_gen) = page_opaque(pg);
        CdPageOpaqueLsn {
            part_id,
            part_gen,
            lsn: page_lsn(pg),
        }
    }
}

#[inline]
pub unsafe fn cd_partmap_meta(pm: *const u8) -> CdPartMapMeta {
    unsafe {
        let pm = pm.cast::<u8>();
        CdPartMapMeta {
            part_gen: pm.add(8).cast::<u64>().read_unaligned(),
            ndirty_granules: pm.add(32).cast::<u32>().read_unaligned(),
            bytes: pm.add(128).cast::<usize>().read_unaligned(),
        }
    }
}

#[inline]
pub unsafe fn cd_txn_stage_get_host(ts: *mut u8) -> *mut u8 {
    unsafe {
        (*ts.cast::<crate::types::CSiftTxnStageHostFields>())
            .host_stage
            .cast()
    }
}

#[inline]
pub unsafe fn cd_txn_stage_set_host(
    ts: *mut u8,
    host_stage: *mut u8,
    event: *mut u8,
    holds_in: *const u8,
    stage_only: bool,
) {
    unsafe {
        let f = &mut *ts.cast::<crate::types::CSiftTxnStageHostFields>();
        f.host_stage = host_stage.cast();
        if !stage_only {
            f.host_event = event.cast();
            f.host_holds_in = holds_in.cast();
        }
    }
}

#[inline]
pub unsafe fn cd_txn_stage_pending_op(ts: *mut u8, mode: u32, val: u32) {
    unsafe {
        let p = &mut (*ts.cast::<crate::types::CSiftTxnStageHostFields>()).host_pending;
        *p = if mode == 1 {
            *p + 1
        } else if mode == 2 {
            val
        } else {
            0
        };
    }
}

#[inline]
pub unsafe fn cd_mcxt_allocated(cx: *mut u8) -> usize {
    unsafe { sift_r3_host_mcxt_allocated(cx.cast(), true) }
}

#[inline]
pub unsafe fn cd_mcxt_delete_release(cx: *mut u8) {
    unsafe { sift_mem_delete_release(cx.cast()) }
}

#[inline]
pub fn cd_epq_arm_xact() {
    unsafe { sift_f2_pg_epq_arm_xact() }
}

#[inline]
pub unsafe fn cd_hash_bytes(p: *const u8, len: usize) -> u64 {
    unsafe { sift_host_hash_bytes_ext(p.cast(), len, 0) }
}

#[inline]
pub fn cd_test_flag(name: &core::ffi::CStr) -> bool {
    let mut io = CSiftF2PgIo {
        a: 2,
        cp0: name.as_ptr().cast(),
        ..Default::default()
    };
    let _ = pg_call(232, &mut io);
    io.b0
}

#[inline]
pub unsafe fn cd_stage_pack_cell(
    rel: *mut HostRel,
    slot: *mut u8,
    cell: *mut u8,
    store: *const u8,
    attnum: u32,
    fits: bool,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        p0: rel.cast(),
        p1: slot.cast(),
        p2: cell.cast(),
        cp0: store.cast(),
        b: attnum,
        b0: fits,
        ..Default::default()
    };
    pg_call(234, &mut io)?;
    Ok(io.b1)
}

#[inline]
pub unsafe fn cd_has_after_update_triggers(
    rel: *mut HostRel,
    extra: *const CSiftTblF2ExtraPrefix,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 1,
        p0: rel.cast(),
        p1: extra.cast_mut().cast(),
        b: 0,
        ..Default::default()
    };
    pg_call(234, &mut io)?;
    Ok(io.b0)
}

#[inline]
pub fn cd_note_phase(b: u32) {
    let _ = pg_call(
        232,
        &mut CSiftF2PgIo {
            a: 5,
            b,
            ..Default::default()
        },
    );
}

#[inline]
pub unsafe fn cd_snap_xid_in(snap: *mut u8, xid: u32) -> bool {
    let mut io = CSiftF2PgIo {
        a: 1,
        p1: snap.cast(),
        b: xid,
        ..Default::default()
    };
    let _ = pg_call(220, &mut io);
    io.b0
}

#[inline]
pub fn cd_xid_did_abort(xid: u32) -> bool {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: xid,
        ..Default::default()
    };
    let _ = pg_call(220, &mut io);
    io.b0
}

#[inline]
pub unsafe fn cd_snap_meta(snap: *mut u8) -> Result<CSiftF2PgIo, SiftError> {
    let mut sio = CSiftF2PgIo {
        p1: snap.cast(),
        b1: true,
        ..Default::default()
    };
    d2_op_dispatch(6, &mut sio)?;
    Ok(CSiftF2PgIo {
        u0: sio.u2,
        b0: sio.b0,
        b: sio.u1 as u32,
        c: sio.i0 as u32,
        p2: sio.p2,
        p3: sio.p3,
        ..Default::default()
    })
}

pub unsafe fn cd_index_deltas(
    rel: *mut HostRel,
    cp0: *const u8,
    cp1: *const u8,
    a: u32,
    include_indexes: bool,
) -> Result<*mut u8, SiftError> {
    let mut bio = CSiftF2PgIo {
        p0: rel.cast(),
        cp1: cp1.cast(),
        a: 6,
        b: a,
        ..Default::default()
    };
    pg_call(33, &mut bio)?;
    let mut s = bio.p1;
    if include_indexes {
        for oid in rel_index_oids(rel)? {
            let mut sio = CSiftF2PgIo {
                p0: rel.cast(),
                p1: s,
                cp0: cp0.cast(),
                a: 5,
                b: oid,
                ..Default::default()
            };
            pg_call(33, &mut sio)?;
            s = sio.p1;
        }
    }
    Ok(s.cast())
}

pub unsafe fn cd_flush_bag_open(
    rel: *mut HostRel,
) -> Result<(*mut u8, *mut u8, *mut u8, usize), SiftError> {
    let mut fs_io = CSiftF2PgIo {
        p0: rel.cast(),
        b0: true,
        ..Default::default()
    };
    let mut vs_io = CSiftF2PgIo {
        p0: rel.cast(),
        b0: false,
        ..Default::default()
    };
    d_op_dispatch(7, &mut fs_io)?;
    d_op_dispatch(7, &mut vs_io)?;
    let mut sub = CSiftF2PgIo {
        a: 0,
        p0: rel.cast(),
        p2: fs_io.p1,
        p3: vs_io.p1,
        ..Default::default()
    };
    pg_call(236, &mut sub)?;
    let mut vi = CSiftF2PgIo {
        p1: vs_io.p1,
        ..Default::default()
    };
    d2_op_dispatch(1, &mut vi)?;
    Ok((
        sub.p1.cast(),
        fs_io.p1.cast(),
        vs_io.p1.cast(),
        vi.a as usize,
    ))
}

pub unsafe fn cd_flush_bag_copy_slot(fs: *mut u8, vs: *mut u8) -> Result<(), SiftError> {
    let mut fi = CSiftF2PgIo {
        p1: fs.cast(),
        ..Default::default()
    };
    let mut vi = CSiftF2PgIo {
        p1: vs.cast(),
        ..Default::default()
    };
    d2_op_dispatch(1, &mut fi)?;
    d2_op_dispatch(1, &mut vi)?;
    c_op_dispatch(
        28,
        &mut CSiftF2PgIo {
            p1: vs.cast(),
            ..Default::default()
        },
    )?;
    let n = fi.a as usize;
    if n > 0 {
        unsafe {
            sift_pg_base::guard::copy_opt(fi.p4.cast::<usize>(), vi.p4.cast::<usize>(), n);
            sift_pg_base::guard::copy_opt(
                fi.cp0.cast::<bool>(),
                vi.cp0.cast_mut().cast::<bool>(),
                n,
            );
        }
    }
    d2_op_dispatch(
        2,
        &mut CSiftF2PgIo {
            p1: vs.cast(),
            a: 5,
            ..Default::default()
        },
    )
}

#[inline]
pub unsafe fn cd_flush_bag_insert_indexes(fb_ctx: *mut u8, vs: *mut u8) -> Result<(), SiftError> {
    pg_call(
        236,
        &mut CSiftF2PgIo {
            a: 2,
            p1: fb_ctx.cast(),
            p2: vs.cast(),
            ..Default::default()
        },
    )
}

pub unsafe fn cd_flush_bag_clear_slots(fs: *mut u8, vs: *mut u8) -> Result<(), SiftError> {
    c_op_dispatch(
        28,
        &mut CSiftF2PgIo {
            p1: fs.cast(),
            ..Default::default()
        },
    )?;
    c_op_dispatch(
        28,
        &mut CSiftF2PgIo {
            p1: vs.cast(),
            ..Default::default()
        },
    )
}

pub unsafe fn cd_flush_bag_flush_indexes(fb_ctx: *mut u8) -> Result<(), SiftError> {
    let mut info = CSiftF2PgIo {
        a: 4,
        p1: fb_ctx.cast(),
        ..Default::default()
    };
    pg_call(236, &mut info)?;
    let idxs = info.p2.cast::<*mut u8>();
    for &idx in unsafe { sift_pg_base::guard::opt_slice(idxs, info.b as usize) } {
        if unsafe { sift_stage_has_pending(idx.cast()) } {
            unsafe { sift_r3_stage_flush_with_deletes(idx.cast())? };
        }
    }
    Ok(())
}

pub unsafe fn cd_flush_bag_close(fb_ctx: *mut u8) {
    let mut sub = CSiftF2PgIo {
        a: 5,
        p1: fb_ctx.cast(),
        ..Default::default()
    };
    let _ = pg_call(236, &mut sub);
    for p1 in [sub.p2, sub.p3] {
        let _ = c_op_dispatch(
            11,
            &mut CSiftF2PgIo {
                p1,
                ..Default::default()
            },
        );
    }
    unsafe { sift_host_free(fb_ctx) };
}
