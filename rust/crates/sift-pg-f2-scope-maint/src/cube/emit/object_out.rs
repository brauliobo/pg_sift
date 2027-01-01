use super::sections::emit_aligned_block;
use super::*;
pub(crate) unsafe fn sift_rs_f2a_emit_l2_root(
    out: &mut dyn ScopeOut,
    l2_start: u64,
    rec: *const SiftKeyRecC,
    out_root: *mut SiftScopeL2RootC,
    off64: *mut bool,
    mut opt: Option<&mut SiftOptWritersC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (rr, oroot) = (&*rec, &mut *out_root);
        if rr.l2block_len == 0 {
            return Ok(());
        }
        let old_base = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 { 0 } else { rr.root.all_cube_off };
        let src_cell_rel = (rr.root.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0;
        let cell_delta = if !src_cell_rel && old_base != 0 { -i64::from(old_base) } else { 0 };
        let src_lo = if !rr.from.is_null() { scope_l2_base(&rr.root) } else { u64::from(rr.l2block_off) };
        let mut blk_len = rr.l2block_len;
        let mut mdir_rel = rr.root.month_dir_off.wrapping_sub(old_base);
        out.pad()?;
        let at = out.len() - l2_start;
        let need_rebind = !rr.from.is_null() && {
            let sm = &*rr.from;
            let has_opt_src = opt.is_some() || sm.dset_streams.len() > 0 || sm.lazy_groups.len() > 0;
            let same_base = opt.as_ref().is_some_and(|w| w.base_src == rr.from);
            has_opt_src && !same_base
        };
        if need_rebind {
            let sm = &*rr.from;
            let base = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 { src_lo } else { 0 };
            let cbase = if src_cell_rel { src_lo } else { 0 };
            let all_abs = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 { src_lo } else { u64::from(rr.root.all_cube_off) };
            let l2 = sm.l2.get();
            let mut blk = Vec::new();
            if rr.root.all_cube_len > 0 {
                sift_rs_f2a_opt_rebind_cube(&mut blk, Some(sm), l2, all_abs, rr.root.all_cube_len, opt.as_deref_mut())?;
            }
            oroot.all_cube_len = blk.len() as u32;
            if rr.root.nmonths > 0 {
                let mut cells = vec![SiftScopeMonthCellC::default(); usize::from(rr.root.nmonths)];
                l2.read_slice(base + u64::from(rr.root.month_dir_off), &mut cells)?;
                for cell in &mut cells {
                    let from = cbase + u64::from(cell.cube_off);
                    if cell.cube_len == rr.root.all_cube_len && from == all_abs {
                        (cell.cube_off, cell.cube_len) = (0, oroot.all_cube_len);
                        continue;
                    }
                    cell.cube_off = blk.len() as u32;
                    if cell.cube_len > 0 {
                        sift_rs_f2a_opt_rebind_cube(&mut blk, Some(sm), l2, from, cell.cube_len, opt.as_deref_mut())?;
                    }
                    cell.cube_len = blk.len() as u32 - cell.cube_off;
                }
                mdir_rel = blk.len() as u32;
                (&mut blk as &mut dyn ScopeOut).put_all(&cells)?;
            }
            blk_len = blk.len() as u32;
            if cell_delta == 0 && blk_len == rr.l2block_len && *l2.view(src_lo, u64::from(blk_len))? == *blk {
                sift_rs_f2a_scope_stream_range(out, l2, src_lo, u64::from(blk_len))?;
            } else {
                out.append(&blk)?;
            }
        } else {
            let p = if rr.from.is_null() { rr.l2block } else { ptr::null() };
            let sec: *const SiftScopeSectionC =
                if !rr.from.is_null() { ptr::from_ref(&(&*rr.from).l2) } else { &rr.l2section };
            emit_aligned_block(
                out,
                p,
                (*sec).get(),
                src_lo,
                rr.l2block_len,
                old_base,
                rr.root.month_dir_off,
                u32::from(rr.root.nmonths),
                cell_delta,
            )?;
        }
        if at + u64::from(blk_len) <= u64::from(u32::MAX) {
            oroot.flags = (oroot.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
            oroot.all_cube_off = at as u32;
            if oroot.nmonths > 0 {
                oroot.month_dir_off = (at + u64::from(mdir_rel)) as u32;
            }
            oroot.reserved1[1] &= 0xFFFF_FFFF;
        } else {
            oroot.flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
            oroot.all_cube_off = at as u32;
            if oroot.nmonths > 0 {
                oroot.month_dir_off = mdir_rel;
            }
            oroot.reserved1[1] = (oroot.reserved1[1] & 0xFFFF_FFFF) | ((at >> 32) << 32);
            *off64 = true;
        }
        Ok(())
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_rs_f2a_emit_object(
    out: &mut dyn ScopeOut,
    em: *mut SiftEmitC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if out.len() != 0 {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope object: the output is not empty"));
        }
        let mut dir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
        let mut nsec = 0u32;
        let mut l0_off64 = false;
        let mut l1_off64 = false;
        let mut any_off64 = false;
        let mut hdr = (&*em).hdr;
        let wide = hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS);
        let nrings = sift_hdr_rings(&hdr);
        hdr.flags = (if wide { hdr.flags | SIFT_SMETA_TOPK_WIDE } else { hdr.flags & !SIFT_SMETA_TOPK_WIDE })
            | SIFT_SMETA_VAR_TOPK
            | SIFT_SMETA_TOPK_DELTA;
        hdr.flags &= !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64);
        let mut total_nodes = 0usize;
        let recs_s = sift_pg_base::guard::opt_slice(recs, nrecs as usize);
        for i in 0..(nrecs as usize) {
            total_nodes += recs_s[i].nnodes as usize;
        }
        let mut descs = vec![SiftScopeL1NodeC::default(); total_nodes.max(1)];
        let mut l1_hi = vec![0u32; total_nodes.max(1)];
        let mut l1_dayindex = Vec::with_capacity(total_nodes);
        let mut di_cache: (*const SiftScopeMetaC, Option<Section<'static>>) = (ptr::null(), None);
        sift_rs_f2a_emit_l0_section(out, dir.as_mut_ptr(), &mut nsec, &*em, &mut l0_off64)?;
        let mut s = 0u64;
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_L1, &mut s)?;
        let mut nnodes = 0u32;
        let recs_s = sift_pg_base::guard::opt_slice_mut(recs, (nrecs) as usize);
        for i in 0..nrecs {
            let r = &mut recs_s[i as usize];
            r.root.l1_first = nnodes;
            r.root.l1_count = r.nnodes;
            for j in 0..r.nnodes {
                let idx = nnodes as usize;
                let node_rec = r.nodes.add(j as usize);
                sift_rs_f2a_emit_l1_node(
                    out,
                    s,
                    nnodes,
                    i,
                    &*node_rec,
                    Section::EMPTY,
                    &mut descs[idx],
                    &mut l1_hi[idx],
                    &mut l1_off64,
                )?;
                l1_dayindex.push(compute_l1_dayindex_entry(&*node_rec, Some(&mut di_cache))?);
                nnodes += 1;
            }
        }
        let pool = out.len() - s;
        out.pad()?;
        if nnodes > 0 {
            out.put_all(&descs[..nnodes as usize])?;
        }
        if l1_off64 {
            if nnodes > 0 {
                out.put_all(&l1_hi[..nnodes as usize])?;
            }
            any_off64 = true;
        }
        crate::f2::cube::common::write_sec_footer(out, nnodes, if l1_off64 { SIFT_SEC_FOOTER_OFF64 } else { 0 }, pool)?;
        sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s);
        let topk_idx = nsec as usize;
        super::tail::emit_sec_with(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_TOPK, |out, _| {
            let topk_flags = sift_rs_f2a_scope_topk_write(out, recs, nrecs, nrings, wide)?;
            dir[topk_idx].flags = topk_flags as u16;
            Ok(())
        })?;
        super::tail::emit_sec_with(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_MONTHMAP, |out, s| {
            let recs_s = sift_pg_base::guard::opt_slice_mut(recs, (nrecs) as usize);
            for i in 0..nrecs {
                let r = &mut recs_s[i as usize];
                if (r.root.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
                    continue;
                }
                let off = out.len() - s;
                if !r.from.is_null() {
                    let fm = &*r.from;
                    let src_off = scope_monthmap_offset(fm, &r.root);
                    sift_rs_f2a_emit_block(
                        out,
                        ptr::null(),
                        fm.monthmap.get(),
                        src_off,
                        r.root.monthmap_len,
                        0,
                        0,
                        0,
                        0,
                    )?;
                } else {
                    out.append(opt_slice(r.monthmap.cast(), r.root.monthmap_len as usize))?;
                }
                r.root.monthmap_off = off as u32;
                r.root.reserved1[1] = (r.root.reserved1[1] & !0xFFFF_FFFF) | (off >> 32);
                if off > u64::from(u32::MAX) {
                    any_off64 = true;
                }
                out.pad()?;
            }
            Ok(())
        })?;
        super::tail::emit_sec_with(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_L2, |out, s| {
            for i in 0..nrecs {
                let r = recs.add(i as usize);
                sift_rs_f2a_emit_l2_root(
                    out,
                    s,
                    r,
                    r.byte_add(core::mem::offset_of!(SiftKeyRecC, root)).cast(),
                    &mut any_off64,
                    None,
                )?;
            }
            let pool_l2 = out.len() - s;
            out.pad()?;
            let recs_s = sift_pg_base::guard::opt_slice(recs, (nrecs) as usize);
            for i in 0..nrecs {
                out.put(&recs_s[i as usize].root)?;
            }
            crate::f2::cube::common::write_sec_footer(out, nrecs, 0, pool_l2)
        })?;
        if l0_off64 {
            hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64;
        }
        if l1_off64 {
            hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64;
        }
        if any_off64 {
            hdr.flags |= SIFT_SMETA_OFF64;
        }
        let opt_secs: [(
            bool,
            u16,
            unsafe fn(&mut dyn ScopeOut, *mut SiftKeyRecC, u32) -> Result<(), sift_host::SiftError>,
        ); 3] = [
            (hdr.time_leaf >= 0, SEC_SCOPE_L2_YEAR, sift_rs_f2a_emit_years),
            (hdr.time_leaf >= 0, SEC_SCOPE_DAYBLOCKS, sift_rs_f2a_emit_dayblocks),
            ((hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0, SEC_SCOPE_EXCL, sift_rs_f2a_emit_excl),
        ];
        for (enabled, tag, emit_fn) in opt_secs {
            if !enabled {
                continue;
            }
            super::tail::emit_sec_with(out, dir.as_mut_ptr(), &mut nsec, tag, |out, _| emit_fn(out, recs, nrecs))?;
        }
        let nkeydir = nrecs.div_ceil(SIFT_SCOPE_KEY_BLOCK);
        let mut keydir = Vec::with_capacity(nkeydir as usize);
        for i in (0..nrecs).step_by(SIFT_SCOPE_KEY_BLOCK as usize) {
            keydir.push(sift_pg_base::guard::opt_slice(recs, nrecs as usize)[i as usize].root.scope_key);
        }
        sift_rs_f2a_emit_tail_sections(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            em,
            &mut hdr,
            nrecs,
            nnodes,
            if keydir.is_empty() { ptr::null() } else { keydir.as_ptr() },
            nkeydir,
            ptr::null_mut(),
            &l1_dayindex,
        )
    }
}
