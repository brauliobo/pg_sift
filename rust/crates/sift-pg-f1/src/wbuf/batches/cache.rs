use super::*;
use crate::common::host_out;
use sift_abi::ffi::CRelFileLocator;
pub(crate) unsafe fn sift_rs_cwbuf_batches(
    index: *mut sift_abi::HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    mcxt: *mut HostMemCtx,
    n: &mut c_int,
    stamp: *mut SiftXWaitC,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), sift_host::SiftError> {
    let mut kr = KeyRead::default();
    let b = unsafe {
        batches_read(crate::wbuf::batches::BatchesReadArgs {
            index,
            entry: &*entry,
            schema,
            keys: ptr::null(),
            mcxt,
            n_out: &mut *n,
            stamp,
            scan_stamp: ptr::null_mut(),
            kr: &mut kr,
        })?
    };
    *out = b;
    Ok(())
}
pub unsafe extern "C" fn set_release_cb(arg: *mut c_void) {
    let s = unsafe { &mut *(arg as *mut BatchSetC) };
    s.refs -= 1;
    if s.refs == 0 && !s.kept {
        unsafe { sift_r3_mcxt_delete(s.cx) };
    }
}
unsafe fn set_drop(s: *mut BatchSetC) {
    BCACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        for slot in &mut c.sets {
            if *slot == s {
                *slot = ptr::null_mut();
            }
        }
    });
    unsafe {
        (*s).kept = false;
        if (*s).refs == 0 {
            sift_cache_delete_context((*s).cx);
        }
    }
}
fn set_victim() -> *mut BatchSetC {
    unsafe {
        BCACHE.with(|cell| {
            let c = cell.borrow();
            let mut lru: *mut BatchSetC = ptr::null_mut();
            for &s in &c.sets {
                if !s.is_null() {
                    let sr = &*s;
                    if sr.refs == 0 && (lru.is_null() || { sr.used < (*lru).used }) {
                        lru = s;
                    }
                }
            }
            lru
        })
    }
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_oldest")]
pub extern "C" fn sets_cache_oldest(_ctx: *mut c_void) -> u64 {
    let s = set_victim();
    if s.is_null() {
        u64::MAX
    } else {
        unsafe { (*s).used }
    }
}
#[unsafe(export_name = "sift_rs_f1_wbuf_sets_cache_evict")]
pub extern "C" fn sets_cache_evict(_ctx: *mut c_void) -> bool {
    let s = set_victim();
    if s.is_null() {
        return false;
    }
    unsafe { set_drop(s) };
    true
}
pub(crate) fn ensure_wbuf_cache_cxt(
    name: &'static core::ffi::CStr,
    register: unsafe fn(),
) -> Result<*mut HostMemCtx, SiftError> {
    let cxt: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| unsafe {
        cache_create_context_try(name.as_ptr(), output, err)
    })?;
    unsafe { register() };
    Ok(cxt)
}
unsafe fn set_new(
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    dirver: u32,
) -> Result<*mut BatchSetC, SiftError> {
    unsafe {
        let need_init = BCACHE.with(|c| c.borrow().sets_cxt.is_null());
        if need_init {
            let cxt =
                ensure_wbuf_cache_cxt(c"sift cache write buffer batches", cache_register_sets)?;
            BCACHE.with(|c| c.borrow_mut().sets_cxt = cxt);
        }
        let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
            allocset_cache_try(
                ptr::null_mut(),
                c"sift cache write buffer batch set".as_ptr(),
                output,
                err,
            )
        })?;
        let s = pg_alloc(cx, size_of::<BatchSetC>(), 8, true)? as *mut BatchSetC;
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
        let serial = BCACHE.with(|cell| {
            let mut c = cell.borrow_mut();
            c.serial += 1;
            c.serial
        });
        let sr = &mut *s;
        sr.cx = cx;
        sr.schema = schema;
        sr.schema_hash = (*schema).hash;
        sr.db = loc.db_oid;
        sr.rel = loc.rel_number;
        sr.seg_gen = entry.r#gen;
        sr.serial = serial;
        sr.dirver = dirver;
        for l in 0..SIFT_LANES {
            sr.lane[l] = WbufLaneC {
                blk: INVALID_BLOCK_NUMBER,
                pos: 0,
            };
            sr.stamp[l].cx = cx;
        }
        Ok(s)
    }
}
unsafe fn stamp_new_dead(
    index: *mut sift_abi::HostRel,
    page: *mut u8,
    st: &mut PageStampC,
    sl: &StampListC,
    dk: &mut Vec<u64>,
) -> Result<bool, SiftError> {
    unsafe {
        let n = wbuf_page_dead_list_impl(WbufPageDeadListImplArgs {
            index,
            hs: sl.hs,
            page,
            from: 0,
            upto: st.used,
            pos: ptr::null_mut(),
            key: ptr::null_mut(),
            cap: 0,
        })?;
        if n < st.dead {
            return Ok(false);
        }
        let mut pos = vec![0u32; (n as usize).max(1)];
        let mut key = vec![0u64; (n as usize).max(1)];
        let _ = wbuf_page_dead_list_impl(WbufPageDeadListImplArgs {
            index,
            hs: sl.hs,
            page,
            from: 0,
            upto: st.used,
            pos: pos.as_mut_ptr(),
            key: key.as_mut_ptr(),
            cap: n,
        })?;
        let mut old = 0u32;
        for i in 0..(n as usize) {
            if old < st.dead {
                if *st.dpos.add(old as usize) == pos[i] {
                    old += 1;
                    continue;
                }
            }
            dk.push(key[i]);
        }
        if old != st.dead {
            return Ok(false);
        }
        if n > st.dead {
            let bytes = (n as usize) * size_of::<u32>();
            st.dpos = if st.dpos.is_null() {
                pg_alloc(sl.cx, bytes, 8, false)?.cast()
            } else {
                pg_realloc(st.dpos.cast(), bytes)?.cast()
            };
            ptr::copy_nonoverlapping(pos.as_ptr(), st.dpos, n as usize);
            st.dead = n;
        }
        Ok(true)
    }
}
unsafe fn set_settle(s: &mut BatchSetC, index: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe {
        let mut dk = Vec::<u64>::new();
        let mut page = vec![0u8; BLCKSZ];
        for l in 0..SIFT_LANES {
            let sl = &mut s.stamp[l];
            let hs = sl.hs;
            let sl_ro = StampListC {
                index: sl.index,
                hs: sl.hs,
                cx: sl.cx,
                p: sl.p,
                n: sl.n,
                cap: sl.cap,
                stale: sl.stale,
            };
            for i in 0..(sl.n as usize) {
                let st = &mut *sl.p.add(i);
                let lsn = read_wbuf_page_try(index, st.blk, s.seg_gen, page.as_mut_ptr())?;
                let ok = if stamp_same(index, hs, page.as_mut_ptr(), st)? {
                    true
                } else {
                    stamp_new_dead(index, page.as_mut_ptr(), st, &sl_ro, &mut dk)?
                };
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
        let mut rows: u64 = 0;
        let mut dead: u64 = 0;
        for i in 0..(s.n as usize) {
            let b = &**s.b.add(i);
            rows += u64::from(b.nrows);
            dead += u64::from(b.ndead);
        }
        if dead + (dk.len() as u64) > rows / 2 + 1024 {
            return Ok(false);
        }
        dk.sort_unstable();
        let mut i = 0usize;
        while i < dk.len() {
            let sb = block_sb(key_block(dk[i]));
            let mut j = i;
            while j < dk.len() && block_sb(key_block(dk[j])) == sb {
                j += 1;
            }
            let (pos, found) = set_find(s, sb);
            if found {
                cbatch_mark_dead_try(*s.b.add(pos), dk.as_ptr().add(i), (j - i) as i32)?;
            }
            i = j;
        }
        s.serial = BCACHE.with(|cell| {
            let mut c = cell.borrow_mut();
            c.serial += 1;
            c.serial
        });
        Ok(true)
    }
}
unsafe fn set_kept_for(index: *mut sift_abi::HostRel, entry: &SiftSegEntryC) -> *mut BatchSetC {
    let mut loc = CRelFileLocator::default();
    unsafe { rel_locator(index.cast(), &mut loc) };
    BCACHE.with(|cell| {
        let c = cell.borrow();
        for &s in &c.sets {
            if !s.is_null() {
                let sr = unsafe { &*s };
                if sr.rel == loc.rel_number && sr.db == loc.db_oid && sr.seg_gen == entry.r#gen {
                    return s;
                }
            }
        }
        ptr::null_mut()
    })
}
pub unsafe fn sift_cwbuf_batches_forget(index: *mut sift_abi::HostRel) {
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
        let mut to_drop = Vec::<*mut BatchSetC>::new();
        BCACHE.with(|cell| {
            let c = cell.borrow();
            for &s in &c.sets {
                if !s.is_null() {
                    let sr = &*s;
                    if sr.rel == loc.rel_number && sr.db == loc.db_oid {
                        to_drop.push(s);
                    }
                }
            }
        });
        for s in to_drop {
            set_drop(s);
        }
    }
}
unsafe fn set_refresh(
    s: &mut BatchSetC,
    r: &mut SiftCWbufReaderC,
    index: *mut sift_abi::HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    dirver: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if s.schema != schema {
            for i in 0..(s.n as usize) {
                (**s.b.add(i)).schema = schema;
            }
            s.schema = schema;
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
        crate::host::sift_cwbuf_decoded_note(index, entry.r#gen, f.held.len() as u64);
        Ok(true)
    }
}
struct CwbufBatchesSharedImplArgs<'a0, 'a1> {
    index: *mut sift_abi::HostRel,
    entry: &'a0 SiftSegEntryC,
    schema: *const SiftColSchema,
    dirver: u32,
    mcxt: *mut HostMemCtx,
    n_out: &'a1 mut c_int,
    tok: *mut SiftCWbufTokenC,
    stamp: *mut u32,
}
unsafe fn cwbuf_batches_shared_impl(
    CwbufBatchesSharedImplArgs {
        index,
        entry,
        schema,
        dirver,
        mcxt,
        n_out,
        tok,
        stamp,
    }: CwbufBatchesSharedImplArgs<'_, '_>,
) -> Result<*mut *mut SiftColBatchC, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let tmp =
            crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer batches")?;
        let old = sift_r3_mcxt_switch(tmp);
        let res = (|| -> Result<*mut BatchSetC, SiftError> {
            let r = wbuf_open_lazy_impl(index, entry, schema, tmp)?;
            let mut s = set_kept_for(index, entry);
            if !s.is_null() {
                let mismatch =
                    (*s).schema_hash != (*schema).hash || ((*s).refs > 0 && (*s).schema != schema);
                if mismatch {
                    set_drop(s);
                    s = ptr::null_mut();
                }
            }
            if !s.is_null() {
                match set_refresh(&mut *s, &mut *r, index, entry, schema, dirver) {
                    Ok(true) => return Ok(s),
                    Ok(false) => {
                        set_drop(s);
                    }
                    Err(e) => {
                        set_drop(s);
                        return Err(e);
                    }
                }
            }
            let s = set_new(index, entry, schema, dirver)?;
            let sr = &mut *s;
            let f = fresh_read(&mut *r, &mut sr.lane, Some(&mut sr.stamp))?;
            if !set_fill(sr, &mut *r, &f)? {
                return Err(corrupt_index(format!(
                    "A write buffer record of segment {} repeats an address.",
                    entry.r#gen
                )));
            }
            {
                crate::host::sift_cwbuf_decoded_note(index, entry.r#gen, f.held.len() as u64);
                let sets_cxt = BCACHE.with(|c| c.borrow().sets_cxt);
                crate::leaf::write_buffer_hooks::MemoryContextSetParent(sr.cx, sets_cxt);
            }
            Ok(s)
        })();
        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);
        let s = res?;
        let st = sift_host_mcxt_register_cb(mcxt, set_release_cb, s.cast(), &mut eb);
        if !st.is_ok() {
            if !(*s).kept && (*s).refs == 0 {
                sift_cache_delete_context((*s).cx);
            }
            return Err(err_from_buf(st, &eb));
        }
        let sr = &mut *s;
        sr.refs += 1;
        if !sr.kept && sr.n > 0 {
            let (slot, victim) = BCACHE.with(|cell| {
                let c = cell.borrow();
                let mut slot = 0usize;
                for i in 0..BATCH_SETS {
                    if c.sets[i].is_null() {
                        slot = i;
                        break;
                    }
                    if !c.sets[slot].is_null() {
                        if (*c.sets[i]).used < (*c.sets[slot]).used {
                            slot = i;
                        }
                    }
                }
                (slot, c.sets[slot])
            });
            if !victim.is_null() {
                set_drop(victim);
            }
            BCACHE.with(|cell| cell.borrow_mut().sets[slot] = s);
            sr.kept = true;
            let mut keep = true;
            let st = cache_commit_try(&mut keep, &mut eb);
            if !st.is_ok() {
                BCACHE.with(|cell| cell.borrow_mut().sets[slot] = ptr::null_mut());
                sr.kept = false;
                return Err(err_from_buf(st, &eb));
            }
            if !keep {
                BCACHE.with(|cell| cell.borrow_mut().sets[slot] = ptr::null_mut());
                sr.kept = false;
            }
        }
        let mut total_rows: i64 = 0;
        for i in 0..(sr.n as usize) {
            total_rows += i64::from((**sr.b.add(i)).nrows);
        }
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
        if !stamp.is_null() {
            *stamp = set_stamp(sr);
        }
        *n_out = sr.n;
        if !tok.is_null() {
            *tok = SiftCWbufTokenC {
                serial: sr.serial,
                fills: sr.fills,
            };
        }
        let nb = sr.n.max(0) as usize;
        let out = pg_alloc(mcxt, nb.max(1) * size_of::<*mut SiftColBatchC>(), 8, false)?
            as *mut *mut SiftColBatchC;
        if nb > 0 {
            ptr::copy_nonoverlapping(sr.b, out, nb);
        }
        Ok(out)
    }
}
#[cfg(feature = "testing")]
pub(crate) struct SiftRsCwbufBatchesSharedArgs<'a0, 'a1, 'a2> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) entry: &'a0 SiftSegEntryC,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) dirver: u32,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) n: &'a1 mut c_int,
    pub(crate) tok: *mut SiftCWbufTokenC,
    pub(crate) stamp: *mut u32,
    pub(crate) out: &'a2 mut *mut *mut SiftColBatchC,
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_cwbuf_batches_shared(
    SiftRsCwbufBatchesSharedArgs {
        index,
        entry,
        schema,
        dirver,
        mcxt,
        n,
        tok,
        stamp,
        out,
    }: SiftRsCwbufBatchesSharedArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let b = cwbuf_batches_shared_impl(CwbufBatchesSharedImplArgs {
            index,
            entry,
            schema,
            dirver,
            mcxt,
            n_out: &mut *n,
            tok,
            stamp,
        })?;
        *out = b;
        Ok(())
    }
}
pub(crate) struct SiftRsCwbufBatchesKeysArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) eref: &'a0 SiftSegEntryC,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) dirver: u32,
    pub(crate) keys: *const SiftCWbufKeysC,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) n: &'a1 mut c_int,
    pub(crate) tok: *mut SiftCWbufTokenC,
    pub(crate) stamp: *mut u32,
    pub(crate) partial: &'a2 mut bool,
    pub(crate) out: &'a3 mut *mut *mut SiftColBatchC,
}
pub(crate) unsafe fn sift_rs_cwbuf_batches_keys(
    SiftRsCwbufBatchesKeysArgs {
        index,
        eref,
        schema,
        dirver,
        keys,
        mcxt,
        n,
        tok,
        stamp,
        partial,
        out,
    }: SiftRsCwbufBatchesKeysArgs<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *partial = false;
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
        let mut read_whole = keys.is_null()
            || u16::from(eref.format) < SIFT_COL_FORMAT_WBUFKEY as u16
            || !set_kept_for(index, eref).is_null()
            || BCACHE.with(|cell| {
                let c = cell.borrow();
                c.written.iter().any(|w| {
                    w.seg_gen == eref.r#gen && w.rel == loc.rel_number && w.db == loc.db_oid
                })
            });
        if !read_whole {
            let found_kr = BCACHE.with(|cell| {
                let c = cell.borrow();
                c.key_reads
                    .iter()
                    .find(|k| {
                        k.seg_gen == eref.r#gen && k.rel == loc.rel_number && k.db == loc.db_oid
                    })
                    .copied()
            });
            if let Some(k) = found_kr {
                read_whole = k.spent + k.last >= k.recs;
            } else {
                let tmp =
                    crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer plan")?;
                let old = sift_r3_mcxt_switch(tmp);
                let plan_res = (|| -> Result<bool, SiftError> {
                    let r = wbuf_open_impl(index, eref, schema, tmp)?;
                    wbuf_reader_keys(&mut *r, keys);
                    wbuf_keys_plan_impl(&mut *r)?;
                    Ok((*r).read_recs * 2 > (*r).page_recs)
                })();
                sift_r3_mcxt_switch(old);
                sift_r3_mcxt_delete(tmp);
                read_whole = plan_res?;
            }
        }
        if read_whole {
            let b = cwbuf_batches_shared_impl(CwbufBatchesSharedImplArgs {
                index,
                entry: eref,
                schema,
                dirver,
                mcxt,
                n_out: &mut *n,
                tok,
                stamp,
            })?;
            *out = b;
            return Ok(());
        }
        *partial = true;
        let mut kr = KeyRead::default();
        let b = batches_read(crate::wbuf::batches::BatchesReadArgs {
            index,
            entry: eref,
            schema,
            keys,
            mcxt,
            n_out: &mut *n,
            stamp: ptr::null_mut(),
            scan_stamp: stamp,
            kr: &mut kr,
        })?;
        crate::host::sift_cwbuf_decoded_note(index, eref.r#gen, kr.decoded);
        BCACHE.with(|cell| {
            let mut c = cell.borrow_mut();
            let idx = c
                .key_reads
                .iter()
                .position(|k| {
                    k.seg_gen == eref.r#gen && k.rel == loc.rel_number && k.db == loc.db_oid
                })
                .unwrap_or_else(|| {
                    let mut best = 0usize;
                    for i in 1..KEY_READS {
                        if c.key_reads[i].used < c.key_reads[best].used {
                            best = i;
                        }
                    }
                    c.key_reads[best] = KeyReads {
                        db: loc.db_oid,
                        rel: loc.rel_number,
                        seg_gen: eref.r#gen,
                        spent: 0,
                        last: 0,
                        recs: 0,
                        used: 0,
                    };
                    best
                });
            c.key_reads_clock += 1;
            let clk = c.key_reads_clock;
            let k = &mut c.key_reads[idx];
            k.spent += kr.read_recs;
            k.last = kr.read_recs;
            k.recs = kr.page_recs;
            k.used = clk;
        });
        if !tok.is_null() {
            *tok = SiftCWbufTokenC::default();
        }
        *out = b;
        Ok(())
    }
}
