use crate::c::{sift_host_colz_available, sift_host_colz_bound};
use crate::host::sift_colz_compress;
use crate::scope::store::chunk::part_pack::{
    CScopeOptSubEntry, sift_f2b_hook_ctree_route_opt_info, sift_f2b_hook_write_mark,
    sift_rs_f2b_opt_read_old_ents,
};
use crate::scope::store::chunk::part_plan::CSiftScopeSecEntry;
use crate::scope::store::chunk::planes_io::{
    sift_f2b_hook_ctree_has_cow, sift_f2b_hook_write_add_len, sift_f2b_hook_write_mark_reused,
};
use crate::scope::store::pack_par::{OptPackBatch, compress_opt_block_zstd};
use crate::scope::store::{CSiftScopeSection, SEC_SCOPE_COW_CHUNK, SIFT_SCOPE_SECTIONS_CAP};
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_f2_scope_store::chunk_wire::{
    SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_DIR_BLK, SIFT_SCOPE_OPT_RAW_BIT, SIFT_SCOPE_OPT_VAR_BIT,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
pub(crate) fn push_opt_blocks(
    ents: &mut Vec<CScopeOptSubEntry>,
    mut off: u64,
    end: u64,
    blk_sz: u64,
) {
    while off < end {
        let len = (end - off).min(blk_sz) as u32;
        ents.push(CScopeOptSubEntry {
            raw_off: off,
            blob_off: 0,
            raw_len: len,
            comp_len: 0,
            crc: 0,
            pad: 0,
        });
        off += u64::from(len);
    }
}
fn load_old_opt_ents(
    old_ctree: *mut c_void,
    old_blob_off: u64,
    old_blob_len: u64,
) -> Result<Vec<CScopeOptSubEntry>, SiftError> {
    unsafe {
        let mut old_cnt = 0u32;
        let mut old_ptr = ptr::null_mut();
        sift_rs_f2b_opt_read_old_ents(
            old_ctree,
            old_blob_off,
            old_blob_len,
            &mut old_cnt,
            &mut old_ptr,
        )?;
        let mut vec = Vec::new();
        if !old_ptr.is_null() && old_cnt > 0 {
            vec.extend_from_slice(slice::from_raw_parts(old_ptr, old_cnt as usize));
            crate::scope::store::host_pfree(old_ptr);
        }
        Ok(vec)
    }
}
fn try_mark_opt_reused(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_blob_off: u64,
    old_blob_len: u64,
    oe: &CScopeOptSubEntry,
    ent: &mut CScopeOptSubEntry,
) -> Result<bool, SiftError> {
    unsafe {
        let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
        if clen == 0 || oe.blob_off + u64::from(clen) > old_blob_len {
            return Ok(false);
        }
        let mut ok = false;
        crate::scope::store::call_eb(|eb| {
            crate::status_of(
                eb,
                sift_f2b_hook_write_mark_reused(
                    &*out,
                    old_blob_off + oe.blob_off,
                    u64::from(clen),
                    SEC_SCOPE_COW_CHUNK,
                    &mut ok,
                ),
            )
        })?;
        if ok {
            ent.comp_len = oe.comp_len;
            sift_f2b_hook_write_add_len(out, u64::from(clen));
        }
        Ok(ok)
    }
}
fn write_opt_block_payload(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    raw: &[u8],
    comp: Option<&[u8]>,
    ent: &mut CScopeOptSubEntry,
) -> Result<(), SiftError> {
    if let Some(c) = comp
        && !c.is_empty()
        && c.len() < raw.len()
    {
        crate::scope::store::scope_write_bytes(out, c)?;
        ent.comp_len = c.len() as u32;
    } else {
        crate::scope::store::scope_write_bytes(out, raw)?;
        ent.comp_len = (raw.len() as u32) | SIFT_SCOPE_OPT_RAW_BIT;
    }
    Ok(())
}
pub(crate) fn mark_opt_sub_range(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base_off: u64,
    blob_off: u64,
) -> Result<(), SiftError> {
    let (after_len, has_mark, _, _) = crate::scope::store::scope_write_meta(out);
    if has_mark && after_len > base_off + blob_off {
        unsafe {
            sift_f2b_hook_write_mark(
                out,
                base_off + blob_off,
                after_len - (base_off + blob_off),
                SEC_SCOPE_COW_CHUNK,
            )
        }?;
    }
    Ok(())
}
pub(crate) fn finish_opt_entries(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    ents: &[CScopeOptSubEntry],
    cnt: u32,
) -> Result<(), SiftError> {
    crate::scope::store::scope_write_slice(out, ents)?;
    crate::scope::store::scope_write_bytes(out, &cnt.to_le_bytes())
}
pub(crate) unsafe fn sift_rs_f2b_pack_route_subs(
    raw_obj: *const CSiftScopeSection,
    dir_ptr: *const CSiftScopeSecEntry,
    nsec: u32,
    route_start: u64,
    route_raw_len: u64,
    level: i32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_ctree: *mut c_void,
    out_off: *mut u64,
    bytes_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (base_off, _, has_mark_reused, _) = crate::scope::store::scope_write_meta(out);
        *out_off = base_off;
        *bytes_out = 0;
        if route_raw_len == 0 {
            return Ok(());
        }
        let dir = crate::scope::store::c_slice(dir_ptr, nsec);
        let route_end = route_start + route_raw_len;
        let mut secs: Vec<CSiftScopeSecEntry> = Vec::with_capacity(SIFT_SCOPE_SECTIONS_CAP);
        for &e in dir {
            if secs.len() >= SIFT_SCOPE_SECTIONS_CAP {
                break;
            }
            if e.len > 0 && e.off >= route_start && e.off < route_end {
                secs.push(e);
            }
        }
        sift_host::sort::sort_by_key(&mut secs[..], |s| s.off);
        let mut ents: Vec<CScopeOptSubEntry> = Vec::new();
        let mut pos = 0u64;
        for s in &secs {
            let lo = s.off - route_start;
            let hi = route_raw_len.min(lo + s.len);
            if lo > pos {
                push_opt_blocks(&mut ents, pos, lo, SIFT_SCOPE_CHUNK_BYTES as u64);
            }
            if hi > lo {
                push_opt_blocks(&mut ents, lo, hi, SIFT_SCOPE_CHUNK_BYTES as u64);
            }
            pos = pos.max(hi);
        }
        if pos < route_raw_len {
            push_opt_blocks(&mut ents, pos, route_raw_len, SIFT_SCOPE_CHUNK_BYTES as u64);
        }
        let (mut old_route_start, mut old_blob_off, mut old_blob_len, mut _oo, mut _ol) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut old_has_cow = false;
        let old_ents_vec = if !old_ctree.is_null() {
            sift_f2b_hook_ctree_route_opt_info(
                old_ctree.cast(),
                &mut old_route_start,
                &mut old_blob_off,
                &mut old_blob_len,
                &mut _oo,
                &mut _ol,
            );
            old_has_cow = sift_f2b_hook_ctree_has_cow(old_ctree.cast());
            load_old_opt_ents(old_ctree, old_blob_off, old_blob_len)?
        } else {
            Vec::new()
        };
        let mut old_by_raw: std::collections::HashMap<(u64, u32), usize> =
            if has_mark_reused && old_has_cow && !old_ents_vec.is_empty() {
                std::collections::HashMap::with_capacity(old_ents_vec.len())
            } else {
                std::collections::HashMap::new()
            };
        let mut old_by_crc: std::collections::HashMap<(u32, u32), u32> =
            if has_mark_reused && !old_ents_vec.is_empty() {
                std::collections::HashMap::with_capacity(old_ents_vec.len())
            } else {
                std::collections::HashMap::new()
            };
        let mut old_crc_next: Vec<u32> = if has_mark_reused && !old_ents_vec.is_empty() {
            vec![u32::MAX; old_ents_vec.len()]
        } else {
            Vec::new()
        };
        if has_mark_reused && !old_ents_vec.is_empty() {
            for (idx, oe) in old_ents_vec.iter().enumerate().rev() {
                let clen = oe.comp_len & !SIFT_SCOPE_OPT_RAW_BIT;
                if clen == 0 || oe.blob_off + u64::from(clen) > old_blob_len {
                    continue;
                }
                if old_has_cow {
                    old_by_raw.insert((oe.raw_off, oe.raw_len), idx);
                }
                let prev = old_by_crc
                    .insert((oe.raw_len, oe.crc), idx as u32)
                    .unwrap_or(u32::MAX);
                old_crc_next[idx] = prev;
            }
        }
        crate::scope::store::scope_write_bytes(out, &SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes())?;
        let mut fallback_comp: Vec<u8> = Vec::new();
        let mut batch = OptPackBatch::new(ents.len() as u32, SIFT_SCOPE_CHUNK_BYTES);
        let flush_batch = |batch: &mut OptPackBatch,
                           ents: &mut [CScopeOptSubEntry],
                           fallback_comp: &mut Vec<u8>|
         -> Result<(), SiftError> {
            batch.flush(
                level,
                |_idx, rlen, crc| {
                    !old_by_crc.is_empty() && old_by_crc.contains_key(&(rlen, crc))
                },
                |idx, raw_sl, comp_sl, sub| {
                    let ent = &mut ents[idx];
                    ent.crc = sub.crc;
                    ent.blob_off = crate::scope::store::scope_write_meta(out).0 - base_off;
                    let mut reused = false;
                    if !old_by_crc.is_empty()
                        && let Some(&first_idx) = old_by_crc.get(&(ent.raw_len, sub.crc))
                    {
                        let mut cur = first_idx;
                        while cur != u32::MAX {
                            let oe = &old_ents_vec[cur as usize];
                            if try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, ent)? {
                                reused = true;
                                break;
                            }
                            cur = old_crc_next[cur as usize];
                        }
                    }
                    if !reused {
                        let comp = if sub.compressed {
                            comp_sl
                        } else {
                            compress_opt_block_zstd(raw_sl, level, fallback_comp)
                        };
                        write_opt_block_payload(out, raw_sl, comp, ent)?;
                        mark_opt_sub_range(out, base_off, ent.blob_off)?;
                    }
                    Ok(())
                },
            )
        };
        for i in 0..ents.len() {
            crate::pg::check_interrupts()?;
            let rlen = ents[i].raw_len;
            let raw_off = ents[i].raw_off;
            let mut reused = false;
            if !old_by_raw.is_empty()
                && let Some(src_off) = crate::cube::pool::sift_scpool_find_source(
                    raw_obj.cast(),
                    route_start + raw_off,
                    u64::from(rlen),
                    old_ctree,
                )
                && src_off >= old_route_start
                && let Some(&idx) = old_by_raw.get(&(src_off - old_route_start, rlen))
            {
                if !batch.is_empty() {
                    flush_batch(&mut batch, &mut ents, &mut fallback_comp)?;
                }
                let oe = &old_ents_vec[idx];
                let cur_len = crate::scope::store::scope_write_meta(out).0;
                if try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, &mut ents[i])? {
                    ents[i].crc = oe.crc;
                    ents[i].blob_off = cur_len - base_off;
                    reused = true;
                }
            }
            if reused {
                continue;
            }
            batch.push_read(raw_obj, route_start + raw_off, i, rlen)?;
            if batch.is_full() {
                flush_batch(&mut batch, &mut ents, &mut fallback_comp)?;
            }
        }
        if !batch.is_empty() {
            flush_batch(&mut batch, &mut ents, &mut fallback_comp)?;
        }
        finish_opt_entries(out, &ents, ents.len() as u32)?;
        let final_len = crate::scope::store::scope_write_meta(out).0;
        *bytes_out = final_len - base_off;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_pack_opt_dir(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_ctree: *mut c_void,
    new_blob_off: &mut u64,
    bytes_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (base_off, _, has_mark_reused, _) = crate::scope::store::scope_write_meta(out);
        *new_blob_off = base_off;
        *bytes_out = 0;
        if raw_len == 0 {
            return Ok(());
        }
        let blk_u64 = SIFT_SCOPE_OPT_DIR_BLK as u64;
        let nblk = raw_len.div_ceil(blk_u64) as u32;
        let (mut _rs, mut _r0, mut _r1, mut old_blob_off, mut old_blob_len) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let old_ents_vec = if !old_ctree.is_null() {
            sift_f2b_hook_ctree_route_opt_info(
                old_ctree.cast(),
                &mut _rs,
                &mut _r0,
                &mut _r1,
                &mut old_blob_off,
                &mut old_blob_len,
            );
            load_old_opt_ents(old_ctree, old_blob_off, old_blob_len)?
        } else {
            Vec::new()
        };
        crate::scope::store::scope_write_bytes(out, &SIFT_SCOPE_OPT_VAR_BIT.to_le_bytes())?;
        let mut ents = vec![CScopeOptSubEntry::default(); nblk as usize];
        let mut raw_buf = vec![0u8; SIFT_SCOPE_OPT_DIR_BLK];
        let has_lz4 = sift_host_colz_available(SIFT_CC_ALG_LZ4);
        let lz4_cap = if has_lz4 {
            sift_host_colz_bound(SIFT_CC_ALG_LZ4, SIFT_SCOPE_OPT_DIR_BLK)
                .max(SIFT_SCOPE_OPT_DIR_BLK)
        } else {
            SIFT_SCOPE_OPT_DIR_BLK
        };
        let mut comp_buf = vec![0u8; lz4_cap];
        let mut copy_buf = ptr::null_mut();
        let mut copy_cap = 0usize;
        for (i, ent) in ents.iter_mut().enumerate() {
            crate::pg::check_interrupts()?;
            let roff = (i as u64) * blk_u64;
            let rlen = blk_u64.min(raw_len - roff) as u32;
            crate::scope::store::section_read_bytes(
                raw_obj,
                start + roff,
                &mut raw_buf[..rlen as usize],
            )?;
            let crc = crc32c(&raw_buf[..rlen as usize]);
            ent.raw_off = roff;
            ent.raw_len = rlen;
            ent.crc = crc;
            ent.blob_off = crate::scope::store::scope_write_meta(out).0 - base_off;
            let mut reused = false;
            if let Some(oe) = old_ents_vec.get(i)
                && oe.raw_len == rlen
                && oe.crc == crc
            {
                if has_mark_reused && try_mark_opt_reused(out, old_blob_off, old_blob_len, oe, ent)?
                {
                    continue;
                }
                let mut copied = false;
                crate::scope::store::pack_par_opt::sift_rs_f2b_opt_copy_old_sub(
                    old_ctree.cast(),
                    out,
                    ent,
                    oe,
                    old_blob_off,
                    old_blob_len,
                    &mut copy_buf,
                    &mut copy_cap,
                    &mut copied,
                )?;
                reused = copied;
            }
            if !reused {
                let clen = if has_lz4 {
                    sift_colz_compress(
                        i32::from(SIFT_CC_ALG_LZ4),
                        9,
                        raw_buf.as_ptr().cast(),
                        rlen as usize,
                        comp_buf.as_mut_ptr().cast(),
                        comp_buf.len(),
                    )
                } else {
                    0
                };
                let comp = (clen > 0).then_some(&comp_buf[..clen]);
                write_opt_block_payload(out, &raw_buf[..rlen as usize], comp, ent)?;
            }
            mark_opt_sub_range(out, base_off, ent.blob_off)?;
        }
        if !copy_buf.is_null() {
            crate::scope::store::host_pfree(copy_buf);
        }
        finish_opt_entries(out, &ents, nblk)?;
        let final_len = crate::scope::store::scope_write_meta(out).0;
        *bytes_out = final_len - base_off;
        Ok(())
    }
}
