use super::*;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cds_map_key_now_try(
    rel: *mut c_void,
    vis_p: *mut c_void,
    e_p: *const c_void,
    pin_p: *const c_void,
    tv_p: *const c_void,
    k_p: *mut CScanMapKey,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let v = unsafe { &*vis_p.cast::<CSiftTblVis>() };
        let mut snap_ty = 0i32;
        let (mut curcid, mut xmin, mut xmax) = (0u32, 0u32, 0u32);
        unsafe {
            sift_f2_pg_snap_info(
                v.snap,
                &mut snap_ty,
                &mut curcid,
                &mut xmin,
                &mut xmax,
                ptr::null_mut(),
            )
        };
        let latest = snap_ty == SNAPSHOT_ANY;
        let snap_xcc = {
            let mut sio = CSiftF2PgIo {
                a: 0,
                p1: v.snap,
                ..Default::default()
            };
            cd_op(8, &mut sio)?;
            sio.u0
        };
        if !latest && (snap_ty != SNAPSHOT_MVCC || snap_xcc == 0) {
            unsafe { *ok = false };
            return Ok(());
        }
        let e = unsafe { &*e_p.cast::<CSiftPartitionEntry>() };
        let pin = unsafe { &*pin_p.cast::<CSiftF2PartPin>() };
        let mut loc = CRelFileLocator::default();
        let mut rfl = 0u8;
        unsafe { sift_f2_pg_rel_info(rel, &mut loc, ptr::null_mut(), ptr::null_mut(), &mut rfl) };
        let rec = (rfl & (1 << 1)) != 0;
        let mut env = CSiftF2PgIo::default();
        cd_op(1, &mut env)?;
        let k = unsafe { &mut *k_p };
        *k = unsafe { zeroed() };
        k.part_id = e.part_id;
        k.part_gen = pin.part_gen;
        k.recovery = rec;
        k.manifest_gen = e.manifest_gen;
        k.manifest_blk = e.manifest_blk;
        k.tail_blk = partentry_disk_tail_blk(e);
        k.snap_xcc = if latest { env.u1 } else { snap_xcc };
        k.snap_xmin = xmin;
        k.snap_xmax = xmax;
        k.curcid = curcid;
        k.subxid = env.b;
        if !rec {
            k.appends = unsafe { sift_part_appends(&loc, e.part_id as u32) };
            if !latest && tv_p.is_null() {
                unsafe { *ok = true };
                return Ok(());
            }
        }
        let a: CSiftColDeltaAnchor = if !tv_p.is_null() {
            unsafe {
                core::ptr::read(
                    ptr::from_ref(&(*tv_p.cast::<CSiftPartTailView>()).col_delta).cast(),
                )
            }
        } else {
            let raw = unsafe { sift_manifest_read_col_delta(rel, e_p.cast()) };
            unsafe { core::ptr::read(ptr::from_ref(&raw).cast()) }
        };
        k.anchor_magic = a.magic;
        k.anchor_ver = a.version;
        k.anchor_npages = a.npages;
        k.anchor_head = a.delta_head_blkno;
        k.anchor_flags = a.flags;
        k.anchor_min_xid = a.min_xid;
        k.anchor_max_xid = a.max_xid;
        if rec
            && (tv_p.is_null()
                || unsafe { (*tv_p.cast::<CSiftPartTailView>()).cd_entries.is_null() })
        {
            if !cd_anchor_has_chain(&a) {
                unsafe { *ok = false };
                return Ok(());
            }
            let mut buf = 0i32;
            let mut pg = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_f2_pg_blk_read_try(
                    rel,
                    a.delta_head_blkno,
                    BUFFER_LOCK_SHARE,
                    &mut buf,
                    &mut pg,
                    eb,
                )
            })?;
            let tp = if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                SIFT_PT_COL_DELTA_DIR
            } else {
                SIFT_PT_COL_DELTA
            };
            let exp = cd_op(
                7,
                &mut CSiftF2PgIo {
                    a: 3,
                    p0: rel,
                    p1: pg.cast(),
                    b: a.delta_head_blkno,
                    c: (u32::from(tp) << 16) | (e.part_id as u32 & 0xFFFF),
                    u0: e.part_id,
                    u1: 0,
                    ..Default::default()
                },
            );
            if exp.is_ok() {
                unsafe {
                    sift_rs_decode_head_page_stamp(
                        pg.cast(),
                        &mut k.head_gen,
                        &mut k.head_lsn,
                        &mut k.head_used,
                        &mut k.head_crc,
                    );
                }
            }
            unsafe { sift_f2_pg_buf_unlock_release(buf) };
            exp?;
        }
        unsafe { *ok = true };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cds_load_map_try(
    rel: *mut c_void,
    cx: *mut c_void,
    vis: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    ver: u64,
    pg: u64,
    ng: u32,
    g: u32,
    whole: bool,
    point: bool,
    bloom: u64,
    mo: *mut *mut c_void,
    mb: *mut usize,
    set: *mut bool,
    fc: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut loaded: *mut c_void = ptr::null_mut();
        let mut settled = false;
        let hit = unsafe {
            sift_col_delta_mapcache_get(
                rel,
                e,
                tv,
                ver,
                pg,
                ng,
                if whole { u32::MAX } else { g },
                if point { g } else { u32::MAX },
                vis,
                bloom,
                &mut loaded,
                &mut settled,
            )
        };
        if hit {
            unsafe { *fc = true };
        } else {
            let pr = CSiftColDeltaPrune {
                part_gen: pg,
                by_granule: !whole,
                granule_lo: g,
                granule_hi: g,
                attnum_bloom: bloom,
            };
            let mcx = unsafe { sift_col_delta_part_map_context(cx.cast()) };
            let old = unsafe { sift_r3_mcxt_switch(mcx.cast()) };
            loaded = unsafe {
                sift_col_delta_load_map_pruned(rel, e, tv, &pr, ng, vis, ver, &mut settled)
            };
            unsafe { sift_r3_mcxt_switch(old) };
            loaded = unsafe { sift_col_delta_part_map_share(mcx, loaded.cast()) }.cast();
            unsafe { *fc = false };
        }
        let bytes = if !loaded.is_null() {
            let mut n_g = 0u32;
            let mut nb = 0usize;
            unsafe { crate::r3_tbl2_ffi::pg_leaf::cd_maint::cd_pm_info(loaded, &mut n_g, &mut nb) };
            nb
        } else {
            0
        };
        unsafe {
            *mo = loaded;
            *mb = bytes;
            *set = settled;
        }
        Ok(())
    })
}

