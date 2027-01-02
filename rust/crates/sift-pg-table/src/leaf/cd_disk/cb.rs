use crate::leaf::cd_disk::*;
use sift_pg_base::zero::FromZeros;
unsafe extern "C" fn disk_append_head_cb(
    ctx: *mut c_void,
    h: u32,
    dh: u32,
    b: *mut CSiftColDeltaBatch,
    n: CFullTransactionId,
) -> bool {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        if !d.capture.is_null() && d.alloc_blks.is_empty() {
            d.chain_mask = u32::MAX;
            return false;
        }
        crate::common::tbl_pg_val(d.rel.as_ref(), || append_in_place_rs(d, h, dh, &mut *b, n.value, false))
    }
}
unsafe extern "C" fn disk_dir_data_head_cb(ctx: *mut c_void, dh: u32) -> u32 {
    unsafe {
        let d = &*ctx.cast::<DiskChainRs>();
        let pid = (*d.entry).part_id as u32;
        crate::common::tbl_pg_val(d.rel.as_ref(), || cddir_newest_data_rs(&*d.rel, pid, dh))
    }
}
fn flush_new_pages(d: &mut DiskChainRs) -> Result<(), SiftError> {
    crate::host::newlog_end_inner(&mut d.new_pages)
}
unsafe extern "C" fn disk_dir_promote_cb(ctx: *mut c_void, dh: u32, np: c_int) -> u32 {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        let (pid, rel) = ((*d.entry).part_id as u32, d.rel);
        crate::common::tbl_pg_val(rel.as_ref(), || {
            flush_new_pages(d)?;
            let mut dr =
                CSiftColDeltaDiskReader { rel, part_id: pid, snap_manifest_ver: 0, head_mask: ptr::null_mut() };
            let r = sift_col_delta_disk_reader(&mut dr);
            let crate::cd::dir_io::Promotion { entries, coverage, lo, hi } =
                crate::cd::dir_io::promote_entries(dh, np, &r, &*rel, pid)?;
            let ncov = coverage.len() as u32;
            let blk = sift_fsm_alloc_meta_page(&*rel);
            let gen_id = sift_manifest_new_gen(rel, 1);
            let v2 = sift_rs_cddir_promote_fits_v2(np, ncov);
            fmt_dir_pg_gen(DirPageGenSpec {
                rel: &*rel,
                blk,
                gen_id,
                pid,
                next: INVALID_BLOCK_NUMBER,
                pb: 0,
                pfx: 0,
                entries: &entries,
                v2,
                coverage: &coverage,
                lo,
                hi,
            })?;

            if blk != INVALID_BLOCK_NUMBER {
                d.alloc_blks.push(blk);
            }
            Ok(blk)
        })
    }
}
unsafe extern "C" fn disk_dir_add_cb(
    ctx: *mut c_void,
    dh: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
) -> u32 {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        let rel = d.rel;
        let pid = (*d.entry).part_id as u32;
        let is_idx = crate::leaf::rel_is_index(&*rel);
        crate::common::tbl_pg_val(rel.as_ref(), || {
            crate::leaf::cd_visit_id(11);
            flush_new_pages(d)?;
            d.tail_committed = false;
            let result = sift_rs_disk_dir_add(DiskDirAddReq {
                rel: &*rel,
                part_id: pid,
                is_index: is_idx,
                dh,
                blks: opt_slice(blks, n.max(0) as usize),
                parts: opt_slice(parts, n.max(0) as usize),
                alloc_blks: &d.alloc_blks,
                has_capture: !d.capture.is_null(),
                tail_blk: d.tail_blk,
            })?;
            d.tail_committed = result.tail_committed;
            if result.replaced_head && dh != INVALID_BLOCK_NUMBER {
                d.replace_blks.push(dh);
            }
            d.alloc_blks.extend(result.created_blks.into_iter().filter(|&blk| blk != INVALID_BLOCK_NUMBER));
            Ok(result.new_head)
        })
    }
}
unsafe extern "C" fn disk_reserve_gens_cb(ctx: *mut c_void, n: u32) -> u64 {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        if d.gen_left < n {
            return sift_manifest_new_gen(d.rel, n);
        }
        let f = d.gen_next;
        d.gen_next += u64::from(n);
        d.gen_left -= n;
        f
    }
}
unsafe extern "C" fn disk_new_page_cb(
    ctx: *mut c_void,
    b: *const CSiftColDeltaBatch,
    prev: u32,
    depth: u16,
    gen_id: u64,
) -> u32 {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        let rel = d.rel;
        let e = &*d.entry;
        let pid = e.part_id as u32;
        let flags = crate::leaf::rel_flags(&*rel);
        let is_idx = (flags & (1 << 4)) != 0;
        crate::common::tbl_pg_val(rel.as_ref(), || {
            let dp = sift_rs_disk_new_page_data_alloc(is_idx, e.total_bytes, depth, sift_fsm_meta_has_spare(&*rel));
            let blk = if dp { sift_fsm_alloc(&*rel, 1).start } else { sift_fsm_alloc_meta_page(&*rel) };
            if blk != INVALID_BLOCK_NUMBER {
                d.alloc_blks.push(blk);
            }
            let page: *mut u8 = crate::host::newlog_page_inner(&mut d.new_pages, blk)?;
            sift_col_delta_page_init(page, gen_id, pid, prev, depth);
            let (flags_off, mask_off) = (SIFT_PAGE_HDR_SIZE + 4, SIFT_PAGE_HDR_SIZE + 20);
            crate::types::wr_at(page, flags_off, crate::types::rd_at::<u16>(page, flags_off) | SIFT_CDPG_CHAIN_MASK);
            crate::types::wr_at(page, mask_off, if depth == 1 { 0u32 } else { d.chain_mask });
            if !sift_col_delta_page_append(page, b) {
                return Err(SiftError::invariant("a column delta batch of one page did not fit an empty page"));
            }
            d.chain_mask = crate::types::rd_at(page, mask_off);
            if crate::leaf::cd_test_flag(c"legacy_delta_header") {
                crate::types::wr_at(
                    page,
                    flags_off,
                    crate::types::rd_at::<u16>(page, flags_off) & !SIFT_CDPG_CHAIN_MASK,
                );
                crate::types::wr_at(page, mask_off, 0u32);
                sift_f2_wire::page::page_seal(&mut *page.cast());
            }
            Ok(blk)
        })
    }
}
unsafe extern "C" fn disk_commit_anchor_cb(ctx: *mut c_void, a: *const CSiftColDeltaAnchor) {
    unsafe {
        let d = &mut *ctx.cast::<DiskChainRs>();
        let rel = d.rel;
        {
            crate::common::tbl_pg_void(rel.as_ref(), || {
                flush_new_pages(d)?;
                if !d.capture.is_null() {
                    *d.capture = *a;
                    return Ok(());
                }
                if d.tail_committed {
                    d.tail_committed = false;
                    d.committed = true;
                    d.alloc_blks.clear();
                    d.replace_blks.clear();
                    crate::leaf::cd_fail_inject_point()?;
                    return Ok(());
                }
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
                tv.tail_blk = d.tail_blk;
                if d.tail_blk != INVALID_BLOCK_NUMBER {
                    part_tail_read_inner(&*rel, &*d.entry.cast::<SiftPartitionEntry>(), &mut *ptr::from_mut(&mut tv))?;
                }
                crate::leaf::cd_check_dsm_fail(c"col_delta_dir_commit")?;
                let rel_ext: Vec<CSiftExtent> =
                    d.replace_blks.iter().map(|&b| CSiftExtent { start: b, nblocks: 1 }).collect();
                d.committed = false;
                let mut edit: crate::types::CSiftManifestEdit = FromZeros::new_zeroed();
                edit.part_id = (*d.entry).part_id;
                edit.key_lo = (*d.entry).key_lo.as_ptr();
                edit.set_col_delta = true;
                edit.new_col_delta = core::ptr::read(a.cast());
                edit.release = if rel_ext.is_empty() { ptr::null() } else { rel_ext.as_ptr() };
                edit.nrelease = rel_ext.len() as i32;
                edit.committed = ptr::from_mut(&mut d.committed);
                sift_part_tail_commit_heads(&*rel, d.entry.cast(), ptr::from_ref(&tv), ptr::from_ref(&edit));
                d.alloc_blks.clear();
                d.replace_blks.clear();
                d.committed = false;
                Ok(())
            });
        }
    }
}
pub fn cdio_dir_newest_data_try(d: &DiskChainRs, dh: u32) -> Result<u32, SiftError> {
    unsafe { cddir_newest_data_rs(&*d.rel, (*d.entry).part_id as u32, dh) }
}
pub fn sift_col_delta_disk_writer(d: &mut DiskChainRs) -> CSiftColDeltaWriter {
    d.tail_blk = if d.capture.is_null() { partentry_disk_tail_blk(unsafe { &*d.entry }) } else { INVALID_BLOCK_NUMBER };
    d.tail_committed = false;
    disk_writer(d)
}
pub(crate) fn disk_writer(d: &mut DiskChainRs) -> CSiftColDeltaWriter {
    CSiftColDeltaWriter {
        ctx: ptr::from_mut(d).cast(),
        append_head: disk_append_head_cb,
        dir_data_head: disk_dir_data_head_cb,
        dir_promote: disk_dir_promote_cb,
        dir_add: disk_dir_add_cb,
        reserve_gens: disk_reserve_gens_cb,
        new_page: disk_new_page_cb,
        commit_anchor: disk_commit_anchor_cb,
    }
}
