use super::*;
use crate::f2::manifest::rt::io_meta::{f2_pages, report_damage};
use sift_page::{PageAt, PageSource, PinnedPage};
pub fn sift_r3_part_in_memory<'a>(
    rel: Option<&'a sift_abi::HostRel>,
    pin: &CPartIn,
) -> Result<(CPartDesc, PgBox<'a, CSiftPart>), sift_host::SiftError> {
    unsafe {
        let nsec = pin.nsections as usize;
        let mut secs = sift_pg_base::guard::opt_slice(pin.sections, nsec).to_vec();
        sift_host::sort::sort_by_key(&mut secs[..], |s| s.tag);
        let mut dir = vec![CSecDirEntry::default(); nsec];
        let fixed = core::mem::size_of::<CPartHeaderData>() as u32
            + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
        let mut inline_bytes = 0u32;
        for i in 0..nsec {
            if secs[i].fill.is_some() || (i > 0 && secs[i].tag == secs[i - 1].tag) {
                return Err(invalid_err("sift: a part in memory takes its sections as they are, once each"));
            }
            secs[i].inline_in_header = true;
            sift_part_secdir_init(&mut dir[i], &secs[i]);
            dir[i].off = (fixed + inline_bytes) as u64;
            inline_bytes += maxalign_u64(secs[i].len) as u32;
        }
        let hdr_ver = part_write_version_impl(rel, pin.fmt21_flags)?;
        let total = (fixed + inline_bytes) as usize;
        let mut h = CPartHeaderData::default();
        init_part_hdr(&mut h, pin, hdr_ver, nsec as i32, 0, 0, 0, INVALID_BLOCK_NUMBER, inline_bytes, true);
        let mut image = vec![0u8; total];
        h.encode(&mut image)?;
        let entries = image[h.secdir_off as usize..].chunks_exact_mut(SiftSecDirEntry::WIRE_SIZE);
        for (to, d) in entries.zip(&dir) {
            SiftSecDirEntry { tag: d.tag, flags: d.flags, crc32c: d.crc32c, off: d.off, len: d.len }.encode(to)?;
        }
        for (s, d) in secs.iter().zip(&dir) {
            let data = sift_pg_base::guard::opt_slice(s.data.cast::<u8>(), s.len as usize);
            image[d.off as usize..][..data.len()].copy_from_slice(data);
        }
        let desc = sift_part_build_desc(pin, INVALID_BLOCK_NUMBER, total as u64, hdr_ver, pin.fmt21_flags, None, None);
        let at = PartAt::new(INVALID_BLOCK_NUMBER, pin.part_gen, pin.part_id);
        let part = keep_part(rel, &PartHeader::parse(image, at)?, None)?;
        Ok((desc, part))
    }
}
pub unsafe extern "C" fn sift_part_open(
    rel: *mut HostRel,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> *mut CSiftPart {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            *out = sift_r3_part_open(&*rel, header_blk, part_gen, part_id)?.into_raw();
            Ok(())
        })
    }
}
pub fn sift_r3_part_open(
    rel: &HostRel,
    header_blk: u32,
    part_gen: u64,
    _part_id: u32,
) -> Result<PgBox<'_, CSiftPart>, SiftError> {
    open_part(rel, PartAt::new(header_blk, part_gen, SIFT_PART_ID_ANY))
}
pub fn sift_r3_part_open_desc<'a>(
    rel: &'a HostRel,
    desc: &CPartDesc,
    _part_id: u32,
) -> Result<PgBox<'a, CSiftPart>, SiftError> {
    let pgen = desc.part_gen;
    if (desc.ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
        let (img, remote, part_id) = sift_r3_pf_tier_host_open_try(rel, desc.part_gen)?;
        let image = img.to_vec();
        let at = PartAt::new(INVALID_BLOCK_NUMBER, pgen, part_id);
        let header = PartHeader::parse_remote(image, at).map_err(|found| name_index(rel, report_damage(rel, found)))?;
        return keep_part(Some(rel), &header, remote);
    }
    let flags = u32::from(desc.flags);
    let packed = flags & SIFT_PART_FLAG_PACKED_SLOT != 0;
    let slot = packed.then_some((flags >> SIFT_PART_PACK_SLOT_SHIFT) as u8 & 0xF);
    open_part(rel, PartAt { slot, ..PartAt::new(desc.header_blk, pgen, SIFT_PART_ID_ANY) })
}
pub fn sift_r3_part_move_tail_guarded(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cut: u32,
    targets: &[CExtent],
    guard: Option<&mut sift_abi::HostBuildGuard>,
) -> Result<CPartMove, sift_host::SiftError> {
    let guard = guard.as_deref().map_or(ptr::null_mut(), sift_abi::HostBuildGuard::as_ptr);
    let nto = targets.len() as c_int;
    unsafe {
        let part = sift_pg_col::host::types::OpenPart::borrow(ptr::from_ref(part))
            .map(crate::storage::abi::PartViewRef::from)?;
        let mut ext = Vec::with_capacity(part.extents().len() + targets.len());
        let mut freed = Vec::with_capacity(part.extents().len() + part.extlist_pages().len() + 1);
        PartWriter::write(rel, targets, false, false, c"sift-part-move-buffered", |writer| {
            let mut at: c_int = 0;
            let mut used = 0u32;
            let pgen = part.part_gen();
            let pid = part.part_id();
            for &e in part.extents() {
                let end = (e.start as u64) + (e.nblocks as u64);
                let moved_from = e.start.max(cut);
                if e.start < cut {
                    add_piece(&mut ext, e.start, (end.min(cut as u64) - e.start as u64) as u32);
                }
                if end <= cut as u64 {
                    continue;
                }
                freed.push(CExtent { start: moved_from, nblocks: (end - moved_from as u64) as u32 });
                let mut from = moved_from;
                while (from as u64) < end {
                    if at >= nto {
                        return Err(corrupt_err(format!(
                            "index \"{}\": the blocks reserved for the move of part {pgen} hold fewer pages than the stream has above block {cut}",
                            rel.name()
                        )));
                    }
                    let t = targets[at as usize];
                    let take = (end - from as u64).min((t.nblocks - used) as u64) as u32;
                    for b in 0..take {
                        sift_r3_pf_copy_stream_page_try(rel, writer, pgen, pid, from + b, t.start + used + b)?;
                    }
                    add_piece(&mut ext, t.start + used, take);
                    from += take;
                    used += take;
                    if used == t.nblocks {
                        at += 1;
                        used = 0;
                    }
                }
            }
            if at != nto {
                return Err(corrupt_err(format!(
                    "index \"{}\": the blocks reserved for the move of part {} hold more pages than the stream has above block {cut}",
                    rel.name(),
                    part.part_gen()
                )));
            }
            Ok(())
        })?;
        let next = ext.len() as i32;
        let mut page_img = [0u64; BLCKSZ / 8];
        let page = page_img.as_mut_ptr().cast::<c_char>();
        let header = PageAt::main(part.header_blk());
        let bytes = &mut *page.cast::<[u8; BLCKSZ]>();
        bytes.copy_from_slice(&*f2_pages(rel).pin(header)?.read()?);
        let mut writer = PageWriter::from_existing(bytes)?;
        let pdata = writer.payload_area_mut();
        let h_copy = *pdata.as_ptr().cast::<CPartHeaderData>();
        let (secdir_off, nsec, fixed, old_meta, inline_meta_len) = (
            h_copy.secdir_off as usize,
            h_copy.nsec as usize,
            h_copy.extents_off,
            h_copy.inline_meta_off,
            h_copy.inline_meta_len,
        );
        let ninline = (((SIFT_PAGE_PAYLOAD as u32) - fixed - inline_meta_len) / core::mem::size_of::<CExtent>() as u32)
            .min(next as u32);
        let meta = if inline_meta_len > 0 { fixed + ninline * core::mem::size_of::<CExtent>() as u32 } else { 0 };
        if inline_meta_len > 0 {
            pdata.copy_within(old_meta as usize..old_meta as usize + inline_meta_len as usize, meta as usize);
            let sdir = crate::f2::storage::common::raw_slice_mut(
                pdata[secdir_off..].as_mut_ptr().cast::<CSecDirEntry>(),
                nsec,
            );
            for s in sdir {
                if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
                    s.off = s.off - old_meta as u64 + meta as u64;
                }
            }
        }
        sift_pg_base::guard::copy_opt(
            ext.as_ptr().cast::<u8>(),
            pdata[fixed as usize..].as_mut_ptr(),
            (ninline as usize) * core::mem::size_of::<CExtent>(),
        );
        let mut extlist = INVALID_BLOCK_NUMBER;
        if (ninline as i32) < next {
            sift_r3_pf_extlist_write_try(
                rel,
                h_copy.part_gen,
                h_copy.part_id,
                &ext[ninline as usize..next as usize],
                guard.cast::<crate::manifest::fsm::release_guard::UncommittedGuard>().as_mut(),
                &mut extlist,
            )?;
        }
        let h = &mut *pdata.as_mut_ptr().cast::<CPartHeaderData>();
        h.total_extents = next as u32;
        h.ninline_extents = ninline;
        h.extlist_blk = extlist;
        h.inline_meta_off = meta;
        let used = fixed + ninline * size_of::<CExtent>() as u32 + inline_meta_len;
        writer.set_used(used as usize)?;
        writer.seal()?;
        let hdr_blk =
            allocate_meta(rel, guard.cast::<crate::manifest::fsm::release_guard::UncommittedGuard>().as_mut())?;
        sift_r3_pf_write_moved_hdr_page_try(rel, hdr_blk, bytes)?;
        freed.push(CExtent { start: part.header_blk(), nblocks: 1 });
        freed.extend(part.extlist_pages().iter().map(|&start| CExtent { start, nblocks: 1 }));
        let mut mv = CPartMove {
            header_blk: hdr_blk,
            freed: save_extents(&freed)?.leak().as_mut_ptr(),
            nfreed: freed.len() as i32,
            ..CPartMove::default()
        };
        if guard.is_null() {
            let list_pages = match extlist {
                INVALID_BLOCK_NUMBER => Vec::new(),
                head => {
                    let n = (next as u32 - ninline) as usize;
                    read_extlist(&f2_pages(rel), head, h.part_gen, h.part_id, n)?.pages
                }
            };
            let mut made = Vec::with_capacity(1 + list_pages.len() + targets.len());
            made.push(CExtent { start: hdr_blk, nblocks: 1 });
            made.extend(list_pages.into_iter().map(|start| CExtent { start, nblocks: 1 }));
            made.extend_from_slice(targets);
            mv.made = save_extents(&made)?.leak().as_mut_ptr();
            mv.nmade = made.len() as i32;
        }
        Ok(mv)
    }
}
fn save_extents(extents: &[CExtent]) -> Result<crate::storage::granule::ScopeSlice<CExtent>, SiftError> {
    let mut dst = crate::storage::granule::ScopeSlice::filled(extents.len(), CExtent::default())?;
    dst.copy_from_slice(extents);
    Ok(dst)
}
