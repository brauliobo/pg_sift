use super::*;

pub(crate) unsafe fn cd_manifest_read_parts(
    rel: *mut c_void,
    e: *const c_void,
    np: *mut c_int,
) -> *mut c_void {
    unsafe { sift_manifest_read_parts(rel, e.cast(), np).cast() }
}

pub(crate) unsafe fn cd_part_lock(
    rel: *mut c_void,
    pid: u64,
    kind: c_int,
    excl: bool,
    cond: bool,
) -> bool {
    let lk = if kind == 1 {
        SIFT_PART_COMPACT
    } else {
        SIFT_PART_CHANGE
    };
    let lm = if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK };
    unsafe { sift_part_lock_acquire(rel, pid as u32, lk, lm, cond) }
}

pub(crate) unsafe fn cd_part_unlock(rel: *mut c_void, pid: u64, kind: c_int, excl: bool) {
    let lk = if kind == 1 {
        SIFT_PART_COMPACT
    } else {
        SIFT_PART_CHANGE
    };
    let lm = if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK };
    unsafe { sift_part_lock_release(rel, pid as u32, lk, lm) };
}

pub(crate) unsafe fn cd_rel_is_index(rel: *mut c_void) -> bool {
    let mut rfl = 0u8;
    unsafe {
        sift_f2_pg_rel_info(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut rfl,
        )
    };
    (rfl & (1 << 4)) != 0
}

pub(crate) fn cd_xlog_pages_written() -> u64 {
    let mut env = CSiftF2PgIo::default();
    let _ = cd_op(1, &mut env);
    env.u2
}

pub(crate) unsafe fn cd_gc_commit_empty(
    rel: *mut c_void,
    pid: u64,
    e: *const c_void,
    rl: *mut CSiftExtent,
    nr: c_int,
    db: *mut u32,
    ndir: c_int,
) {
    let mut edit: crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit = unsafe { zeroed() };
    edit.part_id = pid;
    edit.key_lo = unsafe { (*e.cast::<CSiftPartitionEntry>()).key_lo.as_ptr() };
    edit.set_col_delta = true;
    edit.new_col_delta = unsafe { core::ptr::read(ptr::from_ref(&cd_anchor_none()).cast()) };
    edit.release = rl.cast();
    edit.nrelease = nr;
    edit.struct_release = db;
    edit.nstruct_release = ndir;
    unsafe { sift_manifest_commit(rel, ptr::from_ref(&edit).cast()) };
}

