//! Live C-ABI cutover replacing `src/col/f2/uniq/slab.c`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CChainStamp, CItemPointerData, CL0HeapRef, CL0ShardDirData, CRelFileLocator, CUniqFpPutFn,
    CUniqSlabKeyFn, INVALID_BLOCK_NUMBER, SIFT_L0_HEAPREF_CAP, SIFT_L0_SHARD_ABS_MAX,
    SIZEOF_PART_TAIL_VIEW, SIZEOF_PARTITION_ENTRY, SIZEOF_PLAN_SNAPSHOT, pe_key_hi, pe_key_lo,
    pe_l0_slab_blk_mut, pe_part_id, plan_npartitions, plan_partitions, plan_partitions_mut,
    plan_tails, plan_tails_mut, sift_fmix64, sift_r3_uniq_cache_room, sift_r3_uniq_chain_stamp_try,
    sift_r3_uniq_first_reaching, sift_r3_uniq_fold_tids_try, sift_r3_uniq_manifest_overlaps,
    sift_r3_uniq_phase_visit, sift_r3_uniq_plan_hydrated_get_try, sift_r3_uniq_read_href_page_try,
    sift_r3_uniq_refresh_batches_try, sift_r3_uniq_rel_locator, sift_r3_uniq_slab_lru_enter_try,
    sift_r3_uniq_slab_lru_find, sift_r3_uniq_slab_lru_forget, sift_r3_uniq_walk_init,
    sift_r3_uniq_walk_on_try, tv_l0_head, tv_l0_head_mut,
};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_free, status_from_eb};

const SLAB_SLOTS: u32 = 16384;
const SLAB_SLOTS_MIN: u32 = 256;
const SLAB_BLOOM_WORDS: usize = 8;
const SLAB_BLOOM_PROBES: usize = 6;
const SLAB_BLOOM_BLOCKS_MAX: u32 = 2048;
const SLAB_BLOOM_BLOCKS_MIN: u32 = 256;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct SlabTail {
    blk: u32,
    page_gen: u64,
    stamp: CChainStamp,
    nrefs: u32,
    page_used: u32,
    last: CL0HeapRef,
    stamped: bool,
}

#[repr(C)]
struct SlabFilter {
    cx: *mut c_void, // MUST be at offset 0 for C filter_drop!
    part_id: u64,
    stamped: bool,
    is_dir: bool,
    dir_gen: u64,
    tail: u32,
    shard: [SlabTail; SIFT_L0_SHARD_ABS_MAX],
    draining_blk: u32,
    draining_sealed: bool,
    draining_shard: [SlabTail; SIFT_L0_SHARD_ABS_MAX],
    count: u32,
    full: bool,
    nslots: u32,
    tab: *mut u64,
    bloom: *mut u64,
    bblocks: u32,
}

#[inline]
fn tab_insert(tab: *mut u64, nslots: u32, fp: u64) {
    let mask = (nslots - 1) as usize;
    let mut i = (fp as usize) & mask;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        while *tab.add(i) != 0 && *tab.add(i) != fp {
            i = (i + 1) & mask;
        }
        *tab.add(i) = fp;
    }
}

