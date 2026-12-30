use super::*;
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
pub(crate) fn relocate_l1_node_wide(
    d: &mut SiftScopeL1NodeC,
    old_base: u32,
    new_at: u64,
    blen: u32,
) -> (u32, bool) {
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
pub unsafe fn sift_rs_f2a_scope_stream_range(
    out: *mut SiftScopeWriteC,
    section: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (or, sr) = (&mut *out, &*section);
        if !bytes_fit(sr, off, len) {
            return Err(crate::err_of(
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: section byte range exceeds section length",
            ));
        }
        if !sr.p.is_null() {
            return sift_f2a_scope_write(
                out,
                (sr.p.add(off as usize).cast::<u8>()).cast::<u8>(),
                len,
            );
        }
        if len == 0 {
            return Ok(());
        }
        if !or.borrow.is_null() {
            let mut borrowed = false;
            sift_f2a_scope_write_borrow(out, section, off, len, &mut borrowed)?;
            if borrowed {
                or.len += len;
                return Ok(());
            }
        }
        let cap = 64 * 1024u64;
        let mut buf = vec![0u8; cap.min(len) as usize];
        let mut at = 0u64;
        while at < len {
            let n = cap.min(len - at);
            sift_pg_base::pg::check_interrupts()?;
            crate::f2::cube::read_bytes(section, off + at, n, buf.as_mut_ptr().cast())?;
            crate::f2::cube::write_bytes_st(out, &buf[..n as usize])?;
            at += n;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_block(
    out: *mut SiftScopeWriteC,
    p: *const c_char,
    section: *const SiftScopeSectionC,
    lo: u64,
    len: u32,
    base_off: u32,
    cells: u32,
    nmonths: u32,
    delta: i64,
) -> Result<(), sift_host::SiftError> {
    if p.is_null() && (nmonths == 0 || delta == 0) {
        return unsafe { sift_rs_f2a_scope_stream_range(out, section, lo, u64::from(len)) };
    }
    let mut owned = ptr::null_mut();
    let bytes = if !p.is_null() {
        p
    } else {
        let mut raw = ptr::null();
        unsafe { sift_f2a_bytes_view(section, lo, u64::from(len), &mut owned, &mut raw) }?;
        raw
    };
    let status = if nmonths != 0 && delta != 0 {
        unsafe {
            let at = (cells - base_off) as usize;
            let size = (nmonths as usize) * size_of::<SiftScopeMonthCellC>();
            let mut rebased = vec![0u8; size];
            sift_pg_base::guard::copy_opt(bytes.add(at).cast::<u8>(), rebased.as_mut_ptr(), size);
            let st = rebase_cells(&mut rebased, nmonths, delta);
            if st.is_ok() {
                let s1 = sift_f2a_scope_write(out, bytes.cast(), at as u64);
                if s1.is_ok() {
                    let s2 = sift_f2a_scope_write(out, rebased.as_ptr().cast(), size as u64);
                    if s2.is_ok() {
                        sift_f2a_scope_write(
                            out,
                            bytes.add(at + size).cast(),
                            ((len as usize) - at - size) as u64,
                        )
                    } else {
                        s2
                    }
                } else {
                    s1
                }
            } else {
                st
            }
        }
    } else {
        unsafe { sift_f2a_scope_write(out, bytes.cast(), u64::from(len)) }
    };
    unsafe { pfree(owned) };
    status
}
pub(super) unsafe fn emit_aligned_block(
    out: *mut SiftScopeWriteC,
    p: *const c_char,
    sec: *const SiftScopeSectionC,
    off: u64,
    len: u32,
    base: u32,
    cells: u32,
    nmonths: u32,
    delta: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let aligned = align8_u64(u64::from(len));
        let or = &mut *out;
        if p.is_null() && delta == 0 && !or.borrow.is_null() && !sec.is_null() {
            if bytes_fit(&*sec, off, aligned) {
                let mut borrowed = false;
                sift_f2a_scope_write_borrow(out, sec, off, aligned, &mut borrowed)?;
                if borrowed {
                    or.len += aligned;
                    return Ok(());
                }
            }
        }
        sift_rs_f2a_emit_block(out, p, sec, off, len, base, cells, nmonths, delta)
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
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    start_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_scope_write_pad(out)?;
        {
            let off = (*out).len;
            *dir.add(*nsec as usize) = SiftScopeSecEntryC {
                tag,
                flags: 0,
                pad: 0,
                off,
                len: 0,
            };
            *start_out = off;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_emit_end_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    start: u64,
) {
    unsafe {
        let i = *nsec as usize;
        (*dir.add(i)).len = (*out).len - start;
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
            sift_pg_base::guard::copy_opt(
                em.l0_entries.add(pos as usize),
                buf.as_mut_ptr(),
                take as usize,
            );
            return Ok(());
        }
        let ebytes = scope_l0_entry_bytes(em.l0_entries_untimed);
        let total = (take as usize) * ebytes;
        let dst: *mut u8 = buf.as_mut_ptr().add(take as usize).byte_sub(total).cast();
        sift_f2a_bytes_read(
            ptr::from_ref(&em.l0_entries_sec),
            u64::from(pos) * (ebytes as u64),
            total as u64,
            dst.cast(),
        )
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
            let src = batch
                .as_ptr()
                .add(take as usize)
                .cast::<u8>()
                .sub(((take - i) as usize) * L0_UNTIMED_BYTES);
            ptr::copy(src, entry, L0_UNTIMED_BYTES);
            sift_pg_base::guard::opt_slice_mut(entry.add(L0_UNTIMED_BYTES), esz - L0_UNTIMED_BYTES)
                .fill(0);
        }
    }
    batch[i as usize]
}
pub unsafe fn sift_rs_f2a_emit_l0_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: &mut u32,
    em: *const SiftEmitC,
    off64: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (or, emr) = (&mut *out, &*em);
        let use64 = emr.l0.len > u64::from(u32::MAX);
        *dir.add(*nsec as usize) = SiftScopeSecEntryC {
            tag: SEC_SCOPE_L0_SLICE,
            flags: 0,
            pad: 0,
            off: 0,
            len: 0,
        };
        if or.len == 0 {
            sift_rs_f2a_scope_stream_range(out, &emr.l0, 0, emr.l0.len)?;
        } else if !emr.l0.p.is_null() || !emr.l0.read.is_null() || or.len != emr.l0.len {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope object: unexpected bytes before slice directory",
            ));
        }
        sift_f2a_scope_write_pad(out)?;
        let mut cur = 0u64;
        let mut entry_hash = 0u64;
        let mut memberships = 0u64;
        let mut visited = 0u32;
        let mut pos = 0u32;
        while pos < emr.l0_nentries {
            let mut batch = [SiftScopeL0SliceEntryC::default(); L0_EMIT_BATCH];
            let take = crate::call_host_val(|err| {
                l0_read_checked_batch(emr, pos, &mut batch)
                    .map_err(|e| crate::status_of(err, Err(e)))
            })?;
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
                if !bytes_fit(&emr.l0, off, u64::from(entry.cube_len)) {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        "scope object: level-0 slice outside pool",
                    ));
                }
                cur = off + u64::from(entry.cube_len);
                if cfg!(feature = "testing") {
                    entry_hash = sift_host_hash_bytes_ext(
                        ptr::from_ref(&entry).cast::<u8>(),
                        size_of::<SiftScopeL0SliceEntryC>(),
                        entry_hash,
                    );
                    memberships += u64::from(entry.row_count);
                    visited += 1;
                }
            }
            sift_f2a_scope_write(
                out,
                batch.as_ptr().cast(),
                u64::from(take) * (size_of::<SiftScopeL0SliceEntryC>() as u64),
            )?;
            pos += take;
        }
        if cfg!(feature = "testing") && emr.l0_entries.is_null() && emr.l0_nentries != 0 {
            sift_f2a_l0_dir_debug_log(em, visited, memberships, entry_hash);
        }
        if use64 {
            cur = 0;
            pos = 0;
            while pos < emr.l0_nentries {
                let mut batch = [SiftScopeL0SliceEntryC::default(); L0_EMIT_BATCH];
                let mut hi = [0u32; L0_EMIT_BATCH];
                let take = crate::call_host_val(|err| {
                    l0_read_checked_batch(emr, pos, &mut batch)
                        .map_err(|e| crate::status_of(err, Err(e)))
                })?;
                for i in 0..take {
                    let entry = l0_expand_entry(emr, &mut batch, take, i);
                    let off = if entry.cube_len > 0 {
                        cur + u64::from(entry.cube_off.wrapping_sub(cur as u32))
                    } else {
                        cur
                    };
                    hi[i as usize] = (off >> 32) as u32;
                    cur = off + u64::from(entry.cube_len);
                }
                sift_f2a_scope_write(out, hi.as_ptr().cast(), u64::from(take) * 4)?;
                pos += take;
            }
            *off64 = true;
        }
        let f: [u32; 2] = [
            emr.l0_nentries,
            if use64 { SIFT_SEC_FOOTER_OFF64 } else { 0 },
        ];
        sift_f2a_scope_write(out, f.as_ptr().cast(), 8)?;
        sift_f2a_scope_write(out, ptr::from_ref(&emr.l0.len).cast(), 8)?;
        sift_emit_end_section(out, dir, nsec, 0);
        Ok(())
    }
}
pub unsafe fn sift_emit_parts(
    em: &mut SiftEmitC,
    source: *const c_void,
    parts: *const SiftScopePartMapEntryC,
    n: u32,
) {
    unsafe {
        let emr = {
            sift_f2a_phase_visit_emit(2);
            &mut *em
        };
        emr.source = source;
        emr.parts = parts;
        if !source.is_null() {
            let (mut src_nparts, mut src_max_gen, mut _has_owners) = (0u32, 0u64, false);
            sift_f2a_part_source_info(
                source.cast(),
                &mut src_nparts,
                &mut src_max_gen,
                &mut _has_owners,
            );
            emr.hdr.nparts = src_nparts;
            emr.hdr.max_part_gen = src_max_gen;
        } else {
            emr.hdr.nparts = n;
            emr.hdr.max_part_gen = 0;
        }
        for i in 0..n {
            let pg = (*parts.add(i as usize)).part_gen;
            if pg > emr.hdr.max_part_gen {
                emr.hdr.max_part_gen = pg;
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_emit_l1_node(
    out: *mut SiftScopeWriteC,
    l1_start: u64,
    node_id: u32,
    key_ord: u32,
    nr: *const SiftKeyNodeRecC,
    out_desc: *mut SiftScopeL1NodeC,
    out_hi: *mut u32,
    l1_off64: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrr = &*nr;
        let mut d = nrr.node;
        let sec: *const SiftScopeSectionC = if !nrr.sec.is_null() {
            nrr.sec
        } else if !nrr.from.is_null() {
            ptr::from_ref(&(*nrr.from.cast::<SiftScopeMetaC>()).l1)
        } else {
            ptr::null()
        };
        let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            d.ref_off
        };
        let src_cell_rel = (d.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0;
        let cell_delta = if !src_cell_rel && old_base != 0 {
            -i64::from(old_base)
        } else {
            0
        };
        sift_f2a_scope_write_pad(out)?;
        let at = (*out).len - l1_start;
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

fn decode_sparse_day_id(
    c: &mut crate::f2::cube::wire::WireCurC,
    first: bool,
    prev: i64,
) -> Option<i32> {
    let next = if first {
        crate::f2::cube::wire::wire_unzig(c.get_var())
    } else {
        let delta = c.get_var();
        prev.checked_add(1)?
            .checked_add(i64::try_from(delta).ok()?)?
    };
    if c.bad {
        return None;
    }
    i32::try_from(next).ok()
}

unsafe fn scan_l1_live_day_mask(bytes: *const c_char, len: u32, node_min_day: i32) -> u64 {
    use crate::f2::cube::abi::SiftScopeShapeC;
    use crate::f2::cube::dayblock_sparse::{
        lz4_wrap_read_ex_inner, sparse_read_day_inner, sparse_read_header_inner,
    };
    use crate::f2::cube::wire::{WireCurC, wire_unzig};
    use sift_f2_cube::l1_dayindex::L1_DAYINDEX_SPAN_BITS;

    if len == 0 {
        return 0;
    }
    let (mut raw, mut rlen, mut owned, mut is_sparse) = (ptr::null_mut(), 0u32, false, false);
    let ok = unsafe {
        lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, &mut is_sparse)
    }
    .unwrap_or(false);
    if !ok {
        return u64::MAX;
    }
    let mask = unsafe {
        let mut c = WireCurC::from_raw(raw, rlen as usize);
        let mut acc = 0u64;
        if is_sparse {
            let (mut sh, mut vf) = (SiftScopeShapeC::default(), 0u8);
            if !sparse_read_header_inner(&mut c, &mut sh, &mut vf) {
                acc = u64::MAX;
            } else {
                let n = c.get_var();
                let mut prev_day = 0i64;
                let mut err = SiftErrBuf::default();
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
                    if !sparse_read_day_inner(
                        &mut c,
                        &sh,
                        vf,
                        day32,
                        false,
                        ptr::null_mut(),
                        &mut err,
                    )
                    .unwrap_or(false)
                    {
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
                c.p = c.p.add(clen as usize);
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
    use crate::f2::cube::wire::{WireCurC, wire_unzig};
    use sift_f2_cube::l1_dayindex::{L1_DAYINDEX_EMPTY_EXCL_MAX, L1_DAYINDEX_EMPTY_EXCL_MIN};

    if len == 0 {
        return (L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_EMPTY_EXCL_MAX);
    }
    let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
    let ok = unsafe {
        lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, ptr::null_mut())
    }
    .unwrap_or(false);
    if !ok {
        return (i32::MIN, i32::MAX);
    }
    let bounds = unsafe {
        let mut c = WireCurC::from_raw(raw, rlen as usize);
        let alen = c.get_var();
        if c.bad || alen > c.avail() as u64 {
            (i32::MIN, i32::MAX)
        } else {
            c.p = c.p.add(alen as usize);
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
                c.p = c.p.add(clen as usize);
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
                    if c.bad
                        || clen > c.avail() as u64
                        || day_id < i64::from(i32::MIN)
                        || day_id > i64::from(i32::MAX)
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
                    c.p = c.p.add(clen as usize);
                }
                if failed {
                    (i32::MIN, i32::MAX)
                } else {
                    (min_d, max_d)
                }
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
    src_cache: Option<&mut (*const SiftScopeMetaC, Option<SiftScopeSectionC>)>,
) -> sift_f2_cube::l1_dayindex::L1DayIndexEntry {
    use crate::f2::cube::dayblock::sift_scope_day_of;
    use crate::f2::cube::join::block_fits;
    use sift_f2_cube::l1_dayindex::{
        L1_DAYINDEX_EMPTY_EXCL_MAX, L1_DAYINDEX_EMPTY_EXCL_MIN, L1_DAYINDEX_ENTRY_LEN,
        L1_DAYINDEX_HDR_LEN, L1DayIndexEntry, decode_l1_dayindex_entry_raw,
        l1_dayindex_conservative_entry,
    };

    let d = &nr.node;
    let has_live = d.day_len > 0;
    let has_excl = d.excl_len > 0;
    if !has_live && !has_excl {
        return L1DayIndexEntry::empty();
    }
    if !nr.block.is_null() {
        let old_base = if (d.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            d.ref_off
        };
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
        return L1DayIndexEntry {
            excl_day_min,
            excl_day_max,
            day_bits,
        };
    }
    if !nr.from.is_null() {
        let from_meta = nr.from.cast::<SiftScopeMetaC>();
        let sec = if let Some(cache) = src_cache {
            if cache.0 == from_meta {
                cache.1
            } else {
                let opened =
                    unsafe { crate::f2::cube::native_v3_read::open_l1_dayindex(&*from_meta) }
                        .ok()
                        .flatten();
                *cache = (from_meta, opened);
                opened
            }
        } else {
            unsafe { crate::f2::cube::native_v3_read::open_l1_dayindex(&*from_meta) }
                .ok()
                .flatten()
        };
        if let Some(di_sec) = sec
            && d.node_id < unsafe { (*from_meta).hdr.nl1_nodes }
        {
            let off = (L1_DAYINDEX_HDR_LEN as u64)
                + u64::from(d.node_id) * (L1_DAYINDEX_ENTRY_LEN as u64);
            let mut raw = [0u8; L1_DAYINDEX_ENTRY_LEN];
            if unsafe {
                crate::f2::cube::read_bytes(&di_sec, off, raw.len() as u64, raw.as_mut_ptr().cast())
            }
            .is_ok()
                && let Ok(entry) = decode_l1_dayindex_entry_raw(&raw)
            {
                return entry;
            }
        }
    }
    l1_dayindex_conservative_entry(has_live, has_excl)
}
