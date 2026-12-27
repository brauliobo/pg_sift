use super::*;

/// Rolls `td` up to `months` (when non-null), merges into `days` (when non-null), and frees `td`.
///
/// # Safety
/// `td` must be an initialized `SiftScopeDayTableC`; non-null output tables and `err` must be valid.
pub(crate) unsafe fn merge_and_free_days(
    td: *mut SiftScopeDayTableC,
    shape: SiftScopeShapeC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut st = SiftStatus::Ok;
        if !months.is_null() {
            st = sift_rs_f2a_smonth_from_days(months, shape, td, err);
        }
        if st.is_ok() && !days.is_null() {
            st = sift_rs_f2a_sday_merge(days, shape, td, ptr::null(), err);
        }
        sift_sday_free(td);
        st
    }
}

unsafe fn merge_excl_into(
    shape: SiftScopeShapeC,
    dstp: *mut *mut SiftKeyExclC,
    ea: *const SiftScopeCubeAccC,
    em: *const SiftScopeMonthTableC,
    ed: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `*dstp` if null.
    let dst = unsafe {
        if (*dstp).is_null() {
            let p = palloc(size_of::<SiftKeyExclC>(), true).cast::<SiftKeyExclC>();
            let st = scube_init_inner(&mut (*p).all, shape, err);
            if !st.is_ok() {
                pfree(p);
                return st;
            }
            sift_smonth_init(&mut (*p).months);
            sift_sday_init(&mut (*p).days);
            *dstp = p;
        }
        &mut *(*dstp)
    };
    // SAFETY: merges all/months/days into `*dstp`.
    crate::try_status!(unsafe { sift_rs_f2a_scube_merge(&mut dst.all, ea, ptr::null(), err) });
    // SAFETY: merges months.
    crate::try_status!(unsafe {
        sift_rs_f2a_smonth_merge(&mut dst.months, shape, em, ptr::null(), err)
    });
    // SAFETY: merges days.
    unsafe { sift_rs_f2a_sday_merge(&mut dst.days, shape, ed, ptr::null(), err) }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn decode_node_block(
    spec_shape: SiftScopeShapeC,
    spec_flags: u32,
    meta: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    blk: *const c_char,
    blk_len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: *mut *mut SiftKeyExclC,
    c_shape: SiftScopeShapeC,
    c_all: *mut SiftScopeCubeAccC,
    c_months: *mut SiftScopeMonthTableC,
    c_days: *mut SiftScopeDayTableC,
    c_excl: *mut *mut SiftKeyExclC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let bsec = SiftScopeSectionC {
            p: blk,
            len: u64::from(blk_len),
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        let base = if (nd.flags & SIFT_L1_REL_OFF) != 0 {
            0
        } else {
            nd.ref_off
        };
        let cbase = if (nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
            0
        } else {
            base
        };
        let read_blk_cube = |off: u32,
                             len: u32,
                             rel_base: u32,
                             msg: &str|
         -> Result<SiftScopeCubeAccC, SiftStatus> {
            if !block_fits(rel_base, blk_len, off, len) {
                return Err(set_err(err, SiftStatus::ErrInvariant, msg));
            }
            let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut ok = false;
            crate::check_status(sift_rs_f2a_scube_read_ext(
                meta,
                ptr::from_ref(&bsec),
                u64::from(off - rel_base),
                len,
                need_all(),
                c.as_mut_ptr(),
                &mut ok,
                err,
            ))?;
            if !ok {
                return Err(set_err(err, SiftStatus::ErrInvariant, msg));
            }
            Ok(c.assume_init())
        };
        let mut c = match read_blk_cube(
            nd.all_cube_off,
            nd.all_cube_len,
            base,
            "scope join: a node whose cube does not read",
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut merge_st = SiftStatus::Ok;
        for dst in [all, c_all] {
            if merge_st.is_ok() && !dst.is_null() {
                merge_st = sift_rs_f2a_scube_merge(dst, &c, ptr::null(), err);
            }
        }
        sift_scube_free(&mut c);
        crate::try_status!(merge_st);

        if nd.nmonths > 0 && (!months.is_null() || !c_months.is_null()) {
            let csz = size_of::<SiftScopeMonthCellC>();
            let dir_bytes = u32::from(nd.nmonths) * (csz as u32);
            if !block_fits(base, blk_len, nd.month_dir_off, dir_bytes) {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join: level-1 month directory outside block",
                );
            }
            let dir = blk.add((nd.month_dir_off - base) as usize);
            for j in 0..usize::from(nd.nmonths) {
                let mut cell = SiftScopeMonthCellC::default();

                ptr::copy_nonoverlapping(
                    dir.add(j * csz).cast::<u8>(),
                    ptr::from_mut(&mut cell).cast::<u8>(),
                    csz,
                );

                let mut mc = match read_blk_cube(
                    cell.cube_off,
                    cell.cube_len,
                    cbase,
                    "scope join: a month cube of a node that does not read",
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                let mut mst = SiftStatus::Ok;
                for (dst, sh) in [(months, spec_shape), (c_months, c_shape)] {
                    if mst.is_ok() && !dst.is_null() {
                        mst = sift_rs_f2a_smonth_merge_cube(
                            dst,
                            sh,
                            cell.month_id,
                            &mc,
                            ptr::null(),
                            err,
                        );
                    }
                }
                sift_scube_free(&mut mc);
                crate::try_status!(mst);
            }
        }

        let need_mo = (nd.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0
            && (!months.is_null() || !c_months.is_null());
        if nd.day_len > 0 && (!days.is_null() || !c_days.is_null() || need_mo) {
            if !block_fits(base, blk_len, nd.day_off, nd.day_len) {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join: level-1 day block outside block",
                );
            }
            let dbytes = blk.add((nd.day_off - base) as usize);
            let direct_dst = if !need_mo && days.is_null() != c_days.is_null() {
                if !days.is_null() { days } else { c_days }
            } else {
                ptr::null_mut()
            };
            if !direct_dst.is_null() {
                let mut dok = false;
                crate::try_status!(sift_rs_f2a_l1_days_read(
                    dbytes, nd.day_len, direct_dst, &mut dok, err
                ));
                if !dok {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope join: damaged L1 day block",
                    );
                }
            } else {
                let mut td = MaybeUninit::<SiftScopeDayTableC>::zeroed();
                sift_sday_init(td.as_mut_ptr());
                let mut dok = false;
                let mut st =
                    sift_rs_f2a_l1_days_read(dbytes, nd.day_len, td.as_mut_ptr(), &mut dok, err);
                if st.is_ok() && !dok {
                    st = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope join: damaged L1 day block",
                    );
                }
                if st.is_ok() && need_mo && !months.is_null() {
                    st = sift_rs_f2a_smonth_from_days(months, spec_shape, td.as_ptr(), err);
                }
                if st.is_ok() && !days.is_null() {
                    st = sift_rs_f2a_sday_merge(days, spec_shape, td.as_ptr(), ptr::null(), err);
                }
                let st2 = if st.is_ok() {
                    merge_and_free_days(
                        td.as_mut_ptr(),
                        c_shape,
                        if need_mo { c_months } else { ptr::null_mut() },
                        c_days,
                        err,
                    )
                } else {
                    sift_sday_free(td.as_mut_ptr());
                    st
                };
                crate::try_status!(st2);
            }
        }

        if (spec_flags & SIFT_SMETA_DUAL_EXCL) != 0
            && nd.excl_len > 0
            && (!excl.is_null() || !c_excl.is_null())
        {
            if !block_fits(base, blk_len, nd.excl_off, nd.excl_len) {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join: damaged L1 excl block",
                );
            }
            let mut ea = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut em = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
            let mut ed = MaybeUninit::<SiftScopeDayTableC>::zeroed();
            let mut eok = false;
            let mut st = sift_rs_f2a_l1_excl_read(
                blk.add((nd.excl_off - base) as usize),
                nd.excl_len,
                ea.as_mut_ptr(),
                em.as_mut_ptr(),
                ed.as_mut_ptr(),
                &mut eok,
                err,
            );
            if st.is_ok() && !eok {
                st = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope join: damaged L1 excl block",
                );
            }
            if st.is_ok() && !excl.is_null() {
                st = merge_excl_into(spec_shape, excl, ea.as_ptr(), em.as_ptr(), ed.as_ptr(), err);
            }
            if st.is_ok() && !c_excl.is_null() {
                st = merge_excl_into(c_shape, c_excl, ea.as_ptr(), em.as_ptr(), ed.as_ptr(), err);
            }
            if eok {
                sift_scube_free(ea.as_mut_ptr());
                sift_smonth_free(em.as_mut_ptr());
                sift_sday_free(ed.as_mut_ptr());
            }
            crate::try_status!(st);
        }
        SiftStatus::Ok
    }
}

