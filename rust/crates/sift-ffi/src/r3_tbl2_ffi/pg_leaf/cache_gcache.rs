use super::*;

pub(crate) unsafe fn cc_cd_create_try(
    rel: *mut c_void,
    entry: *const c_void,
    tv: *const c_void,
    cx_out: *mut *mut c_void,
    log_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe {
            sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG);
            sift_f2_pg_point(c"sift-col-delta-log-load".as_ptr());
        }
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), &mut cx, eb)
        })?;
        let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
        let t = unsafe { &*tv.cast::<CSiftPartTailView>() };
        let a: CSiftColDeltaAnchor = unsafe { core::ptr::read(ptr::from_ref(&t.col_delta).cast()) };
        let raw = Box::into_raw(Box::new(ColDeltaLogRs {
            watch: unsafe { zeroed() },
            n: 0,
            ix_rs: ptr::null_mut(),
            headers: Vec::new(),
            err: None,
        }));
        let mut dr = CSiftColDeltaDiskReader {
            rel,
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = unsafe { sift_col_delta_disk_reader(&mut dr) };
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let mut r: CSiftColDeltaWatchRead = unsafe { zeroed() };
        let mut ok = false;
        let run_res = host_try(|eb| unsafe {
            sift_rs_watch_read_run(
                e.manifest_blk,
                e.manifest_gen,
                partentry_disk_tail_blk(e),
                ptr::from_ref(&a).cast(),
                t.cd_entries.cast(),
                &(*raw).watch,
                ptr::null(),
                ptr::from_ref(&reader).cast(),
                sift_pg_cd_watch_read_page_try,
                sift_pg_cd_watch_visit_try,
                cc_cd_idx_pg_cb as *mut c_void,
                raw.cast(),
                &mut r,
                &mut ok,
                eb,
            )
        });
        unsafe { sift_r3_mcxt_switch(old) };
        if let Some(err_cb) = unsafe { (*raw).err.take() } {
            unsafe {
                drop(Box::from_raw(raw));
                pg_mcxt_delete(cx);
            }
            return Err(err_cb);
        }
        if let Err(err_run) = run_res {
            unsafe {
                drop(Box::from_raw(raw));
                pg_mcxt_delete(cx);
            }
            return Err(err_run);
        }
        if !ok {
            unsafe {
                drop(Box::from_raw(raw));
                pg_mcxt_delete(cx);
            }
            let msg = std::ffi::CString::new(format!(
                "the column delta chain of partition {} cannot be read.",
                e.part_id
            ))
            .unwrap_or_default();
            cd_op(
                2,
                &mut CSiftF2PgIo {
                    p0: rel,
                    a: 6,
                    b: 0,
                    cp0: msg.as_ptr().cast(),
                    ..Default::default()
                },
            )?;
        }
        unsafe {
            sift_rs_col_delta_watch_set(&mut (*raw).watch, c_int::from(a.npages), &r);
            sift_col_delta_watch_release(&mut r);
        }
        let raw =
            match crate::r3_tbl2_ffi::pg_leaf::register_mcxt_drop_box(cx, drop_cd_log_cb, unsafe {
                Box::from_raw(raw)
            }) {
                Ok(p) => p,
                Err(e) => {
                    unsafe { pg_mcxt_delete(cx) };
                    return Err(e);
                }
            };
        unsafe {
            *cx_out = cx;
            *log_out = raw.cast();
        }
        Ok(())
    })
}

unsafe extern "C" fn cc_cnt_rows_cb(arg: *mut c_void, page: *const c_char, _d: c_int) {
    let mut b = CSiftColDeltaBatch::default();
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        if sift_rs_col_delta_page_summary(page.cast(), ptr::from_mut(&mut b).cast(), &mut eb)
            == SiftStatus::Ok
        {
            *arg.cast::<u64>() += u64::from(b.nentries);
        }
    }
}