pub(crate) unsafe fn cd_gc_replace_segment(
    rel: *mut c_void,
    e_p: *const c_void,
    t_rs: *mut c_void,
    src: *const CSiftColDeltaPageSource,
    plan: *const CSiftColDeltaCompactPlan,
    pfx: *const CSiftColDeltaAnchor,
) {
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 4,
            b: 22,
            ..Default::default()
        },
    );
    let e = unsafe { &*e_p.cast::<CSiftPartitionEntry>() };
    let mut out_a = cd_anchor_none();
    let co = unsafe { sift_col_delta_chain_out_begin(rel, e_p, &mut out_a) };
    let cd_p = unsafe { sift_col_delta_chain_out_disk(co) };
    let pfx_a = unsafe { *pfx };
    if cd_anchor_has_chain(&pfx_a) {
        out_a = pfx_a;
    }
    let next = cd_read_next_fxid();
    unsafe {
        sift_col_delta_chain_out_feed(co, plan, src, next, ptr::null());
        sift_col_delta_chain_out_seal(co);
    }
    let (mut t_ndir, mut t_from) = (0i32, 0i32);
    unsafe {
        sift_rs_trail_info(
            t_rs,
            ptr::null_mut(),
            &mut t_ndir,
            &mut t_from,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    let mut nrel = 0i32;
    let rl = unsafe { sift_rs_trail_extents(t_rs, t_from, (*src).npages, &mut nrel) };
    let mut sr_vec: Vec<u32> = Vec::new();
    if t_from == 0 {
        let mut n_sr = 0i32;
        let ptr_sr = unsafe { sift_rs_trail_copy_dir_blks(t_rs, &mut n_sr) };
        if !ptr_sr.is_null() && n_sr > 0 {
            sr_vec.extend_from_slice(unsafe { core::slice::from_raw_parts(ptr_sr, n_sr as usize) });
            unsafe { sift_host_free(ptr_sr.cast()) };
        }
    } else if t_ndir > 0 {
        sr_vec.push(unsafe { sift_rs_trail_dir_blk_at(t_rs, 0) });
    }
    let d = unsafe { &mut *cd_p.cast::<DiskChainRs>() };
    if !d.replace_blks.is_empty() {
        let blk1 = if t_ndir > 1 {
            unsafe { sift_rs_trail_dir_blk_at(t_rs, 1) }
        } else {
            INVALID_BLOCK_NUMBER
        };
        let ok = sift_rs_replace_segment_release_valid(
            (sr_vec.len() + d.replace_blks.len()) as c_int,
            t_ndir,
            d.replace_blks.len() as c_int,
            d.replace_blks[0],
            blk1,
        );
        if !ok {
            cd_corrupt_raise(rel, "GC replace_segment release mismatch");
        }
        sr_vec.extend_from_slice(&d.replace_blks);
    }
    let mut edit: crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit = unsafe { zeroed() };
    edit.part_id = e.part_id;
    edit.key_lo = e.key_lo.as_ptr();
    edit.set_col_delta = true;
    edit.new_col_delta = unsafe { core::ptr::read(ptr::from_ref(&out_a).cast()) };
    edit.release = rl.cast();
    edit.nrelease = nrel;
    edit.struct_release = if sr_vec.is_empty() {
        ptr::null_mut()
    } else {
        sr_vec.as_mut_ptr()
    };
    edit.nstruct_release = sr_vec.len() as c_int;
    unsafe {
        sift_manifest_commit(rel, ptr::from_ref(&edit).cast());
        d.replace_blks.clear();
        sift_col_delta_disk_finish(cd_p);
        sift_col_delta_chain_out_free(co);
        if !rl.is_null() {
            sift_host_free(rl.cast());
        }
    }
    let _ = sift_col_delta_disk_abort;
}

pub(crate) unsafe fn cd_manifest_read_cd(
    rel: *mut c_void,
    e: *const c_void,
    out: *mut CSiftColDeltaAnchor,
) {
    let raw = unsafe { sift_manifest_read_col_delta(rel, e.cast()) };
    unsafe { *out = core::ptr::read(ptr::from_ref(&raw).cast()) };
}

pub(crate) unsafe fn cd_fold_due(
    rel: *mut c_void,
    a: *const CSiftColDeltaAnchor,
    e: *const c_void,
) -> bool {
    unsafe {
        sift_f2_fold_due(
            rel,
            core::ptr::read(a.cast()),
            (*e.cast::<CSiftPartitionEntry>()).total_bytes,
        )
    }
}

pub(crate) unsafe fn cd_fill_density_in(
    parts_p: *const c_void,
    np: c_int,
    out: *mut CPartDensityIn,
) {
    let parts = parts_p.cast::<CSiftPartDesc>();
    for i in 0..np.max(0) as usize {
        let p = unsafe { &*parts.add(i) };
        unsafe {
            *out.add(i) = CPartDensityIn {
                part_gen: p.part_gen,
                nbytes: p.nbytes,
                is_remote: (p.ext_flags & SIFT_PART_EXT_REMOTE) != 0,
            };
        }
    }
}

pub(crate) unsafe fn cd_hc_new_on_stack(
    hz_u64: u64,
    out_hc: *mut *mut c_void,
    out_hz: *mut CSiftColDeltaHorizon,
) {
    let mut eb = SiftErrBuf::zeroed();
    let hc = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            size_of::<CXidHorizonCache>(),
            8,
            true,
            &mut eb,
        )
    };
    unsafe {
        sift_xid_horizon_init(hc.cast(), CFullTransactionId { value: hz_u64 });
        *out_hc = hc.cast();
        *out_hz = CSiftColDeltaHorizon {
            ctx: hc.cast(),
            status: core::ptr::read(
                ptr::from_ref(&(sift_col_delta_horizon_status as *const c_void)).cast(),
            ),
        };
    }
}

