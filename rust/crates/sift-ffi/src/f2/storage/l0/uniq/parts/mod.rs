//! Live C-ABI cutover replacing `src/col/f2/uniq/parts.c`.

mod refresh;
pub(crate) use self::refresh::{
    sift_r3_uniq_parts_prune, sift_uniq_parts_forget, uniq_cache_alloc_ctx,
};

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::common::{err_from_buf, scope_free, status_from_eb};
use crate::f2::storage::l0::rowbuf::{sift_r3_rb_alloc, sift_r3_rb_ctx_reset};
use crate::f2::storage::l0::uniq::persist::{sift_uniq_persist_store, uniq_persist_load_impl};
use crate::f2::storage::l0::uniq::{
    CF2KeyRange, CF2KeySet, CPlanPartList, CRelFileLocator, CUniqFilterHdr, CUniqPartId,
    CUniqSlabKeyFn, SIFT_FIB64, SIFT_FOLD64, SIFT_UNIQ_BLOOM_BLOCK_BYTES,
    SIFT_UNIQ_BLOOM_MAX_BYTES, SIFT_UNIQ_BLOOM_PROBES, SIFT_UNIQ_FILTER_MAGIC,
    SIFT_UNIQ_FILTER_VERSION, SIZEOF_PART_TAIL_VIEW, SIZEOF_PARTITION_ENTRY, SIZEOF_PLAN_SNAPSHOT,
    pe_part_id, plan_npartitions, plan_npartitions_mut, plan_partitions, plan_partitions_mut,
    plan_partlists, plan_partlists_mut, plan_parts_fp, plan_tails_mut, plan_vis_fp,
    sift_r3_uniq_cache_commit, sift_r3_uniq_cache_create_cx_try, sift_r3_uniq_cache_delete_cx,
    sift_r3_uniq_cache_limit_bytes, sift_r3_uniq_cache_room, sift_r3_uniq_cache_used_in_xact,
    sift_r3_uniq_first_reaching, sift_r3_uniq_last_overlapping, sift_r3_uniq_part_overlaps,
    sift_r3_uniq_parts_lru_enter_try, sift_r3_uniq_parts_lru_find, sift_r3_uniq_parts_lru_forget,
    sift_r3_uniq_parts_lru_set_filter, sift_r3_uniq_phase_visit, sift_r3_uniq_read_part_sec_try,
    sift_r3_uniq_read_part_tags_try, sift_r3_uniq_rel_locator, uniq_bloom_bytes, uniq_bloom_has,
    uniq_bloom_nblocks, uniq_bloom_put, uniq_bloom_tag,
};
use crate::f2::storage::part::base::format_abi::{
    SIFT_PART_DESC_UNIQUE_FILTER, pd_header_blk_mut, pd_min_xid_mut, pd_nrows_mut, pd_part_gen_mut,
    pd_section_flags_mut,
};

const PART_ROWS_MAX: u64 = 1_048_576;
const DIRECT_ROWS_THRESHOLD: u64 = 16384;
const COVERED_MAX: usize = 4096;
const STALE_SLACK: u64 = 4096;
const BLOOM_BITS_PER_KEY: u32 = 16;
const BLOOM_LARGE_BITS_PER_KEY: u32 = 8;
const BLOOM_PROBES: usize = 4;
const UNION_BLOCK_WORDS: usize = 8;
const UNION_BLOCKS_MIN: u32 = 1024;
const UNION_BLOCKS_MAX: u32 = 262_144;
const UNION_BITS_PER_KEY: u64 = 8;

#[repr(C)]
#[derive(Copy, Clone)]
struct Covered {
    id: CUniqPartId,
    partition: c_int,
    part_idx: c_int,
    desc: CPartDesc,
    bloom: *mut u64,
    tags: *mut u32,
    ntags: u32,
    nblocks: u32,
}

#[repr(C)]
struct PartsFilter {
    cx: *mut c_void, // MUST be at offset 0 for C filter_drop!
    rest_cx: *mut c_void,
    ubits: *mut u64,
    ublocks: u32,
    count: u32,
    full: bool,
    tombstone: bool,
    parts_fp_valid: bool,
    all_covered: bool,
    has_direct: bool,
    torn: bool,
    npartitions: c_int,
    covered: *mut Covered,
    ncovered: c_int,
    parts_fp: u64,
    visibility_fp: u64,
    tomb_xact_used: u64,
    tomb_budget_bytes: usize,
    rest_partlists: *mut CPlanPartList,
}

