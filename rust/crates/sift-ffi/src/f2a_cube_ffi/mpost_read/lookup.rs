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

/// Callback invoked by `sift_rdep_lookup_i64` for each candidate partition index.
///
/// # Safety
/// `arg` must point to a valid `RdepLookupCtx`.
pub unsafe extern "C" fn sift_f2a_mpost_rdep_part_cb(arg: *mut c_void, pi: u32) {
    // SAFETY: `arg` is valid.
    let c = unsafe { &mut *arg.cast::<RdepLookupCtx<'_>>() };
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
    // SAFETY: looks up `c.member` inside partition `idx`.
    let st = match unsafe {
        mpost_lookup_in_part(
            c.sec,
            c.hdr,
            c.data_cap,
            &c.part_hdrs[idx],
            c.member,
            c.grans,
            &mut c.err,
        )
    } {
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
        // SAFETY: updates test stats counters.
        unsafe { sift_f2a_mpost_stat_add(1, c.grans.len() as u64) };
        for &lg in c.grans.iter() {
            let mut gidx = 0u32;
            // SAFETY: maps local granule to global index.
            if !unsafe { sift_mpost_local_to_global(&c.layouts[idx], lg, &mut gidx) } {
                c.ok = false;
                return;
            }
            c.hits.push((c.member, gidx));
        }
    }
}

/// FFI entrypoint for `sift_mpost_lookup_parts`.
///
/// # Safety
/// All non-null pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_mpost_lookup_parts(
    old: *const SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    sorted_members: *const i64,
    nmembers: u32,
    covered: *mut bool,
    cb: *const c_void,
    cb_arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows `old`, initializes `*ok_out`.
    let oldr = unsafe {
        sift_f2a_phase_visit_mpost_read(3);
        *ok_out = true;
        &*old
    };
    if oldr.member_postings.len == 0 {
        return SiftStatus::Ok;
    }
    let mut h = SiftMemberPostHdrC::default();
    let mut nb = 0u64;
    // SAFETY: reads header.
    match unsafe { mpost_read_hdr(&oldr.member_postings, &mut h, Some(&mut nb), err) } {
        Ok(true) => {}
        Ok(false) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = false };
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
        // SAFETY: `sorted_members` has `nmembers` entries.
        unsafe { core::slice::from_raw_parts(sorted_members, nmembers as usize) }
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
        // SAFETY: views section bytes.
        let (rdep_owned, rdep_raw) = match unsafe {
            crate::f2a_cube_ffi::bytes_view(
                ptr::from_ref(&oldr.member_postings).cast::<c_void>(),
                oldr.member_postings.len - u64::from(h.reserved),
                u64::from(h.reserved),
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        // SAFETY: validates rdep directory.
        if !unsafe { sift_f2a_mpost_rdep_validate(rdep_raw, u64::from(h.reserved)) } {
            ok = false;
        }
        let mut status = SiftStatus::Ok;
        for pi in 0..np {
            if !ok {
                break;
            }
            // SAFETY: reads part descriptor `pi`.
            status = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&oldr.member_postings).cast::<c_void>(),
                    h.parts_off + (pi as u64) * psz,
                    psz,
                    ptr::from_mut(&mut phdrs[pi]).cast::<c_void>(),
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            if pi > 0 && phdrs[pi].part_id <= prev_pid {
                ok = false;
                break;
            }
            // SAFETY: validates part.
            match unsafe {
                mpost_validate_part(&oldr.member_postings, &h, nb, data_cap, &phdrs[pi], err)
            } {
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
            // SAFETY: builds layout for part.
            unsafe {
                sift_mpost_build_layout(
                    phdrs[pi].part_id,
                    parts,
                    part_ids,
                    nparts,
                    &mut layouts[pi],
                )
            };
            if layouts[pi].ngranules != phdrs[pi].ngranules
                || layouts[pi].gen_hash != phdrs[pi].part_gen_hash
            {
                // SAFETY: frees unused layout spans.
                unsafe { pfree(layouts[pi].spans.cast::<c_void>()) };
                layouts[pi].spans = ptr::null_mut();
                continue;
            }
            part_ok[pi] = true;
            for (e, sc) in stage_cov.iter_mut().enumerate() {
                // SAFETY: `e < nparts`.
                let pgen = unsafe { (*parts.add(e)).part_gen };
                let pid = if !part_ids.is_null() {
                    // SAFETY: `e < nparts`.
                    unsafe { *part_ids.add(e) }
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
                err: SiftErrBuf::zeroed(),
            };
            for &mem in members {
                if !rctx.ok || !rctx.status.is_ok() {
                    break;
                }
                rctx.member = mem;
                // SAFETY: invokes `sift_rdep_lookup_i64` with `sift_f2a_mpost_rdep_part_cb`.
                let st = unsafe {
                    sift_f2a_mpost_rdep_lookup(
                        rdep_raw,
                        u64::from(h.reserved),
                        mem,
                        ptr::from_mut(&mut rctx).cast::<c_void>(),
                        err,
                    )
                };
                if !st.is_ok() {
                    status = st;
                    break;
                }
            }
            if status.is_ok() && !rctx.status.is_ok() {
                if !err.is_null() {
                    // SAFETY: copies callback error.
                    unsafe { *err = rctx.err };
                }
                status = rctx.status;
            }
            ok = rctx.ok;
        }
        // SAFETY: frees rdep view and layout spans.
        unsafe { pfree(rdep_owned.cast::<c_void>()) };
        for l in &layouts {
            // SAFETY: frees layout spans.
            unsafe { pfree(l.spans.cast::<c_void>()) };
        }
        crate::try_status!(status);
    } else {
        for pi in 0..h.nparts {
            if !ok {
                break;
            }
            // SAFETY: reads `SiftMemberPostPartC` from section.
            let p: SiftMemberPostPartC = match unsafe {
                crate::f2a_cube_ffi::read_pod(
                    ptr::from_ref(&oldr.member_postings).cast::<c_void>(),
                    h.parts_off + u64::from(pi) * psz,
                    err,
                )
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if pi > 0 && p.part_id <= prev_pid {
                ok = false;
                break;
            }
            // SAFETY: validates part.
            match unsafe { mpost_validate_part(&oldr.member_postings, &h, nb, data_cap, &p, err) } {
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
            // SAFETY: builds layout for part.
            unsafe { sift_mpost_build_layout(p.part_id, parts, part_ids, nparts, &mut pl) };
            if pl.ngranules != p.ngranules || pl.gen_hash != p.part_gen_hash {
                // SAFETY: frees layout spans.
                unsafe { pfree(pl.spans.cast::<c_void>()) };
                continue;
            }
            let mut mi = members.partition_point(|&m| m < p.member_lo);
            while mi < members.len() && members[mi] <= p.member_hi {
                // SAFETY: looks up member in part.
                let lst = match unsafe {
                    mpost_lookup_in_part(
                        &oldr.member_postings,
                        &h,
                        data_cap,
                        &p,
                        members[mi],
                        &mut grans,
                        err,
                    )
                } {
                    Ok(v) => v,
                    Err(st) => {
                        // SAFETY: frees layout spans.
                        unsafe { pfree(pl.spans.cast::<c_void>()) };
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
                        // SAFETY: maps local granule to global.
                        if !unsafe { sift_mpost_local_to_global(&pl, lg, &mut gidx) } {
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
                    // SAFETY: `e < nparts`.
                    let pgen = unsafe { (*parts.add(e)).part_gen };
                    let pid = if !part_ids.is_null() {
                        // SAFETY: `e < nparts`.
                        unsafe { *part_ids.add(e) }
                    } else {
                        0
                    };
                    if pgen != 0 && pid == p.part_id {
                        *sc = true;
                    }
                }
            }
            // SAFETY: frees layout spans.
            unsafe { pfree(pl.spans.cast::<c_void>()) };
        }
    }

    if ok {
        if !covered.is_null() {
            for (e, &sc) in stage_cov.iter().enumerate() {
                if sc {
                    // SAFETY: `e < nparts`.
                    unsafe { *covered.add(e) = true };
                }
            }
        }
        for &(mem, gidx) in &hits {
            // SAFETY: invokes caller hit callback inside `SIFT_HOST_TRY`.
            crate::try_status!(unsafe { sift_f2a_mpost_call_hit_cb(cb, cb_arg, mem, gidx, err) });
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn mw_copy_part_verbatim(
    w: &mut SiftMpostWriterC,
    src: &SiftScopeSectionC,
    sh: &SiftMemberPostHdrC,
    sp: &SiftMemberPostPartC,
    new_gen_hash: u64,
    new_base: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost_read(4) };
    let mut dst = *sp;
    dst.part_gen_hash = new_gen_hash;
    dst.base_granule = new_base;
    let is_coarse = (sp.flags & SIFT_MPOST_PART_COARSE) != 0;
    dst.block_first = if is_coarse { 0 } else { w.nblocks };
    if !is_coarse && sp.block_count > 0 {
        for b in 0..sp.block_count {
            // SAFETY: reads block descriptor.
            let sb =
                match unsafe { mpost_read_block_desc(src, sh, u64::from(sp.block_first + b), err) }
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            // SAFETY: views block bytes and pushes into writer.
            if let Err(st) = unsafe {
                mpost_with_block_view(src, sh, &sb, err, |raw| {
                    let st = mw_push_block_inner(
                        w,
                        sb.first_member,
                        raw.cast::<u8>(),
                        sb.data_len,
                        sb.nmembers,
                        err,
                    );
                    if st.is_ok() { Ok(()) } else { Err(st) }
                })
            } {
                return st;
            }
        }
    }
    dst.block_count = if is_coarse {
        0
    } else {
        w.nblocks - dst.block_first
    };
    // SAFETY: appends `dst` to `w.parts`.
    unsafe {
        crate::f2a_cube_ffi::pg_vec_push(&mut w.parts, &mut w.nparts, &mut w.pcap, 16, dst);
    }
    SiftStatus::Ok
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
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_mpost_read(5) };
    if (sp.flags & SIFT_MPOST_PART_COARSE) != 0 {
        // SAFETY: records coarse range.
        unsafe { sift_mpost_note_coarse(acc, sp.part_id, sp.member_lo, sp.member_hi) };
        return Ok(true);
    }
    let is_v2 = sh.version == SIFT_MPOST_V2_VER;
    let mut grans: Vec<u32> = Vec::with_capacity(64);
    let mut ok = true;
    for b in 0..sp.block_count {
        if !ok {
            break;
        }
        // SAFETY: reads block descriptor.
        let sb = unsafe { mpost_read_block_desc(src, sh, u64::from(sp.block_first + b), err)? };
        // SAFETY: views block bytes.
        let (owned, raw) = unsafe {
            crate::f2a_cube_ffi::bytes_view(
                ptr::from_ref(src).cast::<c_void>(),
                sh.data_off + sb.data_off,
                u64::from(sb.data_len),
                err,
            )?
        };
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
                // SAFETY: maps local granule to global.
                if !unsafe { sift_mpost_local_to_global(src_pl, lg, &mut gidx) } {
                    ok = false;
                    break;
                }
                if !msrc.is_null() {
                    // SAFETY: remaps source granule index.
                    gidx = unsafe { sift_f2a_mpost_map_gidx(msrc, gidx) };
                }
                // SAFETY: notes `(part_id, cur_mem, gidx)`.
                status = unsafe { sift_rs_f2a_mpost_note(acc, sp.part_id, cur_mem, gidx, err) };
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
        // SAFETY: frees view copy if allocated.
        unsafe { pfree(owned.cast::<c_void>()) };
        if !status.is_ok() {
            return Err(status);
        }
    }
    Ok(ok)
}