#[inline]
fn bloom_put_fp(bloom: *mut u64, bblocks: u32, fp: u64) {
    let h1 = sift_fmix64(fp);
    let h2 = sift_fmix64(h1);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe { bloom.add(((h1 as usize) & (bblocks as usize - 1)) * SLAB_BLOOM_WORDS) };
    for j in 0..SLAB_BLOOM_PROBES {
        let b = ((h2 >> (9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *block.add(b >> 6) |= 1u64 << (b & 63) };
    }
}

#[inline]
fn bloom_has_fp(f: &SlabFilter, fp: u64) -> bool {
    let h1 = sift_fmix64(fp);
    let h2 = sift_fmix64(h1);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe {
        f.bloom
            .add(((h1 as usize) & (f.bblocks as usize - 1)) * SLAB_BLOOM_WORDS)
    };
    for j in 0..SLAB_BLOOM_PROBES {
        let b = ((h2 >> (9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if (unsafe { *block.add(b >> 6) } & (1u64 << (b & 63))) == 0 {
            return false;
        }
    }
    true
}

fn tab_to_bloom(f: &mut SlabFilter) {
    let cur_bytes = (f.nslots as usize) * 8;
    let mut bblocks = SLAB_BLOOM_BLOCKS_MAX;
    while bblocks >= SLAB_BLOOM_BLOCKS_MIN {
        let bytes = (bblocks as usize) * SLAB_BLOOM_WORDS * 8;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if bytes <= cur_bytes || unsafe { sift_r3_uniq_cache_room(bytes - cur_bytes) } {
            break;
        }
        bblocks >>= 1;
    }
    if bblocks < SLAB_BLOOM_BLOCKS_MIN {
        f.full = true;
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let bloom = unsafe {
        sift_r3_rb_alloc(
            f.cx,
            (bblocks as usize) * SLAB_BLOOM_WORDS * 8,
            true,
            false,
            &mut eb,
        )
    }
    .cast::<u64>();
    if bloom.is_null() {
        f.full = true;
        return;
    }
    rehash_tab(f, |v| bloom_put_fp(bloom, bblocks, v));
    f.tab = ptr::null_mut();
    f.nslots = 0;
    f.bloom = bloom;
    f.bblocks = bblocks;
}

fn rehash_tab(f: &mut SlabFilter, mut put: impl FnMut(u64)) {
    for i in 0..f.nslots as usize {
        // SAFETY: `i < f.nslots` within `f.tab`.
        let v = unsafe { *f.tab.add(i) };
        if v != 0 {
            put(v);
        }
    }
    // SAFETY: frees old hash table buffer.
    unsafe { scope_free(f.tab.cast()) };
}

fn tab_grow(f: &mut SlabFilter) {
    let nslots = f.nslots * 2;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_r3_uniq_cache_room((nslots as usize) * 8) } {
        tab_to_bloom(f);
        return;
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let tab = unsafe { sift_r3_rb_alloc(f.cx, (nslots as usize) * 8, true, false, &mut eb) }
        .cast::<u64>();
    if tab.is_null() {
        tab_to_bloom(f);
        return;
    }
    rehash_tab(f, |v| tab_insert(tab, nslots, v));
    f.tab = tab;
    f.nslots = nslots;
}

fn tab_put(f: &mut SlabFilter, fp: u64) {
    if !f.bloom.is_null() {
        bloom_put_fp(f.bloom, f.bblocks, fp);
        f.count += 1;
        if f.count >= f.bblocks * 128 {
            f.full = true;
        }
        return;
    }
    let mask = (f.nslots - 1) as usize;
    let mut i = (fp as usize) & mask;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        while *f.tab.add(i) != 0 && *f.tab.add(i) != fp {
            i = (i + 1) & mask;
        }
        if *f.tab.add(i) != 0 {
            return;
        }
        *f.tab.add(i) = fp;
    }
    f.count += 1;
    if f.count >= SLAB_SLOTS / 2 {
        tab_to_bloom(f);
    } else if f.count * 2 >= f.nslots {
        tab_grow(f);
    }
}

fn tab_has(f: &SlabFilter, fp: u64) -> bool {
    if !f.bloom.is_null() {
        return bloom_has_fp(f, fp);
    }
    let mask = (f.nslots - 1) as usize;
    let mut i = (fp as usize) & mask;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        while *f.tab.add(i) != 0 {
            if *f.tab.add(i) == fp {
                return true;
            }
            i = (i + 1) & mask;
        }
    }
    false
}

fn filter_reset(f: &mut SlabFilter) -> Result<(), SiftError> {
    if !f.bloom.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(f.bloom.cast()) };
        f.bloom = ptr::null_mut();
        f.bblocks = 0;
    }
    if f.tab.is_null() || f.nslots > SLAB_SLOTS_MIN {
        if !f.tab.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(f.tab.cast()) };
        }
        let mut eb = SiftErrBuf::zeroed();
        let tab =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_rb_alloc(f.cx, (SLAB_SLOTS_MIN as usize) * 8, true, false, &mut eb) }
                .cast::<u64>();
        if tab.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        f.tab = tab;
        f.nslots = SLAB_SLOTS_MIN;
    } else {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(f.tab.cast::<u8>(), 0, (f.nslots as usize) * 8) };
    }
    f.count = 0;
    f.shard = [SlabTail::default(); SIFT_L0_SHARD_ABS_MAX];
    f.draining_blk = INVALID_BLOCK_NUMBER;
    f.draining_sealed = false;
    f.draining_shard = [SlabTail::default(); SIFT_L0_SHARD_ABS_MAX];
    f.is_dir = false;
    f.dir_gen = 0;
    f.full = false;
    Ok(())
}