struct ProbeRange {
    first: c_int,
    count: c_int,
    keys: CF2KeySet,
}

#[inline]
fn tag_mix(tag: u32) -> u64 {
    let mut h = (tag as u64).wrapping_mul(SIFT_FIB64);
    h ^= h >> 32;
    h = h.wrapping_mul(SIFT_FOLD64);
    h ^ (h >> 29)
}

#[inline]
fn union_has(f: &PartsFilter, tag: u32) -> bool {
    let h = tag_mix(tag);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe {
        f.ubits
            .add(((h as usize) & (f.ublocks as usize - 1)) * UNION_BLOCK_WORDS)
    };
    for j in 0..BLOOM_PROBES {
        let b = ((h >> (20 + 9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if (unsafe { *block.add(b >> 6) } & (1u64 << (b & 63))) == 0 {
            return false;
        }
    }
    true
}

#[inline]
fn union_put(f: &mut PartsFilter, tag: u32) {
    let h = tag_mix(tag);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let block = unsafe {
        f.ubits
            .add(((h as usize) & (f.ublocks as usize - 1)) * UNION_BLOCK_WORDS)
    };
    for j in 0..BLOOM_PROBES {
        let b = ((h >> (20 + 9 * j)) & 511) as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *block.add(b >> 6) |= 1u64 << (b & 63) };
    }
    f.count += 1;
}

#[inline]
fn union_capacity(f: &PartsFilter) -> u32 {
    (((f.ublocks as u64) * (UNION_BLOCK_WORDS as u64) * 64) / UNION_BITS_PER_KEY) as u32
}

#[inline]
fn desc_part_id(d: *const CPartDesc) -> CUniqPartId {
    let dm = d.cast_mut();
    CUniqPartId {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        part_gen: unsafe { *pd_part_gen_mut(dm) },
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        xmin: unsafe { *pd_min_xid_mut(dm) },
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        blk: unsafe { *pd_header_blk_mut(dm) },
        _pad: 0,
    }
}

#[inline]
fn desc_nrows(d: *const CPartDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *pd_nrows_mut(d.cast_mut()) }
}

#[inline]
fn desc_sec_flags(d: *const CPartDesc) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *pd_section_flags_mut(d.cast_mut()) }
}

fn covered_find<'a>(f: &'a PartsFilter, id: &CUniqPartId) -> Option<&'a Covered> {
    if f.ncovered <= 0 || f.covered.is_null() {
        return None;
    }
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let slice = unsafe { core::slice::from_raw_parts(f.covered, f.ncovered as usize) };
    let idx = slice
        .binary_search_by_key(&id.part_gen, |c| c.id.part_gen)
        .ok()?;
    let c = &slice[idx];
    if c.id.xmin == id.xmin && c.id.blk == id.blk {
        Some(c)
    } else {
        None
    }
}

fn bloom_make(
    f: &PartsFilter,
    tags: &[u32],
    extra_bytes: usize,
) -> Result<Option<(*mut u64, u32)>, SiftError> {
    let n = tags.len() as u32;
    let bpk = if (n as u64) > DIRECT_ROWS_THRESHOLD * 4 {
        BLOOM_LARGE_BITS_PER_KEY
    } else {
        BLOOM_BITS_PER_KEY
    };
    let nblocks = uniq_bloom_nblocks(n, bpk);
    let bytes = uniq_bloom_bytes(nblocks);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_r3_uniq_cache_room(bytes + extra_bytes) } {
        return Ok(None);
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let words = unsafe { sift_r3_rb_alloc(f.cx, bytes, true, false, &mut eb) }.cast::<u64>();
    if words.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    for &t in tags {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { uniq_bloom_put(words, nblocks, t) };
    }
    Ok(Some((words, nblocks)))
}

