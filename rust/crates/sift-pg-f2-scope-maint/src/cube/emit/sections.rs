use super::*;
use crate::cube::abi::Section;
use sift_pg_f2_storage::host::record_bytes_mut;
unsafe fn l0_read_checked_batch(
    emr: &SiftEmitC,
    pos: u32,
    batch: &mut [SiftScopeL0SliceEntryC; L0_EMIT_BATCH],
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut take = 0u32;
        l0_read_batch(emr, pos, batch, &mut take)?;
        sift_pg_base::pg::check_interrupts()?;
        Ok(take)
    }
}
pub(crate) fn relocate_l1_node_wide(d: &mut SiftScopeL1NodeC, old_base: u32, new_at: u64, blen: u32) -> (u32, bool) {
    if new_at + u64::from(blen) <= u64::from(u32::MAX) {
        sift_emit_relocate_l1_node(d, old_base, new_at);
        (0, false)
    } else {
        d.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
        d.ref_off = new_at as u32;
        if d.bloom_len > 0 {
            d.bloom_off -= old_base;
        }
        d.all_cube_off -= old_base;
        if d.nmonths > 0 {
            d.month_dir_off -= old_base;
        }
        if d.day_len > 0 {
            d.day_off -= old_base;
        }
        if d.excl_len > 0 {
            d.excl_off -= old_base;
        }
        ((new_at >> 32) as u32, true)
    }
}
pub fn sift_rs_f2a_scope_stream_range(
    out: &mut dyn ScopeOut,
    section: Section<'_>,
    off: u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    if !bytes_fit(section, off, len) {
        return Err(crate::err_of(
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: section byte range exceeds section length",
        ));
    }
    if let Some(bytes) = section.memory() {
        return out.append(&bytes[off as usize..][..len as usize]);
    }
    if len == 0 {
        return Ok(());
    }
    if out.borrow(section, off, len)? {
        return Ok(());
    }
    let cap = 64 * 1024u64;
    let mut buf = vec![0u8; cap.min(len) as usize];
    for at in (0..len).step_by(cap as usize) {
        let n = cap.min(len - at);
        sift_pg_base::pg::check_interrupts()?;
        section.read_slice(off + at, &mut buf[..n as usize])?;
        out.append(&buf[..n as usize])?;
    }
    Ok(())
}
pub(crate) fn sift_rs_f2a_emit_block(
    out: &mut dyn ScopeOut,
    p: Option<&[u8]>,
    section: Section<'_>,
    lo: u64,
    len: u32,
    base_off: u32,
    cells: u32,
    nmonths: u32,
    delta: i64,
) -> Result<(), sift_host::SiftError> {
    if p.is_none() && (nmonths == 0 || delta == 0) {
        return sift_rs_f2a_scope_stream_range(out, section, lo, u64::from(len));
    }
    let copy;
    let bytes: &[u8] = if p.is_none() {
        copy = section.view(lo, u64::from(len))?;
        &copy
    } else {
        p.unwrap_or_default()
    };
    if nmonths == 0 || delta == 0 {
        return out.append(bytes);
    }
    let (head, cells) = bytes.split_at((cells - base_off) as usize);
    let (cells, tail) = cells.split_at(nmonths as usize * size_of::<SiftScopeMonthCellC>());
    let mut rebased = cells.to_vec();
    rebase_cells(&mut rebased, nmonths, delta)?;
    out.append(head)?;
    out.append(&rebased)?;
    out.append(tail)
}
pub(super) unsafe fn emit_aligned_block(
    out: &mut dyn ScopeOut,
    p: *const c_char,
    sec: Section<'_>,
    off: u64,
    len: u32,
    base: u32,
    cells: u32,
    nmonths: u32,
    delta: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let aligned = align8_u64(u64::from(len));
        if p.is_null() && delta == 0 && sec.fits(off, aligned) && out.borrow(sec, off, aligned)? {
            return Ok(());
        }
        sift_rs_f2a_emit_block(
            out,
            sift_pg_base::guard::some_slice(p.cast(), len as usize),
            sec,
            off,
            len,
            base,
            cells,
            nmonths,
            delta,
        )
    }
}
pub fn sift_emit_relocate_l1_node(d: &mut SiftScopeL1NodeC, old_base: u32, at: u64) {
    let dr = &mut *d;
    dr.flags = (dr.flags & !SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
    dr.ref_off = at as u32;
    if dr.bloom_len > 0 {
        dr.bloom_off = (at + u64::from(dr.bloom_off - old_base)) as u32;
    }
    dr.all_cube_off = (at + u64::from(dr.all_cube_off - old_base)) as u32;
    if dr.nmonths > 0 {
        dr.month_dir_off = (at + u64::from(dr.month_dir_off - old_base)) as u32;
    }
    if dr.day_len > 0 {
        dr.day_off = (at + u64::from(dr.day_off - old_base)) as u32;
    }
    if dr.excl_len > 0 {
        dr.excl_off = (at + u64::from(dr.excl_off - old_base)) as u32;
    }
}
pub unsafe fn sift_rs_f2a_emit_begin_section(
    out: &mut dyn ScopeOut,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    start_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        out.pad()?;
        {
            let off = out.len();
            dir.add(*nsec as usize).write(SiftScopeSecEntryC { tag, flags: 0, pad: 0, off, len: 0 });
            *start_out = off;
        }
        Ok(())
    }
}
pub unsafe fn sift_emit_end_section(out: &mut dyn ScopeOut, dir: *mut SiftScopeSecEntryC, nsec: &mut u32, start: u64) {
    unsafe {
        let i = *nsec as usize;
        sift_pg_base::guard::opt_slice_mut(dir, i + 1)[i].len = out.len() - start;
        *nsec += 1;
    }
}
unsafe fn l0_read_batch(
    em: &SiftEmitC,
    pos: u32,
    buf: &mut [SiftScopeL0SliceEntryC; L0_EMIT_BATCH],
    take_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let take = (L0_EMIT_BATCH as u32).min(em.l0_nentries - pos);
        *take_out = take;
        if !em.l0_entries.is_null() {
            sift_pg_base::guard::copy_opt(em.l0_entries.add(pos as usize), buf.as_mut_ptr(), take as usize);
            return Ok(());
        }
        let ebytes = scope_l0_entry_bytes(em.l0_entries_untimed);
        let total = (take as usize) * ebytes;
        let dst = record_bytes_mut(&mut buf[..take as usize]);
        let at = dst.len() - total;
        em.l0_entries_sec.get().read_into(u64::from(pos) * (ebytes as u64), &mut dst[at..])
    }
}
fn l0_expand_entry(
    em: &SiftEmitC,
    batch: &mut [SiftScopeL0SliceEntryC; L0_EMIT_BATCH],
    take: u32,
    i: u32,
) -> SiftScopeL0SliceEntryC {
    if em.l0_entries_untimed {
        let esz = size_of::<SiftScopeL0SliceEntryC>();
        unsafe {
            let entry = batch.as_mut_ptr().add(i as usize).cast::<u8>();
            let src = batch.as_ptr().add(take as usize).cast::<u8>().sub(((take - i) as usize) * L0_UNTIMED_BYTES);
            ptr::copy(src, entry, L0_UNTIMED_BYTES);
            sift_pg_base::guard::opt_slice_mut(entry.add(L0_UNTIMED_BYTES), esz - L0_UNTIMED_BYTES).fill(0);
        }
    }
    batch[i as usize]
}
pub unsafe fn sift_rs_f2a_emit_l0_section(
    out: &mut dyn ScopeOut,
    dir: &mut [SiftScopeSecEntryC],
    nsec: &mut u32,
    em: &SiftEmitC,
    off64: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let emr = &*em;
        let use64 = emr.l0.len() > u64::from(u32::MAX);
        dir.as_mut_ptr().add(*nsec as usize).write(SiftScopeSecEntryC {
            tag: SEC_SCOPE_L0_SLICE,
            flags: 0,
            pad: 0,
            off: 0,
            len: 0,
        });
        if out.len() == 0 {
            sift_rs_f2a_scope_stream_range(out, emr.l0.get(), 0, emr.l0.len())?;
        } else if emr.l0.get().memory().is_some_and(|b| !b.is_empty())
            || emr.l0.get().is_stream()
            || out.len() != emr.l0.len()
        {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope object: unexpected bytes before slice directory",
            ));
        }
        out.pad()?;
        let mut cur = 0u64;
        #[cfg(feature = "testing")]
        let mut visits = crate::cube::fanout::Visits::default();
        for pos in (0..emr.l0_nentries).step_by(L0_EMIT_BATCH) {
            let mut batch = [SiftScopeL0SliceEntryC::default(); L0_EMIT_BATCH];
            let take = l0_read_checked_batch(emr, pos, &mut batch)?;
            for i in 0..take {
                let entry = l0_expand_entry(emr, &mut batch, take, i);
                if entry.cube_len == 0 {
                    continue;
                }
                let off = if use64 {
                    cur + u64::from(entry.cube_off.wrapping_sub(cur as u32))
                } else {
                    u64::from(entry.cube_off)
                };
                if !bytes_fit(emr.l0.get(), off, u64::from(entry.cube_len)) {
                    return Err(crate::err_of(SiftStatus::ErrInvariant, "scope object: level-0 slice outside pool"));
                }
                cur = off + u64::from(entry.cube_len);
                #[cfg(feature = "testing")]
                visits.note(&entry);
            }
            out.put_all(&batch[..take as usize])?;
        }
        #[cfg(feature = "testing")]
        if emr.l0_entries.is_null() && emr.l0_nentries > 0 {
            visits.report(emr, size_of::<[SiftScopeL0SliceEntryC; L0_EMIT_BATCH]>());
        }
        if use64 {
            cur = 0;
            for pos in (0..emr.l0_nentries).step_by(L0_EMIT_BATCH) {
                let mut batch = [SiftScopeL0SliceEntryC::default(); L0_EMIT_BATCH];
                let mut hi = [0u32; L0_EMIT_BATCH];
                let take = l0_read_checked_batch(emr, pos, &mut batch)?;
                for i in 0..take {
                    let entry = l0_expand_entry(emr, &mut batch, take, i);
                    let off =
                        if entry.cube_len > 0 { cur + u64::from(entry.cube_off.wrapping_sub(cur as u32)) } else { cur };
                    hi[i as usize] = (off >> 32) as u32;
                    cur = off + u64::from(entry.cube_len);
                }
                out.put_all(&hi[..take as usize])?;
            }
            *off64 = true;
        }
        let f: [u32; 2] = [emr.l0_nentries, if use64 { SIFT_SEC_FOOTER_OFF64 } else { 0 }];
        out.put(&f)?;
        out.put(&emr.l0.len())?;
        sift_emit_end_section(out, dir.as_mut_ptr(), nsec, 0);
        Ok(())
    }
}
pub unsafe fn sift_emit_parts(em: &mut SiftEmitC, source: *const c_void, parts: *const SiftScopePartMapEntryC, n: u32) {
    unsafe {
        let emr = {
            sift_f2a_phase_visit_emit(2);
            &mut *em
        };
        emr.source = source;
        emr.parts = parts;
        if !source.is_null() {
            let (mut src_nparts, mut src_max_gen, mut _has_owners) = (0u32, 0u64, false);
            sift_f2a_part_source_info(&*source.cast(), &mut src_nparts, &mut src_max_gen, &mut _has_owners);
            emr.hdr.nparts = src_nparts;
            emr.hdr.max_part_gen = src_max_gen;
        } else {
            emr.hdr.nparts = n;
            emr.hdr.max_part_gen = 0;
        }
        let parts_s = opt_slice(parts, (n) as usize);
        for i in 0..n {
            let pg = parts_s[i as usize].part_gen;
            if pg > emr.hdr.max_part_gen {
                emr.hdr.max_part_gen = pg;
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_l1_node(
    out: &mut dyn ScopeOut,
    l1_start: u64,
    node_id: u32,
    key_ord: u32,
    nr: &SiftKeyNodeRecC,
    pool: Section<'_>,
    out_desc: *mut SiftScopeL1NodeC,
    out_hi: &mut u32,
    l1_off64: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrr = &*nr;
        let mut d = nrr.node;
        let sec = match nrr.from.cast::<SiftScopeMetaC>().as_ref() {
            Some(from) if pool.is_empty() => from.l1.get(),
            _ => pool,
        };
        let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { d.ref_off };
        let src_cell_rel = (d.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0;
        let cell_delta = if !src_cell_rel && old_base != 0 { -i64::from(old_base) } else { 0 };
        out.pad()?;
        let at = out.len() - l1_start;
        emit_aligned_block(
            out,
            nrr.block,
            sec,
            nrr.block_off,
            nrr.block_len,
            old_base,
            d.month_dir_off,
            u32::from(d.nmonths),
            cell_delta,
        )?;
        d.node_id = node_id;
        d.key_ordinal = key_ord;
        let (hi, off64) = relocate_l1_node_wide(&mut d, old_base, at, nrr.block_len);
        *out_hi = hi;
        if off64 {
            *l1_off64 = true;
        }
        *out_desc = d;
        Ok(())
    }
}

fn decode_sparse_day_id(c: &mut crate::f2::cube::wire::WireCursor<'_>, first: bool, prev: i64) -> Option<i32> {
    let next = if first {
        crate::f2::cube::wire::wire_unzig(c.get_var())
    } else {
        let delta = c.get_var();
        prev.checked_add(1)?.checked_add(i64::try_from(delta).ok()?)?
    };
    if c.bad {
        return None;
    }
    i32::try_from(next).ok()
}

unsafe fn scan_l1_live_day_mask(bytes: *const c_char, len: u32, node_min_day: i32) -> u64 {
    use crate::f2::cube::abi::SiftScopeShapeC;
    use crate::f2::cube::dayblock_sparse::{lz4_wrap_read_ex_inner, sparse_read_day_inner, sparse_read_header_inner};
    use crate::f2::cube::wire::{WireCursor, wire_unzig};
    use sift_f2_cube::l1_dayindex::L1_DAYINDEX_SPAN_BITS;

    if len == 0 {
        return 0;
    }
    let (mut raw, mut rlen, mut owned, mut is_sparse) = (ptr::null_mut(), 0u32, false, false);
    let ok =
        unsafe { lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, &mut is_sparse) }.unwrap_or(false);
    if !ok {
        return u64::MAX;
    }
    let mask = unsafe {
        let mut c = WireCursor::new(sift_pg_base::guard::opt_slice(raw.cast(), rlen as usize));
        let mut acc = 0u64;
        if is_sparse {
            let (mut sh, mut vf) = (SiftScopeShapeC::default(), 0u8);
            if !sparse_read_header_inner(&mut c, &mut sh, &mut vf) {
                acc = u64::MAX;
            } else {
                let n = c.get_var();
                let mut prev_day = 0i64;
                for i in 0..n {
                    let Some(day32) = decode_sparse_day_id(&mut c, i == 0, prev_day) else {
                        acc = u64::MAX;
                        break;
                    };
                    prev_day = i64::from(day32);
                    let delta = prev_day - i64::from(node_min_day);
                    if !(0..i64::from(L1_DAYINDEX_SPAN_BITS)).contains(&delta) {
                        acc = u64::MAX;
                        break;
                    }
                    acc |= 1u64 << (delta as u32);
                    if !sparse_read_day_inner(&mut c, &sh, vf, day32, None).unwrap_or(false) {
                        acc = u64::MAX;
                        break;
                    }
                }
            }
        } else {
            let n = c.get_var();
            for _ in 0..n {
                if c.bad {
                    acc = u64::MAX;
                    break;
                }
                let day_id = wire_unzig(c.get_var());
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    acc = u64::MAX;
                    break;
                }
                let delta = day_id - i64::from(node_min_day);
                if !(0..i64::from(L1_DAYINDEX_SPAN_BITS)).contains(&delta) {
                    acc = u64::MAX;
                    break;
                }
                acc |= 1u64 << (delta as u32);
                c.skip_bytes(clen as usize);
            }
        }
        acc
    };
    if owned {
        unsafe { pfree(raw) };
    }
    mask
}

unsafe fn scan_l1_excl_day_bounds(bytes: *const c_char, len: u32) -> (i32, i32) {
    use crate::f2::cube::dayblock_sparse::lz4_wrap_read_ex_inner;
    use crate::f2::cube::wire::{WireCursor, wire_unzig};
    use sift_f2_cube::l1_dayindex::{L1_DAYINDEX_EMPTY_EXCL_MAX, L1_DAYINDEX_EMPTY_EXCL_MIN};

    if len == 0 {
        return (L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_EMPTY_EXCL_MAX);
    }
    let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
    let ok = unsafe { lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, ptr::null_mut()) }
        .unwrap_or(false);
    if !ok {
        return (i32::MIN, i32::MAX);
    }
    let bounds = unsafe {
        let mut c = WireCursor::new(sift_pg_base::guard::opt_slice(raw.cast(), rlen as usize));
        let alen = c.get_var();
        if c.bad || alen > c.avail() as u64 {
            (i32::MIN, i32::MAX)
        } else {
            c.skip_bytes(alen as usize);
            let nm = c.get_var();
            let mut failed = c.bad;
            for _ in 0..nm {
                if failed {
                    break;
                }
                let _mid = c.get_var();
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    failed = true;
                    break;
                }
                c.skip_bytes(clen as usize);
            }
            if failed {
                (i32::MIN, i32::MAX)
            } else {
                let nd = c.get_var();
                let mut min_d = L1_DAYINDEX_EMPTY_EXCL_MIN;
                let mut max_d = L1_DAYINDEX_EMPTY_EXCL_MAX;
                for _ in 0..nd {
                    if c.bad {
                        failed = true;
                        break;
                    }
                    let day_id = wire_unzig(c.get_var());
                    let clen = c.get_var();
                    if c.bad || clen > c.avail() as u64 || day_id < i64::from(i32::MIN) || day_id > i64::from(i32::MAX)
                    {
                        failed = true;
                        break;
                    }
                    let d32 = day_id as i32;
                    if d32 < min_d {
                        min_d = d32;
                    }
                    if d32 > max_d {
                        max_d = d32;
                    }
                    c.skip_bytes(clen as usize);
                }
                if failed { (i32::MIN, i32::MAX) } else { (min_d, max_d) }
            }
        }
    };
    if owned {
        unsafe { pfree(raw) };
    }
    bounds
}