fn filter_restart(f: &mut SlabFilter) -> Result<(), SiftError> {
    let was_dir = f.is_dir;
    let dg = f.dir_gen;
    filter_reset(f)?;
    f.is_dir = was_dir;
    f.dir_gen = dg;
    Ok(())
}

fn filter_get(index: *mut c_void, part_id: u64) -> Result<*mut SlabFilter, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(index) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let existing = unsafe { sift_r3_uniq_slab_lru_find(&loc, part_id) };
    if !existing.is_null() {
        return Ok(existing.cast());
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_r3_uniq_cache_room(8192) } {
        return Ok(ptr::null_mut());
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: creates unique slab hashes cache context and allocates `SlabFilter`.
    let (cx, f) = unsafe {
        super::parts::uniq_cache_alloc_ctx::<SlabFilter>(c"sift cache unique slab hashes")?
    };
    // SAFETY: allocates initial hash table slots in `cx`.
    let tab: *mut u64 = unsafe {
        crate::r3_f2_gp_ffi::l0_ffi::stage::rb_alloc_typed(cx, SLAB_SLOTS_MIN as usize, true)?
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*f).cx = cx;
        (*f).nslots = SLAB_SLOTS_MIN;
        (*f).tab = tab;
        (*f).part_id = part_id;
        (*f).draining_blk = INVALID_BLOCK_NUMBER;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_uniq_slab_lru_enter_try(&loc, part_id, f.cast(), &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(f)
}

unsafe extern "C" fn tab_put_fn(arg: *mut c_void, fp: u64) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let f = unsafe { &mut *arg.cast::<SlabFilter>() };
    tab_put(f, fp);
    !f.full
}

