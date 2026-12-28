use super::*;
unsafe fn l0_read_checked_batch(
    emr: &SiftEmitC,
    pos: u32,
    batch: &mut [SiftScopeL0SliceEntryC; L0_EMIT_BATCH],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let mut take = 0u32;
        crate::check_status(l0_read_batch(emr, pos, batch, &mut take, err))?;
        crate::check_status(sift_host_check_interrupts(err))?;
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (or, sr) = (&mut *out, &*section);
        if !bytes_fit(sr, off, len) {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: section byte range exceeds section length",
            );
        }
        if !sr.p.is_null() {
            return sift_f2a_scope_write(out, sr.p.add(off as usize).cast::<c_void>(), len, err);
        }
        if len == 0 {
            return SiftStatus::Ok;
        }
        if !or.borrow.is_null() {
            let mut borrowed = false;
            crate::try_status!(sift_f2a_scope_write_borrow(
                out,
                section,
                off,
                len,
                &mut borrowed,
                err
            ));
            if borrowed {
                or.len += len;
                return SiftStatus::Ok;
            }
        }
        let cap = 64 * 1024u64;
        let mut buf = vec![0u8; cap.min(len) as usize];
        let mut at = 0u64;
        while at < len {
            let n = cap.min(len - at);
            crate::try_status!(sift_host_check_interrupts(err));
            if let Err(st) = crate::f2::cube::read_bytes(
                section,
                off + at,
                n,
                buf.as_mut_ptr().cast::<c_void>(),
                err,
            ) {
                return st;
            }
            crate::try_status!(crate::f2::cube::write_bytes_st(
                out,
                &buf[..n as usize],
                err
            ));
            at += n;
        }
        SiftStatus::Ok
    }
}
pub(crate) struct SiftRsF2aEmitBlockArgs {
    pub(crate) out: *mut SiftScopeWriteC,
    pub(crate) p: *const c_char,
    pub(crate) section: *const SiftScopeSectionC,
    pub(crate) lo: u64,
    pub(crate) len: u32,
    pub(crate) base_off: u32,
    pub(crate) cells: u32,
    pub(crate) nmonths: u32,
    pub(crate) delta: i64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_emit_block(
    SiftRsF2aEmitBlockArgs {
        out,
        p,
        section,
        lo,
        len,
        base_off,
        cells,
        nmonths,
        delta,
        err,
    }: SiftRsF2aEmitBlockArgs,
) -> SiftStatus {
    unsafe {
        if p.is_null() && (nmonths == 0 || delta == 0) {
            return sift_rs_f2a_scope_stream_range(out, section, lo, u64::from(len), err);
        }
        let mut owned = ptr::null_mut();
        let bytes = if !p.is_null() {
            p
        } else {
            let mut raw = ptr::null();
            crate::try_status!(sift_f2a_bytes_view(
                section,
                lo,
                u64::from(len),
                &mut owned,
                &mut raw,
                err
            ));
            raw
        };
        let status = if nmonths != 0 && delta != 0 {
            {
                let at = (cells - base_off) as usize;
                let size = (nmonths as usize) * size_of::<SiftScopeMonthCellC>();
                let mut rebased = vec![0u8; size];
                ptr::copy_nonoverlapping(bytes.add(at).cast::<u8>(), rebased.as_mut_ptr(), size);
                let st = rebase_cells(&mut rebased, nmonths, delta, err);
                if st.is_ok() {
                    let s1 = sift_f2a_scope_write(out, bytes.cast::<c_void>(), at as u64, err);
                    if s1.is_ok() {
                        let s2 = sift_f2a_scope_write(
                            out,
                            rebased.as_ptr().cast::<c_void>(),
                            size as u64,
                            err,
                        );
                        if s2.is_ok() {
                            sift_f2a_scope_write(
                                out,
                                bytes.add(at + size).cast::<c_void>(),
                                ((len as usize) - at - size) as u64,
                                err,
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
            sift_f2a_scope_write(out, bytes.cast::<c_void>(), u64::from(len), err)
        };
        pfree(owned);
        status
    }
}
pub(super) struct EmitAlignedBlockArgs {
    pub(super) out: *mut SiftScopeWriteC,
    pub(super) p: *const c_char,
    pub(super) sec: *const SiftScopeSectionC,
    pub(super) off: u64,
    pub(super) len: u32,
    pub(super) base: u32,
    pub(super) cells: u32,
    pub(super) nmonths: u32,
    pub(super) delta: i64,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn emit_aligned_block(
    EmitAlignedBlockArgs {
        out,
        p,
        sec,
        off,
        len,
        base,
        cells,
        nmonths,
        delta,
        err,
    }: EmitAlignedBlockArgs,
) -> SiftStatus {
    unsafe {
        let aligned = align8_u64(u64::from(len));
        let or = &mut *out;
        if p.is_null() && delta == 0 && !or.borrow.is_null() && !sec.is_null() {
            if bytes_fit(&*sec, off, aligned) {
                let mut borrowed = false;
                crate::try_status!(sift_f2a_scope_write_borrow(
                    out,
                    sec,
                    off,
                    aligned,
                    &mut borrowed,
                    err
                ));
                if borrowed {
                    or.len += aligned;
                    return SiftStatus::Ok;
                }
            }
        }
        sift_rs_f2a_emit_block(SiftRsF2aEmitBlockArgs {
            out,
            p,
            section: sec,
            lo: off,
            len,
            base_off: base,
            cells,
            nmonths,
            delta,
            err,
        })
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(sift_f2a_scope_write_pad(out, err));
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
        SiftStatus::Ok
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let take = (L0_EMIT_BATCH as u32).min(em.l0_nentries - pos);
        *take_out = take;
        if !em.l0_entries.is_null() {
            ptr::copy_nonoverlapping(
                em.l0_entries.add(pos as usize),
                buf.as_mut_ptr(),
                take as usize,
            );
            return SiftStatus::Ok;
        }
        let ebytes = scope_l0_entry_bytes(em.l0_entries_untimed);
        let total = (take as usize) * ebytes;
        let dst = buf
            .as_mut_ptr()
            .add(take as usize)
            .byte_sub(total)
            .cast::<c_void>();
        sift_f2a_bytes_read(
            ptr::from_ref(&em.l0_entries_sec),
            u64::from(pos) * (ebytes as u64),
            total as u64,
            dst,
            err,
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
            ptr::write_bytes(entry.add(L0_UNTIMED_BYTES), 0, esz - L0_UNTIMED_BYTES);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
            crate::try_status!(sift_rs_f2a_scope_stream_range(
                out, &emr.l0, 0, emr.l0.len, err
            ));
        } else if !emr.l0.p.is_null() || !emr.l0.read.is_null() || or.len != emr.l0.len {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope object: unexpected bytes before slice directory",
            );
        }
        crate::try_status!(sift_f2a_scope_write_pad(out, err));
        let (mut cur, mut entry_hash, mut memberships, mut visited) = (0u64, 0u64, 0u64, 0u32);
        let mut pos = 0u32;
        while pos < emr.l0_nentries {
            let mut batch = [SiftScopeL0SliceEntryC::default(); L0_EMIT_BATCH];
            let take =
                sift_pg_base::try_status!(value, l0_read_checked_batch(emr, pos, &mut batch, err));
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
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope object: level-0 slice outside pool",
                    );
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
            crate::try_status!(sift_f2a_scope_write(
                out,
                batch.as_ptr().cast::<c_void>(),
                u64::from(take) * (size_of::<SiftScopeL0SliceEntryC>() as u64),
                err,
            ));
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
                let take = sift_pg_base::try_status!(
                    value,
                    l0_read_checked_batch(emr, pos, &mut batch, err)
                );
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
                crate::try_status!(sift_f2a_scope_write(
                    out,
                    hi.as_ptr().cast::<c_void>(),
                    u64::from(take) * 4,
                    err
                ));
                pos += take;
            }
            *off64 = true;
        }
        let f: [u32; 2] = [
            emr.l0_nentries,
            if use64 { SIFT_SEC_FOOTER_OFF64 } else { 0 },
        ];
        crate::try_status!(sift_f2a_scope_write(
            out,
            f.as_ptr().cast::<c_void>(),
            8,
            err
        ));
        crate::try_status!(sift_f2a_scope_write(
            out,
            ptr::from_ref(&emr.l0.len).cast::<c_void>(),
            8,
            err
        ));
        sift_emit_end_section(out, dir, nsec, 0);
        SiftStatus::Ok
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
pub(crate) struct SiftRsF2aEmitL1NodeArgs {
    pub(crate) out: *mut SiftScopeWriteC,
    pub(crate) l1_start: u64,
    pub(crate) node_id: u32,
    pub(crate) key_ord: u32,
    pub(crate) nr: *const SiftKeyNodeRecC,
    pub(crate) out_desc: *mut SiftScopeL1NodeC,
    pub(crate) out_hi: *mut u32,
    pub(crate) l1_off64: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_emit_l1_node(
    SiftRsF2aEmitL1NodeArgs {
        out,
        l1_start,
        node_id,
        key_ord,
        nr,
        out_desc,
        out_hi,
        l1_off64,
        err,
    }: SiftRsF2aEmitL1NodeArgs,
) -> SiftStatus {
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
        crate::try_status!(sift_f2a_scope_write_pad(out, err));
        let at = (*out).len - l1_start;
        crate::try_status!(emit_aligned_block(EmitAlignedBlockArgs {
            out,
            p: nrr.block,
            sec,
            off: nrr.block_off,
            len: nrr.block_len,
            base: old_base,
            cells: d.month_dir_off,
            nmonths: u32::from(d.nmonths),
            delta: cell_delta,
            err
        }));
        d.node_id = node_id;
        d.key_ordinal = key_ord;
        let (hi, off64) = relocate_l1_node_wide(&mut d, old_base, at, nrr.block_len);
        *out_hi = hi;
        if off64 {
            *l1_off64 = true;
        }
        *out_desc = d;
        SiftStatus::Ok
    }
}