fn parse_filter_sec(buf: *const c_void, len: u64) -> Option<(CUniqFilterHdr, *const u8)> {
    if buf.is_null() || (len as usize) < core::mem::size_of::<CUniqFilterHdr>() {
        return None;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hdr = unsafe { ptr::read_unaligned(buf.cast::<CUniqFilterHdr>()) };
    if hdr.magic != SIFT_UNIQ_FILTER_MAGIC
        || hdr.version != SIFT_UNIQ_FILTER_VERSION
        || hdr.nprobes as usize != SIFT_UNIQ_BLOOM_PROBES
        || hdr.flags != 0
        || hdr.nblocks == 0
        || (hdr.nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_BYTES as usize > SIFT_UNIQ_BLOOM_MAX_BYTES
        || len
            != (core::mem::size_of::<CUniqFilterHdr>()
                + (hdr.nblocks as usize) * SIFT_UNIQ_BLOOM_BLOCK_BYTES as usize)
                as u64
    {
        return None;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let words = unsafe { buf.cast::<u8>().add(core::mem::size_of::<CUniqFilterHdr>()) };
    Some((hdr, words))
}

#[allow(clippy::too_many_arguments)]
fn cover(
    f: &mut PartsFilter,
    index: *mut c_void,
    heap: *mut c_void,
    partition_id: u64,
    partition: c_int,
    part_idx: c_int,
    d: *const CPartDesc,
    key_fp: CUniqSlabKeyFn,
    arg: *mut c_void,
    out: &mut Covered,
) -> Result<bool, SiftError> {
    let id = desc_part_id(d);
    let has_sec = (desc_sec_flags(d) & SIFT_PART_DESC_UNIQUE_FILTER) != 0;
    let nrows = desc_nrows(d);
    let large = nrows > DIRECT_ROWS_THRESHOLD;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(index) };
    let mut eb = SiftErrBuf::zeroed();

    if large || has_sec {
        let mut bloom = ptr::null_mut();
        let mut nblocks = 0u32;
        let mut ntags = 0u32;
        if uniq_persist_load_impl(&loc, &id, f.cx, &mut bloom, &mut nblocks, &mut ntags)? {
            *out = Covered {
                id,
                partition,
                part_idx,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                desc: unsafe { *d },
                bloom,
                tags: ptr::null_mut(),
                ntags,
                nblocks,
            };
            f.has_direct = true;
            return Ok(true);
        }
    }
    if has_sec {
        let mut raw_len = 0u64;
        let mut raw = ptr::null_mut();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_uniq_read_part_sec_try(index, partition_id, d, &mut raw_len, &mut raw, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !raw.is_null() {
            let mut oom = false;
            let mut loaded = false;
            if let Some((hdr, words)) = parse_filter_sec(raw, raw_len) {
                let bytes = uniq_bloom_bytes(hdr.nblocks);
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if !unsafe { sift_r3_uniq_cache_room(bytes) } {
                    oom = true;
                } else {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let b = unsafe { sift_r3_rb_alloc(f.cx, bytes, false, false, &mut eb) }
                        .cast::<u64>();
                    if b.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { scope_free(raw) };
                        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(words, b.cast::<u8>(), bytes);
                        sift_uniq_persist_store(&loc, &id, b, hdr.nblocks, hdr.nkeys);
                    }
                    *out = Covered {
                        id,
                        partition,
                        part_idx,
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        desc: unsafe { *d },
                        bloom: b,
                        tags: ptr::null_mut(),
                        ntags: hdr.nkeys,
                        nblocks: hdr.nblocks,
                    };
                    f.has_direct = true;
                    loaded = true;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(raw) };
            if loaded {
                return Ok(true);
            }
            if oom {
                f.full = true;
                return Ok(false);
            }
        }
    }

    let cap = nrows.max(1) as u32;
    let mut tags = vec![0u32; cap as usize];
    let mut ntags = 0u32;
    let mut ok = false;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_uniq_read_part_tags_try(
            index,
            heap,
            partition_id,
            d,
            key_fp,
            arg,
            tags.as_mut_ptr(),
            cap,
            &mut ntags,
            &mut ok,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let tslice = &tags[..ntags as usize];

    if large {
        let made = if ok { bloom_make(f, tslice, 0)? } else { None };
        if let Some((bloom, nblocks)) = made {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_uniq_persist_store(&loc, &id, bloom, nblocks, ntags) };
            *out = Covered {
                id,
                partition,
                part_idx,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                desc: unsafe { *d },
                bloom,
                tags: ptr::null_mut(),
                ntags,
                nblocks,
            };
            f.has_direct = true;
            return Ok(true);
        }
        f.full = true;
        return Ok(false);
    }

    let fits = ok && f.count.saturating_add(ntags) <= union_capacity(f);
    let tag_bytes = (ntags.max(1) as usize) * 4;
    let made = if fits {
        bloom_make(f, tslice, tag_bytes)?
    } else {
        None
    };
    if let Some((bloom, nblocks)) = made {
        let tbuf =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_rb_alloc(f.cx, tag_bytes, false, false, &mut eb) }.cast::<u32>();
        if tbuf.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(bloom.cast()) };
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        if ntags > 0 {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(tslice.as_ptr(), tbuf, ntags as usize) };
        }
        for &t in tslice {
            union_put(f, t);
        }
        *out = Covered {
            id,
            partition,
            part_idx,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            desc: unsafe { *d },
            bloom,
            tags: tbuf,
            ntags,
            nblocks,
        };
        Ok(true)
    } else {
        f.full = true;
        Ok(false)
    }
}

