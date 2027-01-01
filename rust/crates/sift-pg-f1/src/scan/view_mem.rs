use crate::abi::src::{SiftColSourceC, SiftDirSnapshotC};
use crate::abi::ws::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};
use crate::common::host_out;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_free;
use crate::core::SiftColBatchC;
use crate::core::ctest::SiftColPredC;
use crate::core::misc_state::SiftKeyRangeC;
use crate::guard::call_host;
use crate::scan::source::scan_add_mem_impl;
use crate::scan::unit::col_hf_deleted_impl;
use crate::scan::{COLO_TABLE, SIFT_COLO_NOWBUF, dir_bytes, dvec_open_try};
use crate::tomb::abi::{CSiftTombLog, CSiftTombMemo};
use crate::wbuf::batches::sift_rs_cwbuf_batches_keys;
use crate::wbuf::core_wbuf::sift_cwbuf_key_leaf;
use crate::wbuf::pending::cwbuf_flush_impl;
use crate::wbuf::{SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SiftCWbufKeysC, SiftCWbufTokenC, block_sb};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_XID;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{RelFields, borrow::PgRef};
use sift_pg_col::settings::SIFT_COL_HF_BLOCK_HITS;
const COLVIEW_DIR_OFF: usize = size_of::<ColViewHdrC>();
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct ColViewHdrC {
    heap_sbs: u32,
    ends: bool,
}
use crate::consts::SIFT_SEG_ROOTS;
const HF_BLOCKS_MAX: u32 = 1 << 17;
const HF_SEEN_MAX: u32 = 1 << 24;
const HF_GONE: u8 = 1;
const HF_ANY: u8 = 2;
#[repr(C)]
#[derive(Copy, Clone)]
struct ColHfBlockC {
    blk: u32,
    used: bool,
    have: u8,
    ok: bool,
    any: bool,
    gone: [u64; SIFT_OFFMASK_WORDS],
}
#[repr(C)]
struct ColHfBlocksC {
    hf_gen: u64,
    cap: u32,
    n: u32,
    nseen: u32,
    e: *mut ColHfBlockC,
    seen: *mut u64,
}
#[inline]
const fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}
pub(crate) unsafe fn scan_view_load_impl(
    src: &mut SiftColSourceC,
    heap: &HostRel,
    view: Option<PgRef<'_, ColViewHdrC>>,
    keys: Option<&SiftKeyRangeC>,
) -> Result<bool, SiftError> {
    unsafe {
        if let Some(view) = view {
            let view = view.as_ptr();
            let hdr = &*view;
            let dir_copy = crate::leaf::pg::dir_copy(view.add(1).cast())?;
            src.dir = dir_copy.cast::<SiftDirSnapshotC>();
            src.heap_sbs = hdr.heap_sbs;
            return Ok(hdr.ends);
        }
        let (index, flags) = (src.storage(), src.flags);
        let _ = cwbuf_flush_impl(index)?;
        let nblocks = heap.blocks()?;
        let scope = (flags & crate::scan::SIFT_COLO_SCOPE) != 0;
        let dir = host_out(ptr::null_mut(), |output, err| {
            crate::seg::core_exports::sift_rs_col_dir_read(
                index,
                if keys.is_some() { 2 } else { 0 },
                scope,
                keys.map_or(ptr::null(), ptr::from_ref).cast(),
                output,
                err,
            )
        })?;
        src.dir = dir.cast::<SiftDirSnapshotC>();
        src.heap_sbs = if nblocks == 0 { 0 } else { block_sb(nblocks - 1) + 1 };
        if let Some(keys) = keys {
            src.keys = *keys;
        }
        Ok(false)
    }
}
pub unsafe fn sift_col_view_size(src: &SiftColSourceC) -> usize {
    unsafe { COLVIEW_DIR_OFF + dir_bytes(&*src.dir) }
}
pub(crate) unsafe fn sift_col_view_export(src: &SiftColSourceC, buf: &mut [core::mem::MaybeUninit<u8>]) {
    let (header, dir) = buf.split_at_mut(COLVIEW_DIR_OFF);
    unsafe {
        header.as_mut_ptr().cast::<ColViewHdrC>().write_unaligned(ColViewHdrC { heap_sbs: src.heap_sbs, ends: true });
        dir.copy_from_slice(opt_slice(src.dir.cast(), dir_bytes(&*src.dir)));
    }
}
pub(crate) unsafe fn scan_load_wbuf_keys_impl(
    src: &mut SiftColSourceC,
    keys: Option<&SiftCWbufKeysC>,
) -> Result<(), SiftError> {
    unsafe {
        let (index, mcxt, schema, dir, own) =
            { (src.storage().as_ptr(), src.mcxt, src.schema, src.dir, src.nwtok >= 0) };
        let (nsegs, dirver, segs) = {
            let d = &*dir;
            (d.nsegs as usize, d.version, d.segs_ptr())
        };
        let mut wtok: *mut SiftCWbufTokenC = ptr::null_mut();
        let mut nwtok: c_int = 0;
        if own {
            wtok = pg_alloc(mcxt, nsegs.max(1) * size_of::<SiftCWbufTokenC>(), 8, true)? as *mut SiftCWbufTokenC;
            src.wtok = wtok;
            src.nwtok = 0;
        }
        let mut partial = false;
        for seg in opt_slice(segs, nsegs) {
            if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
                continue;
            }
            let mut n: c_int = 0;
            let mut seg_partial = false;
            let mut stamp: u32 = INVALID_XID;
            let mut bs: *mut *mut SiftColBatchC = ptr::null_mut();
            let tok_ptr = if own {
                let p = wtok.add(nwtok as usize);
                nwtok += 1;
                src.nwtok = nwtok;
                p
            } else {
                ptr::null_mut()
            };
            sift_rs_cwbuf_batches_keys(
                index,
                seg,
                schema,
                dirver,
                keys.map_or(ptr::null(), ptr::from_ref),
                {
                    let _h: *const sift_abi::HostMemCtx = mcxt;
                    _h.as_ref()
                },
                &mut n,
                tok_ptr,
                &mut stamp,
                &mut seg_partial,
                &mut bs,
            )?;
            partial |= seg_partial;
            let roots = (seg.flags & SIFT_SEG_ROOTS) != 0;
            for &b in opt_slice(bs, n.max(0) as usize) {
                scan_add_mem_impl(src, &*b, true, stamp, roots)?;
            }
        }
        if partial {
            src.wtok = ptr::null_mut();
            src.mem_keys = *keys.ok_or_else(|| SiftError::invariant("partial write buffer read without keys"))?;
        }
        src.mem_partial = partial;
        src.mem_loaded = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_scan_load_wbuf(src: &mut SiftColSourceC) -> Result<(), sift_host::SiftError> {
    unsafe { scan_load_wbuf_keys_impl(src, None) }
}
pub unsafe fn scan_load_mem_impl(src: &mut SiftColSourceC, preds: &[SiftColPredC]) -> Result<(), SiftError> {
    unsafe {
        let (flags, index, mem_partial, mem_loaded, mem_keys) =
            { (src.flags, src.storage(), src.mem_partial, src.mem_loaded, src.mem_keys) };
        if (flags & SIFT_COLO_NOWBUF) != 0 {
            return Ok(());
        }
        let mut keys = SiftCWbufKeysC { leaf: -1, lo: i64::MIN, hi: i64::MAX };
        let mut has_keys = false;
        if (flags & COLO_TABLE) == 0 {
            let leaf = sift_cwbuf_key_leaf(index.as_ptr());
            if leaf >= 0 {
                keys.leaf = leaf;
                for p in preds {
                    if p.col != leaf || p.nvals < 1 {
                        continue;
                    }
                    let vals = opt_slice(p.vals, p.nvals as usize);
                    let v0 = vals[0].v as i64;
                    match p.op as u32 {
                        SIFT_COL_CMP_EQ => {
                            keys.lo = keys.lo.max(v0);
                            keys.hi = keys.hi.min(v0);
                        }
                        SIFT_COL_CMP_LT => {
                            keys.hi = keys.hi.min(if v0 == i64::MIN { i64::MIN } else { v0 - 1 });
                            if v0 == i64::MIN {
                                keys.lo = i64::MAX;
                            }
                        }
                        SIFT_COL_CMP_LE => keys.hi = keys.hi.min(v0),
                        SIFT_COL_CMP_GT => {
                            keys.lo = keys.lo.max(if v0 == i64::MAX { i64::MAX } else { v0 + 1 });
                            if v0 == i64::MAX {
                                keys.hi = i64::MIN;
                            }
                        }
                        SIFT_COL_CMP_GE => keys.lo = keys.lo.max(v0),
                        SIFT_COL_CMP_IN => {
                            let (mut lo, mut hi) = (v0, v0);
                            for val in &vals[1..] {
                                let vk = val.v as i64;
                                lo = lo.min(vk);
                                hi = hi.max(vk);
                            }
                            keys.lo = keys.lo.max(lo);
                            keys.hi = keys.hi.min(hi);
                        }
                        _ => continue,
                    }
                    has_keys = true;
                }
            }
        }
        let mut requested = has_keys.then_some(&keys);
        let mut loaded = mem_loaded;
        if mem_partial && !(has_keys && keys.leaf == mem_keys.leaf && keys.lo >= mem_keys.lo && keys.hi <= mem_keys.hi)
        {
            src.nmem = 0;
            src.nwtok = 0;
            src.mem_loaded = false;
            src.mem_partial = false;
            loaded = false;
            requested = None;
        }
        if !loaded {
            scan_load_wbuf_keys_impl(src, requested)?;
        }
        Ok(())
    }
}
pub use self::scan_load_mem_impl as sift_rs_scan_load_mem;
fn hf_blocks_make(sp: &mut SiftColSourceC, cap: u32) -> Result<(), SiftError> {
    unsafe {
        let (mcxt, hfgen, old_ptr) = (sp.mcxt, sp.hfgen, sp.hfblocks as *mut ColHfBlocksC);
        let c_ptr = pg_alloc(mcxt, size_of::<ColHfBlocksC>(), 8, true)? as *mut ColHfBlocksC;
        let e_ptr = pg_alloc(mcxt, (cap as usize) * size_of::<ColHfBlockC>(), 8, true)? as *mut ColHfBlockC;
        let c = &mut *c_ptr;
        c.hf_gen = hfgen;
        c.cap = cap;
        c.e = e_ptr;
        if let Some(old) = old_ptr.as_mut() {
            if old.hf_gen == hfgen {
                c.seen = old.seen;
                c.nseen = old.nseen;
                old.seen = ptr::null_mut();
                let mask = cap - 1;
                let dst = opt_slice_mut(e_ptr, cap as usize);
                for &ent in opt_slice(old.e, old.cap as usize) {
                    if ent.used {
                        let mut j = hash_u32(ent.blk) & mask;
                        while dst[j as usize].used {
                            j = (j + 1) & mask;
                        }
                        dst[j as usize] = ent;
                        c.n += 1;
                    }
                }
            }
            pg_free(old.seen);
            pg_free(old.e);
            pg_free(old_ptr);
        }
        sp.hfblocks = c_ptr.cast();
        Ok(())
    }
}
unsafe fn col_hf_block(sp: &mut SiftColSourceC, blk: u32) -> Result<Option<usize>, SiftError> {
    unsafe {
        let (mut c, hfgen, mcxt) = (sp.hfblocks as *mut ColHfBlocksC, sp.hfgen, sp.mcxt);
        if c.is_null() || (*c).hf_gen != hfgen {
            sp.hfblocks = ptr::null_mut();
            hf_blocks_make(sp, 64)?;
            c = sp.hfblocks as *mut ColHfBlocksC;
        }
        if blk >= HF_SEEN_MAX {
            return Ok(None);
        }
        let cr = &mut *c;
        let word = blk / 64;
        if word >= cr.nseen {
            let n = (word + 1).max(cr.nseen * 2);
            let s = pg_alloc(mcxt, (n as usize) * size_of::<u64>(), 8, true)? as *mut u64;
            if cr.nseen > 0 {
                sift_pg_base::guard::copy_opt(cr.seen, s, cr.nseen as usize);
                pg_free(cr.seen);
            }
            cr.seen = s;
            cr.nseen = n;
        }
        let seen = opt_slice_mut(cr.seen, cr.nseen as usize);
        let bit = 1u64 << (blk % 64);
        if (seen[word as usize] & bit) == 0 {
            seen[word as usize] |= bit;
            return Ok(None);
        }
        let mut mask = cr.cap - 1;
        let mut i = hash_u32(blk) & mask;
        let entries = opt_slice_mut(cr.e, cr.cap as usize);
        loop {
            let ent = &mut entries[i as usize];
            if !ent.used {
                break;
            }
            if ent.blk == blk {
                return Ok(Some(i as usize));
            }
            i = (i + 1) & mask;
        }
        if cr.n >= cr.cap / 2 {
            if cr.cap >= HF_BLOCKS_MAX {
                return Ok(None);
            }
            let next_cap = cr.cap * 2;
            hf_blocks_make(sp, next_cap)?;
            let cr2 = &mut *sp.hfblocks.cast::<ColHfBlocksC>();
            mask = cr2.cap - 1;
            i = hash_u32(blk) & mask;
            let entries2 = opt_slice_mut(cr2.e, cr2.cap as usize);
            while entries2[i as usize].used {
                i = (i + 1) & mask;
            }
            let ent = &mut entries2[i as usize];
            ent.used = true;
            ent.blk = blk;
            cr2.n += 1;
            return Ok(Some(i as usize));
        }
        let ent = &mut entries[i as usize];
        ent.used = true;
        ent.blk = blk;
        cr.n += 1;
        Ok(Some(i as usize))
    }
}
unsafe fn hf_entry(src: &mut SiftColSourceC, slot: usize) -> &mut ColHfBlockC {
    unsafe {
        let cache = &mut *src.hfblocks.cast::<ColHfBlocksC>();
        &mut opt_slice_mut(cache.e, cache.cap as usize)[slot]
    }
}
pub(crate) unsafe fn col_hf_block_any_impl(src: &mut SiftColSourceC, blk: u32) -> Result<bool, SiftError> {
    unsafe {
        let Some(slot) = col_hf_block(src, blk)? else { return col_hf_deleted_impl(src, blk, 1, None) };
        let entry = hf_entry(src, slot);
        if entry.have & HF_ANY != 0 {
            SIFT_COL_HF_BLOCK_HITS.fetch_add(1, Ordering::Relaxed);
            return Ok(entry.any);
        }
        let any = col_hf_deleted_impl(src, blk, 1, None)?;
        let entry = hf_entry(src, slot);
        entry.any = any;
        entry.have |= HF_ANY;
        Ok(any)
    }
}
pub(crate) unsafe fn col_hf_block_gone_impl(
    src: &mut SiftColSourceC,
    blk: u32,
    gone: &mut [u64; SIFT_OFFMASK_WORDS],
) -> Result<bool, SiftError> {
    unsafe {
        let slot = col_hf_block(src, blk)?;
        if let Some(slot) = slot {
            let br = hf_entry(src, slot);
            if (br.have & HF_GONE) != 0 {
                SIFT_COL_HF_BLOCK_HITS.fetch_add(1, Ordering::Relaxed);
                *gone = br.gone;
                return Ok(br.ok);
            }
        }
        let (log, memo) =
            (&mut *src.hflog.cast::<CSiftTombLog>(), (&raw mut src.hfmemo).cast::<CSiftTombMemo>().as_mut());
        let ok = log.deleted_offsets(src.storage(), &*src.snap, blk, 4096, gone, memo)?;
        if let Some(slot) = slot {
            let br = hf_entry(src, slot);
            br.have |= HF_GONE;
            br.ok = ok;
            br.gone = *gone;
        }
        Ok(ok)
    }
}
pub unsafe fn sift_rs_col_dv_open(src: &mut SiftColSourceC) -> Result<(), SiftError> {
    call_host(|eb| unsafe { dvec_open_try(src, eb) })
}
