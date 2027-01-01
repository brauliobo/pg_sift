use crate::f2::gcache::HostFSlot;
use crate::host::{sift_f2_gbuf_track_xact, sift_f2_gbuf_untrack_xact};
use crate::leaf::cache::*;
use sift_pg_base::backend_cell::PgBackendRaw;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn cc_cd_create_try(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    t: &CSiftPartTailView,
    cx_out: &mut *mut sift_abi::HostMemCtx,
    log_out: &mut *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2_pg_gate(SIFT_F2_GATE_CD_LOG);
        sift_f2_pg_point(c"sift-col-delta-log-load".as_ptr());
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2s3_chk_mcxt_create_try(c"sift cache f2 chain log".as_ptr(), output, eb)
        })?;
        let a: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&t.col_delta).cast());
        let (raw, _) = match sift_pg_base::pg::mcxt::pg_own_box(
            cx,
            ColDeltaLogRs {
                cx,
                watch: Default::default(),
                n: 0,
                room: 0,
                ix: PgRowIndex::empty(),
                headers: ptr::null_mut(),
                err: None,
            },
        ) {
            Ok(v) => v,
            Err(e) => {
                pg_mcxt_delete(cx);
                return Err(e);
            }
        };
        let mut dr = CSiftColDeltaDiskReader {
            rel: rel.as_ptr(),
            part_id: e.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let reader = sift_col_delta_disk_reader(&mut dr);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut r: CSiftColDeltaWatchRead = FromZeros::new_zeroed();
        let mut ok = false;
        let raw_ref = &mut *raw;
        let run_res = run_cd_watch_read(e, &a, t, &reader, raw_ref, &mut r, &mut ok);
        drop(_old_mcxt);
        if let Some(err_cb) = raw_ref.err.take() {
            pg_mcxt_delete(cx);
            return Err(err_cb);
        }
        if let Err(err_run) = run_res {
            pg_mcxt_delete(cx);
            return Err(err_run);
        }
        if !ok {
            pg_mcxt_delete(cx);
            let msg =
                std::ffi::CString::new(format!("the column delta chain of partition {} cannot be read.", e.part_id))
                    .unwrap_or_default();
            report_chain_corruption(rel, &msg)?;
        }
        sift_rs_col_delta_watch_set(&mut raw_ref.watch, c_int::from(a.npages), &r);
        sift_col_delta_watch_release(&mut r);
        *cx_out = cx;
        *log_out = raw.cast();
        Ok(())
    }
}
unsafe extern "C" fn cc_cnt_rows_cb(arg: *mut c_void, page: *const c_char, _d: c_int) {
    let mut b = CSiftColDeltaBatch::default();
    let mut eb = SiftErrBuf::default();
    unsafe {
        if sift_rs_col_delta_page_summary(page.cast(), ptr::from_mut(&mut b), &mut eb) == SiftStatus::Ok {
            let p = arg.cast::<u64>();
            p.write_unaligned(p.read_unaligned() + u64::from(b.nentries));
        }
    }
}
pub(crate) unsafe fn cc_cd_fits_read_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    a: &CSiftColDeltaAnchor,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        if (a.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            let mut d = CSiftColDeltaDiskReader {
                rel: rel.as_ptr(),
                part_id: e.part_id as u32,
                snap_manifest_ver: 0,
                head_mask: ptr::null_mut(),
            };
            let r = sift_col_delta_disk_reader(&mut d);
            let mut rows = 0u64;
            let mut host = PgWalkReverseHost {
                reader: ptr::from_ref(&r),
                read_try: sift_pg_cd_walk_rev_read_try,
                visit_try: sift_pg_cd_walk_rev_visit_try,
                visit_fn: (cc_cnt_rows_cb as *mut u8).cast(),
                visit_arg: ptr::from_mut(&mut rows).cast(),
            };
            if run_walk_reverse(&mut host, to_walk_anchor(a))?.is_none() {
                return Ok(Some(rows));
            }
        } else {
            let (mut ent, mut db) = (ptr::null_mut(), ptr::null_mut());
            let mut nd: c_int = 0;
            let why = sift_col_delta_safe_cddir_entries(rel, e.part_id, 0, a, &mut ent, &mut db, &mut nd);
            if why.is_null() {
                let entries = sift_pg_base::guard::opt_slice(ent, usize::from(a.npages));
                let rows: u64 = entries.iter().map(|d| u64::from(d.nrecs)).sum();
                if !ent.is_null() {
                    crate::host::pg_free(ent.cast());
                }
                if !db.is_null() {
                    crate::host::pg_free(db.cast());
                }
                return Ok(Some(rows));
            }
        }
        Ok(None)
    }
}
/* ---- GCache (Granule / Frame / Row-Pack) host hooks ---- */
pub fn gc_g_init() {
    let cx = init_cache_kind(c"sift cache f2 table granules", &GC_G_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_g_cx = cx.cast();
    CACHE_CX.set(s);
}
pub(crate) fn gc_g_key(rel: &HostRel, pin: &CSiftF2PartPin, granule_id: u32, schema_hash: u32) -> (GKey, u32) {
    let (locator, hash) = cache_relation(rel);
    (GKey { locator, part_gen: pin.part_gen, header_blk: pin.desc.header_blk, granule_id, schema_hash }, hash)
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
pub(crate) struct CF2GcEntry {
    key: GKey,
    hold: CSiftLruHold,
}
static F2_GC_EVICTION: PgBackendRaw<CSiftPinLru> = PgBackendRaw::new(CSiftPinLru {
    eligible: CDlistNode { prev: ptr::null_mut(), next: ptr::null_mut() },
    held: CDlistNode { prev: ptr::null_mut(), next: ptr::null_mut() },
});
unsafe fn dlist_init_if_needed(head: *mut CDlistNode) {
    let h = unsafe { &mut *head };
    if h.next.is_null() {
        h.prev = head;
        h.next = head;
    }
}
unsafe fn dlist_push_tail(head: *mut CDlistNode, node: *mut CDlistNode) {
    unsafe {
        dlist_init_if_needed(head);
        let h = &mut *head;
        let prev = h.prev;
        let n = &mut *node;
        n.next = head;
        n.prev = prev;
        if prev == head {
            h.next = node;
        } else {
            let p = &mut *prev;
            p.next = node;
        }
        h.prev = node;
    }
}
fn dlist_delete(node: &mut CDlistNode) {
    unsafe {
        let prev = node.prev;
        let next = node.next;
        (&mut *prev).next = next;
        (&mut *next).prev = prev;
    }
}
fn lru_first_entry() -> *mut CF2GcEntry {
    unsafe {
        let head = &raw mut (*F2_GC_EVICTION.as_ptr()).eligible;
        let first = (&*head).next;
        if first.is_null() || first == head {
            return ptr::null_mut();
        }
        first.byte_sub(core::mem::offset_of!(CF2GcEntry, hold) + core::mem::offset_of!(CSiftLruHold, node)).cast()
    }
}
unsafe extern "C" fn f2_gc_idle_cb(ent: *mut c_void, idle: bool) {
    unsafe {
        let key = (*ent.cast::<CF2GcEntry>()).key;
        crate::f2::gcache::sift_rs_gc_granule_idle(&key, idle);
    }
}
pub(crate) fn gc_g_victim() -> Option<GKey> {
    unsafe { lru_first_entry().as_ref() }.map(|entry| entry.key)
}
pub unsafe fn gc_g_oldest_tick() -> u64 {
    unsafe { sift_pg_base::view::opt_ref(lru_first_entry()) }.map_or(u64::MAX, |e| e.hold.tick)
}
pub(crate) unsafe fn gc_g_drop_entry(e_raw: *mut CF2GcEntry, gb: *mut CSiftF2GranuleBuf) {
    unsafe {
        let e = &mut *e_raw;
        dlist_delete(&mut e.hold.node);
        let g = &mut *gb;
        g.cache_hold = ptr::null_mut();
        g.on_idle = None;
        g.cache_entry = ptr::null_mut();
        g.cached = false;
        sift_f2_gbuf_unref(gb.cast());
        sift_host_free(e_raw);
        sift_mem_trim_if_free(256 * 1024);
    }
}
pub(crate) unsafe fn gc_g_bytes(g: &CSiftF2GranuleBuf) -> usize {
    unsafe {
        if !g.cx.is_null() {
            return sift_f2_gbuf_bytes(ptr::from_ref(g).cast());
        }
        let ncols = usize::from(g.ncols);
        let nrows = usize::from(g.nrows);
        let mut n = size_of::<CSiftF2GranuleBuf>()
            + g.gdesc.data_len as usize
            + if !g.tids.get().is_null() { nrows * 8 } else { 0 }
            + if !g.vers.is_null() { nrows * 8 } else { 0 };
        let col_decoded = sift_pg_base::guard::opt_slice(g.col_decoded, ncols);
        let col_i = sift_pg_base::guard::opt_slice(g.col_i, ncols);
        let col_f = sift_pg_base::guard::opt_slice(g.col_f, ncols);
        let col_tag = sift_pg_base::guard::opt_slice(g.col_tag, ncols);
        for c in 0..col_decoded.len() {
            if col_decoded[c] {
                let elem = if !col_i[c].is_null() || !col_f[c].is_null() { 8 } else { 16 };
                let tag = usize::from(!col_tag[c].is_null());
                n += nrows * (1 + elem + tag);
            }
        }
        n
    }
}
pub(crate) unsafe fn gc_g_load_lazy_try(
    rel: &HostRel,
    store: &crate::types::CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    g: u32,
) -> Result<*mut CSiftF2GranuleBuf, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 3,
        p0: rel.as_ptr().cast(),
        p1: ptr::from_ref(store).cast_mut().cast(),
        p2: pin.cast(),
        b: g,
        ..Default::default()
    };
    crate::leaf::dispatch::pg_call(129, &mut io)?;
    Ok(io.p3.cast())
}
pub(crate) unsafe fn gc_g_track_uncached(gb: *mut CSiftF2GranuleBuf) {
    unsafe {
        sift_cache_adopt_in_raw((*gb).cx.cast(), sift_f2_pg_top_xact_cx().cast());
        sift_f2_gbuf_track_xact(gb.cast());
    }
}
pub(crate) unsafe fn gc_g_adopt_and_attach_try(
    k: GKey,
    gb: *mut CSiftF2GranuleBuf,
) -> Result<*mut CF2GcEntry, SiftError> {
    unsafe {
        let gcx = CACHE_CX.get().gc_g_cx;
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(gcx, ptr::null_mut(), size_of::<CF2GcEntry>(), 8, true, &mut eb);
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        let e = &mut *raw.cast::<CF2GcEntry>();
        e.key = k;
        sift_cache_adopt_in_raw((*gb).cx.cast(), gcx);
        sift_f2_gbuf_untrack_xact(gb.cast());
        (*gb).cached = true;
        sift_f2_gbuf_ref(gb.cast());
        e.hold = CSiftLruHold {
            queue: F2_GC_EVICTION.as_ptr(),
            node: CDlistNode { prev: ptr::null_mut(), next: ptr::null_mut() },
            tick: 0,
            refs: 1,
            _pad: 0,
        };
        (*gb).cache_hold = (&raw mut e.hold).cast();
        dlist_push_tail(&raw mut (*F2_GC_EVICTION.as_ptr()).held, &raw mut e.hold.node);
        Ok(raw.cast())
    }
}
pub(crate) unsafe fn gc_g_set_idle_cb(e: *mut CF2GcEntry, g: &mut CSiftF2GranuleBuf) {
    g.cache_entry = e.cast();
    g.on_idle = Some(f2_gc_idle_cb);
}
pub(crate) unsafe fn gc_g_release_hold(entry: &mut CF2GcEntry) {
    unsafe {
        let h = &mut entry.hold;
        h.refs -= 1;
        if h.refs == 0 {
            h.tick = sift_cache_tick();
            dlist_delete(&mut h.node);
            let q = &mut *h.queue;
            dlist_push_tail(&raw mut q.eligible, &raw mut h.node);
        }
    }
}
pub fn gc_f_init() {
    let cx = init_cache_kind(c"sift cache f2 table frames", &GC_F_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_f_cx = cx.cast();
    CACHE_CX.set(s);
}
pub(crate) unsafe fn gc_f_key(rel: &HostRel, g: &CSiftF2GranuleBuf, ph: c_int, row: u16) -> Option<(FKey, u16, u32)> {
    unsafe {
        if sift_cache_limit_bytes() == 0 {
            return None;
        }
        let mut ok = false;
        let mut fref = [0u32; 2];
        let mut eb = SiftErrBuf::default();
        let view = (&raw const g.view).cast();
        let st = crate::guard::run_ffi(&mut eb, || {
            sift_rs_granule_frame_ref(view, ph, row, fref.as_mut_ptr().cast(), &mut ok)
        });
        if st != SiftStatus::Ok || !ok {
            return None;
        }
        let (granule, hash) = gc_g_key(rel, &*g.pin, g.granule_id, 0);
        Some((FKey { granule, col: ph as u32, frame: fref[0] }, fref[1] as u16, hash))
    }
}
#[derive(Copy, Clone, Debug)]
pub struct GcInflatedFrame {
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub nstr: u32,
    pub f8: *mut f64,
    pub entry_bytes: usize,
}
pub(crate) unsafe fn gc_f_inflate_try(
    gb: &CSiftF2GranuleBuf,
    kind: c_int,
    col: u32,
    fr: u32,
) -> Result<GcInflatedFrame, sift_host::SiftError> {
    unsafe {
        let fcx = CACHE_CX.get().gc_f_cx;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(fcx);
        let res = (|| -> Result<GcInflatedFrame, SiftError> {
            let mut off = ptr::null_mut();
            let mut bytes = ptr::null_mut();
            let mut nstr = 0u32;
            let mut f8 = ptr::null_mut();
            let entry_bytes;
            let view = (&raw const gb.view).cast();
            if kind == SIFT_CELL_F8 as i32 {
                let mut eb = SiftErrBuf::default();
                let ptr_f = sift_host_alloc(fcx, ptr::null_mut(), SIFT_FRAME_ROWS * 8, 8, false, &mut eb);
                if ptr_f.is_null() {
                    return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
                }
                f8 = ptr_f.cast();
                (sift_rs_granule_frame_f8(view, col as i32, fr, ptr_f.cast()))?;
                entry_bytes = 96 + SIFT_FRAME_ROWS * 8;
            } else {
                let mut nstr_i = 0i32;
                (sift_rs_granule_frame_str(view, col as i32, fr, &mut off, &mut bytes, &mut nstr_i))?;
                let n = nstr_i as u32;
                let total_bytes = (*off.add(n as usize)) as usize;
                nstr = n;
                entry_bytes = 96 + (n as usize + 1) * 4 + total_bytes;
            }
            Ok(GcInflatedFrame { off, bytes, nstr, f8, entry_bytes })
        })();
        drop(_old_mcxt);
        res
    }
}
pub(crate) unsafe fn gc_f_free_bufs(HostFSlot { off, bytes_buf: bb, f8, .. }: HostFSlot) {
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
pub(crate) unsafe fn gc_f_install_unkept_try(slot: HostFSlot) -> Result<HostFSlot, SiftError> {
    unsafe {
        gc_f_drop_unkept();
        let cx = make_unkept_cx(c"sift f2 unkept frame", gc_fu_gone)?;
        let mut s = CACHE_CX.get();
        s.gc_fu_cx = cx.cast();
        CACHE_CX.set(s);
        gc_f_copy_keep_try(&*cx.cast(), slot)
    }
}
pub(crate) unsafe fn gc_f_copy_keep_try(cx: McxtRef<'_>, slot: HostFSlot) -> Result<HostFSlot, SiftError> {
    unsafe {
        if !slot.f8.is_null() {
            let f8 = crate::leaf::alloc_cx(cx, SIFT_FRAME_ROWS * size_of::<f64>(), false)?.cast();
            sift_pg_base::guard::copy_opt(slot.f8, f8, SIFT_FRAME_ROWS);
            return Ok(HostFSlot { f8, ..slot });
        }
        let count = slot.nstr as usize;
        let offsets = sift_pg_base::guard::opt_slice(slot.off, count + 1);
        let bytes = sift_pg_base::guard::opt_slice(slot.bytes_buf.cast::<u8>(), offsets[count] as usize);
        let off = crate::leaf::alloc_cx(cx, core::mem::size_of_val(offsets), false)?.cast();
        sift_pg_base::guard::copy_opt(offsets.as_ptr(), off, offsets.len());
        let bytes_buf = crate::leaf::copy_bytes_in_cx(cx, bytes)?.cast();
        Ok(HostFSlot { off, bytes_buf, ..slot })
    }
}
pub fn gc_b_init() {
    let cx = init_cache_kind(c"sift cache f2 table row pack blocks", &GC_B_KIND.0, true);
    let mut s = CACHE_CX.get();
    s.gc_b_cx = cx.cast();
    CACHE_CX.set(s);
}
pub(crate) fn gc_b_key(rel: &HostRel, pin: &CSiftF2PartPin, blk: u32) -> (BKey, bool, u32) {
    let (locator, hash) = cache_relation(rel);
    (BKey { locator, part_gen: pin.part_gen, header_blk: pin.desc.header_blk, blk }, pin.uncached.get(), hash)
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
                sift_cache_free(o.cast());
            }
        }
    }
}
pub(crate) unsafe fn gc_b_read_unkept_try(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    blk: u32,
) -> Result<*mut crate::row::pack::SiftRowPackBlkC, SiftError> {
    unsafe {
        gc_b_drop_unkept();
        let cx = make_unkept_cx(c"sift f2 unkept block", gc_bu_gone)?;
        let mut s = CACHE_CX.get();
        s.gc_bu_cx = cx.cast();
        CACHE_CX.set(s);
        let part = pin.part;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
        let res = row_pack_read_block_rs(rel, &*part.cast(), blk);
        drop(_old_mcxt);
        let blk_ptr = res?;
        let mut s2 = CACHE_CX.get();
        s2.gc_bu_blk = blk_ptr.cast();
        CACHE_CX.set(s2);
        Ok(blk_ptr)
    }
}
pub(crate) unsafe fn gc_b_read_cached_try(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    blk: u32,
) -> Result<*mut crate::row::pack::SiftRowPackBlkC, SiftError> {
    unsafe {
        let bcx = CACHE_CX.get().gc_b_cx;
        let part = pin.part;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(bcx);
        let res = row_pack_read_block_rs(rel, &*part.cast(), blk);
        drop(_old_mcxt);
        res
    }
}
pub(crate) unsafe fn locate_cached(
    rel: &sift_abi::HostRel,
    store: sift_pg_base::pg::borrow::PgRef<'_, crate::types::CSiftF2Store>,
    tid: u64,
) -> Result<Option<CSiftF2Loc>, SiftError> {
    let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
    let found = unsafe {
        locate_checked_packed_res(
            rel,
            store.as_ptr(),
            tid,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut loc,
            ptr::null_mut(),
        )?
    };
    Ok(found.then_some(loc))
}