unsafe fn join_ring(
    src: &[SiftJoinSrcC],
    ring: u32,
    depth: u32,
    h: &mut SiftTopKHeapC,
    partial_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cap = SIFT_SCOPE_TOPK_CAP * src.len().max(1);
        let mut cand = Vec::with_capacity(cap);
        let mut cand_excl = Vec::with_capacity(cap);
        let mut limit = SiftScopeNewestC::default();
        let mut limited = false;
        let mut none_valid = false;
        h.depth = depth;

        for s in src {
            if s.root.is_null() {
                continue;
            }
            let mut slot = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut k = 0u32;
            crate::try_status!(sift_rs_f2a_scope_topk_get_ring(
                s.meta,
                s.root,
                ring,
                slot.as_mut_ptr(),
                &mut k,
                err
            ));
            let ord = if s.root_ord != u32::MAX {
                s.root_ord
            } else {
                let mut o = 0u32;
                crate::try_status!(sift_rs_f2a_scope_root_ordinal(s.meta, s.root, &mut o, err));
                o
            };
            let mut excl = 0u64;
            crate::try_status!(sift_rs_f2a_scope_ring_excl_mask_ord(
                s.meta, ord, ring, &mut excl, err
            ));
            let is_partial = k == SIFT_SCOPE_TOPK_CAP as u32
                || (sift_scope_ring_present(s.meta, s.root, ring)
                    && sift_scope_ring_partial(s.root, ring));
            if is_partial {
                if k > 0 {
                    let mut last = slot[(k - 1) as usize];
                    last.gidx = sift_f2a_src_map_gidx(
                        s.part_gidx_map.cast::<u32>(),
                        s.npart_gidx_map,
                        s.gidx_shift,
                        last.gidx,
                    );
                    if !limited || newest_cmp(&last, &limit) == core::cmp::Ordering::Greater {
                        limit = last;
                    }
                } else {
                    none_valid = true;
                }
                limited = true;
            }
            let drops = if s.ndrop > 0 && !s.drop.is_null() {
                core::slice::from_raw_parts(s.drop, s.ndrop as usize)
            } else {
                &[]
            };
            let takens = if s.ntaken > 0 && !s.taken.is_null() {
                core::slice::from_raw_parts(s.taken, s.ntaken as usize)
            } else {
                &[]
            };
            for (i, &e) in slot.iter().enumerate().take(k as usize) {
                if drops.binary_search(&e.gidx).is_ok() {
                    continue;
                }
                let row_key = (u64::from(e.gidx) << 16) | u64::from(e.row_ord);
                if takens.binary_search(&row_key).is_ok() {
                    continue;
                }
                let mut ce = e;
                ce.gidx = sift_f2a_src_map_gidx(
                    s.part_gidx_map.cast::<u32>(),
                    s.npart_gidx_map,
                    s.gidx_shift,
                    ce.gidx,
                );
                cand.push(ce);
                cand_excl.push(((excl >> i) & 1) != 0);
            }
        }
        if !none_valid {
            for (i, c) in cand.iter().enumerate() {
                if !limited || newest_cmp(c, &limit) != core::cmp::Ordering::Less {
                    sift_topk_offer_excl(h, c.time, c.gidx, c.row_ord, cand_excl[i]);
                }
            }
        }
        *partial_out = limited && h.n < SIFT_SCOPE_TOPK_CAP as u32;
        SiftStatus::Ok
    }
}