pub(crate) unsafe fn cc_cd_fits_read_try(
    rel: *mut c_void,
    entry: *const c_void,
    a_p: *const CSiftColDeltaAnchor,
    rows_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*entry.cast::<CSiftPartitionEntry>() };
        let a = unsafe { &*a_p };
        unsafe {
            *ok_out = false;
            *rows_out = 0;
        }
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            let mut d = CSiftColDeltaDiskReader {
                rel,
                part_id: e.part_id as u32,
                snap_manifest_ver: 0,
                head_mask: ptr::null_mut(),
            };
            let r = unsafe { sift_col_delta_disk_reader(&mut d) };
            let mut rows = 0u64;
            let mut why: *const c_char = ptr::null();
            host_try(|eb| unsafe {
                sift_rs_walk_reverse_run(
                    a_p.cast(),
                    ptr::from_ref(&r).cast(),
                    sift_pg_cd_walk_rev_read_try,
                    sift_pg_cd_walk_rev_visit_try,
                    cc_cnt_rows_cb as *mut c_void,
                    ptr::from_mut(&mut rows).cast(),
                    &mut why,
                    eb,
                )
            })?;
            if why.is_null() {
                unsafe {
                    *rows_out = rows;
                    *ok_out = true;
                }
            }
        } else {
            let mut ent: *mut CSiftColDeltaDirEntry = ptr::null_mut();
            let mut db: *mut u32 = ptr::null_mut();
            let mut nd: c_int = 0;
            let why = unsafe {
                sift_col_delta_safe_cddir_entries(
                    rel, e.part_id, 0, a_p, &mut ent, &mut db, &mut nd,
                )
            };
            if why.is_null() {
                let mut rows = 0u64;
                for i in 0..usize::from(a.npages) {
                    rows += u64::from(unsafe { (*ent.add(i)).nrecs });
                }
                if !ent.is_null() {
                    unsafe { crate::f2d_storage_ffi::abi::pg_free(ent.cast()) };
                }
                if !db.is_null() {
                    unsafe { crate::f2d_storage_ffi::abi::pg_free(db.cast()) };
                }
                unsafe {
                    *rows_out = rows;
                    *ok_out = true;
                }
            }
        }
        Ok(())
    })
}

/* ---- GCache (Granule / Frame / Row-Pack) host hooks ---- */

pub(crate) unsafe fn gc_g_init() {
    let cx = unsafe { init_cache_kind(c"sift cache f2 table granules", &GC_G_KIND.0, true) };
    let mut s = CACHE_CX.get();
    s.gc_g_cx = cx;
    CACHE_CX.set(s);
}

pub(crate) unsafe fn gc_g_key(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    uc: *mut bool,
    rh: *mut u32,
    k: *mut GKey,
) {
    let (locator, part_gen, header_blk) = unsafe { pin_key_base(rel, pin, uc, rh) };
    let s = unsafe { &*store.cast::<CSiftF2Store>() };
    unsafe {
        *k = GKey {
            locator,
            part_gen,
            header_blk,
            granule_id: g,
            schema_hash: s.schema_hash,
        };
    }
}

#[repr(C)]
struct CDlistNode {
    prev: *mut CDlistNode,
    next: *mut CDlistNode,
}

#[repr(C)]
struct CSiftPinLru {
    eligible: CDlistNode,
    held: CDlistNode,
}

#[repr(C)]
struct CSiftLruHold {
    queue: *mut CSiftPinLru,
    node: CDlistNode,
    tick: u64,
    refs: u32,
    _pad: u32,
}

#[repr(C)]
struct CF2GcEntry {
    key: GKey,
    hold: CSiftLruHold,
}

struct SyncPinLru(core::cell::UnsafeCell<CSiftPinLru>);
unsafe impl Sync for SyncPinLru {}

static F2_GC_EVICTION: SyncPinLru = SyncPinLru(core::cell::UnsafeCell::new(CSiftPinLru {
    eligible: CDlistNode {
        prev: ptr::null_mut(),
        next: ptr::null_mut(),
    },
    held: CDlistNode {
        prev: ptr::null_mut(),
        next: ptr::null_mut(),
    },
}));

unsafe fn dlist_init_if_needed(head: *mut CDlistNode) {
    if unsafe { (*head).next.is_null() } {
        unsafe {
            (*head).prev = head;
            (*head).next = head;
        }
    }
}

unsafe fn dlist_push_tail(head: *mut CDlistNode, node: *mut CDlistNode) {
    unsafe {
        dlist_init_if_needed(head);
        let prev = (*head).prev;
        (*node).next = head;
        (*node).prev = prev;
        (*prev).next = node;
        (*head).prev = node;
    }
}

unsafe fn dlist_delete(node: *mut CDlistNode) {
    unsafe {
        (*(*node).prev).next = (*node).next;
        (*(*node).next).prev = (*node).prev;
    }
}