pub(crate) unsafe fn compute_l1_dayindex_entry(
    nr: &SiftKeyNodeRecC,
    src_cache: Option<&mut (*const SiftScopeMetaC, Option<Section<'static>>)>,
) -> Result<sift_f2_cube::l1_dayindex::L1DayIndexEntry, sift_host::SiftError> {
    use crate::f2::cube::dayblock::sift_scope_day_of;
    use crate::f2::cube::join::block_fits;
    use sift_f2_cube::l1_dayindex::{
        L1_DAYINDEX_EMPTY_EXCL_MAX, L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_ENTRY_LEN, L1_DAYINDEX_HDR_LEN,
        L1DayIndexEntry, decode_l1_dayindex_entry_raw, l1_dayindex_conservative_entry,
    };

    let d = &nr.node;
    let has_live = d.day_len > 0;
    let has_excl = d.excl_len > 0;
    if !has_live && !has_excl {
        return Ok(L1DayIndexEntry::empty());
    }
    if !nr.block.is_null() {
        let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { d.ref_off };
        let day_bits = if !has_live {
            0
        } else if d.row_count == 0
            || d.time_min > d.time_max
            || !block_fits(old_base, nr.block_len, d.day_off, d.day_len)
        {
            u64::MAX
        } else {
            let day_ptr = unsafe { nr.block.add((d.day_off - old_base) as usize) };
            unsafe { scan_l1_live_day_mask(day_ptr, d.day_len, sift_scope_day_of(d.time_min)) }
        };
        let (excl_day_min, excl_day_max) = if !has_excl {
            (L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_EMPTY_EXCL_MAX)
        } else if !block_fits(old_base, nr.block_len, d.excl_off, d.excl_len) {
            (i32::MIN, i32::MAX)
        } else {
            let excl_ptr = unsafe { nr.block.add((d.excl_off - old_base) as usize) };
            unsafe { scan_l1_excl_day_bounds(excl_ptr, d.excl_len) }
        };
        return Ok(L1DayIndexEntry { excl_day_min, excl_day_max, day_bits });
    }
    if !nr.from.is_null() {
        let from_meta = nr.from.cast::<SiftScopeMetaC>();
        let meta = unsafe { &*from_meta };
        let sec = match src_cache {
            Some(cache) if cache.0 == from_meta => cache.1,
            Some(cache) => {
                let section = crate::cube::native_v3_read::open_l1_dayindex(meta)?;
                // SAFETY: the source stays open until the last node using this cache is emitted.
                *cache = (from_meta, section.map(|sec| unsafe { sec.unbound() }));
                section
            }
            None => crate::cube::native_v3_read::open_l1_dayindex(meta)?,
        };
        if let Some(di_sec) = sec
            && d.node_id < meta.hdr.nl1_nodes
        {
            let off = (L1_DAYINDEX_HDR_LEN as u64) + u64::from(d.node_id) * (L1_DAYINDEX_ENTRY_LEN as u64);
            let mut raw = [0u8; L1_DAYINDEX_ENTRY_LEN];
            di_sec.read_slice(off, &mut raw)?;
            return decode_l1_dayindex_entry_raw(&raw);
        }
    }
    Ok(l1_dayindex_conservative_entry(has_live, has_excl))
}
