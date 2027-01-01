use super::*;
use crate::cube::abi::Section;
use sift_f2_part::SIFT_RDEP_DOMAIN_SCOPE_MEMBER;
pub(crate) unsafe fn sift_rs_f2a_mpost_lookup_parts(
    old: &SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    sorted_members: *const i64,
    nmembers: u32,
    covered: *mut bool,
    cb: *const c_void,
    cb_arg: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oldr = {
            sift_f2a_phase_visit_mpost_read(3);
            *ok_out = true;
            old
        };
        if oldr.member_postings.len() == 0 {
            return Ok(());
        }
        let (mut h, mut nb) = (SiftMemberPostHdrC::default(), 0u64);
        if !mpost_read_hdr(oldr.member_postings.get(), &mut h, Some(&mut nb))? {
            *ok_out = false;
            return Ok(());
        }
        let data_cap = if (h.flags & SIFT_MPOST_HDR_RDEP) != 0 {
            oldr.member_postings.len() - u64::from(h.reserved) - h.data_off
        } else {
            oldr.member_postings.len() - h.data_off
        };
        let members = if nmembers > 0 && !sorted_members.is_null() {
            sift_pg_base::guard::opt_slice(sorted_members, nmembers as usize)
        } else {
            &[]
        };
        let mut stage_cov = vec![false; nparts as usize];
        let mut grans: Vec<u32> = Vec::with_capacity(64);
        let mut hits: Vec<(i64, u32)> = Vec::new();
        let mut ok = true;
        let psz = size_of::<SiftMemberPostPartC>() as u64;
        let mut prev_pid = 0u64;
        if (h.flags & SIFT_MPOST_HDR_RDEP) != 0 && h.nparts > 0 {
            let np = h.nparts as usize;
            let mut phdrs = vec![SiftMemberPostPartC::default(); np];
            let mut layouts = vec![
                SiftMpostLayoutC {
                    part_id: 0,
                    gen_hash: 0,
                    ngranules: 0,
                    pad0: 0,
                    spans: ptr::null_mut(),
                    nspans: 0,
                    pad1: 0,
                };
                np
            ];
            let mut part_ok = vec![false; np];
            let rdep_raw = oldr
                .member_postings
                .get()
                .view(oldr.member_postings.len() - u64::from(h.reserved), u64::from(h.reserved))?;
            let dir = RdepDir::open_checked(&rdep_raw);
            ok = dir.is_ok();
            let mut status: Result<(), sift_host::SiftError> = Ok(());
            for pi in 0..np {
                if !ok {
                    break;
                }
                status = oldr.member_postings.get().read(h.parts_off + (pi as u64) * psz).map(|v| phdrs[pi] = v);
                if status.is_err() {
                    break;
                }
                if pi > 0 && phdrs[pi].part_id <= prev_pid {
                    ok = false;
                    break;
                }
                match mpost_validate_part(oldr.member_postings.get(), &h, nb, data_cap, &phdrs[pi]) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(e) => {
                        status = Err(e);
                        break;
                    }
                }
                prev_pid = phdrs[pi].part_id;
                if (phdrs[pi].flags & SIFT_MPOST_PART_COARSE) != 0 {
                    continue;
                }
                sift_mpost_build_layout(phdrs[pi].part_id, parts, part_ids, nparts, &mut layouts[pi]);
                if layouts[pi].ngranules != phdrs[pi].ngranules || layouts[pi].gen_hash != phdrs[pi].part_gen_hash {
                    pfree(layouts[pi].spans.cast::<u8>());
                    layouts[pi].spans = ptr::null_mut();
                    continue;
                }
                part_ok[pi] = true;
                for (e, sc) in stage_cov.iter_mut().enumerate() {
                    let pgen = sift_pg_base::guard::opt_slice(parts, nparts as usize)[e].part_gen;
                    let pid = if !part_ids.is_null() {
                        sift_pg_base::guard::opt_slice(part_ids, nparts as usize)[e]
                    } else {
                        0
                    };
                    if pgen != 0 && pid == phdrs[pi].part_id {
                        *sc = true;
                    }
                }
            }
            if let Ok(dir) = dir
                && status.is_ok()
                && ok
            {
                let mut dependents = Vec::new();
                status = (|| {
                    for &member in members {
                        dependents.clear();
                        let postings = dir
                            .lookup_i64(SIFT_RDEP_DOMAIN_SCOPE_MEMBER, 0, member, |pi| dependents.push(pi as usize))?;
                        sift_f2a_mpost_stat_add(u64::from(postings), 0);
                        for &pi in &dependents {
                            if pi >= np {
                                ok = false;
                                return Ok(());
                            }
                            if !part_ok[pi] {
                                continue;
                            }
                            let sec = oldr.member_postings.get();
                            match mpost_lookup_in_part(sec, &h, data_cap, &phdrs[pi], member, &mut grans)? {
                                LookupStatus::Absent => continue,
                                LookupStatus::Corrupt => {
                                    ok = false;
                                    return Ok(());
                                }
                                LookupStatus::Found => sift_f2a_mpost_stat_add(1, grans.len() as u64),
                            }
                            for &lg in &grans {
                                let mut gidx = 0u32;
                                if !sift_mpost_local_to_global(&layouts[pi], lg, &mut gidx) {
                                    ok = false;
                                    return Ok(());
                                }
                                hits.push((member, gidx));
                            }
                        }
                    }
                    Ok(())
                })();
            }
            drop(rdep_raw);
            for l in &layouts {
                pfree(l.spans);
            }
            status?;
        } else {
            for pi in 0..h.nparts {
                if !ok {
                    break;
                }
                let p: SiftMemberPostPartC = oldr.member_postings.get().read(h.parts_off + u64::from(pi) * psz)?;
                if pi > 0 && p.part_id <= prev_pid {
                    ok = false;
                    break;
                }
                if !mpost_validate_part(oldr.member_postings.get(), &h, nb, data_cap, &p)? {
                    ok = false;
                    break;
                }
                prev_pid = p.part_id;
                if (p.flags & SIFT_MPOST_PART_COARSE) != 0 {
                    continue;
                }
                let mut pl = SiftMpostLayoutC {
                    part_id: 0,
                    gen_hash: 0,
                    ngranules: 0,
                    pad0: 0,
                    spans: ptr::null_mut(),
                    nspans: 0,
                    pad1: 0,
                };
                sift_mpost_build_layout(p.part_id, parts, part_ids, nparts, &mut pl);
                if pl.ngranules != p.ngranules || pl.gen_hash != p.part_gen_hash {
                    pfree(pl.spans);
                    continue;
                }
                let mi = members.partition_point(|&m| m < p.member_lo);
                for &member in members[mi..].iter().take_while(|&&m| m <= p.member_hi) {
                    let lst =
                        match mpost_lookup_in_part(oldr.member_postings.get(), &h, data_cap, &p, member, &mut grans) {
                            Ok(v) => v,
                            Err(e) => {
                                pfree(pl.spans);
                                return Err(e);
                            }
                        };
                    if lst == LookupStatus::Corrupt {
                        ok = false;
                        break;
                    }
                    if lst == LookupStatus::Found {
                        for &lg in &grans {
                            let mut gidx = 0u32;
                            if !sift_mpost_local_to_global(&pl, lg, &mut gidx) {
                                ok = false;
                                break;
                            }
                            hits.push((member, gidx));
                        }
                        if !ok {
                            break;
                        }
                    }
                }
                if ok {
                    for (e, sc) in stage_cov.iter_mut().enumerate() {
                        let pgen = sift_pg_base::guard::opt_slice(parts, nparts as usize)[e].part_gen;
                        let pid = if !part_ids.is_null() {
                            sift_pg_base::guard::opt_slice(part_ids, nparts as usize)[e]
                        } else {
                            0
                        };
                        if pgen != 0 && pid == p.part_id {
                            *sc = true;
                        }
                    }
                }
                pfree(pl.spans);
            }
        }
        if ok {
            if !covered.is_null() {
                for (e, &sc) in stage_cov.iter().enumerate() {
                    if sc {
                        sift_pg_base::guard::opt_slice_mut(covered, nparts as usize)[e] = true;
                    }
                }
            }
            for &(mem, gidx) in &hits {
                sift_f2a_mpost_call_hit_cb(cb, cb_arg, mem, gidx)?;
            }
        }
        *ok_out = ok;
        Ok(())
    }
}
pub(super) unsafe fn mw_copy_part_verbatim(
    w: &mut SiftMpostWriterC,
    src: Section<'_>,
    sh: &SiftMemberPostHdrC,
    sp: &SiftMemberPostPartC,
    new_gen_hash: u64,
    new_base: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_mpost_read(4);
        let mut dst = *sp;
        dst.part_gen_hash = new_gen_hash;
        dst.base_granule = new_base;
        let is_coarse = (sp.flags & SIFT_MPOST_PART_COARSE) != 0;
        dst.block_first = if is_coarse { 0 } else { w.nblocks };
        if !is_coarse && sp.block_count > 0 {
            let nb = sp.block_count as usize;
            let bsz = size_of::<SiftMemberPostBlockC>() as u64;
            let mut blks = vec![SiftMemberPostBlockC::default(); nb];
            src.read_slice(sh.blocks_off + u64::from(sp.block_first) * bsz, &mut blks[..sp.block_count as usize])?;
            let first_off = blks[0].data_off;
            let mut expected_off = first_off;
            let mut contiguous = true;
            for sb in &blks {
                if sb.data_off != expected_off {
                    contiguous = false;
                    break;
                }
                expected_off += u64::from(sb.data_len);
            }
            if contiguous {
                let total_len = expected_off - first_off;
                let dst_base_off = (*w.data.as_ptr().cast::<crate::cube::abi::SiftScopePoolC>()).len;
                if total_len > 0 {
                    crate::f2::cube::abi::sift_f2a_scpool_append_section(
                        &mut (*w.data.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>()),
                        src,
                        sh.data_off + first_off,
                        total_len,
                    )?;
                }
                for sb in &blks {
                    crate::f2::cube::pg_vec_push(
                        &mut w.blocks,
                        &mut w.nblocks,
                        &mut w.bcap,
                        16,
                        SiftMemberPostBlockC {
                            first_member: sb.first_member,
                            data_off: dst_base_off + (sb.data_off - first_off),
                            data_len: sb.data_len,
                            nmembers: sb.nmembers,
                            flags: 0,
                        },
                    );
                }
            } else {
                for sb in &blks {
                    let raw = src.view(sh.data_off + sb.data_off, u64::from(sb.data_len))?;
                    let res = mw_push_block_inner(w, sb.first_member, raw.as_ptr(), sb.data_len, sb.nmembers);
                    res?;
                }
            }
        }
        dst.block_count = if is_coarse { 0 } else { w.nblocks - dst.block_first };
        crate::f2::cube::pg_vec_push(&mut w.parts, &mut w.nparts, &mut w.pcap, 16, dst);
        Ok(())
    }
}
pub(super) unsafe fn decode_part_to_acc(
    src: Section<'_>,
    sh: &SiftMemberPostHdrC,
    sp: &SiftMemberPostPartC,
    src_pl: &SiftMpostLayoutC,
    msrc: *const c_void,
    acc: *mut SiftMpostAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_mpost_read(5);
        if (sp.flags & SIFT_MPOST_PART_COARSE) != 0 {
            sift_mpost_note_coarse(&mut *acc, sp.part_id, sp.member_lo, sp.member_hi);
            return Ok(true);
        }
        let is_v2 = sh.version == SIFT_MPOST_V2_VER;
        let mut grans: Vec<u32> = Vec::with_capacity(64);
        let mut ok = true;
        for b in 0..sp.block_count {
            if !ok {
                break;
            }
            let sb = mpost_read_block_desc(src, sh, u64::from(sp.block_first + b))?;
            let raw = src.view(sh.data_off + sb.data_off, u64::from(sb.data_len))?;
            let mut cur = WireCursor::new(&raw[..sb.data_len as usize]);
            let mut cur_mem = sb.first_member;
            let res = (|| -> Result<(), sift_host::SiftError> {
                for i in 0..sb.nmembers {
                    if i > 0 && !mpost_step_member(&mut cur, &mut cur_mem, sp.member_hi) {
                        ok = false;
                        return Ok(());
                    }
                    let mut ng = 0u32;
                    if !decode_member_grans(&mut cur, is_v2, sp.ngranules, Some(&mut grans), Some(&mut ng)) || ng == 0 {
                        ok = false;
                        return Ok(());
                    }
                    for &lg in &grans {
                        let mut gidx = 0u32;
                        if !sift_mpost_local_to_global(src_pl, lg, &mut gidx) {
                            ok = false;
                            return Ok(());
                        }
                        if !msrc.is_null() {
                            gidx = sift_f2a_mpost_map_gidx(&*msrc.cast(), gidx);
                        }
                        sift_rs_f2a_mpost_note(&mut *acc, sp.part_id, cur_mem, gidx)?;
                    }
                }
                if cur.bad || !cur.is_empty() {
                    ok = false;
                }
                Ok(())
            })();
            res?;
        }
        Ok(ok)
    }
}