unsafe fn lru_first_entry() -> *mut CF2GcEntry {
    let head = unsafe { &raw mut (*F2_GC_EVICTION.0.get()).eligible };
    unsafe {
        if (*head).next.is_null() || (*head).next == head {
            return ptr::null_mut();
        }
        (*head)
            .next
            .cast::<u8>()
            .sub(
                core::mem::offset_of!(CF2GcEntry, hold) + core::mem::offset_of!(CSiftLruHold, node),
            )
            .cast()
    }
}

unsafe extern "C" fn f2_gc_idle_cb(ent: *mut c_void, idle: bool) {
    let e = unsafe { &*ent.cast::<CF2GcEntry>() };
    unsafe { crate::r3_tbl2_ffi::tbl_gcache::sift_rs_gc_granule_idle(&e.key, idle) };
}

unsafe extern "C" {
    fn sift_f2_gbuf_track_xact(gb: *mut c_void);
    fn sift_f2_gbuf_untrack_xact(gb: *mut c_void);
}

pub(crate) unsafe fn gc_g_victim(k: *mut GKey) -> bool {
    let e = unsafe { lru_first_entry() };
    if !e.is_null() {
        unsafe { *k = (*e).key };
        true
    } else {
        false
    }
}

pub(crate) unsafe fn gc_g_oldest_tick() -> u64 {
    let e = unsafe { lru_first_entry() };
    if e.is_null() {
        u64::MAX
    } else {
        unsafe { (*e).hold.tick }
    }
}

pub(crate) unsafe fn gc_g_drop_entry(e_raw: *mut c_void, gb: *mut c_void) {
    let e = unsafe { &mut *e_raw.cast::<CF2GcEntry>() };
    unsafe {
        dlist_delete(&raw mut e.hold.node);
        *gb.cast::<*mut c_void>() = ptr::null_mut();
        *gb.cast::<u8>().add(376).cast::<*mut c_void>() = ptr::null_mut();
        *gb.cast::<u8>().add(368).cast::<*mut c_void>() = ptr::null_mut();
        *gb.cast::<u8>().add(364).cast::<bool>() = false;
        sift_f2_gbuf_unref(gb);
        sift_host_free(e_raw);
        sift_mem_trim_if_free(256 * 1024);
    }
}

pub(crate) unsafe fn gc_g_bytes(gb_p: *const c_void) -> usize {
    let g = unsafe { &*gb_p.cast::<CSiftF2GranuleBuf>() };
    let cx = unsafe { *gb_p.cast::<u8>().add(16).cast::<*mut c_void>() };
    if !cx.is_null() {
        return unsafe { sift_f2_gbuf_bytes(gb_p) };
    }
    let data_len = unsafe { *g._gdesc_pad.as_ptr().add(32).cast::<u32>() } as usize;
    let ncols = unsafe { *gb_p.cast::<u8>().add(78).cast::<u16>() } as usize;
    let nrows = usize::from(g.nrows);
    let mut n = size_of::<CSiftF2GranuleBuf>()
        + data_len
        + if !g.tids.is_null() { nrows * 8 } else { 0 }
        + if !g.vers.is_null() { nrows * 8 } else { 0 };
    for c in 0..ncols {
        if unsafe { *g.col_decoded.add(c) } {
            let elem =
                if !unsafe { *g.col_i.add(c) }.is_null() || !unsafe { *g.col_f.add(c) }.is_null() {
                    8
                } else {
                    16
                };
            let tag = usize::from(!unsafe { *g.col_tag.add(c) }.is_null());
            n += nrows * (1 + elem + tag);
        }
    }
    n
}

pub(crate) unsafe fn gc_g_load_lazy_try(
    rel: *mut c_void,
    s: *mut c_void,
    p: *mut c_void,
    g: u32,
    go: *mut *mut c_void,
    bo: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut gb: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2_pg_gc_op_try(
                3,
                rel,
                s,
                p,
                g,
                0,
                ptr::from_mut(&mut gb).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        })?;
        unsafe {
            *go = gb;
            *bo = gc_g_bytes(gb);
        }
        Ok(())
    })
}

pub(crate) unsafe fn gc_g_track_uncached_try(gb: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        let gcx = unsafe { *gb.cast::<u8>().add(16).cast::<*mut c_void>() };
        unsafe {
            sift_cache_adopt_in_raw(gcx, sift_f2_pg_top_xact_cx());
            sift_f2_gbuf_track_xact(gb);
        }
        Ok(())
    })
}