fn filter_fold(
    f: *mut SlabFilter,
    heap: *mut c_void,
    tids: *const CItemPointerData,
    n: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*f).full } || n == 0 {
        return Ok(());
    }
    let mut dummy = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_uniq_fold_tids_try(
            heap,
            tids,
            n,
            key_fp,
            arg,
            tab_put_fn,
            f.cast(),
            &mut dummy,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn refresh_refs(
    f: &mut SlabFilter,
    s_idx: (bool, usize),
    index: *mut c_void,
    heap: *mut c_void,
    tail: u32,
    stamp: CChainStamp,
    reset_on_miss: bool,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_phase_visit(0) };
    let mut refs = vec![CL0HeapRef::default(); SIFT_L0_HEAPREF_CAP];
    let mut tids = vec![CItemPointerData::default(); SIFT_L0_HEAPREF_CAP];
    let mut tail_rows = 0u32;
    let mut tail_gen = 0u64;
    let mut tail_last = CL0HeapRef::default();
    let mut matched = false;
    let mut walk = [0u64; 8];
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_uniq_walk_init(
            walk.as_mut_ptr().cast(),
            index,
            c"the reference chain of an L0 slab".as_ptr(),
        )
    };
    let s_snap = if s_idx.0 {
        f.draining_shard[s_idx.1]
    } else {
        f.shard[s_idx.1]
    };
    let mut blk = tail;
    let mut eb = SiftErrBuf::zeroed();
    loop {
        let mut go = false;
        let rc =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_uniq_walk_on_try(walk.as_mut_ptr().cast(), blk, &mut go, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !go {
            break;
        }
        let mut pgen = 0u64;
        let mut prows = 0u32;
        let mut prev = INVALID_BLOCK_NUMBER;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_uniq_read_href_page_try(
                index,
                f.part_id,
                blk,
                &mut pgen,
                &mut prows,
                &mut prev,
                refs.as_mut_ptr(),
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if blk == tail {
            tail_gen = pgen;
            tail_rows = prows;
            if prows > 0 {
                tail_last = refs[prows as usize - 1];
            }
        }
        let mut from = 0u32;
        if s_snap.stamped
            && blk == s_snap.blk
            && pgen == s_snap.page_gen
            && prows >= s_snap.nrefs
            && (s_snap.nrefs == 0 || refs[s_snap.nrefs as usize - 1] == s_snap.last)
        {
            from = s_snap.nrefs;
            matched = true;
        }
        for i in from..prows {
            tids[(i - from) as usize] = refs[i as usize].ctid;
        }
        if !f.full {
            filter_fold(f, heap, tids.as_ptr(), prows - from, key_fp, arg)?;
        }
        if matched || (f.full && !reset_on_miss) {
            break;
        }
        blk = prev;
    }
    if !matched && reset_on_miss && s_snap.stamped {
        filter_restart(f)?;
        return refresh_refs(f, s_idx, index, heap, tail, stamp, false, key_fp, arg);
    }
    let s = shard_tail_mut(f, s_idx);
    s.blk = tail;
    s.page_gen = tail_gen;
    s.nrefs = tail_rows;
    s.last = tail_last;
    s.stamp = stamp;
    s.stamped = true;
    Ok(())
}

#[inline]
fn shard_tail_mut(f: &mut SlabFilter, s_idx: (bool, usize)) -> &mut SlabTail {
    if s_idx.0 {
        &mut f.draining_shard[s_idx.1]
    } else {
        &mut f.shard[s_idx.1]
    }
}

fn read_dir_chain_stamp(
    index: *mut c_void,
    part_id: u64,
    blk: u32,
    href: &mut bool,
    dir: &mut CL0ShardDirData,
    sealed: *mut bool,
    stamp: &mut CChainStamp,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: queries chain stamp and directory under `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_uniq_chain_stamp_try(
                index,
                part_id,
                blk,
                href,
                ptr::null_mut(),
                dir,
                true,
                sealed,
                stamp,
                eb,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn refresh_shard(
    f: &mut SlabFilter,
    s_idx: (bool, usize),
    index: *mut c_void,
    heap: *mut c_void,
    tail: u32,
    reset_on_miss: bool,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut href = false;
    let mut rev = false;
    let mut stamp = CChainStamp::default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_uniq_chain_stamp_try(
            index,
            f.part_id,
            tail,
            &mut href,
            &mut rev,
            ptr::null_mut(),
            false,
            ptr::null_mut(),
            &mut stamp,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let s_snap = if s_idx.0 {
        f.draining_shard[s_idx.1]
    } else {
        f.shard[s_idx.1]
    };
    if s_snap.stamped && s_snap.blk == tail && (href || rev) && s_snap.stamp == stamp {
        return Ok(());
    }
    if f.full && !reset_on_miss {
        return Ok(());
    }
    if href {
        refresh_refs(
            f,
            s_idx,
            index,
            heap,
            tail,
            stamp,
            reset_on_miss,
            key_fp,
            arg,
        )
    } else {
        let mut out_blk = s_snap.blk;
        let mut out_pgen = s_snap.page_gen;
        let mut out_nrefs = s_snap.nrefs;
        let mut out_pused = s_snap.page_used;
        let mut out_stamp = stamp;
        let mut matched = false;
        let mut skip = false;
        let mut tids = ptr::null_mut();
        let mut ntids = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: refreshes batch shard under `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_uniq_refresh_batches_try(
                    index,
                    heap,
                    f.part_id,
                    tail,
                    rev,
                    s_snap.stamped,
                    s_snap.blk,
                    s_snap.page_gen,
                    s_snap.nrefs,
                    s_snap.page_used,
                    s_snap.stamp,
                    &mut out_blk,
                    &mut out_pgen,
                    &mut out_nrefs,
                    &mut out_pused,
                    &mut out_stamp,
                    &mut matched,
                    &mut skip,
                    &mut tids,
                    &mut ntids,
                    eb,
                )
            }
        })?;
        if skip {
            return Ok(());
        }
        if !matched && reset_on_miss && f.stamped {
            filter_restart(f)?;
        }
        let s = shard_tail_mut(f, s_idx);
        s.blk = out_blk;
        s.page_gen = out_pgen;
        s.nrefs = out_nrefs;
        s.page_used = out_pused;
        s.stamp = out_stamp;
        s.stamped = true;
        if ntids > 0 && !tids.is_null() {
            let fold_res = filter_fold(f, heap, tids, ntids, key_fp, arg);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(tids.cast()) };
            fold_res?;
        }
        Ok(())
    }
}

