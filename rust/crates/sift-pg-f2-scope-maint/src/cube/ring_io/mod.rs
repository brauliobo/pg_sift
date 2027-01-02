use crate::cube::abi::SiftScopeMetaC;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SIFT_L2_HAS_TOPK, SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_LZ4_MIN_PCT, SIFT_SEC_LZ4,
    SIFT_SEC_TOPK_BLOCKS, SIFT_SEC_TOPK_BLOCKS64, SiftKeyRecC, SiftScopeNewestC, SiftScopeTopKBlock64C,
    SiftScopeTopKBlockC, SiftScopeTopKEntryWideC, SiftTopKHeapC, sift_f2a_allocset_create, sift_f2a_mcxt_delete,
    sift_f2a_ring_count, sift_f2a_ring_offset, sift_f2a_ring_start, sift_f2a_rings_bytes, sift_f2a_scope_stream_range,
    sift_f2a_scope_topk_get_ring,
};
use crate::f2::cube::heap::sift_rs_f2a_topk_write;
use crate::f2::cube::wire::{SIFT_CC_ALG_LZ4, lz4_decompress_exact, lz4_try_compress, require_lz4, scope_inner_lz4};
use crate::f2::cube::{palloc, palloc_in, pfree, regrow_in};
use crate::host::sift_host_current_mcxt;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_host::SiftError;
pub(crate) mod blocks;
pub(in crate::cube) use blocks::{
    sift_rs_f2a_scope_topk_append_blocks, sift_rs_f2a_scope_topk_can_append, sift_rs_f2a_scope_topk_open_blocks,
};
const TOPK_CACHE_SLOTS: usize = 8;
#[derive(Copy, Clone)]
struct TopKCache {
    block: u32,
    used: u64,
    raw: *mut u8,
    cap: usize,
}
/// Appends the rings of `rec` in the wide or the narrow form.
pub(super) fn put_ring_as(
    out: &mut dyn ScopeOut,
    rec: &SiftKeyRecC,
    wide: bool,
    nrings: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for r in 0..nrings {
            let mut e = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut n = sift_f2a_ring_count(&rec.root, r);
            if !rec.from.is_null() {
                sift_f2a_scope_topk_get_ring(&*rec.from, &rec.root, r, e.as_mut_ptr(), &mut n)?;
            } else {
                let start = sift_f2a_ring_start(&rec.root, r, rec.topk_wide) as usize;
                let esize = if rec.topk_wide {
                    size_of::<crate::cube::abi::SiftScopeTopKEntryWideC>()
                } else {
                    size_of::<crate::cube::abi::SiftScopeTopKEntryC>()
                };
                let bytes =
                    &sift_pg_base::guard::opt_slice(rec.topk.cast::<u8>(), start + (n as usize) * esize)[start..];
                crate::f2::cube::topk::sift_topk_read(bytes, n, rec.topk_wide, &mut e[..n as usize]);
            }
            let h = SiftTopKHeapC {
                n,
                cap: 0,
                depth: 0,
                dropped: false,
                invalid: false,
                excl_bits: 0,
                e: e.as_mut_ptr(),
                order: ptr::null(),
            };
            let mut wn = 0u32;
            sift_rs_f2a_topk_write(&h, wide, out, &mut wn)?;
        }
        Ok(())
    }
}
/// Compresses a block of rings in place when that pays, and says whether it did.
pub(super) fn pack_block_vec(block: &mut Vec<u8>, legacy: bool) -> Result<bool, sift_host::SiftError> {
    let raw_len = block.len() as u64;
    if raw_len > u64::from(u32::MAX) {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope object: rings exceed 4 GiB block limit"));
    }
    if raw_len > 0
        && (!legacy || raw_len <= 64 * 1024)
        && scope_inner_lz4()
        && let Some(packed) = lz4_try_compress(block)
    {
        let overhead = if legacy { 4u64 } else { 0u64 };
        if (packed.len() as u64 + overhead) * 100 <= raw_len * (100 - SIFT_SCOPE_TOPK_LZ4_MIN_PCT) {
            let raw32 = raw_len as u32;
            block.clear();
            if legacy {
                block.extend_from_slice(&raw32.to_ne_bytes());
            }
            block.extend_from_slice(&packed);
            return Ok(true);
        }
    }
    Ok(false)
}
fn write_block_vec(
    out: &mut Vec<u8>,
    raw_off: u64,
    recs: &mut [SiftKeyRecC],
    nrings: u32,
    wide: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for rec in recs.iter_mut() {
            if (rec.root.flags & SIFT_L2_HAS_TOPK) == 0 {
                continue;
            }
            let bytes = sift_f2a_rings_bytes(&rec.root, nrings, wide);
            let off = raw_off + out.len() as u64;
            if rec.topk_wide != wide {
                put_ring_as(out, rec, wide, nrings)?;
            } else if !rec.from.is_null() {
                let roff = sift_f2a_ring_offset(&rec.root);
                let old_len = out.len();
                out.resize(old_len + bytes as usize, 0);
                if bytes > 0 {
                    (&*rec.from).topk.get().read_into(roff, &mut out[old_len..])?;
                }
            } else if bytes > 0 {
                out.extend_from_slice(sift_pg_base::guard::opt_slice(rec.topk.cast::<u8>(), bytes as usize));
            }
            rec.root.topk_off = off as u32;
            rec.root.reserved0 = (off >> 32) as u32;
        }
        Ok(())
    }
}
pub fn sift_rs_f2a_scope_topk_write(
    out: &mut dyn ScopeOut,
    recs: &mut [SiftKeyRecC],
    nrecs: u32,
    nrings: u32,
    wide: bool,
) -> Result<u32, sift_host::SiftError> {
    let n = nrecs.div_ceil(SIFT_SCOPE_KEY_BLOCK);
    let start = out.len();
    let rec_sl = if nrecs == 0 { &mut [][..] } else { &mut recs[..nrecs as usize] };
    let mut block = Vec::new();
    if n <= 1 {
        write_block_vec(&mut block, 0, rec_sl, nrings, wide)?;
        let lz4 = pack_block_vec(&mut block, true)?;
        out.append(&block)?;
        return Ok(if lz4 { SIFT_SEC_LZ4 } else { 0 });
    }
    let mut dir = vec![SiftScopeTopKBlock64C::default(); n as usize + 1];
    let mut raw = 0u64;
    for i in 0..n {
        let first = (i * SIFT_SCOPE_KEY_BLOCK) as usize;
        let cnt = (nrecs as usize - first).min(SIFT_SCOPE_KEY_BLOCK as usize);
        let stored_off = out.len() - start;
        dir[i as usize] = SiftScopeTopKBlock64C { raw_off: raw, stored_off };
        block.clear();
        write_block_vec(&mut block, raw, &mut rec_sl[first..first + cnt], nrings, wide)?;
        raw += block.len() as u64;
        pack_block_vec(&mut block, false)?;
        out.append(&block)?;
    }
    let end_stored = out.len() - start;
    dir[n as usize] = SiftScopeTopKBlock64C { raw_off: raw, stored_off: end_stored };
    blocks::write_topk_fences_dir(out, &dir)
}