pub(crate) unsafe fn gc_g_adopt_and_attach_try(
    k: *const GKey,
    gb: *mut c_void,
    eo: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let gcx = CACHE_CX.get().gc_g_cx;
        let mut eb = SiftErrBuf::zeroed();
        let raw = unsafe {
            sift_host_alloc(
                gcx.cast(),
                ptr::null_mut(),
                size_of::<CF2GcEntry>(),
                8,
                true,
                &mut eb,
            )
        };
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let e = unsafe { &mut *raw.cast::<CF2GcEntry>() };
        e.key = unsafe { *k };
        let buf_cx = unsafe { *gb.cast::<u8>().add(16).cast::<*mut c_void>() };
        unsafe {
            sift_cache_adopt_in_raw(buf_cx, gcx);
            sift_f2_gbuf_untrack_xact(gb);
            *gb.cast::<u8>().add(364).cast::<bool>() = true;
            let _ = sift_f2_gbuf_ref(gb);
            e.hold = CSiftLruHold {
                queue: F2_GC_EVICTION.0.get(),
                node: CDlistNode {
                    prev: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
                tick: 0,
                refs: 1,
                _pad: 0,
            };
            *gb.cast::<*mut CSiftLruHold>() = &raw mut e.hold;
            dlist_push_tail(
                &raw mut (*F2_GC_EVICTION.0.get()).held,
                &raw mut e.hold.node,
            );
            *eo = raw;
        }
        Ok(())
    })
}

pub(crate) unsafe fn gc_g_set_idle_cb(e: *mut c_void, gb: *mut c_void) {
    unsafe {
        *gb.cast::<u8>().add(368).cast::<*mut c_void>() = e;
        *gb.cast::<u8>().add(376).cast::<*const c_void>() = f2_gc_idle_cb as *const c_void;
    }
}

pub(crate) unsafe fn gc_g_release_hold(e_raw: *mut c_void) {
    let h = unsafe { &mut (*e_raw.cast::<CF2GcEntry>()).hold };
    h.refs -= 1;
    if h.refs == 0 {
        h.tick = sift_cache_tick();
        unsafe {
            dlist_delete(&raw mut h.node);
            dlist_push_tail(&raw mut (*h.queue).eligible, &raw mut h.node);
        }
    }
}

pub(crate) unsafe fn gc_g_refcnt(gb: *const c_void) -> i64 {
    i64::from(unsafe { *gb.cast::<u8>().add(8).cast::<u32>() })
}

pub(crate) unsafe fn gc_f_init() {
    let cx = unsafe { init_cache_kind(c"sift cache f2 table frames", &GC_F_KIND.0, true) };
    let mut s = CACHE_CX.get();
    s.gc_f_cx = cx;
    CACHE_CX.set(s);
}