fn refresh_draining(
    f: &mut SlabFilter,
    index: *mut c_void,
    heap: *mut c_void,
    draining_blk: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    if f.draining_blk != draining_blk {
        f.draining_blk = draining_blk;
        f.draining_sealed = false;
        f.draining_shard = [SlabTail::default(); SIFT_L0_SHARD_ABS_MAX];
    }
    if f.draining_sealed || f.full {
        return Ok(());
    }
    let mut href = false;
    let mut sealed = false;
    let mut ddir = CL0ShardDirData::default();
    let mut stamp = CChainStamp::default();
    read_dir_chain_stamp(
        index,
        f.part_id,
        draining_blk,
        &mut href,
        &mut ddir,
        &mut sealed,
        &mut stamp,
    )?;
    if ddir.nshards == 0 {
        refresh_shard(f, (true, 0), index, heap, draining_blk, false, key_fp, arg)?;
    } else {
        for i in 0..ddir.nshards as usize {
            if f.full {
                break;
            }
            refresh_shard(
                f,
                (true, i),
                index,
                heap,
                ddir.slab_tail[i],
                false,
                key_fp,
                arg,
            )?;
        }
    }
    if sealed {
        f.draining_sealed = true;
    }
    Ok(())
}

fn filter_refresh(
    f: &mut SlabFilter,
    index: *mut c_void,
    heap: *mut c_void,
    tail: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut href = false;
    let mut dir = CL0ShardDirData::default();
    let mut stamp = CChainStamp::default();
    read_dir_chain_stamp(
        index,
        f.part_id,
        tail,
        &mut href,
        &mut dir,
        ptr::null_mut(),
        &mut stamp,
    )?;
    if dir.nshards == 0 {
        if f.stamped && f.is_dir {
            filter_reset(f)?;
        }
        f.tail = tail;
        f.is_dir = false;
        f.stamped = true;
        return refresh_shard(f, (false, 0), index, heap, tail, true, key_fp, arg);
    }
    let mut check_promoted_miss = false;
    if !f.stamped {
        f.tail = tail;
        f.is_dir = true;
        f.dir_gen = dir.dir_gen;
        f.stamped = true;
    } else if !f.is_dir {
        f.tail = tail;
        f.is_dir = true;
        f.dir_gen = dir.dir_gen;
        check_promoted_miss = true;
    } else if f.tail != tail {
        if dir.draining_slab_blk == f.tail {
            f.draining_shard = f.shard;
            f.draining_blk = dir.draining_slab_blk;
            f.draining_sealed = false;
            f.shard = [SlabTail::default(); SIFT_L0_SHARD_ABS_MAX];
        } else if dir.draining_slab_blk == INVALID_BLOCK_NUMBER
            && f.draining_blk != INVALID_BLOCK_NUMBER
        {
            let mut active_rows = 0u64;
            f.draining_blk = INVALID_BLOCK_NUMBER;
            f.draining_sealed = false;
            f.draining_shard = [SlabTail::default(); SIFT_L0_SHARD_ABS_MAX];
            for i in 0..dir.nshards as usize {
                active_rows += dir.slab_rows[i];
            }
            if (f.count as u64) > 2 * active_rows + 8192 {
                filter_reset(f)?;
                f.is_dir = true;
            }
        } else {
            filter_reset(f)?;
            f.is_dir = true;
        }
        f.tail = tail;
        f.dir_gen = dir.dir_gen;
        f.stamped = true;
    }
    if dir.draining_slab_blk != INVALID_BLOCK_NUMBER {
        refresh_draining(f, index, heap, dir.draining_slab_blk, key_fp, arg)?;
    }
    for i in 0..dir.nshards as usize {
        if f.full {
            break;
        }
        refresh_shard(
            f,
            (false, i),
            index,
            heap,
            dir.slab_tail[i],
            i == 0 && check_promoted_miss,
            key_fp,
            arg,
        )?;
    }
    Ok(())
}

