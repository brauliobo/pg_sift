use crate::host::{sift_f2_gbuf_track_xact, sift_f2_gbuf_untrack_xact};
use crate::leaf::cache::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn cc_cd_create_try(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    tv: *const c_void,
    cx_out: &mut *mut sift_abi::HostMemCtx,
    log_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG);
        sift_f2_pg_point(c"sift-col-delta-log-load".as_ptr());
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), output, eb)
        })?;
        let e = &*entry.cast::<CSiftPartitionEntry>();
        let t = &*tv.cast::<CSiftPartTailView>();
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&t.col_delta).cast());
        let raw = Box::into_raw(Box::new(ColDeltaLogRs {
            cx,
            watch: FromZeros::new_zeroed(),
            n: 0,
            room: 0,
            ix: PgRowIndex::empty(),
            headers: ptr::null_mut(),
            err: None,
        }));
        let mut dr = CSiftColDeltaDiskReader {
            rel,
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut dr);
        let old = sift_r3_mcxt_switch(cx);
        let mut r: CSiftColDeltaWatchRead = FromZeros::new_zeroed();
        let mut ok = false;
        let run_res = sift_rs_watch_read_run(SiftRsWatchReadRunArgs {
            manifest_blk: e.manifest_blk,
            manifest_gen: e.manifest_gen,
            tail_blk: partentry_disk_tail_blk(e),
            anchor: ptr::from_ref(&a),
            entries: t.cd_entries.cast(),
            w: &(*raw).watch,
            prune: ptr::null(),
            reader: ptr::from_ref(&reader),
            read_page_try: sift_pg_cd_watch_read_page_try,
            visit_try: sift_pg_cd_watch_visit_try,
            visit_fn: cc_cd_idx_pg_cb as *mut c_void,
            visit_arg: raw.cast(),
            r: &mut r,
            ok_out: &mut ok,
        });
        sift_r3_mcxt_switch(old);
        if let Some(err_cb) = (*raw).err.take() {
            drop(Box::from_raw(raw));
            pg_mcxt_delete(cx);
            return Err(err_cb);
        }
        if let Err(err_run) = run_res {
            drop(Box::from_raw(raw));
            pg_mcxt_delete(cx);
            return Err(err_run);
        }
        if !ok {
            drop(Box::from_raw(raw));
            pg_mcxt_delete(cx);
            let msg = std::ffi::CString::new(format!(
                "the column delta chain of partition {} cannot be read.",
                e.part_id
            ))
            .unwrap_or_default();
            report_chain_corruption(rel, &msg)?;
        }
        sift_rs_col_delta_watch_set(&mut (*raw).watch, c_int::from(a.npages), &r);
        sift_col_delta_watch_release(&mut r);
        let raw = match crate::leaf::register_mcxt_drop_box(cx, drop_cd_log_cb, Box::from_raw(raw))
        {
            Ok(p) => p,
            Err(e) => {
                pg_mcxt_delete(cx);
                return Err(e);
            }
        };
        *cx_out = cx;
        *log_out = raw.cast();
        Ok(())
    }
}
unsafe extern "C" fn cc_cnt_rows_cb(arg: *mut c_void, page: *const c_char, _d: c_int) {
    let mut b = CSiftColDeltaBatch::default();
    let mut eb = SiftErrBuf::default();
    unsafe {
        if sift_rs_col_delta_page_summary(page.cast(), ptr::from_mut(&mut b), &mut eb)
            == SiftStatus::Ok
        {
            *arg.cast::<u64>() += u64::from(b.nentries);
        }
    }
}
pub unsafe fn cc_cd_fits_read_try(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    a_p: *const CSiftColDeltaAnchor,
    rows_out: &mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (e, a) = (&*entry.cast::<CSiftPartitionEntry>(), &*a_p);
        *ok_out = false;
        *rows_out = 0;
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            let mut d = CSiftColDeltaDiskReader {
                rel,
                part_id: e.part_id as u32,
                snap_manifest_ver: 0,
                head_mask: ptr::null_mut(),
            };
            let r = sift_col_delta_disk_reader(&mut d);
            let (mut rows, mut why) = (0u64, ptr::null());
            (sift_rs_walk_reverse_run(
                &*a_p,
                ptr::from_ref(&r),
                sift_pg_cd_walk_rev_read_try,
                sift_pg_cd_walk_rev_visit_try,
                cc_cnt_rows_cb as *mut c_void,
                ptr::from_mut(&mut rows).cast(),
                &mut why,
            ))?;
            if why.is_null() {
                *rows_out = rows;
                *ok_out = true;
            }
        } else {
            let (mut ent, mut db) = (ptr::null_mut(), ptr::null_mut());
            let mut nd: c_int = 0;
            let why = sift_col_delta_safe_cddir_entries(
                rel, e.part_id, 0, a_p, &mut ent, &mut db, &mut nd,
            );
            if why.is_null() {
                let mut rows = 0u64;
                for i in 0..usize::from(a.npages) {
                    rows += u64::from((*ent.add(i)).nrecs);
                }
                if !ent.is_null() {
                    crate::host::pg_free(ent.cast());
                }
                if !db.is_null() {
                    crate::host::pg_free(db.cast());
                }
                *rows_out = rows;
                *ok_out = true;
            }
        }
        Ok(())
    }
}
/* ---- GCache (Granule / Frame / Row-Pack) host hooks ---- */
pub fn gc_g_init() {
    let cx = init_cache_kind(c"sift cache f2 table granules", &GC_G_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_g_cx = cx.cast();
    CACHE_CX.set(s);
}
pub unsafe fn gc_g_key(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
    uc: &mut bool,
    rh: &mut u32,
    k: &mut GKey,
) {
    unsafe {
        let (locator, part_gen, header_blk) = pin_key_base(rel, pin, uc, rh);
        let s = &*store;
        *k = GKey {
            locator,
            part_gen,
            header_blk,
            granule_id: g,
            schema_hash: s.schema_hash,
        };
    }
}
use sift_pg_base::abi::sift_types::CDlistNode;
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
    unsafe {
        if (*head).next.is_null() {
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
fn dlist_delete(node: &mut CDlistNode) {
    unsafe {
        (*node.prev).next = node.next;
        (*node.next).prev = node.prev;
    }
}
fn lru_first_entry() -> *mut CF2GcEntry {
    unsafe {
        let head = &raw mut (*F2_GC_EVICTION.0.get()).eligible;
        if (*head).next.is_null() || (*head).next == head {
            return ptr::null_mut();
        }
        (*head)
            .next
            .byte_sub(
                core::mem::offset_of!(CF2GcEntry, hold) + core::mem::offset_of!(CSiftLruHold, node),
            )
            .cast()
    }
}
unsafe extern "C" fn f2_gc_idle_cb(ent: *mut c_void, idle: bool) {
    unsafe {
        let e = &*ent.cast::<CF2GcEntry>();
        crate::f2::gcache::sift_rs_gc_granule_idle(&e.key, idle);
    }
}
pub unsafe fn gc_g_victim(k: &mut GKey) -> bool {
    let e = lru_first_entry();
    if !e.is_null() {
        unsafe { *k = (*e).key };
        true
    } else {
        false
    }
}
pub unsafe fn gc_g_oldest_tick() -> u64 {
    let e = lru_first_entry();
    if e.is_null() {
        u64::MAX
    } else {
        unsafe { (*e).hold.tick }
    }
}
pub unsafe fn gc_g_drop_entry(e_raw: *mut c_void, gb: *mut c_void) {
    unsafe {
        let e = &mut *e_raw.cast::<CF2GcEntry>();
        dlist_delete(&mut e.hold.node);
        *gb.cast::<*mut c_void>() = ptr::null_mut();
        *gb.byte_add(376).cast::<*mut c_void>() = ptr::null_mut();
        *gb.byte_add(368).cast::<*mut c_void>() = ptr::null_mut();
        *gb.byte_add(364).cast::<bool>() = false;
        sift_f2_gbuf_unref(gb);
        sift_host_free(e_raw);
        sift_mem_trim_if_free(256 * 1024);
    }
}
pub unsafe fn gc_g_bytes(gb_p: *const c_void) -> usize {
    unsafe {
        let g = &*gb_p.cast::<CSiftF2GranuleBuf>();
        let cx = *gb_p.byte_add(16).cast::<*mut c_void>();
        if !cx.is_null() {
            return sift_f2_gbuf_bytes(gb_p);
        }
        let data_len = (*g._gdesc_pad.as_ptr().add(32).cast::<u32>()) as usize;
        let ncols = (*gb_p.byte_add(78).cast::<u16>()) as usize;
        let nrows = usize::from(g.nrows);
        let mut n = size_of::<CSiftF2GranuleBuf>()
            + data_len
            + if !g.tids.is_null() { nrows * 8 } else { 0 }
            + if !g.vers.is_null() { nrows * 8 } else { 0 };
        for c in 0..ncols {
            if *g.col_decoded.add(c) {
                let elem = if !(*g.col_i.add(c)).is_null() || !(*g.col_f.add(c)).is_null() {
                    8
                } else {
                    16
                };
                let tag = usize::from(!(*g.col_tag.add(c)).is_null());
                n += nrows * (1 + elem + tag);
            }
        }
        n
    }
}
pub unsafe fn gc_g_load_lazy_try(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    p: *mut c_void,
    g: u32,
) -> Result<(*mut c_void, usize), SiftError> {
    let mut io = CSiftF2PgIo {
        a: 3,
        p0: rel.cast(),
        p1: s,
        p2: p,
        b: g,
        ..Default::default()
    };
    crate::leaf::dispatch::pg_call(129, &mut io)?;
    Ok((io.p3, unsafe { gc_g_bytes(io.p3) }))
}
pub unsafe fn gc_g_track_uncached_try(gb: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gcx = *gb.byte_add(16).cast::<*mut c_void>();
        sift_cache_adopt_in_raw(gcx.cast(), sift_f2_pg_top_xact_cx().cast());
        sift_f2_gbuf_track_xact(gb);
        Ok(())
    }
}
pub unsafe fn gc_g_adopt_and_attach_try(
    k: &GKey,
    gb: *mut c_void,
    eo: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gcx = CACHE_CX.get().gc_g_cx;
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(
            gcx,
            ptr::null_mut(),
            size_of::<CF2GcEntry>(),
            8,
            true,
            &mut eb,
        );
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let e = &mut *raw.cast::<CF2GcEntry>();
        e.key = *k;
        let buf_cx = *gb.byte_add(16).cast::<*mut c_void>();
        {
            sift_cache_adopt_in_raw(buf_cx.cast(), gcx);
            sift_f2_gbuf_untrack_xact(gb);
            *gb.byte_add(364).cast::<bool>() = true;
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
    }
}
pub unsafe fn gc_g_set_idle_cb(e: *mut c_void, gb: *mut c_void) {
    unsafe {
        *gb.byte_add(368).cast::<*mut c_void>() = e;
        *gb.byte_add(376).cast::<*const c_void>() = f2_gc_idle_cb as *const c_void;
    }
}
pub unsafe fn gc_g_release_hold(e_raw: *mut c_void) {
    unsafe {
        let h = &mut (*e_raw.cast::<CF2GcEntry>()).hold;
        h.refs -= 1;
        if h.refs == 0 {
            h.tick = sift_cache_tick();
            dlist_delete(&mut h.node);
            dlist_push_tail(&raw mut (*h.queue).eligible, &raw mut h.node);
        }
    }
}
pub unsafe fn gc_g_refcnt(gb: *const c_void) -> i64 {
    i64::from(unsafe { *gb.byte_add(8).cast::<u32>() })
}
pub fn gc_f_init() {
    let cx = init_cache_kind(c"sift cache f2 table frames", &GC_F_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_f_cx = cx.cast();
    CACHE_CX.set(s);
}
pub unsafe fn gc_f_key(
    rel: *mut sift_abi::HostRel,
    gb: *const c_void,
    ph: c_int,
    row: u16,
    k: *mut FKey,
    wi: &mut u16,
    rh: *mut u32,
) -> bool {
    unsafe {
        if sift_cache_limit_bytes() == 0 {
            return false;
        }
        let mut ok = false;
        let mut fref = [0u32; 2];
        let mut eb = SiftErrBuf::default();
        let view = gb.byte_add(112).cast();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_granule_frame_ref(view, ph, row, fref.as_mut_ptr().cast(), &mut ok)
        });
        if st != SiftStatus::Ok || !ok {
            return false;
        }
        let packed = (u64::from(fref[0]) << 16) | u64::from(fref[1] as u16);
        let mut cloc = CRelFileLocator::default();
        sift_f2_pg_rel_info(rel, &mut cloc, ptr::null_mut(), rh, ptr::null_mut());
        let g = &*gb.cast::<CSiftF2GranuleBuf>();
        let pin = &*g.pin;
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
        true
    }
}
#[derive(Debug)]
pub struct GcFInflateTryArgs<'a0, 'a1, 'a2> {
    pub gb: *const c_void,
    pub kind: c_int,
    pub col: u32,
    pub fr: u32,
    pub oo: *mut *mut u32,
    pub bo: *mut *mut c_char,
    pub ns: &'a0 mut u32,
    pub fo: &'a1 mut *mut f64,
    pub eb_out: &'a2 mut usize,
}
pub unsafe fn gc_f_inflate_try(
    GcFInflateTryArgs {
        gb,
        kind,
        col,
        fr,
        oo,
        bo,
        ns,
        fo,
        eb_out,
    }: GcFInflateTryArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fcx = CACHE_CX.get().gc_f_cx;
        let old = sift_r3_mcxt_switch(fcx);
        *oo = ptr::null_mut();
        *bo = ptr::null_mut();
        *ns = 0;
        *fo = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            if kind == SIFT_CELL_F8 as i32 {
                let mut eb = SiftErrBuf::default();
                let ptr_f =
                    sift_host_alloc(fcx, ptr::null_mut(), SIFT_FRAME_ROWS * 8, 8, false, &mut eb);
                if ptr_f.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                *fo = ptr_f.cast();
                let view = gb.byte_add(112).cast();
                (sift_rs_granule_frame_f8(view, col as i32, fr, ptr_f.cast()))?;
                *eb_out = 96 + SIFT_FRAME_ROWS * 8;
            } else {
                let mut nstr = 0i32;
                let view = gb.byte_add(112).cast();
                (sift_rs_granule_frame_str(view, col as i32, fr, oo, bo, &mut nstr))?;
                let n = nstr as u32;
                let total_bytes = (*(*oo).add(n as usize)) as usize;
                *ns = n;
                *eb_out = 96 + (n as usize + 1) * 4 + total_bytes;
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}
pub unsafe fn gc_f_free_bufs(off: *mut u32, bb: *mut c_char, f8: *mut f64) {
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
pub unsafe fn gc_f_drop_unkept() {
    let mut s = CACHE_CX.get();
    if !s.gc_fu_cx.is_null() {
        let cx = s.gc_fu_cx;
        s.gc_fu_cx = ptr::null_mut();
        CACHE_CX.set(s);
        unsafe { pg_mcxt_delete(cx) };
    }
}
unsafe fn alloc_copy_in(
    cx: *mut sift_abi::HostMemCtx,
    src: *const u8,
    len: usize,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let dst = sift_host_alloc(cx, ptr::null_mut(), len.max(1), 8, false, &mut eb);
        if dst.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if len > 0 && !src.is_null() {
            ptr::copy_nonoverlapping(src, dst.cast(), len);
        }
        Ok(dst.cast())
    }
}
pub unsafe fn gc_f_install_unkept_try(
    off: *const u32,
    bb: *const c_char,
    ns: u32,
    f8: *const f64,
    oo: &mut *mut u32,
    bo: &mut *mut c_char,
    fo: &mut *mut f64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        gc_f_drop_unkept();
        let cx = make_unkept_cx(c"sift f2 unkept frame", gc_fu_gone)?;
        let mut s = CACHE_CX.get();
        s.gc_fu_cx = cx.cast();
        CACHE_CX.set(s);
        *oo = ptr::null_mut();
        *bo = ptr::null_mut();
        *fo = ptr::null_mut();
        if !f8.is_null() {
            let p = alloc_copy_in(cx.cast(), f8.cast(), SIFT_FRAME_ROWS * 8)?;
            *fo = p.cast();
        } else if !off.is_null() {
            let po = alloc_copy_in(cx.cast(), off.cast(), (ns as usize + 1) * 4)?;
            let blen = (*off.add(ns as usize)) as usize;
            let pb = if blen > 0 {
                alloc_copy_in(cx.cast(), bb.cast(), blen)?
            } else {
                ptr::null_mut()
            };
            *oo = po.cast();
            *bo = pb.cast();
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct GcFCopyKeepTryArgs {
    pub cx: *mut sift_abi::HostMemCtx,
    pub so: *const u32,
    pub sb: *const c_char,
    pub ns: u32,
    pub sf: *const f64,
    pub do_: *mut *mut u32,
    pub db: *mut *mut c_char,
    pub df: *mut *mut f64,
}
pub unsafe fn gc_f_copy_keep_try(
    GcFCopyKeepTryArgs {
        cx,
        so,
        sb,
        ns,
        sf,
        do_,
        db,
        df,
    }: GcFCopyKeepTryArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !sf.is_null() {
            let p = alloc_copy_in(cx, sf.cast(), SIFT_FRAME_ROWS * 8)?;
            *df = p.cast();
        } else {
            let po = alloc_copy_in(cx, so.cast(), (ns as usize + 1) * 4)?;
            let blen = (*so.add(ns as usize)) as usize;
            let pb = alloc_copy_in(cx, sb.cast(), blen)?;
            *do_ = po.cast();
            *db = pb.cast();
        }
        Ok(())
    }
}
pub fn gc_b_init() {
    let cx = init_cache_kind(c"sift cache f2 table row pack blocks", &GC_B_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_b_cx = cx.cast();
    CACHE_CX.set(s);
}
pub unsafe fn gc_b_key(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    blk: u32,
    uc: &mut bool,
    rh: *mut u32,
    k: *mut BKey,
) {
    unsafe {
        let (locator, part_gen, header_blk) = pin_key_base(rel, pin, uc, rh);
        *k = BKey {
            locator,
            part_gen,
            header_blk,
            blk,
        };
    }
}
pub unsafe fn gc_b_drop_unkept() {
    unsafe {
        let mut s = CACHE_CX.get();
        let o = s.gc_bu_blk;
        s.gc_bu_blk = ptr::null_mut();
        if !s.gc_bu_cx.is_null() {
            let cx = s.gc_bu_cx;
            s.gc_bu_cx = ptr::null_mut();
            CACHE_CX.set(s);
            pg_mcxt_delete(cx);
        } else {
            CACHE_CX.set(s);
            if !o.is_null() {
                sift_cache_free(o);
            }
        }
    }
}
pub unsafe fn gc_b_read_unkept_try(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    blk: u32,
    out: *mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        gc_b_drop_unkept();
        let cx = make_unkept_cx(c"sift f2 unkept block", gc_bu_gone)?;
        let mut s = CACHE_CX.get();
        s.gc_bu_cx = cx.cast();
        CACHE_CX.set(s);
        let part = (*pin.cast::<CSiftF2PartPin>()).part;
        let old = sift_r3_mcxt_switch(cx.cast());
        let res = row_pack_read_block_rs(rel, part.cast(), blk);
        sift_r3_mcxt_switch(old);
        let blk_ptr = res?.cast::<c_void>();
        let mut s2 = CACHE_CX.get();
        s2.gc_bu_blk = blk_ptr;
        CACHE_CX.set(s2);
        *out = blk_ptr;
        Ok(())
    }
}
pub unsafe fn gc_b_read_cached_try(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    blk: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bcx = CACHE_CX.get().gc_b_cx;
        let part = (*pin.cast::<CSiftF2PartPin>()).part;
        let old = sift_r3_mcxt_switch(bcx);
        let res = row_pack_read_block_rs(rel, part.cast(), blk);
        sift_r3_mcxt_switch(old);
        *out = res?.cast();
        Ok(())
    }
}
pub unsafe fn gc_locate_checked_try(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    tid: u64,
    loc: *mut c_void,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let found = locate_checked_packed_res(
            rel,
            s.cast(),
            tid,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            loc.cast::<CSiftF2Loc>(),
            ptr::null_mut(),
        )?;
        *ok = found;
        let _ = (BLCKSZ, SIFT_PAGE_OPAQUE_SIZE, RefCell::new(()));
        Ok(())
    }
}
