use super::*;
use sift_abi::ffi::CRelFileLocator;
pub(crate) unsafe fn sift_rs_cwbuf_batches(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    n: &mut c_int,
    stamp: *mut SiftXWaitC,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let got = batches_read(&*index, &*entry, &*schema, None, mcxt.as_ref(), !stamp.is_null(), false)?;
        sift_pg_base::guard::write_opt(stamp, got.stamp);
        (*n, *out) = (got.n, got.batches);
        Ok(())
    }
}
pub unsafe extern "C" fn set_release_cb(arg: *mut c_void) {
    unsafe {
        let s = &mut *(arg as *mut BatchSetC);
        s.refs -= 1;
        if s.refs == 0 && !s.kept {
            crate::abi::ws::sift_r3_mcxt_delete(s.cx);
        }
    }
}
fn set_drop(s: NonNull<BatchSetC>) {
    BCACHE.with(|cell| {
        for slot in &mut cell.borrow_mut().sets {
            if *slot == Some(s) {
                *slot = None;
            }
        }
    });
    unsafe {
        let sr = &mut *s.as_ptr();
        sr.kept = false;
        if sr.refs == 0 {
            sift_cache_delete_context(sr.cx);
        }
    }
}
fn set_victim() -> Option<NonNull<BatchSetC>> {
    BCACHE.with(|cell| {
        let c = cell.borrow();
        let mut lru: Option<NonNull<BatchSetC>> = None;
        unsafe {
            for &opt in &c.sets {
                let Some(s) = opt else { continue };
                let sr = s.as_ref();
                if sr.refs == 0 && lru.is_none_or(|cur| sr.used < cur.as_ref().used) {
                    lru = Some(s);
                }
            }
        }
        lru
    })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_oldest")]
pub extern "C" fn sets_cache_oldest(_ctx: *mut c_void) -> u64 {
    set_victim().map_or(u64::MAX, |s| unsafe { s.as_ref().used })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_evict")]
pub extern "C" fn sets_cache_evict(_ctx: *mut c_void) -> bool {
    let Some(s) = set_victim() else {
        return false;
    };
    set_drop(s);
    true
}
pub(crate) fn ensure_wbuf_cache_cxt(
    name: &'static core::ffi::CStr,
    register: unsafe fn(),
) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        let cxt = cache_create_context_try(name.as_ptr())?;
        register();
        Ok(cxt)
    }
}
fn set_new(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
) -> Result<NonNull<BatchSetC>, SiftError> {
    if BCACHE.with(|c| c.borrow().sets_cxt.is_null()) {
        let cxt = ensure_wbuf_cache_cxt(c"sift cache write buffer batches", cache_register_sets)?;
        BCACHE.with(|c| c.borrow_mut().sets_cxt = cxt);
    }
    let serial = BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.serial += 1;
        c.serial
    });
    unsafe {
        let cx = allocset_cache_try(ptr::null_mut(), c"sift cache write buffer batch set".as_ptr())?;
        let s_ptr = pg_alloc(cx, size_of::<BatchSetC>(), 8, true)? as *mut BatchSetC;
        let mut loc = CRelFileLocator::default();
        rel_locator(index.as_ptr().cast(), &mut loc);
        let sr = &mut *s_ptr;
        sr.cx = cx;
        sr.schema = schema;
        sr.schema_hash = schema.hash;
        sr.db = loc.db_oid;
        sr.rel = loc.rel_number;
        sr.seg_gen = entry.r#gen;
        sr.serial = serial;
        sr.dirver = dirver;
        for l in 0..SIFT_LANES {
            sr.lane[l] = WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 };
            sr.stamp[l].cx = cx;
        }
        Ok(NonNull::new_unchecked(s_ptr))
    }
}
fn stamp_new_dead(
    page: &PageBytes,
    st: &mut PageStampC,
    hs: usize,
    cx: Option<&HostMemCtx>,
    dk: &mut Vec<u64>,
) -> Result<bool, SiftError> {
    let n = wbuf_page_dead_list_impl(hs, page, 0, st.used, None)?;
    if n < st.dead {
        return Ok(false);
    }
    let mut pos = vec![0u32; (n as usize).max(1)];
    let mut key = vec![0u64; (n as usize).max(1)];
    let _ = wbuf_page_dead_list_impl(hs, page, 0, st.used, Some((&mut pos[..n as usize], &mut key[..n as usize])))?;
    unsafe {
        let old_dpos = crate::guard::opt_slice(st.dpos, st.dead as usize);
        let mut old = 0usize;
        for i in 0..(n as usize) {
            if old < old_dpos.len() && old_dpos[old] == pos[i] {
                old += 1;
                continue;
            }
            dk.push(key[i]);
        }
        if old != st.dead as usize {
            return Ok(false);
        }
        if n > st.dead {
            let bytes = (n as usize) * size_of::<u32>();
            let cx_p = cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
            st.dpos = if st.dpos.is_null() {
                pg_alloc(cx_p, bytes, 8, false)?.cast()
            } else {
                pg_realloc(st.dpos.cast(), bytes)?.cast()
            };
            sift_pg_base::guard::copy_opt(pos.as_ptr(), st.dpos, n as usize);
            st.dead = n;
        }
        Ok(true)
    }
}
fn set_settle(s: &mut BatchSetC, index: &HostRel) -> Result<bool, SiftError> {
    let mut dk = Vec::<u64>::new();
    let mut page: PageBytes = [0u8; BLCKSZ];
    unsafe {
        for l in 0..SIFT_LANES {
            let sl = &mut s.stamp[l];
            let (hs, cx) = (sl.hs, sl.cx.as_ref());
            let stamps = crate::guard::opt_slice_mut(sl.p, sl.n.max(0) as usize);
            for st in stamps {
                let lsn = read_wbuf_page_try(index.as_ptr(), st.blk, s.seg_gen, page.as_mut_ptr())?;
                let ok =
                    if stamp_same(index, hs, &page, st)? { true } else { stamp_new_dead(&page, st, hs, cx, &mut dk)? };
                st.lsn = lsn;
                if !ok {
                    return Ok(false);
                }
            }
        }
        if dk.is_empty() {
            return Ok(true);
        }
        if s.dups || s.refs > 0 {
            return Ok(false);
        }
        let (mut rows, mut dead) = (0u64, 0u64);
        for &bp in crate::guard::opt_slice(s.b, s.n.max(0) as usize) {
            let b = &*bp;
            rows += u64::from(b.nrows);
            dead += u64::from(b.ndead);
        }
        if dead + (dk.len() as u64) > rows / 2 + 1024 {
            return Ok(false);
        }
        dk.sort_unstable();
        for grp in dk.chunk_by(|&a, &b| block_sb(key_block(a)) == block_sb(key_block(b))) {
            let sb = block_sb(key_block(grp[0]));
            let (pos, found) = set_find(s, sb);
            if found {
                cbatch_mark_dead_try(*s.b.add(pos), grp.as_ptr(), grp.len() as i32)?;
            }
        }
    }
    s.serial = BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.serial += 1;
        c.serial
    });
    Ok(true)
}
fn set_kept_for(index: &HostRel, entry: &SiftSegEntryC) -> Option<NonNull<BatchSetC>> {
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.as_ptr().cast(), &mut loc);
        BCACHE.with(|cell| {
            cell.borrow().sets.iter().flatten().copied().find(|&s| {
                let sr = s.as_ref();
                sr.rel == loc.rel_number && sr.db == loc.db_oid && sr.seg_gen == entry.r#gen
            })
        })
    }
}
pub unsafe fn sift_cwbuf_batches_forget(index: *mut HostRel) {
    let to_drop: Vec<_> = unsafe {
        let Some(idx) = index.as_ref() else { return };
        let mut loc = CRelFileLocator::default();
        rel_locator(idx.as_ptr().cast(), &mut loc);
        BCACHE.with(|cell| {
            cell.borrow()
                .sets
                .iter()
                .flatten()
                .copied()
                .filter(|&s| {
                    let sr = s.as_ref();
                    sr.rel == loc.rel_number && sr.db == loc.db_oid
                })
                .collect()
        })
    };
    for s in to_drop {
        set_drop(s);
    }
}
fn set_refresh(
    s: &mut BatchSetC,
    r: &mut SiftCWbufReaderC,
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let schema_ptr = ptr::from_ref(schema);
        if s.schema != schema_ptr {
            for &bp in crate::guard::opt_slice(s.b, s.n.max(0) as usize) {
                (*bp).schema = schema_ptr;
            }
            s.schema = schema_ptr;
        }
        if s.dirver != dirver {
            if !set_settle(s, index)? {
                return Ok(false);
            }
            s.dirver = s.dirver.max(dirver);
        }
        let mut lane = s.lane;
        let f = fresh_read(r, &mut lane, Some(&mut s.stamp))?;
        if s.stamp.iter().any(|sl| sl.stale) {
            return Ok(false);
        }
        if f.held.is_empty() {
            return Ok(true);
        }
        if s.refs > 0 || !set_fill(s, r, &f)? {
            return Ok(false);
        }
        s.lane = lane;
        s.fills += 1;
        crate::host::sift_cwbuf_decoded_note(index.as_ptr(), entry.r#gen, f.held.len() as u64);
        Ok(true)
    }
}
struct SharedBatchesOut {
    batches: *mut *mut SiftColBatchC,
    n: c_int,
    tok: SiftCWbufTokenC,
    stamp: u32,
}
fn cwbuf_batches_shared_impl(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
    mcxt: Option<&HostMemCtx>,
    want_stamp: bool,
) -> Result<SharedBatchesOut, SiftError> {
    let tmp_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer batches")?;
    unsafe {
        let s = {
            let _tmp = PgMemCtx::from_owned(tmp_raw);
            let _old_mcxt = PgMcxtGuard::switch(tmp_raw);
            let mut r = wbuf_open_lazy_impl(index, entry, schema, tmp_raw.as_ref())?;
            let mut existing = set_kept_for(index, entry);
            if let Some(s) = existing {
                let sr = s.as_ref();
                if sr.schema_hash != schema.hash || (sr.refs > 0 && sr.schema != ptr::from_ref(schema)) {
                    set_drop(s);
                    existing = None;
                }
            }
            let mut refreshed = None;
            if let Some(s) = existing {
                match set_refresh(&mut *s.as_ptr(), &mut r, index, entry, schema, dirver) {
                    Ok(true) => refreshed = Some(s),
                    Ok(false) => set_drop(s),
                    Err(e) => {
                        set_drop(s);
                        return Err(e);
                    }
                }
            }
            if let Some(s) = refreshed {
                s
            } else {
                let s = set_new(index, entry, schema, dirver)?;
                let sr = &mut *s.as_ptr();
                let f = fresh_read(&mut r, &mut sr.lane, Some(&mut sr.stamp))?;
                if !set_fill(sr, &mut r, &f)? {
                    return Err(corrupt_index(format!(
                        "A write buffer record of segment {} repeats an address.",
                        entry.r#gen
                    )));
                }
                let sets_cxt = BCACHE.with(|c| c.borrow().sets_cxt);
                crate::host::sift_cwbuf_decoded_note(index.as_ptr(), entry.r#gen, f.held.len() as u64);
                crate::leaf::write_buffer_hooks::MemoryContextSetParent(sr.cx, sets_cxt);
                s
            }
        };
        let mcxt_p = mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
        let mut eb = SiftErrBuf::default();
        let st = sift_host_mcxt_register_cb(mcxt_p, set_release_cb, s.as_ptr().cast(), &mut eb);
        let sr = &mut *s.as_ptr();
        if !st.is_ok() {
            if !sr.kept && sr.refs == 0 {
                sift_cache_delete_context(sr.cx);
            }
            return Err(err_from_buf(st, &eb));
        }
        sr.refs += 1;
        if !sr.kept && sr.n > 0 {
            let (slot, victim) = BCACHE.with(|cell| {
                let c = cell.borrow();
                let mut slot = 0usize;
                for i in 0..BATCH_SETS {
                    let Some(si) = c.sets[i] else {
                        slot = i;
                        break;
                    };
                    if let Some(ss) = c.sets[slot]
                        && si.as_ref().used < ss.as_ref().used
                    {
                        slot = i;
                    }
                }
                (slot, c.sets[slot])
            });
            if let Some(v) = victim {
                set_drop(v);
            }
            BCACHE.with(|cell| cell.borrow_mut().sets[slot] = Some(s));
            sr.kept = true;
            match cache_commit_try() {
                Ok(true) => {}
                Ok(false) => {
                    BCACHE.with(|cell| cell.borrow_mut().sets[slot] = None);
                    sr.kept = false;
                }
                Err(e) => {
                    BCACHE.with(|cell| cell.borrow_mut().sets[slot] = None);
                    sr.kept = false;
                    return Err(e);
                }
            }
        }
        let total_rows: i64 =
            crate::guard::opt_slice(sr.b, sr.n.max(0) as usize).iter().map(|&bp| i64::from((*bp).nrows)).sum();
        let alloc_bytes = mcxt_mem_allocated(sr.cx);
        BCACHE.with(|cell| {
            cell.borrow_mut().last_set = SiftWbufSetStatsC {
                rows: total_rows,
                allocated: alloc_bytes,
                consumed: alloc_bytes,
                recbytes: sr.recbytes as i64,
                kept: i64::from(sr.kept),
                batches: i64::from(sr.n),
            };
        });
        sr.used = crate::host::sift_cache_tick();
        let stamp = if want_stamp { set_stamp(sr) } else { 0 };
        let nb = sr.n.max(0) as usize;
        let batches =
            pg_alloc(mcxt_p, nb.max(1) * size_of::<*mut SiftColBatchC>(), 8, false)? as *mut *mut SiftColBatchC;
        if nb > 0 {
            sift_pg_base::guard::copy_opt(sr.b, batches, nb);
        }
        Ok(SharedBatchesOut { batches, n: sr.n, tok: SiftCWbufTokenC { serial: sr.serial, fills: sr.fills }, stamp })
    }
}
#[cfg(feature = "testing")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_cwbuf_batches_shared(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    dirver: u32,
    mcxt: *mut HostMemCtx,
    n: &mut c_int,
    tok: *mut SiftCWbufTokenC,
    stamp: *mut u32,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let got = cwbuf_batches_shared_impl(&*index, entry, &*schema, dirver, mcxt.as_ref(), !stamp.is_null())?;
        sift_pg_base::guard::write_opt(tok, got.tok);
        sift_pg_base::guard::write_opt(stamp, got.stamp);
        (*n, *out) = (got.n, got.batches);
        Ok(())
    }
}
fn cwbuf_batches_keys_ref(
    index: &HostRel,
    eref: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
    keys: Option<&SiftCWbufKeysC>,
    mcxt: Option<&HostMemCtx>,
    want_stamp: bool,
) -> Result<(SharedBatchesOut, bool), SiftError> {
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.as_ptr().cast(), &mut loc);
        let mut read_whole = keys.is_none()
            || u16::from(eref.format) < SIFT_COL_FORMAT_WBUFKEY as u16
            || set_kept_for(index, eref).is_some()
            || BCACHE.with(|cell| {
                cell.borrow()
                    .written
                    .iter()
                    .any(|w| w.seg_gen == eref.r#gen && w.rel == loc.rel_number && w.db == loc.db_oid)
            });
        if !read_whole {
            let found_kr = BCACHE.with(|cell| {
                cell.borrow()
                    .key_reads
                    .iter()
                    .find(|k| k.seg_gen == eref.r#gen && k.rel == loc.rel_number && k.db == loc.db_oid)
                    .copied()
            });
            if let Some(k) = found_kr {
                read_whole = k.spent + k.last >= k.recs;
            } else {
                let tmp_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer plan")?;
                let _tmp = PgMemCtx::from_owned(tmp_raw);
                let _old_mcxt = PgMcxtGuard::switch(tmp_raw);
                let mut r = wbuf_open_impl(index, eref, schema, tmp_raw.as_ref())?;
                wbuf_reader_keys(&mut r, keys);
                wbuf_keys_plan_impl(&mut r)?;
                read_whole = r.read_recs * 2 > r.page_recs;
            }
        }
        if read_whole {
            return Ok((cwbuf_batches_shared_impl(index, eref, schema, dirver, mcxt, want_stamp)?, false));
        }
        let got = batches_read(index, eref, schema, keys, mcxt, false, want_stamp)?;
        crate::host::sift_cwbuf_decoded_note(index.as_ptr(), eref.r#gen, got.kr.decoded);
        BCACHE.with(|cell| {
            let mut c = cell.borrow_mut();
            let idx = c
                .key_reads
                .iter()
                .position(|k| k.seg_gen == eref.r#gen && k.rel == loc.rel_number && k.db == loc.db_oid)
                .unwrap_or_else(|| {
                    let best = (0..KEY_READS).min_by_key(|&i| c.key_reads[i].used).unwrap_or(0);
                    c.key_reads[best] =
                        KeyReads { db: loc.db_oid, rel: loc.rel_number, seg_gen: eref.r#gen, ..KeyReads::default() };
                    best
                });
            c.key_reads_clock += 1;
            let clk = c.key_reads_clock;
            let k = &mut c.key_reads[idx];
            k.spent += got.kr.read_recs;
            k.last = got.kr.read_recs;
            k.recs = got.kr.page_recs;
            k.used = clk;
        });
        Ok((
            SharedBatchesOut { batches: got.batches, n: got.n, tok: SiftCWbufTokenC::default(), stamp: got.scan_stamp },
            true,
        ))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_cwbuf_batches_keys(
    index: *mut HostRel,
    eref: &SiftSegEntryC,
    schema: *const SiftColSchema,
    dirver: u32,
    keys: *const SiftCWbufKeysC,
    mcxt: *mut HostMemCtx,
    n: &mut c_int,
    tok: *mut SiftCWbufTokenC,
    stamp: *mut u32,
    partial: &mut bool,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let (got, is_partial) =
            cwbuf_batches_keys_ref(&*index, eref, &*schema, dirver, keys.as_ref(), mcxt.as_ref(), !stamp.is_null())?;
        *partial = is_partial;
        sift_pg_base::guard::write_opt(tok, got.tok);
        sift_pg_base::guard::write_opt(stamp, got.stamp);
        (*n, *out) = (got.n, got.batches);
        Ok(())
    }
}