fn union_reset(f: &mut PartsFilter, blocks: u32, keep: &[Covered]) -> Result<usize, SiftError> {
    let bytes = (blocks as usize) * UNION_BLOCK_WORDS * 8;
    if !f.ubits.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(f.ubits.cast()) };
        f.ubits = ptr::null_mut();
    }
    f.count = 0;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    f.full = !unsafe { sift_r3_uniq_cache_room(bytes) };
    if f.full {
        return Ok(0);
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let ubits = unsafe { sift_r3_rb_alloc(f.cx, bytes, true, false, &mut eb) }.cast::<u64>();
    if ubits.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    f.ubits = ubits;
    f.ublocks = blocks;
    let cap = union_capacity(f);
    let mut k = 0usize;
    while k < keep.len() && (keep[k].tags.is_null() || f.count.saturating_add(keep[k].ntags) <= cap)
    {
        if !keep[k].tags.is_null() {
            for i in 0..keep[k].ntags as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                union_put(f, unsafe { *keep[k].tags.add(i) });
            }
        }
        k += 1;
    }
    f.full = k < keep.len();
    Ok(k)
}

fn union_fit(f: &mut PartsFilter, rows: u64, keep: &[Covered]) -> Result<usize, SiftError> {
    let mut blocks = UNION_BLOCKS_MIN;
    while blocks < UNION_BLOCKS_MAX
        && (blocks as u64) * (UNION_BLOCK_WORDS as u64) * 64 < rows * 4 * UNION_BITS_PER_KEY
    {
        blocks <<= 1;
    }
    if f.ubits.is_null()
        || (!f.full && blocks > f.ublocks)
        || (f.count as u64) > 2 * rows + STALE_SLACK
    {
        return union_reset(f, blocks, keep);
    }
    Ok(keep.len())
}

fn build_rest_partlists(f: &mut PartsFilter, plan: *const c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    if f.rest_cx.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_uniq_cache_create_cx_try(
                c"sift cache unique part keys rest".as_ptr(),
                f.cx,
                &mut f.rest_cx,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_rb_ctx_reset(f.rest_cx) };
    }
    let np = plan_npartitions(plan) as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rpl = unsafe {
        sift_r3_rb_alloc(
            f.rest_cx,
            np.max(1) * core::mem::size_of::<CPlanPartList>(),
            false,
            false,
            &mut eb,
        )
    }
    .cast::<CPlanPartList>();
    if rpl.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    f.rest_partlists = rpl;
    let mut all = true;
    let src_pl = plan_partlists(plan);
    for i in 0..np {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let from = unsafe { &*src_pl.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let to = unsafe { &mut *rpl.add(i) };
        *to = *from;
        to.parts = ptr::null_mut();
        to.nparts = 0;
        for p in 0..from.nparts as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { from.parts.add(p).cast::<CPartDesc>() };
            let id = desc_part_id(d);
            if covered_find(f, &id).is_none() {
                if to.parts.is_null() {
                    // SAFETY: allocates `CPartDesc` array in `f.rest_cx`.
                    to.parts = unsafe {
                        crate::f2::storage::l0::ops::stage::rb_alloc_typed(
                            f.rest_cx,
                            from.nparts as usize,
                            false,
                        )?
                    };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *to.parts.add(to.nparts as usize).cast::<CPartDesc>() = *d };
                to.nparts += 1;
                all = false;
            }
        }
    }
    f.all_covered = all;
    f.visibility_fp = plan_vis_fp(plan);
    Ok(())
}
