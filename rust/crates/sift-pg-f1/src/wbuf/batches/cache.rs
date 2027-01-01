use super::*;
pub(crate) fn sift_rs_cwbuf_batches(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    mcxt: Option<&HostMemCtx>,
    stamp: Option<&mut SiftXWaitC>,
) -> Result<Batches, SiftError> {
    let got = batches_read(index, entry, schema, None, mcxt, stamp.is_some(), false)?;
    if let Some(st) = stamp {
        *st = got.stamp;
    }
    Ok(got.batches)
}
pub unsafe extern "C" fn set_release_cb(arg: *mut c_void) {
    unsafe {
        let s = &mut *(arg as *mut BatchSet<'static>);
        s.refs -= 1;
        if s.refs == 0 && !s.kept {
            crate::abi::ws::sift_r3_mcxt_delete(s.cx.as_ptr());
        }
    }
}
fn set_drop(slot: usize) {
    let Some(s) = BCACHE.with(|cell| cell.borrow_mut().sets[slot].take()) else { return };
    // SAFETY: the slot owned the set. Readers that still hold it are counted in `refs`.
    unsafe {
        let sr = &mut *s.as_ptr();
        sr.kept = false;
        if sr.refs == 0 {
            sift_cache_delete_context(sr.cx.as_ptr());
        }
    }
}
/// The slot and age of the unread set used longest ago.
fn set_victim() -> Option<(usize, u64)> {
    BCACHE.with(|cell| {
        let sets = &cell.borrow().sets;
        // SAFETY: a filled slot owns a live set.
        let filled = sets.iter().enumerate().filter_map(|(i, s)| s.map(|s| (i, unsafe { s.as_ref() })));
        filled.filter(|(_, s)| s.refs == 0).map(|(i, s)| (i, s.used)).min_by_key(|&(_, used)| used)
    })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_oldest")]
pub extern "C" fn sets_cache_oldest(_ctx: Option<core::ptr::NonNull<c_void>>) -> u64 {
    set_victim().map_or(u64::MAX, |(_, used)| used)
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_evict")]
pub extern "C" fn sets_cache_evict(_ctx: Option<core::ptr::NonNull<c_void>>) -> bool {
    let Some((slot, _)) = set_victim() else {
        return false;
    };
    set_drop(slot);
    true
}
pub(crate) fn ensure_wbuf_cache_cxt(
    name: &'static core::ffi::CStr,
    register: unsafe fn(),
) -> Result<sift_pg_base::pg::McxtRef<'static>, SiftError> {
    unsafe {
        let cxt = cache_create_context_try(name)?;
        register();
        Ok(cxt)
    }
}
fn set_new(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
) -> Result<(NonNull<BatchSet<'static>>, McxtRef<'static>), SiftError> {
    let parent = match BCACHE.with(|c| c.borrow().sets_cxt) {
        Some(cx) => cx,
        None => {
            let cx = ensure_wbuf_cache_cxt(c"sift cache write buffer batches", cache_register_sets)?;
            BCACHE.with(|c| c.borrow_mut().sets_cxt = Some(cx));
            cx
        }
    };
    let serial = BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.serial += 1;
        c.serial
    });
    unsafe {
        let cx = allocset_cache_try(sift_pg_base::pg::context(ptr::null_mut()), c"sift cache write buffer batch set")?;
        let loc = index.locator();
        let mut set = BatchSet::new(cx, schema);
        set.db = loc.db_oid;
        set.rel = loc.rel_number;
        set.seg_gen = entry.r#gen;
        set.serial = serial;
        set.dirver = dirver;
        Ok((NonNull::from(cx.boxed(set)?.leak()), parent))
    }
}
fn stamp_new_dead(page: &PageBytes, st: &mut PageStamp<'_>, hs: usize, dk: &mut Vec<u64>) -> Result<bool, SiftError> {
    let n = wbuf_page_dead_list_impl(hs, page, 0, st.used, None)?;
    if (n as usize) < st.dpos.len() {
        return Ok(false);
    }
    let mut pos = vec![0u32; (n as usize).max(1)];
    let mut key = vec![0u64; (n as usize).max(1)];
    let _ = wbuf_page_dead_list_impl(hs, page, 0, st.used, Some((&mut pos[..n as usize], &mut key[..n as usize])))?;
    let mut old = st.dpos.iter().peekable();
    for (&p, &k) in pos[..n as usize].iter().zip(&key) {
        if old.next_if_eq(&&p).is_none() {
            dk.push(k);
        }
    }
    if old.next().is_some() {
        return Ok(false);
    }
    if n as usize > st.dpos.len() {
        st.dpos.clear();
        st.dpos.extend_from_slice(&pos[..n as usize])?;
    }
    Ok(true)
}
fn set_settle(s: &mut BatchSet<'_>, index: &HostRel) -> Result<bool, SiftError> {
    let mut dk = Vec::<u64>::new();
    let mut page: PageBytes = [0u8; BLCKSZ];
    unsafe {
        for l in 0..SIFT_LANES {
            let sl = &mut s.stamp[l];
            let hs = sl.hs;
            for st in sl.pages.iter_mut() {
                let lsn = read_wbuf_page_try(index, st.blk, s.seg_gen, &mut page)?;
                let ok = if stamp_same(index, hs, &page, st)? { true } else { stamp_new_dead(&page, st, hs, &mut dk)? };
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
        for &bp in s.batches.iter() {
            let b = bp.as_ref();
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
                cbatch_mark_dead_try(s.batches[pos].as_mut(), grp)?;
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
fn set_kept_for(index: &HostRel, entry: &SiftSegEntryC) -> Option<(usize, NonNull<BatchSet<'static>>)> {
    let loc = index.locator();
    BCACHE.with(|cell| {
        cell.borrow().sets.iter().enumerate().find_map(|(i, &s)| {
            // SAFETY: a filled slot owns a live set.
            let (s, sr) = s.map(|s| (s, unsafe { s.as_ref() }))?;
            (sr.rel == loc.rel_number && sr.db == loc.db_oid && sr.seg_gen == entry.r#gen).then_some((i, s))
        })
    })
}
pub fn sift_cwbuf_batches_forget(index: Option<&HostRel>) {
    let Some(idx) = index else { return };
    let loc = idx.locator();
    let to_drop: Vec<usize> = BCACHE.with(|cell| {
        let sets = &cell.borrow().sets;
        // SAFETY: a filled slot owns a live set.
        let kept = |i: usize| sets[i].map(|s| unsafe { s.as_ref() });
        (0..sets.len()).filter(|&i| kept(i).is_some_and(|s| s.rel == loc.rel_number && s.db == loc.db_oid)).collect()
    });
    for slot in to_drop {
        set_drop(slot);
    }
}
fn set_refresh(
    s: &mut BatchSet<'_>,
    r: &mut SiftCWbufReaderC,
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let schema_ptr = NonNull::from(schema);
        if s.schema != schema_ptr {
            for &bp in s.batches.iter() {
                (*bp.as_ptr()).schema = schema_ptr.as_ptr();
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
        let arena = gen_context_create_try()?;
        let f = fresh_read(arena.mcxt(), r, &mut lane, Some(&mut s.stamp))?;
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
    batches: Batches,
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
    let tmp_raw = crate::common::allocset_create(None, c"sift col write buffer batches")?.into_raw();
    unsafe {
        let s = {
            let _tmp = PgMemCtx::from_owned(tmp_raw);
            let _old_mcxt = PgMcxtGuard::switch(tmp_raw);
            let mut r = wbuf_open_lazy_impl(index, entry, schema, tmp_raw.as_ref())?;
            let mut existing = set_kept_for(index, entry);
            if let Some((slot, s)) = existing {
                let sr = s.as_ref();
                if sr.schema_hash != schema.hash || (sr.refs > 0 && sr.schema != NonNull::from(schema)) {
                    set_drop(slot);
                    existing = None;
                }
            }
            let mut refreshed = None;
            if let Some((slot, s)) = existing {
                match set_refresh(&mut *s.as_ptr(), &mut r, index, entry, schema, dirver) {
                    Ok(true) => refreshed = Some(s),
                    Ok(false) => set_drop(slot),
                    Err(e) => {
                        set_drop(slot);
                        return Err(e);
                    }
                }
            }
            if let Some(s) = refreshed {
                s
            } else {
                let (s, sets_cxt) = set_new(index, entry, schema, dirver)?;
                let sr = &mut *s.as_ptr();
                let arena = gen_context_create_try()?;
                let f = fresh_read(arena.mcxt(), &mut r, &mut sr.lane, Some(&mut sr.stamp))?;
                if !set_fill(sr, &mut r, &f)? {
                    return Err(corrupt_index(format!(
                        "A write buffer record of segment {} repeats an address.",
                        entry.r#gen
                    )));
                }
                crate::host::sift_cwbuf_decoded_note(index.as_ptr(), entry.r#gen, f.held.len() as u64);
                crate::leaf::write_buffer_hooks::MemoryContextSetParent(sr.cx.as_ptr(), sets_cxt.as_ptr());
                s
            }
        };
        let mcxt_p = mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
        let mut eb = SiftErrBuf::default();
        let st = sift_host_mcxt_register_cb(mcxt_p, set_release_cb, s.as_ptr().cast(), &mut eb);
        let sr = &mut *s.as_ptr();
        if !st.is_ok() {
            if !sr.kept && sr.refs == 0 {
                sift_cache_delete_context(sr.cx.as_ptr());
            }
            return Err(err_from_buf(st, &eb));
        }
        sr.refs += 1;
        if !sr.kept && !sr.batches.is_empty() {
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
            if victim.is_some() {
                set_drop(slot);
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
        let total_rows: i64 = sr.batches.iter().map(|bp| i64::from(bp.as_ref().nrows)).sum();
        let alloc_bytes = mcxt_mem_allocated(sr.cx);
        BCACHE.with(|cell| {
            cell.borrow_mut().last_set = SiftWbufSetStatsC {
                rows: total_rows,
                allocated: alloc_bytes,
                consumed: alloc_bytes,
                recbytes: sr.recbytes as i64,
                kept: i64::from(sr.kept),
                batches: sr.batches.len() as i64,
            };
        });
        sr.used = crate::host::sift_cache_tick();
        let stamp = if want_stamp { set_stamp(sr) } else { 0 };
        Ok(SharedBatchesOut {
            batches: sr.batches.to_vec(),
            tok: SiftCWbufTokenC { serial: sr.serial, fills: sr.fills },
            stamp,
        })
    }
}
#[cfg(feature = "testing")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_cwbuf_batches_shared(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
    mcxt: Option<&HostMemCtx>,
    tok: Option<&mut SiftCWbufTokenC>,
    stamp: Option<&mut u32>,
) -> Result<Batches, SiftError> {
    let got = cwbuf_batches_shared_impl(index, entry, schema, dirver, mcxt, stamp.is_some())?;
    if let Some(t) = tok {
        *t = got.tok;
    }
    if let Some(st) = stamp {
        *st = got.stamp;
    }
    Ok(got.batches)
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
        let loc = index.locator();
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
                let tmp_raw = crate::common::allocset_create(None, c"sift col write buffer plan")?.into_raw();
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
        Ok((SharedBatchesOut { batches: got.batches, tok: SiftCWbufTokenC::default(), stamp: got.scan_stamp }, true))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_cwbuf_batches_keys(
    index: &HostRel,
    eref: &SiftSegEntryC,
    schema: &SiftColSchema,
    dirver: u32,
    keys: Option<&SiftCWbufKeysC>,
    mcxt: Option<&HostMemCtx>,
    tok: Option<&mut SiftCWbufTokenC>,
    stamp: Option<&mut u32>,
) -> Result<(bool, Batches), SiftError> {
    let (got, is_partial) = cwbuf_batches_keys_ref(index, eref, schema, dirver, keys, mcxt, stamp.is_some())?;
    if let Some(t) = tok {
        *t = got.tok;
    }
    if let Some(st) = stamp {
        *st = got.stamp;
    }
    Ok((is_partial, got.batches))
}