pub(crate) unsafe fn cd_test_classify_bytes(
    rel: *mut c_void,
    e: *const c_void,
    hz_u64: u64,
    _t_rs: *mut c_void,
    npages: c_int,
    page_fn: unsafe extern "C" fn(*mut c_void, c_int, *mut u32, *mut u32) -> *const c_char,
    page_ctx: *mut c_void,
) -> i64 {
    let parts = read_parts_vec(
        rel,
        unsafe { &*e.cast::<SiftPartitionEntry>() },
        None,
        None,
        None,
        None,
    )
    .ok()
    .flatten()
    .unwrap_or_default();
    let live = unsafe { sift_col_delta_sorted_gens(parts.as_ptr().cast(), parts.len() as c_int) };
    let mut hc: CXidHorizonCache = unsafe { zeroed() };
    unsafe { sift_xid_horizon_init(&mut hc, CFullTransactionId { value: hz_u64 }) };
    let hz = CSiftColDeltaHorizon {
        ctx: ptr::from_mut(&mut hc).cast(),
        status: unsafe {
            core::ptr::read(ptr::from_ref(&(sift_col_delta_horizon_status as *const c_void)).cast())
        },
    };
    let mut cx: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        sift_f2s3_chk_mcxt_create_try(c"sift delta classification".as_ptr(), &mut cx, &mut eb)
    };
    let outer = unsafe { sift_r3_mcxt_switch(cx) };
    let pass = unsafe {
        sift_col_delta_pass_begin(
            live,
            parts.len() as c_int,
            live,
            parts.len() as c_int,
            &hz,
            u32::MAX,
        )
    };
    for j in 0..npages {
        let (mut seq, mut left) = (0u32, 0u32);
        let pg = unsafe { page_fn(page_ctx, j, &mut seq, &mut left) };
        let used = usize::from(unsafe { *pg.cast::<u8>().add(12).cast::<u16>() })
            .saturating_sub(SIFT_PAGE_HDR_SIZE);
        let first = unsafe { pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 64) };
        let end = unsafe { pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + used) };
        let mut recs: CSiftColDeltaRecs = unsafe { zeroed() };
        let mut h: CSiftColDeltaEntryHdr = unsafe { zeroed() };
        let mut rec: *const u8 = ptr::null();
        unsafe { sift_col_delta_recs_init(&mut recs, first, end) };
        while left > 0
            && unsafe {
                sift_col_delta_recs_next(&mut recs, &mut rec, ptr::from_mut(&mut h).cast())
            }
        {
            left -= 1;
            let mut frz = false;
            let mut stp = 0u64;
            let _ = unsafe { sift_col_delta_pass_class(pass, rec, seq, &mut frz, &mut stp) };
            seq += 1;
        }
    }
    let mut mio = CSiftF2PgIo {
        a: 4,
        p1: cx,
        ..Default::default()
    };
    let _ = cd_op(8, &mut mio);
    unsafe {
        sift_col_delta_pass_end(pass);
        sift_r3_mcxt_switch(outer);
        pg_mcxt_delete(cx);
        if !live.is_null() {
            sift_host_free(live.cast());
        }
    }
    mio.u0 as i64
}

/* ---- CDDIR / ParView / Cov helpers (`cd_api.rs`) ---- */

pub(crate) unsafe fn cd_page_init_seal(page: *mut c_char, gen_id: u64, pid: u32, seal_only: bool) {
    if seal_only {
        let _ = cd_op(
            7,
            &mut CSiftF2PgIo {
                a: 7,
                p1: page.cast(),
                ..Default::default()
            },
        );
    } else {
        let _ = cd_op(
            7,
            &mut CSiftF2PgIo {
                a: 5,
                p1: page.cast(),
                u0: gen_id,
                b: u32::from(SIFT_PT_COL_DELTA_DIR),
                c: pid,
                ..Default::default()
            },
        );
    }
}

