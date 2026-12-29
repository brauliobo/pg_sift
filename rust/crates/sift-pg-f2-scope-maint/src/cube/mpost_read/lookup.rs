use super::*;
struct RdepLookupCtx<'a> {
    sec: &'a SiftScopeSectionC,
    hdr: &'a SiftMemberPostHdrC,
    data_cap: u64,
    part_hdrs: &'a [SiftMemberPostPartC],
    layouts: &'a [SiftMpostLayoutC],
    part_ok: &'a [bool],
    member: i64,
    grans: &'a mut Vec<u32>,
    hits: &'a mut Vec<(i64, u32)>,
    ok: bool,
    status: SiftStatus,
    err: SiftErrBuf,
}
pub unsafe fn sift_f2a_mpost_rdep_part_cb(arg: *mut c_void, pi: u32) {
    unsafe {
        let c = &mut *arg.cast::<RdepLookupCtx<'_>>();
        if !c.ok || !c.status.is_ok() {
            return;
        }
        let idx = pi as usize;
        if idx >= c.part_hdrs.len() {
            c.ok = false;
            return;
        }
        if !c.part_ok[idx] {
            return;
        }
        let st = match mpost_lookup_in_part(
            c.sec,
            c.hdr,
            c.data_cap,
            &c.part_hdrs[idx],
            c.member,
            c.grans,
            &mut c.err,
        ) {
            Ok(v) => v,
            Err(st) => {
                c.status = st;
                c.ok = false;
                return;
            }
        };
        if st == LookupStatus::Corrupt {
            c.ok = false;
            return;
        }
        if st == LookupStatus::Found {
            sift_f2a_mpost_stat_add(1, c.grans.len() as u64);
            for &lg in c.grans.iter() {
                let mut gidx = 0u32;
                if !sift_mpost_local_to_global(&c.layouts[idx], lg, &mut gidx) {
                    c.ok = false;
                    return;
                }
                c.hits.push((c.member, gidx));
            }
        }
    }
}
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
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let oldr = {
            sift_f2a_phase_visit_mpost_read(3);
            *ok_out = true;
            old
        };
        if oldr.member_postings.len == 0 {
            return SiftStatus::Ok;
        }
        let (mut h, mut nb) = (SiftMemberPostHdrC::default(), 0u64);
        match mpost_read_hdr(&oldr.member_postings, &mut h, Some(&mut nb))
            .map_err(|e| crate::status_of(err, Err(e)))
        {
            Ok(true) => {}
            Ok(false) => {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
        let data_cap = if (h.flags & SIFT_MPOST_HDR_RDEP) != 0 {
            oldr.member_postings.len - u64::from(h.reserved) - h.data_off
        } else {
            oldr.member_postings.len - h.data_off
        };
        let members = if nmembers > 0 && !sorted_members.is_null() {
            core::slice::from_raw_parts(sorted_members, nmembers as usize)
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
            let (rdep_owned, rdep_raw) = match crate::f2::cube::bytes_view(
                ptr::from_ref(&oldr.member_postings),
                oldr.member_postings.len - u64::from(h.reserved),
                u64::from(h.reserved),
            )
            .map_err(|e| crate::status_of(err, Err(e)))
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            if !sift_f2a_mpost_rdep_validate(rdep_raw, u64::from(h.reserved)) {
                ok = false;
            }
            let mut status = SiftStatus::Ok;
            for pi in 0..np {
                if !ok {
                    break;
                }
                status = crate::status_of(
                    err,
                    sift_f2a_bytes_read(
                        ptr::from_ref(&oldr.member_postings),
                        h.parts_off + (pi as u64) * psz,
                        psz,
                        ptr::from_mut(&mut phdrs[pi]).cast(),
                    ),
                );
                if !status.is_ok() {
                    break;
                }
                if pi > 0 && phdrs[pi].part_id <= prev_pid {
                    ok = false;
                    break;
                }
                match mpost_validate_part(&oldr.member_postings, &h, nb, data_cap, &phdrs[pi], err)
                {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
                prev_pid = phdrs[pi].part_id;
                if (phdrs[pi].flags & SIFT_MPOST_PART_COARSE) != 0 {
                    continue;
                }
                sift_mpost_build_layout(
                    phdrs[pi].part_id,
                    parts,
                    part_ids,
                    nparts,
                    &mut layouts[pi],
                );
                if layouts[pi].ngranules != phdrs[pi].ngranules
                    || layouts[pi].gen_hash != phdrs[pi].part_gen_hash
                {
                    pfree(layouts[pi].spans.cast::<u8>());
                    layouts[pi].spans = ptr::null_mut();
                    continue;
                }
                part_ok[pi] = true;
                for (e, sc) in stage_cov.iter_mut().enumerate() {
                    let pgen = (*parts.add(e)).part_gen;
                    let pid = if !part_ids.is_null() {
                        *part_ids.add(e)
                    } else {
                        0
                    };
                    if pgen != 0 && pid == phdrs[pi].part_id {
                        *sc = true;
                    }
                }
            }
            if status.is_ok() && ok {
                let mut rctx = RdepLookupCtx {
                    sec: &oldr.member_postings,
                    hdr: &h,
                    data_cap,
                    part_hdrs: &phdrs,
                    layouts: &layouts,
                    part_ok: &part_ok,
                    member: 0,
                    grans: &mut grans,
                    hits: &mut hits,
                    ok: true,
                    status: SiftStatus::Ok,
                    err: SiftErrBuf::default(),
                };
                for &mem in members {
                    if !rctx.ok || !rctx.status.is_ok() {
                        break;
                    }
                    rctx.member = mem;
                    let st = crate::status_of(
                        err,
                        sift_f2a_mpost_rdep_lookup(
                            rdep_raw,
                            u64::from(h.reserved),
                            mem,
                            ptr::from_mut(&mut rctx).cast(),
                        ),
                    );
                    if !st.is_ok() {
                        status = st;
                        break;
                    }
                }
                if status.is_ok() && !rctx.status.is_ok() {
                    *err = rctx.err;

                    status = rctx.status;
                }
                ok = rctx.ok;
            }
            pfree(rdep_owned);
            for l in &layouts {
                pfree(l.spans);
            }
            crate::try_status!(status);
        } else {
            for pi in 0..h.nparts {
                if !ok {
                    break;
                }
                let p: SiftMemberPostPartC = match crate::f2::cube::read_pod(
                    ptr::from_ref(&oldr.member_postings),
                    h.parts_off + u64::from(pi) * psz,
                )
                .map_err(|e| crate::status_of(err, Err(e)))
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if pi > 0 && p.part_id <= prev_pid {
                    ok = false;
                    break;
                }
                match mpost_validate_part(&oldr.member_postings, &h, nb, data_cap, &p, err) {
                    Ok(true) => {}
                    Ok(false) => {
                        ok = false;
                        break;
                    }
                    Err(st) => return st,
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
                let mut mi = members.partition_point(|&m| m < p.member_lo);
                while mi < members.len() && members[mi] <= p.member_hi {
                    let lst = match mpost_lookup_in_part(
                        &oldr.member_postings,
                        &h,
                        data_cap,
                        &p,
                        members[mi],
                        &mut grans,
                        err,
                    ) {
                        Ok(v) => v,
                        Err(st) => {
                            pfree(pl.spans);
                            return st;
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
                            hits.push((members[mi], gidx));
                        }
                        if !ok {
                            break;
                        }
                    }
                    mi += 1;
                }
                if ok {
                    for (e, sc) in stage_cov.iter_mut().enumerate() {
                        let pgen = (*parts.add(e)).part_gen;
                        let pid = if !part_ids.is_null() {
                            *part_ids.add(e)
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
                        *covered.add(e) = true;
                    }
                }
            }
            for &(mem, gidx) in &hits {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_mpost_call_hit_cb(cb, cb_arg, mem, gidx)
                ));
            }
        }
        *ok_out = ok;
        SiftStatus::Ok
    })
}
pub(super) unsafe fn mw_copy_part_verbatim(
    w: &mut SiftMpostWriterC,
    src: &SiftScopeSectionC,
    sh: &SiftMemberPostHdrC,
    sp: &SiftMemberPostPartC,
    new_gen_hash: u64,
    new_base: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(src),
                    sh.blocks_off + u64::from(sp.block_first) * bsz,
                    u64::from(sp.block_count) * bsz,
                    blks.as_mut_ptr().cast(),
                )
            ));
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
                let dst_base_off =
                    crate::f2::cube::abi::sift_f2a_scpool_len(w.data.as_ptr().cast());
                if total_len > 0 {
                    crate::try_status!(crate::status_of(
                        err,
                        crate::f2::cube::abi::sift_f2a_scpool_append_section(
                            w.data.as_mut_ptr().cast(),
                            ptr::from_ref(src).cast(),
                            sh.data_off + first_off,
                            total_len,
                        )
                    ));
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
                    if let Err(st) = mpost_with_block_view(src, sh, sb, err, |raw| {
                        let st = crate::status_of(
                            err,
                            mw_push_block_inner(
                                w,
                                sb.first_member,
                                raw.cast::<u8>(),
                                sb.data_len,
                                sb.nmembers,
                            ),
                        );
                        if st.is_ok() { Ok(()) } else { Err(st) }
                    }) {
                        return st;
                    }
                }
            }
        }
        dst.block_count = if is_coarse {
            0
        } else {
            w.nblocks - dst.block_first
        };
        crate::f2::cube::pg_vec_push(&mut w.parts, &mut w.nparts, &mut w.pcap, 16, dst);
        SiftStatus::Ok
    }
}
pub(super) unsafe fn decode_part_to_acc(
    src: &SiftScopeSectionC,
    sh: &SiftMemberPostHdrC,
    sp: &SiftMemberPostPartC,
    src_pl: &SiftMpostLayoutC,
    msrc: *const c_void,
    acc: *mut SiftMpostAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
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
            let sb = mpost_read_block_desc(src, sh, u64::from(sp.block_first + b))
                .map_err(|e| crate::status_of(err, Err(e)))?;
            let (owned, raw) = crate::f2::cube::bytes_view(
                ptr::from_ref(src),
                sh.data_off + sb.data_off,
                u64::from(sb.data_len),
            )
            .map_err(|e| crate::status_of(err, Err(e)))?;
            let mut cur = WireCurC::from_raw(raw, sb.data_len as usize);
            let mut cur_mem = sb.first_member;
            let mut status = SiftStatus::Ok;
            for i in 0..sb.nmembers {
                if i > 0 && !mpost_step_member(&mut cur, &mut cur_mem, sp.member_hi) {
                    ok = false;
                    break;
                }
                let mut ng = 0u32;
                if !decode_member_grans(
                    &mut cur,
                    is_v2,
                    sp.ngranules,
                    Some(&mut grans),
                    Some(&mut ng),
                ) || ng == 0
                {
                    ok = false;
                    break;
                }
                for &lg in &grans {
                    let mut gidx = 0u32;
                    if !sift_mpost_local_to_global(src_pl, lg, &mut gidx) {
                        ok = false;
                        break;
                    }
                    if !msrc.is_null() {
                        gidx = sift_f2a_mpost_map_gidx(msrc.cast(), gidx);
                    }
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_mpost_note(acc, sp.part_id, cur_mem, gidx),
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                if !ok || !status.is_ok() {
                    break;
                }
            }
            if ok && status.is_ok() && (cur.bad || cur.rem() != 0) {
                ok = false;
            }
            pfree(owned);
            status.into_result()?;
        }
        Ok(ok)
    }
}