pub(super) unsafe fn join_rings(
    src: &[SiftJoinSrcC],
    nrings: u32,
    depth: *const u32,
    wide: bool,
    rec: &mut SiftKeyRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut h = [SiftTopKHeapC {
            n: 0,
            cap: 0,
            depth: 0,
            dropped: false,
            invalid: false,
            excl_bits: 0,
            e: ptr::null_mut(),
            order: ptr::null(),
        }; SIFT_SCOPE_TOPK_RINGS_CAP];
        let mut partial = 0u32;
        let mut any = false;
        let mut status = SiftStatus::Ok;
        for r in 0..nrings {
            let d = if !depth.is_null() {
                *depth.add(r as usize)
            } else {
                0
            };
            let mut part = false;
            status = join_ring(src, r, d, &mut h[r as usize], &mut part, err);
            if !status.is_ok() {
                break;
            }
            if part {
                partial |= 1u32 << r;
            }
            if h[r as usize].n > 0 || part {
                any = true;
            }
        }
        if status.is_ok() && any {
            let data = palloc(256, false).cast::<c_char>();
            let mut slot = StringInfoDataC {
                data,
                len: 0,
                maxlen: 256,
                cursor: 0,
            };
            status = sift_rs_f2a_rings_write(
                h.as_ptr(),
                nrings,
                partial,
                wide,
                ptr::from_mut(&mut slot).cast::<c_void>(),
                &mut rec.root,
                err,
            );
            if status.is_ok() {
                if !rec.excl.is_null() {
                    sift_rings_excl_masks(
                        h.as_ptr(),
                        nrings,
                        (*rec.excl).ring_excl_mask.as_mut_ptr(),
                    );
                }
                rec.topk = slot.data;
                rec.topk_wide = wide;
            } else {
                pfree(slot.data);
            }
        }
        for hr in h.iter_mut().take(nrings as usize) {
            sift_topk_release(hr);
        }
        status
    }
}