pub(crate) unsafe fn cds_gran_changes(m: *mut c_void, g: u32) -> *const c_void {
    let mut io = CSiftF2PgIo {
        a: 8,
        p1: m,
        b: g,
        ..Default::default()
    };
    let _ = cd_op(3, &mut io);
    io.cp1
}

pub(crate) unsafe fn cds_view_tail(
    v: *const c_void,
    e: *const c_void,
    ver: *mut u64,
) -> *const c_void {
    unsafe {
        *ver = if !v.is_null() {
            (*v.cast::<CSiftPlanSnapshot>()).manifest_version
        } else {
            0
        };
        sift_col_delta_view_tail(v.cast(), e.cast()).cast()
    }
}

pub(crate) unsafe fn cds_gb_pin_gran(gb_p: *const c_void, pin: *mut *const c_void, g: *mut u32) {
    let gb = unsafe { &*gb_p.cast::<CSiftF2GranuleBuf>() };
    unsafe {
        *pin = gb.pin.cast();
        *g = gb.granule_id;
    }
}

unsafe extern "C" fn patch_decoded_rs(gb_p: *mut c_void, phys: c_int) {
    let gb = unsafe { &mut *gb_p.cast::<CSiftF2GranuleBuf>() };
    let store = unsafe { &*(*gb_p.cast::<u8>().add(24).cast::<*const CSiftF2Store>()) };
    let map = unsafe { (*gb.pin).col_map };
    let leaf: c_int = if map.is_null() {
        phys
    } else {
        let p_ncols = unsafe { *map.cast::<u8>().add(4).cast::<c_int>() };
        if phys < p_ncols {
            let lop = unsafe { *map.cast::<u8>().add(8).cast::<*const i16>() };
            c_int::from(unsafe { *lop.add(phys as usize) })
        } else {
            -1
        }
    };
    if leaf < 0 {
        return;
    }
    let lfu = leaf as usize;
    if !map.is_null() {
        let pk = unsafe { *map.cast::<u8>().add(40).cast::<*const u8>() };
        if c_int::from(unsafe { *pk.add(lfu) }) != unsafe { *store.kinds.add(lfu) } {
            return;
        }
    }
    let phu = phys as usize;
    let gb_cx = unsafe { *gb_p.cast::<u8>().add(16).cast::<*mut c_void>() };
    let mut cells = CSiftColDeltaCells {
        kind: unsafe { *store.kinds.add(lfu) },
        i: unsafe { *gb.col_i.add(phu) },
        f: unsafe { *gb.col_f.add(phu) },
        s: unsafe { *gb.col_s.add(phu) },
        isnull: unsafe { *gb.col_isnull.add(phu) },
        tagp: unsafe { gb.col_tag.add(phu) },
        nrows: u32::from(gb.nrows),
        cx: gb_cx,
    };
    unsafe {
        sift_col_delta_apply_cells(
            ptr::from_mut(&mut cells).cast(),
            gb.patch_arg.cast(),
            *store.leaf_attno.add(lfu),
        );
    }
}