// ---- Exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_slab_forget(locator: *const CRelFileLocator) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_slab_lru_forget(locator) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_uniq_fold_tids(
    heap: *mut c_void,
    tids: *const CItemPointerData,
    n: u32,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    put: CUniqFpPutFn,
    put_arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_uniq_fold_tids_try(heap, tids, n, key_fp, arg, put, put_arg, out, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_uniq_slab_prune(
    index: *mut c_void,
    heap: *mut c_void,
    mut plan: *const c_void,
    lo: *const u8,
    hi: *const u8,
    fp64: u64,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    cx: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        if plan_tails(plan).is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_uniq_plan_hydrated_get_try(index, cx, &mut plan, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        let npart = plan_npartitions(plan);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let first = unsafe { sift_r3_uniq_first_reaching(plan, lo) };
        let mut pruned: *mut c_void = ptr::null_mut();
        for i in first..npart {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pe = unsafe { plan_partitions(plan).add((i as usize) * SIZEOF_PARTITION_ENTRY) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe {
                sift_r3_uniq_manifest_overlaps(pe_key_lo(pe), pe_key_hi(pe), ptr::null(), hi)
            } {
                break;
            }
            let l0_head =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                tv_l0_head(unsafe { plan_tails(plan).add((i as usize) * SIZEOF_PART_TAIL_VIEW) });
            if l0_head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let f_ptr = filter_get(index, pe_part_id(pe))?;
            if f_ptr.is_null() {
                continue;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let f = unsafe { &mut *f_ptr };
            filter_refresh(f, index, heap, l0_head, key_fp, arg)?;
            if f.full || tab_has(f, fp64) {
                continue;
            }
            if pruned.is_null() {
                // SAFETY: allocates snapshot, partition entries, and tail views in `cx`.
                let (p, parts, tails) = unsafe {
                    (
                        crate::r3_f2_gp_ffi::l0_ffi::stage::rb_alloc_typed::<u8>(
                            cx,
                            SIZEOF_PLAN_SNAPSHOT,
                            false,
                        )?
                        .cast::<c_void>(),
                        crate::r3_f2_gp_ffi::l0_ffi::stage::rb_alloc_typed::<u8>(
                            cx,
                            (npart.max(1) as usize) * SIZEOF_PARTITION_ENTRY,
                            false,
                        )?,
                        crate::r3_f2_gp_ffi::l0_ffi::stage::rb_alloc_typed::<u8>(
                            cx,
                            (npart.max(1) as usize) * SIZEOF_PART_TAIL_VIEW,
                            false,
                        )?,
                    )
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        plan.cast::<u8>(),
                        p.cast::<u8>(),
                        SIZEOF_PLAN_SNAPSHOT,
                    );
                    ptr::copy_nonoverlapping(
                        plan_partitions(plan),
                        parts,
                        (npart as usize) * SIZEOF_PARTITION_ENTRY,
                    );
                    ptr::copy_nonoverlapping(
                        plan_tails(plan),
                        tails,
                        (npart as usize) * SIZEOF_PART_TAIL_VIEW,
                    );
                    *plan_partitions_mut(p) = parts;
                    *plan_tails_mut(p) = tails;
                }
                pruned = p;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let pe_m =
                    (*plan_partitions_mut(pruned)).add((i as usize) * SIZEOF_PARTITION_ENTRY);
                let tv_m = (*plan_tails_mut(pruned)).add((i as usize) * SIZEOF_PART_TAIL_VIEW);
                *pe_l0_slab_blk_mut(pe_m) = INVALID_BLOCK_NUMBER;
                *tv_l0_head_mut(tv_m) = INVALID_BLOCK_NUMBER;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out = if !pruned.is_null() {
                pruned.cast_const()
            } else {
                plan
            }
        };
        Ok(())
    })
}