pub(crate) unsafe fn cd_cddir_cov_append_prep(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    ncov: u32,
    ep: u32,
) {
    let p = page.cast::<u8>();
    let h_tot = unsafe { *p.add(SIFT_PAGE_HDR_SIZE + 20).cast::<u32>() };
    if !unsafe { sift_cddir_page_is_v2(page) }
        || h_tot != ep
        || n <= 0
        || !unsafe { sift_cddir_cov_page_room(page, n, ncov) }
    {
        unsafe { cd_invariant_fail(c"CDDIR v2 append exceeds page bounds".as_ptr()) };
    }
    let h_fl = unsafe { p.add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() };
    let h_cm = unsafe { p.add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() };
    if (unsafe { *h_fl } & 1) == 0 {
        unsafe {
            *h_fl |= 1;
            *h_cm = u32::MAX;
        }
    }
    let mut mask = unsafe { *h_cm };
    for i in 0..n as usize {
        mask |= crate::r3_tbl2_ffi::pg_leaf::cd_disk::cd_chain_mask(unsafe {
            (*ents.add(i)).attnum_bloom
        });
    }
    unsafe { *h_cm = mask };
}

pub(crate) unsafe fn cd_invariant_fail(msg: *const c_char) -> ! {
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(
            2,
            &mut CSiftF2PgIo {
                a: 6,
                b: 2,
                cp0: msg.cast(),
                ..Default::default()
            },
            &mut eb,
        )
    };
    unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}