pub(crate) unsafe fn gc_f_key(
    rel: *mut c_void,
    gb: *const c_void,
    ph: c_int,
    row: u16,
    k: *mut FKey,
    wi: *mut u16,
    rh: *mut u32,
) -> bool {
    if sift_cache_limit_bytes() == 0 {
        return false;
    }
    let mut ok = false;
    let mut fref = [0u32; 2];
    let mut eb = SiftErrBuf::zeroed();
    let view = unsafe { gb.cast::<u8>().add(112).cast() };
    let st = unsafe {
        sift_rs_granule_frame_ref(view, ph, row, fref.as_mut_ptr().cast(), &mut ok, &mut eb)
    };
    if st != SiftStatus::Ok || !ok {
        return false;
    }
    let packed = (u64::from(fref[0]) << 16) | u64::from(fref[1] as u16);
    let mut cloc = CRelFileLocator::default();
    unsafe { sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh, ptr::null_mut()) };
    let g = unsafe { &*gb.cast::<CSiftF2GranuleBuf>() };
    let pin = unsafe { &*g.pin };
    unsafe {
        *k = FKey {
            granule: GKey {
                locator: RelFileLocator {
                    spc_oid: cloc.spc_oid,
                    db_oid: cloc.db_oid,
                    rel_number: cloc.rel_number,
                },
                part_gen: pin.part_gen,
                header_blk: pin.desc.header_blk,
                granule_id: g.granule_id,
                schema_hash: 0,
            },
            col: ph as u32,
            frame: (packed >> 16) as u32,
        };
        *wi = packed as u16;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gc_f_inflate_try(
    gb: *const c_void,
    kind: c_int,
    col: u32,
    fr: u32,
    oo: *mut *mut u32,
    bo: *mut *mut c_char,
    ns: *mut u32,
    fo: *mut *mut f64,
    eb_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let fcx = CACHE_CX.get().gc_f_cx;
        let old = unsafe { sift_r3_mcxt_switch(fcx) };
        unsafe {
            *oo = ptr::null_mut();
            *bo = ptr::null_mut();
            *ns = 0;
            *fo = ptr::null_mut();
        }
        let res = (|| -> Result<(), SiftError> {
            if kind == SIFT_CELL_F8 as c_int {
                let mut eb = SiftErrBuf::zeroed();
                let ptr_f = unsafe {
                    sift_host_alloc(
                        fcx.cast(),
                        ptr::null_mut(),
                        SIFT_FRAME_ROWS * 8,
                        8,
                        false,
                        &mut eb,
                    )
                };
                if ptr_f.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                unsafe { *fo = ptr_f.cast() };
                let view = unsafe { gb.cast::<u8>().add(112).cast() };
                host_try(|eb2| unsafe {
                    sift_rs_granule_frame_f8(view, col as c_int, fr, ptr_f.cast(), eb2)
                })?;
                unsafe { *eb_out = 96 + SIFT_FRAME_ROWS * 8 };
            } else {
                let mut nstr = 0i32;
                let view = unsafe { gb.cast::<u8>().add(112).cast() };
                host_try(|eb2| unsafe {
                    sift_rs_granule_frame_str(view, col as c_int, fr, oo, bo, &mut nstr, eb2)
                })?;
                let n = nstr as u32;
                let total_bytes = unsafe { *(*oo).add(n as usize) } as usize;
                unsafe {
                    *ns = n;
                    *eb_out = 96 + (n as usize + 1) * 4 + total_bytes;
                }
            }
            Ok(())
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        res
    })
}

pub(crate) unsafe fn gc_f_free_bufs(off: *mut u32, bb: *mut c_char, f8: *mut f64) {
    unsafe {
        if !bb.is_null() {
            sift_cache_free(off.cast());
            sift_cache_free(bb.cast());
        }
        if !f8.is_null() {
            sift_cache_free(f8.cast());
        }
    }
}

pub(crate) unsafe fn gc_f_drop_unkept() {
    let mut s = CACHE_CX.get();
    if !s.gc_fu_cx.is_null() {
        let cx = s.gc_fu_cx;
        s.gc_fu_cx = ptr::null_mut();
        CACHE_CX.set(s);
        unsafe { pg_mcxt_delete(cx) };
    }
}

unsafe fn alloc_copy_in(cx: *mut c_void, src: *const u8, len: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let dst = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), len.max(1), 8, false, &mut eb) };
    if dst.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    if len > 0 && !src.is_null() {
        unsafe { ptr::copy_nonoverlapping(src, dst.cast(), len) };
    }
    Ok(dst.cast())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gc_f_install_unkept_try(
    off: *const u32,
    bb: *const c_char,
    ns: u32,
    f8: *const f64,
    oo: *mut *mut u32,
    bo: *mut *mut c_char,
    fo: *mut *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { gc_f_drop_unkept() };
        let cx = unsafe { make_unkept_cx(c"sift f2 unkept frame", gc_fu_gone)? };
        let mut s = CACHE_CX.get();
        s.gc_fu_cx = cx;
        CACHE_CX.set(s);
        unsafe {
            *oo = ptr::null_mut();
            *bo = ptr::null_mut();
            *fo = ptr::null_mut();
        }
        if !f8.is_null() {
            let p = unsafe { alloc_copy_in(cx, f8.cast(), SIFT_FRAME_ROWS * 8)? };
            unsafe { *fo = p.cast() };
        } else if !off.is_null() {
            let po = unsafe { alloc_copy_in(cx, off.cast(), (ns as usize + 1) * 4)? };
            let blen = unsafe { *off.add(ns as usize) } as usize;
            let pb = if blen > 0 {
                unsafe { alloc_copy_in(cx, bb.cast(), blen)? }
            } else {
                ptr::null_mut()
            };
            unsafe {
                *oo = po.cast();
                *bo = pb.cast();
            }
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gc_f_copy_keep_try(
    cx: *mut c_void,
    so: *const u32,
    sb: *const c_char,
    ns: u32,
    sf: *const f64,
    do_: *mut *mut u32,
    db: *mut *mut c_char,
    df: *mut *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if !sf.is_null() {
            let p = unsafe { alloc_copy_in(cx, sf.cast(), SIFT_FRAME_ROWS * 8)? };
            unsafe { *df = p.cast() };
        } else {
            let po = unsafe { alloc_copy_in(cx, so.cast(), (ns as usize + 1) * 4)? };
            let blen = unsafe { *so.add(ns as usize) } as usize;
            let pb = unsafe { alloc_copy_in(cx, sb.cast(), blen)? };
            unsafe {
                *do_ = po.cast();
                *db = pb.cast();
            }
        }
        Ok(())
    })
}