unsafe fn map_months(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    map: &[u32],
    acc: &mut SiftMonthMapAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if r.is_null() {
            return SiftStatus::Ok;
        }
        let mut ngrans = 0u32;
        let st = sift_rs_f2a_scope_monthmap_ngranules(m, r, &mut ngrans, err);
        if !st.is_ok() || ngrans == 0 {
            return st;
        }
        let mut nb = 0u32;
        let st = sift_rs_f2a_scope_monthmap_nmonths(m, r, &mut nb, err);
        if !st.is_ok() || nb == 0 {
            return st;
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); nb as usize];
        let mut ords = vec![0u32; map.len().max(1)];
        let mut got_nb = 0u32;
        crate::try_status!(sift_rs_f2a_scope_monthmap_buckets(
            m,
            r,
            bk.as_mut_ptr(),
            nb,
            &mut got_nb,
            err
        ));
        for b in bk.iter().take(got_nb as usize) {
            let mut ng = 0u32;
            crate::try_status!(sift_rs_f2a_scope_monthmap_bucket_granules(
                m,
                r,
                b,
                ords.as_mut_ptr(),
                map.len() as u32,
                &mut ng,
                err,
            ));
            for &o in ords.iter().take(ng as usize) {
                if (o as usize) < map.len() && map[o as usize] != NO_ORD {
                    crate::try_status!(sift_rs_f2a_mmap_add(acc, b.month_id, map[o as usize], err));
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn join_monthmap(
    src: &[SiftJoinSrcC],
    ns: &[NodeSrc],
    nl2_months: u32,
    rec: &mut SiftKeyRecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut maps: Vec<Vec<u32>> = Vec::with_capacity(src.len());
        let mut bases: Vec<Vec<u32>> = Vec::with_capacity(src.len());
        for s in src {
            if s.root.is_null() {
                maps.push(Vec::new());
                bases.push(Vec::new());
                continue;
            }
            let rr = &*s.root;
            let mut base = Vec::with_capacity(rr.l1_count as usize);
            let mut at = 0u32;
            for i in 0..rr.l1_count {
                base.push(at);
                let mut nd = SiftScopeL1NodeC::default();
                crate::try_status!(sift_f2a_scope_node_at(
                    s.meta,
                    rr.l1_first + i,
                    &mut nd,
                    err
                ));
                at += u32::from(nd.nrefs);
            }
            maps.push(vec![NO_ORD; at as usize]);
            bases.push(base);
        }

        let mut total = 0u32;
        for node_s in ns {
            let si = node_s.origin as usize;
            let ni = node_s.idx as usize;
            let from = bases[si][ni] as usize;
            let has_dirty = !src[si].dirty_refs.is_null() && { *src[si].dirty_refs.add(ni) != 0 };
            if has_dirty {
                let rr = &*src[si].root;
                let mut old_nd = SiftScopeL1NodeC::default();
                crate::try_status!(sift_f2a_scope_node_at(
                    src[si].meta,
                    rr.l1_first + (ni as u32),
                    &mut old_nd,
                    err
                ));
                let mask = *src[si].dirty_refs.add(ni);
                for q in 0..(old_nd.nrefs as usize) {
                    if (mask & (1u64 << q)) == 0 {
                        maps[si][from + q] = total;
                        total += 1;
                    }
                }
            } else {
                for q in 0..(node_s.nd.nrefs as usize) {
                    maps[si][from + q] = total + (q as u32);
                }
                total += u32::from(node_s.nd.nrefs);
            }
        }

        let mut acc = MaybeUninit::<SiftMonthMapAccC>::zeroed();
        let acc = acc.assume_init_mut();
        let mut status = SiftStatus::Ok;
        for (si, s) in src.iter().enumerate() {
            if !s.root.is_null() {
                status = map_months(s.meta, s.root, &maps[si], acc, err);
                if !status.is_ok() {
                    break;
                }
            }
        }
        if status.is_ok() && acc.n > 0 && (total > 1 || acc.n > nl2_months) {
            for i in 0..(acc.n as usize) {
                let ent = &*acc.e.add(i);
                if ent.n > 1 {
                    core::slice::from_raw_parts_mut(ent.ord, ent.n as usize).sort_unstable();
                }
            }
            let data = palloc(256, false).cast::<c_char>();
            let mut mm = StringInfoDataC {
                data,
                len: 0,
                maxlen: 256,
                cursor: 0,
            };
            status = sift_rs_f2a_mmap_write(
                acc,
                total,
                ptr::null(),
                ptr::from_mut(&mut mm).cast::<c_void>(),
                err,
            );
            if status.is_ok() {
                rec.monthmap = mm.data;
                rec.root.monthmap_len = mm.len as u32;
                rec.root.flags |= SIFT_L2_HAS_MONTHMAP;
            } else {
                pfree(mm.data);
            }
        }
        sift_mmap_free(acc);
        status
    }
}