pub(crate) unsafe fn cds_attach_gb_try(
    gb_p: *mut c_void,
    pm: *mut c_void,
    gm: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let gb = unsafe { &mut *gb_p.cast::<CSiftF2GranuleBuf>() };
        let gb_cx = unsafe { *gb_p.cast::<u8>().add(16).cast::<*mut HostMemCtx>() };
        unsafe { sift_col_delta_part_map_hold_in(gb_cx, pm.cast()) };
        gb.patch_arg = gm.cast_mut();
        gb.patch = patch_decoded_rs as *mut c_void;
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cds_point_read_try(
    rel: *mut c_void,
    vis_p: *mut c_void,
    tail_p: *mut c_void,
    entry_p: *const c_void,
    gb_p: *const c_void,
    ver: u64,
    ds: *mut c_void,
    mo: *mut *const c_void,
    cur: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe {
            *mo = ptr::null();
            *cur = true;
        }
        let gb = unsafe { &*gb_p.cast::<CSiftF2GranuleBuf>() };
        if gb.pin.is_null() || unsafe { (*gb.pin).part_gen } == 0 {
            return Ok(());
        }
        let pgen = unsafe { (*gb.pin).part_gen };
        unsafe { sift_f2_pg_gate(SIFT_F2_GATE_CD_FETCH) };
        let guard = StructReadGuard::begin(rel)?;
        let mut now = unsafe { *entry_p.cast::<CSiftPartitionEntry>() };
        let v = unsafe { &*vis_p.cast::<CSiftTblVis>() };
        let mut snap_ty = 0i32;
        unsafe {
            sift_f2_pg_snap_info(
                v.snap,
                &mut snap_ty,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let mut meta = SiftColMetaPageData::default();
        let cacheable = if ver != 0 && snap_ty == SNAPSHOT_MVCC && !v.serializable {
            host_try(|eb| unsafe { sift_f2_pg_col_meta_read_try(rel, &mut meta, eb) })?;
            meta.manifest_version == ver
        } else {
            false
        };
        let mut loc = CRelFileLocator::default();
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                &mut loc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        let app = if cacheable {
            unsafe { sift_part_appends(&loc, now.part_id as u32) }
        } else {
            0
        };
        let tail = unsafe { &mut *tail_p.cast::<CPointTailHolder>() };
        let mut tv: CSiftPartTailView = unsafe { zeroed() };
        let c;
        if sift_rs_point_tail_cache_hit(
            cacheable,
            tail.ver,
            tail.gen_id,
            tail.part_id,
            tail.appends,
            tail.view.tail_blk,
            ver,
            now.manifest_gen,
            now.part_id,
            app,
            partentry_disk_tail_blk(&now),
        ) {
            tv = tail.view;
            c = true;
        } else {
            c = unsafe {
                sift_part_tail_read_chain_at(
                    guard.as_ref(),
                    ptr::from_mut(&mut now).cast(),
                    ver,
                    pgen,
                    ptr::from_mut(&mut tv).cast(),
                )
            };
            if c && cacheable {
                *tail = CPointTailHolder {
                    ver,
                    gen_id: now.manifest_gen,
                    part_id: now.part_id,
                    appends: app,
                    view: tv,
                };
            }
        }
        if c {
            host_try(|eb| unsafe {
                sift_rs_col_delta_scan_granule_tv(
                    ds.cast::<SiftColDeltaScanRs>(),
                    ptr::from_ref(&now).cast(),
                    gb.pin.cast(),
                    gb.granule_id,
                    ptr::from_ref(&tv).cast(),
                    0,
                    mo,
                    eb,
                )
            })?;
        }
        unsafe { *cur = c };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_writers_of(
    rel: *mut c_void,
    loc_p: *const CSiftF2Loc,
    tid: u64,
    ops: *const CSiftColDeltaOps,
) -> CSiftColDeltaWriters {
    let mut w = CSiftColDeltaWriters::default();
    let loc = unsafe { &*loc_p };
    let mut e = loc.entry;
    let gb_p = loc.gb.cast::<CSiftF2GranuleBuf>();
    if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
        || gb_p.is_null()
        || unsafe { (*gb_p).pin.is_null() || (*(*gb_p).pin).part_gen == 0 }
    {
        return w;
    }
    let t = CSiftColDeltaTarget {
        part_gen: unsafe { (*(*gb_p).pin).part_gen },
        granule_id: unsafe { (*gb_p).granule_id },
        row_ordinal: loc.row,
        tid,
    };
    unsafe {
        crate::r3_tbl2_ffi::tbl_pg_val(rel, || {
            let guard = StructReadGuard::begin(rel)?;
            let mut rloc = CRelFileLocator::default();
            sift_f2_pg_rel_info(
                rel,
                &mut rloc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let app = sift_part_appends(&rloc, e.part_id as u32);
            let mut tv: CSiftPartTailView = zeroed();
            if loc.captured_version != 0 {
                part_tail_read_captured_inner(
                    rel,
                    &*ptr::from_ref(&e).cast::<sift_f2_manifest::wire::SiftPartitionEntry>(),
                    loc.captured_version,
                    &mut *ptr::from_mut(&mut tv).cast(),
                )?;
            } else if !sift_part_tail_read_chain_at(
                guard.as_ref(),
                ptr::from_mut(&mut e).cast(),
                0,
                t.part_gen,
                ptr::from_mut(&mut tv).cast(),
            ) {
                tv.has_col_delta = false;
            }
            if tv.has_col_delta {
                let mut fits = false;
                host_try(|eb| {
                    sift_rs_col_delta_log_fits(
                        rel,
                        ptr::from_ref(&e).cast(),
                        ptr::from_ref(&tv.col_delta).cast(),
                        &mut fits,
                        eb,
                    )
                })?;
                if !fits {
                    sift_f2_pg_gate(SIFT_F2_GATE_CD_WRITERS);
                    w = sift_col_delta_foreign_writers(
                        rel,
                        ptr::from_ref(&e).cast(),
                        ptr::from_ref(&tv.col_delta).cast(),
                        &t,
                        ops,
                        app,
                    );
                } else {
                    let mut lg: *const c_void = ptr::null();
                    host_try(|eb| {
                        sift_rs_col_delta_log(
                            rel,
                            ptr::from_ref(&e).cast(),
                            ptr::from_ref(&tv).cast(),
                            app,
                            &mut lg,
                            eb,
                        )
                    })?;
                    let mut i = sift_col_delta_log_newest(lg, t.tid);
                    while i >= 0 {
                        let h = &*sift_col_delta_log_hdr(lg, i);
                        if cd_rec_is_of_row(h, &t) && cd_writers_add(&mut w, h, &*ops) {
                            break;
                        }
                        i = sift_col_delta_log_prev(lg, i);
                    }
                }
            }
            Ok(w)
        })
    }
}

#[repr(C)]
struct CScopeDecl {
    spec: *const c_void,
    member_leaf: c_int,
    time_leaf: c_int,
}

use crate::f2b_scope_ffi::cfg_maps_ffi::sift_f2s_kept;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_protected_attrs(
    rel: *mut c_void,
    store_p: *const c_void,
) -> *mut c_void {
    let s = unsafe { &*store_p.cast::<CSiftF2Store>() };
    let mut atts: Vec<i16> = Vec::new();
    let has_connect = !s.opts.connect.is_null() && unsafe { *s.opts.connect } != 0;
    if has_connect {
        for l in 0..s.ncols.max(0) as usize {
            atts.push(unsafe { *s.leaf_attno.add(l) });
        }
    } else {
        for i in 0..s.nscopes.max(0) as usize {
            let d = unsafe { &*s.scopes.cast::<CScopeDecl>().add(i) };
            atts.push(unsafe { *s.leaf_attno.add(d.member_leaf as usize) });
            if d.time_leaf >= 0 {
                atts.push(unsafe { *s.leaf_attno.add(d.time_leaf as usize) });
            }
            for l in 0..s.ncols.max(0) {
                if unsafe { sift_f2s_kept(store_p, d.spec, l) } {
                    atts.push(unsafe { *s.leaf_attno.add(l as usize) });
                }
            }
        }
    }
    for k in 0..s.nkey.max(0) as usize {
        atts.push(unsafe { *s.leaf_attno.add(usize::from(s.key_cols[k])) });
    }
    for l in 0..s.ncols.max(0) {
        let a = unsafe { *s.leaf_attno.add(l as usize) };
        if unsafe { *s.att_first.add(a as usize) } != l {
            atts.push(a);
        }
    }
    let mut io = CSiftF2PgIo {
        p0: rel,
        cp0: store_p,
        cp1: atts.as_ptr().cast(),
        a: atts.len() as u32,
        b0: !has_connect,
        ..Default::default()
    };
    let _ = cd_op(5, &mut io);
    io.p1
}

struct ChainOutRs {
    d: DiskChainRs,
    w: Option<CSiftColDeltaWriter>,
    anchor: *mut CSiftColDeltaAnchor,
    next: CFullTransactionId,
    carry: *mut c_void,
}

pub(crate) unsafe fn cd_chain_out_alloc(
    r: *mut c_void,
    e: *const c_void,
    a: *mut CSiftColDeltaAnchor,
    _em: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    cs: *mut *mut *mut c_void,
) -> *mut c_void {
    let boxed = Box::new(ChainOutRs {
        d: DiskChainRs::new(r, e.cast(), a),
        w: None,
        anchor: a,
        next: CFullTransactionId { value: 0 },
        carry: ptr::null_mut(),
    });
    let raw = Box::into_raw(boxed);
    unsafe {
        (*raw).w = Some(sift_col_delta_disk_writer(
            ptr::from_mut(&mut (*raw).d).cast(),
        ));
        *a = cd_anchor_none();
        *cs = ptr::from_mut(&mut (*raw).carry);
    }
    raw.cast()
}

pub(crate) unsafe fn cd_chain_out_append_page(o_p: *mut c_void, p: *mut CSiftColDeltaBatch) {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    let w = o.w.as_ref().unwrap();
    unsafe {
        sift_col_delta_chain_append(
            ptr::from_ref(w).cast(),
            o.anchor.cast(),
            p.cast(),
            o.next.value,
            u32::MAX,
        )
    };
}

pub(crate) unsafe fn cd_chain_out_prep_feed(
    o_p: *mut c_void,
    np: c_int,
    next: CFullTransactionId,
) -> *mut c_void {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    if np > 0 {
        o.d.gen_next = unsafe { sift_manifest_new_gen(o.d.rel, np as u32) };
        o.d.gen_left = np as u32;
    }
    o.next = next;
    o.carry
}

pub(crate) unsafe fn cd_chain_out_take_carry(o_p: *mut c_void) -> *mut c_void {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    let c = o.carry;
    o.carry = ptr::null_mut();
    c
}

pub(crate) unsafe fn cd_chain_out_disk_ptr(o_p: *mut c_void) -> *mut c_void {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    ptr::from_mut(&mut o.d).cast()
}

pub(crate) unsafe fn cd_chain_out_drop(o_p: *mut c_void) {
    if !o_p.is_null() {
        unsafe { drop(Box::from_raw(o_p.cast::<ChainOutRs>())) };
    }
}

pub(crate) unsafe fn cd_entry_zero(out: *mut c_void) {
    unsafe { ptr::write_bytes(out.cast::<u8>(), 0, size_of::<CSiftPartitionEntry>()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fresh_entry(
    r: *mut c_void,
    pid: u64,
    klo: *const u8,
) -> CSiftPartitionEntry {
    let mut e: CSiftPartitionEntry = unsafe { zeroed() };
    unsafe { sift_tbl_cd_fresh_entry_into(r, pid, klo, ptr::from_mut(&mut e).cast()) };
    e
}

pub(crate) unsafe fn cd_latest_of_into(
    r: *mut c_void,
    l: *const c_void,
    t: u64,
    out: *mut CSiftColDeltaLast,
) {
    let mut o_uninit = core::mem::MaybeUninit::<CSiftColDeltaOps>::uninit();
    unsafe {
        sift_col_delta_ops_init(o_uninit.as_mut_ptr(), ptr::null_mut());
        let o = o_uninit.assume_init();
        *out = sift_col_delta_writers_of(r, l.cast(), t, &o).newest;
    }
}

pub(crate) unsafe fn cd_modify_verdict_into(
    r: *mut c_void,
    _l: *const c_void,
    t: u64,
    c: u32,
    s: *mut c_void,
    last: *const CSiftColDeltaLast,
    out_p: *mut c_void,
) {
    let out = unsafe { &mut *out_p.cast::<CSiftColDeltaVerdict>() };
    if !unsafe { (*last).found } {
        *out = CSiftColDeltaVerdict::default();
        return;
    }
    let mut v: CSiftTblVis = unsafe { zeroed() };
    let mut o_uninit = core::mem::MaybeUninit::<CSiftColDeltaOps>::uninit();
    let mut rloc = CRelFileLocator::default();
    unsafe {
        sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut v).cast(), r, s);
        sift_col_delta_ops_init(o_uninit.as_mut_ptr(), ptr::from_mut(&mut v).cast());
        let o = o_uninit.assume_init();
        sift_f2_pg_rel_info(
            r,
            &mut rloc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let j = sift_col_delta_judge(
            ptr::from_ref(&rloc).cast(),
            t,
            c,
            last.cast(),
            ptr::from_ref(&o).cast(),
        );
        *out = core::ptr::read(ptr::from_ref(&j).cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_modify_verdict(
    r: *mut c_void,
    l: *const CSiftF2Loc,
    t: u64,
    c: u32,
    s: *mut c_void,
) -> CSiftColDeltaVerdict {
    let mut out = CSiftColDeltaVerdict::default();
    unsafe {
        sift_tbl_cd_modify_verdict_into(r, l.cast(), t, c, s, ptr::from_mut(&mut out).cast())
    };
    out
}