pub(crate) unsafe fn gc_b_init() {
    let cx = unsafe { init_cache_kind(c"sift cache f2 table row pack blocks", &GC_B_KIND.0, true) };
    let mut s = CACHE_CX.get();
    s.gc_b_cx = cx;
    CACHE_CX.set(s);
}

pub(crate) unsafe fn gc_b_key(
    rel: *mut c_void,
    pin: *mut c_void,
    blk: u32,
    uc: *mut bool,
    rh: *mut u32,
    k: *mut BKey,
) {
    let (locator, part_gen, header_blk) = unsafe { pin_key_base(rel, pin, uc, rh) };
    unsafe {
        *k = BKey {
            locator,
            part_gen,
            header_blk,
            blk,
        };
    }
}

pub(crate) unsafe fn gc_b_drop_unkept() {
    let mut s = CACHE_CX.get();
    let o = s.gc_bu_blk;
    s.gc_bu_blk = ptr::null_mut();
    if !s.gc_bu_cx.is_null() {
        let cx = s.gc_bu_cx;
        s.gc_bu_cx = ptr::null_mut();
        CACHE_CX.set(s);
        unsafe { pg_mcxt_delete(cx) };
    } else {
        CACHE_CX.set(s);
        if !o.is_null() {
            unsafe { sift_cache_free(o) };
        }
    }
}

pub(crate) unsafe fn gc_b_read_unkept_try(
    rel: *mut c_void,
    pin: *mut c_void,
    blk: u32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { gc_b_drop_unkept() };
        let cx = unsafe { make_unkept_cx(c"sift f2 unkept block", gc_bu_gone)? };
        let mut s = CACHE_CX.get();
        s.gc_bu_cx = cx;
        CACHE_CX.set(s);
        let part = unsafe { (*pin.cast::<CSiftF2PartPin>()).part };
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = unsafe { row_pack_read_block_rs(rel, part.cast(), blk) };
        unsafe { sift_r3_mcxt_switch(old) };
        let blk_ptr = res?.cast::<c_void>();
        let mut s2 = CACHE_CX.get();
        s2.gc_bu_blk = blk_ptr;
        CACHE_CX.set(s2);
        unsafe { *out = blk_ptr };
        Ok(())
    })
}

pub(crate) unsafe fn gc_b_read_cached_try(
    rel: *mut c_void,
    pin: *mut c_void,
    blk: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let bcx = CACHE_CX.get().gc_b_cx;
        let part = unsafe { (*pin.cast::<CSiftF2PartPin>()).part };
        let old = unsafe { sift_r3_mcxt_switch(bcx) };
        let res = unsafe { row_pack_read_block_rs(rel, part.cast(), blk) };
        unsafe { sift_r3_mcxt_switch(old) };
        unsafe { *out = res?.cast() };
        Ok(())
    })
}

pub(crate) unsafe fn gc_locate_checked_try(
    rel: *mut c_void,
    s: *mut c_void,
    tid: u64,
    loc: *mut c_void,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let found = unsafe {
            locate_checked_packed_res(
                rel,
                s,
                tid,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                loc.cast::<CSiftF2Loc>(),
                ptr::null_mut(),
            )?
        };
        unsafe { *ok = found };
        let _ = (
            sift_host_free,
            BLCKSZ,
            SIFT_PAGE_OPAQUE_SIZE,
            RefCell::new(()),
        );
        Ok(())
    })
}