pub(crate) unsafe fn cd_par_cdview_attach_set(
    tv_p: *mut c_void,
    e: *const CSiftColDeltaDirEntry,
    ne: c_int,
    c: *const CSiftCdCoverage,
    nc: u32,
    comp: bool,
) {
    let tv = unsafe { &mut *tv_p.cast::<CSiftPartTailView>() };
    tv.cd_entries = e.cast_mut().cast();
    tv.ncd_entries = ne;
    tv.cd_cov = c.cast_mut().cast();
    tv.ncd_cov = nc;
    tv.cd_cov_complete = comp;
    let _ = cd_op(
        2,
        &mut CSiftF2PgIo {
            a: 1,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn cd_par_cdview_read(
    tv_p: *const c_void,
    e: *mut *const CSiftColDeltaDirEntry,
    ne: *mut c_int,
    c: *mut *const CSiftCdCoverage,
    nc: *mut u32,
    comp: *mut bool,
) {
    let tv = unsafe { &*tv_p.cast::<CSiftPartTailView>() };
    unsafe {
        *e = tv.cd_entries.cast();
        *ne = tv.ncd_entries;
        *c = tv.cd_cov.cast();
        *nc = tv.ncd_cov;
        *comp = tv.cd_cov_complete;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cd_cov_format_page_gen(
    rel: *mut c_void,
    blk: u32,
    gen_id: u64,
    pid: u32,
    next: u32,
    pb: u32,
    pfx: u32,
    f: *const CSiftColDeltaDirEntry,
    nf: c_int,
    c: *const CSiftCdCoverage,
    nc: u32,
    lo: CFullTransactionId,
    hi: CFullTransactionId,
) {
    unsafe {
        crate::r3_tbl2_ffi::tbl_pg_void(rel, || {
            let mut xlog = [0u8; 96];
            let p =
                crate::r3_tbl2_ffi::pg_leaf::cd_disk::xlog_start_new_dir_page(rel, blk, &mut xlog)?;
            sift_cddir_cov_page_init(p, gen_id, pid, next, pb);
            *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 6).cast::<u16>() |= 1;
            *p.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 28).cast::<u32>() = pfx;
            sift_cddir_cov_page_append(p, f, nf, c, nc, pb, lo, hi);
            cd_op(
                7,
                &mut CSiftF2PgIo {
                    a: 1,
                    p1: xlog.as_mut_ptr().cast(),
                    ..Default::default()
                },
            )
        });
    }
}

/* ---- Patch widening ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_patch_widen(p_p: *mut CSiftColDeltaPatch, scale: u8) {
    let p = unsafe { &mut *p_p };
    let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
    if u32::from((p.flags & SIFT_CDCOL_KIND_MASK) >> 1) != SIFT_CELL_INT {
        return;
    }
    if !isnull {
        let mut io = CSiftF2PgIo {
            a: 2,
            i0: p.val_raw as i64,
            b: u32::from(scale),
            ..Default::default()
        };
        let _ = cd_op(4, &mut io);
        p.val_raw = io.cp1 as usize as u64;
        p.vlen = io.c as u16;
    }
    p.flags = (p.flags & !SIFT_CDCOL_KIND_MASK) | ((SIFT_CELL_STR as u8) << 1);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_patch_widened(
    gb_p: *const CSiftF2GranuleBuf,
    attnum: i16,
    scale: u8,
    isnull: *mut bool,
    s: *mut *const c_char,
    slen: *mut u32,
) {
    let gb = unsafe { &*gb_p };
    let mut it: CSiftColDeltaPatchIter = unsafe { zeroed() };
    let arg = if !gb.patch.is_null() {
        gb.patch_arg.cast()
    } else {
        ptr::null()
    };
    unsafe { sift_col_delta_patches_of(&mut it, arg, attnum) };
    let mut eb = SiftErrBuf::zeroed();
    loop {
        let at = unsafe { patch_iter_next(&mut it) };
        if at.is_null() {
            break;
        }
        let mut p = unsafe { *at };
        let r = usize::from(p.row_ordinal);
        unsafe { sift_col_delta_patch_widen(&mut p, scale) };
        let isn = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        unsafe {
            *isnull.add(r) = isn;
            if isn {
                *s.add(r) = ptr::null();
                *slen.add(r) = 0;
            } else {
                let copy = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    usize::from(p.vlen),
                    1,
                    false,
                    &mut eb,
                );
                if !copy.is_null() {
                    ptr::copy_nonoverlapping(
                        p.val_raw as *const u8,
                        copy.cast::<u8>(),
                        usize::from(p.vlen),
                    );
                }
                *s.add(r) = copy.cast();
                *slen.add(r) = u32::from(p.vlen);
            }
        }
    }
}

/* ---- EPQ / Watch / WalkRev / FoldIdx / Foreign hooks (`cd_api_ext.rs`) ---- */

pub(crate) fn cd_epq_arm_xact() {
    let _ = cd_op(
        8,
        &mut CSiftF2PgIo {
            a: 6,
            ..Default::default()
        },
    );
}

pub(crate) unsafe fn cd_snap_mvcc_cid(snap: *mut c_void, out_cid: *mut u32) -> bool {
    if snap.is_null() {
        return false;
    }
    let (mut ty, mut cid) = (0i32, 0u32);
    unsafe {
        sift_f2_pg_snap_info(
            snap,
            &mut ty,
            &mut cid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if ty != SNAPSHOT_MVCC {
        return false;
    }
    unsafe { *out_cid = cid };
    true
}

pub(crate) unsafe fn cd_rel_loc(rel: *mut c_void) -> RelFileLocator {
    crate::r3_tbl2_ffi::pg_leaf::rel_locator(rel)
}

pub(crate) unsafe fn cd_entry_watch_fields(
    e_p: *const c_void,
    pid: *mut u64,
    mblk: *mut u32,
    mgen: *mut u64,
    tblk: *mut u32,
) {
    let e = unsafe { &*e_p.cast::<CSiftPartitionEntry>() };
    unsafe {
        *pid = e.part_id;
        *mblk = e.manifest_blk;
        *mgen = e.manifest_gen;
        *tblk = crate::f2d_storage_ffi::f2_tail_ffi::prims::partentry_disk_tail_blk(e);
    }
}

pub(crate) unsafe extern "C" fn cd_watch_read_page_try(
    r: *const CSiftColDeltaPageReader,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { cd_trail_read_blk_try(r, blk, dst, why_out, err) }
}

pub(crate) unsafe extern "C" fn cd_watch_visit_try(
    fn_p: *mut c_void,
    arg: *mut c_void,
    blk: u32,
    pg: *const c_char,
    from_used: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_cb_bool_try(
            2,
            fn_p,
            arg,
            pg.cast(),
            blk,
            from_used,
            ok_out,
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn cd_walk_rev_read_try(
    r: *const CSiftColDeltaPageReader,
    is_dir: bool,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rd = unsafe { &*r };
    let f = if is_dir { rd.read_dir } else { rd.read };
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_cb_read_try(
            f as *mut c_void,
            rd.ctx,
            blk,
            dst,
            why_out,
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn cd_walk_rev_visit_try(
    fn_p: *mut c_void,
    arg: *mut c_void,
    pg: *const c_char,
    depth: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(
            3,
            &mut CSiftF2PgIo {
                a: 3,
                p1: fn_p,
                p2: arg,
                cp0: pg.cast(),
                i0: i64::from(depth),
                ..Default::default()
            },
            err,
        )
    }
}

pub(crate) fn cd_fold_idx_alloc_cx() -> *mut c_void {
    let mut cx: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        sift_f2s3_chk_mcxt_create_try(c"sift column delta fold window".as_ptr(), &mut cx, &mut eb)
    };
    cx
}

pub(crate) unsafe fn cd_own(p: *mut c_void, drop_fn: unsafe extern "C" fn(*mut c_void)) {
    let cur = unsafe { sift_r3_mcxt_current() };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        crate::r3_aex_ffi::sift_host_mcxt_register_cb(cur.cast::<HostMemCtx>(), drop_fn, p, &mut eb)
    };
}

pub(crate) unsafe fn cd_mcxt_reset(cx: *mut c_void) {
    unsafe { pg_mcxt_reset(cx) };
}

pub(crate) unsafe fn cd_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { sift_r3_mcxt_switch(cx) }
}

pub(crate) unsafe extern "C" fn cd_fold_page_read_try(
    fn_p: *mut c_void,
    ctx: *mut c_void,
    i: c_int,
    fs: *mut u32,
    nr: *mut u32,
    pg_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        a: 4,
        p1: fn_p,
        p2: ctx,
        i0: i64::from(i),
        ..Default::default()
    };
    let st = unsafe { crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_cd_op_try(3, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *fs = io.b;
            *nr = io.c;
            *pg_out = io.cp1.cast();
        }
    }
    st
}

pub(crate) unsafe extern "C" fn cd_fold_collect_rec_try(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const sift_f2_manifest::col_delta::SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { sift_col_delta_collect_record(c, rec, h.cast()) };
        Ok(())
    })
}

pub(crate) unsafe fn cd_foreign_env(
    rel: *mut c_void,
    loc: *mut RelFileLocator,
    prim: *mut bool,
    xmin: *mut u32,
    tick: *mut u64,
) {
    if !FOREIGN_REGISTERED.get() {
        unsafe { sift_cache_register(&FOREIGN_CACHE_KIND.0) };
        FOREIGN_REGISTERED.set(true);
    }
    let mut rfl = 0u8;
    if !rel.is_null() {
        let mut rloc = CRelFileLocator::default();
        unsafe { sift_f2_pg_rel_info(rel, &mut rloc, ptr::null_mut(), ptr::null_mut(), &mut rfl) };
        unsafe {
            *loc = RelFileLocator {
                spc_oid: rloc.spc_oid,
                db_oid: rloc.db_oid,
                rel_number: rloc.rel_number,
            };
        }
    }
    let mut env = CSiftF2PgIo::default();
    let _ = cd_op(1, &mut env);
    unsafe {
        *prim = (rfl & (1 << 1)) == 0;
        *xmin = env.i0 as u32;
        *tick = sift_cache_tick();
    }
}

pub(crate) unsafe fn cd_foreign_finish_commit(changed: bool, tick: *mut u64) {
    unsafe { *tick = sift_cache_tick() };
    if changed {
        unsafe { sift_cache_commit() };
    }
}

pub(crate) unsafe fn cd_foreign_visit_hooks(_pg: *const c_char, _from: u32, _gen: u64, _g: u32) {
    crate::r3_tbl2_ffi::pg_leaf::cache::bump_chain_cache_pages();
    unsafe { sift_f2_pg_point(c"sift-col-delta-foreign-visit".as_ptr()) };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
}

pub(crate) unsafe fn cd_corrupt_chain(rel: *mut c_void, part_id: u64) -> ! {
    cd_corrupt_raise(
        rel,
        &format!("the column delta chain of partition {part_id} cannot be read."),
    )
}

pub(crate) unsafe fn cd_corrupt_why(rel: *mut c_void, why: *const c_char, part_id: u64) -> ! {
    let ws = unsafe { core::ffi::CStr::from_ptr(why).to_string_lossy() };
    cd_corrupt_raise(rel, &format!("{ws} (partition {part_id})."))
}

pub(crate) extern "C" fn cd_xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

pub(crate) unsafe fn cd_foreign_emit_one(
    t: *const CSiftColDeltaTarget,
    ops: *const c_void,
    w: *mut c_void,
    h: *const ForeignEntryHdr,
) -> bool {
    let hdr = unsafe { &*h.cast::<CSiftColDeltaEntryHdr>() };
    let tgt = unsafe { &*t };
    let wr = unsafe { &mut *w.cast::<CSiftColDeltaWriters>() };
    let op = unsafe { &*ops.cast::<CSiftColDeltaOps>() };
    cd_rec_is_of_row(hdr, tgt) && unsafe { cd_writers_add(wr, hdr, op) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_foreign_writers(
    rel: *mut c_void,
    entry: *const c_void,
    anchor: *const CSiftColDeltaAnchor,
    t: *const CSiftColDeltaTarget,
    ops: *const CSiftColDeltaOps,
    appends: u64,
) -> CSiftColDeltaWriters {
    let mut w = CSiftColDeltaWriters::default();
    unsafe {
        sift_tbl_cd_foreign_writers_into(
            rel,
            entry,
            anchor,
            t,
            ops.cast(),
            appends,
            ptr::from_mut(&mut w).cast(),
        );
    }
    w
}

#[repr(C)]
struct CSiftCompactFold {
    open: *const c_void,
    folded_leaves: *const c_void,
    folded_watermark: *const c_void,
    folded_part_digest: *const c_void,
    folded_granule_state: *const c_void,
    folds_part: *const c_void,
    folds_granule: *const c_void,
    apply: *const c_void,
    row_tids: *const c_void,
    prepare: *const c_void,
    commit: *const c_void,
    finish: *const c_void,
}
unsafe impl Sync for CSiftCompactFold {}

unsafe extern "C" {
    static mut sift_compact_fold: *const c_void;
}

static COL_DELTA_FOLD: CSiftCompactFold = CSiftCompactFold {
    open: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_open as *const c_void,
    folded_leaves: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_leaves as *const c_void,
    folded_watermark: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_wm as *const c_void,
    folded_part_digest: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_part_dig as *const c_void,
    folded_granule_state: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_gran_state
        as *const c_void,
    folds_part: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_folds_part as *const c_void,
    folds_granule: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_folds_gran as *const c_void,
    apply: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_apply as *const c_void,
    row_tids: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_row_tids as *const c_void,
    prepare: crate::r3_tbl2_ffi::cd_gc_orch::sift_tbl_cd_fo_prepare as *const c_void,
    commit: crate::r3_tbl2_ffi::cd_gc_orch::sift_tbl_cd_fo_commit as *const c_void,
    finish: crate::r3_tbl2_ffi::cd_fold_orch::sift_tbl_cd_fo_finish as *const c_void,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_install() {
    unsafe { sift_compact_fold = ptr::from_ref(&COL_DELTA_FOLD).cast() };
}
