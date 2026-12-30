use super::*;
use crate::scan::source::seg_nsb;
use sift_abi::col::SIFT_COLS_INT;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_col_gorder_str(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    key: i64,
    err: &mut SiftErrBuf,
) -> Result<(u32, *const c_char), SiftStatus> {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, v) = gorder_src(src, i);
        if let Some(cur) = sv.seg(j as usize) {
            let (mut len, mut out) = (0u32, ptr::null());
            try_res(
                cseg_gorder_str_try(
                    cur.seg,
                    gorder_slot(src, j, col),
                    key as u32,
                    &mut len,
                    &mut out,
                ),
                err,
            )?;
            return Ok((len, out));
        }
        let g = gorder_mem(src, j, v);
        Ok((*(*g).len.add(key as usize), *(*g).str_arr.add(key as usize)))
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_strrank(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    s: *const c_char,
    len: u32,
    after: bool,
    err: &mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, v) = gorder_src(src, i);
        if let Some(cur) = sv.seg(j as usize) {
            let mut out = 0u32;
            try_res(
                cseg_gorder_strrank_try(cur.seg, gorder_slot(src, j, col), s, len, after, &mut out),
                err,
            )?;
            return Ok(out);
        }
        let g = gorder_mem(src, j, v);
        if (*g).plen > 0 {
            let n = (len.min((*g).plen)) as usize;
            let a = crate::guard::opt_slice(s as *const u8, n);
            let b = crate::guard::opt_slice((*g).pre as *const u8, n);
            match a.cmp(b) {
                Ordering::Less => return Ok(0),
                Ordering::Greater => return Ok((*g).nvals),
                Ordering::Equal => {}
            }
        }
        if len < (*g).plen {
            return Ok(0);
        }
        let pk = if (*g).bytes {
            let tail = crate::guard::opt_slice(
                (s as *const u8).add((*g).plen as usize),
                (len - (*g).plen) as usize,
            );
            gord_prefix(tail)
        } else {
            0
        };
        if pk < (*g).kmin {
            return Ok(0);
        }
        let d = ((pk as u64).wrapping_sub((*g).kmin as u64)) >> (*g).shift;
        if (*g).nb == 0 || d >= (*g).nb as u64 {
            return Ok((*g).nvals);
        }
        gmem_sort(&mut *g, d as u32, err)?;
        let lo = *(*g).bstart.add(d as usize) as usize;
        let hi = *(*g).bstart.add(d as usize + 1) as usize;
        Ok(
            sift_host::sort::try_partition_point_usize_err(lo, hi, |mid| {
                let mut cmp = 0;
                check_status(cgord_str_order_try(
                    *(*g).str_arr.add(mid),
                    *(*g).len.add(mid),
                    s,
                    len,
                    (*g).collid,
                    &mut cmp,
                    err,
                ))?;
                Ok(if after { cmp <= 0 } else { cmp < 0 })
            })? as u32,
        )
    }
}
pub unsafe fn sift_col_gorder_cuts(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    _col: c_int,
    cuts: &mut SiftCGOrdCutsC,
) -> bool {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, _) = gorder_src(src, i);
        let Some(c) = sv.seg(j as usize) else {
            return false;
        };
        if !c.gends {
            return false;
        }
        *cuts = c.gcuts;
        true
    }
}
pub unsafe fn sift_col_gorder_compact(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
) -> bool {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, _) = gorder_src(src, i);
        sv.seg(j as usize)
            .is_some_and(|c| cseg_gorder_compact(c.seg, gorder_slot(src, j, col)))
    }
}
pub unsafe fn sift_rs_col_gorder_info(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, v) = gorder_src(src, i);
        if let Some(c) = sv.seg(j as usize) {
            if c.gfree {
                *entries = 0;
                *values = 0;
                *out = true;
                return SiftStatus::Ok;
            }
            let slot = gorder_slot(src, j, col);
            if c.gends {
                let (mut head, mut vtotal) = (0u32, 0u32);
                return sift_pg_base::guard::run_ffi(err, || {
                    cseg_gorder_ends_try(c.seg, slot, entries, values, &mut head, &mut vtotal, out)
                });
            }
            return sift_pg_base::guard::run_ffi(err, || {
                cseg_gorder_info_try(c.seg, slot, entries, values, out)
            });
        }
        let g = gorder_mem(src, j, v);
        *entries = (*g).n;
        *values = (*g).nvals;
        *out = true;
        SiftStatus::Ok
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_range(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    vs: *mut u32,
    ve: *mut u32,
    ns: *mut u32,
    ne: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = crate::abi::F1SourceView::from_ref(&*src);
        let (j, v) = gorder_src(src, i);
        if let Some(c) = sv.seg(j as usize) {
            if c.gends {
                *vs = c.gwin[0];
                *ve = c.gwin[1];
                *ns = c.gwin[2];
                *ne = c.gwin[3];
                return SiftStatus::Ok;
            }
            let gval = (*src).gpin_vals[v as usize];
            return sift_pg_base::guard::run_ffi(err, || {
                cseg_gorder_range_try(c.seg, gorder_slot(src, j, col), gval, vs, ve, ns, ne)
            });
        }
        let g = gorder_mem(src, j, v);
        *vs = 0;
        *ve = (*g).nvals;
        *ns = (*g).nvals;
        *ne = (*g).n;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_col_gorder_groups(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    ngroups: *mut u32,
) -> bool {
    unsafe {
        let (j, _) = gorder_src(src, i);
        if (*src).galeaf1 == 0 || j >= (*src).nseg {
            return false;
        }
        let seg = (*(*src).seg.add(j as usize)).seg;
        *ngroups = cseg_gorder_ngroups(seg, gorder_slot(src, j, col));
        true
    }
}
pub unsafe fn sift_rs_col_gorder_group_at(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    gi: u32,
    err: &mut SiftErrBuf,
) -> Result<(i64, u32, u32, u32, u32), SiftStatus> {
    unsafe {
        let (j, _) = gorder_src(src, i);
        let seg = (*(*src).seg.add(j as usize)).seg;
        let (mut group, mut vs, mut ve, mut ns, mut ne) = (0i64, 0u32, 0u32, 0u32, 0u32);
        try_res(
            cseg_gorder_group_at_try(
                seg,
                gorder_slot(src, j, col),
                gi,
                &mut group,
                &mut vs,
                &mut ve,
                &mut ns,
                &mut ne,
            ),
            err,
        )?;
        Ok((group, vs, ve, ns, ne))
    }
}
#[inline]
unsafe fn gorder_seg_slot(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
) -> Result<(*mut sift_pg_col::host::types::SiftColSegmentC, c_int), *mut ColGOrdMemC> {
    unsafe {
        let (j, v) = gorder_src(src, i);
        if j < (*src).nseg {
            let seg = (*(*src).seg.add(j as usize)).seg;
            Ok((seg, gorder_slot(src, j, col)))
        } else {
            Err(gorder_mem(src, j, v))
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_seek(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    vs: u32,
    ve: u32,
    key: i64,
    after: bool,
    keep: *mut c_void,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = match gorder_seg_slot(src, i, col) {
            Ok((seg, slot)) => {
                return sift_pg_base::guard::run_ffi(err, || {
                    cseg_gorder_seek_try(seg, slot, vs, ve, key, after, keep, out)
                });
            }
            Err(g) => g,
        };
        if !(*g).ent.is_null() {
            let pos = ((key as u64).min((*g).nvals as u64)) as u32;
            *out = pos.min(ve).max(vs);
            return SiftStatus::Ok;
        }
        if !(*g).raw.is_null() {
            match gmem_rank(g, key, after, err) {
                Ok(r) => {
                    *out = r.min(ve).max(vs);
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let keys =
            crate::guard::opt_slice((*g).key.add(vs as usize), ve.saturating_sub(vs) as usize);
        *out = vs + keys.partition_point(|&mk| if after { mk <= key } else { mk < key }) as u32;
        SiftStatus::Ok
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_before(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    vs: u32,
    ve: u32,
    v: i64,
    desc: bool,
    clo: &mut u32,
    chi: &mut u32,
    memo: *mut c_void,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = match gorder_seg_slot(src, i, col) {
            Ok((seg, slot)) => {
                return sift_pg_base::guard::run_ffi(err, || {
                    cseg_gorder_before_try(seg, slot, vs, ve, v, desc, clo, chi, memo, out)
                });
            }
            Err(g) => g,
        };
        let lo = if !(*g).raw.is_null() {
            match gmem_rank(g, v, desc, err) {
                Ok(r) => r.min(ve).max(vs),
                Err(st) => return st,
            }
        } else {
            let keys =
                crate::guard::opt_slice((*g).key.add(vs as usize), ve.saturating_sub(vs) as usize);
            vs + keys.partition_point(|&mk| if desc { mk <= v } else { mk < v }) as u32
        };
        *chi = if desc { ve - lo } else { lo - vs };
        *clo = 0;
        *out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_col_gorder_head(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    col: c_int,
    p: u32,
    w: u32,
    buf: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (j, v) = gorder_src(src, i);
        let stored = j < (*src).nseg;
        let b = buf as *mut u8;
        ptr::write(b.add(GORDBUF_OFF_STORED) as *mut bool, stored);
        if stored {
            let seg = (*(*src).seg.add(j as usize)).seg;
            return sift_pg_base::guard::run_ffi(err, || {
                cseg_gorder_fill_try(seg, gorder_slot(src, j, col), p, w, buf.cast())
            });
        }
        let g = gorder_mem(src, j, v);
        let at = (p / SIFT_CGORD_ROWS) * SIFT_CGORD_ROWS;
        let rows = ((*g).n - at).min(SIFT_CGORD_ROWS);
        let cm = rows.min(w.max(p - at + 1));
        if let Err(st) = gmem_sort_range(g, at, (at + cm).min((*g).nvals), err) {
            return st;
        }
        ptr::write_unaligned(b.add(GORDBUF_OFF_AT).cast::<u32>(), at);
        ptr::write_unaligned(b.add(GORDBUF_OFF_ROWS).cast::<u32>(), rows);
        ptr::write_unaligned(b.add(GORDBUF_OFF_CM).cast::<u32>(), cm);
        ptr::write(b.add(GORDBUF_OFF_COMPACT) as *mut bool, false);
        ptr::write_unaligned(b.add(GORDBUF_OFF_KFROM).cast::<u32>(), 0u32);
        ptr::write_unaligned(b.add(GORDBUF_OFF_KN).cast::<u32>(), cm);
        ptr::write_unaligned(b.add(GORDBUF_OFF_AFROM).cast::<u32>(), 0u32);
        ptr::write_unaligned(b.add(GORDBUF_OFF_AN).cast::<u32>(), cm);
        let dst_key = b.add(GORDBUF_OFF_KEY) as *mut i64;
        let dst_addr = b.add(GORDBUF_OFF_ADDR) as *mut u64;
        sift_pg_base::guard::copy_opt((*g).key.add(at as usize), dst_key, cm as usize);
        sift_pg_base::guard::copy_opt((*g).tid.add(at as usize), dst_addr, cm as usize);
        SiftStatus::Ok
    }
}
unsafe fn gorder_clean_impl(
    src: *mut crate::abi::src::SiftColSourceC,
    c: *mut ColCursorC,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let seg = (*c).seg;
        let nsb = seg_nsb(&*seg);
        if cseg_keyed(seg_entry(seg)) || nsb == 0 || !segments_current_impl(src, err)? {
            return Ok(false);
        }
        jitter();
        let nw = col_nwords(nsb);
        let mut dp = ptr::null_mut();
        check_status(palloc_try(nw.max(1) * size_of::<u64>(), &mut dp, err))?;
        let dirty = dp as *mut u64;
        let dirty_res = cseg_dirty_units_try(seg, dirty);
        let mut clean = true;
        if dirty_res.is_ok() {
            for w in 0..nw {
                if *dirty.add(w) != 0 {
                    clean = false;
                }
            }
        }
        let _ = pfree_try(dp, err);
        try_res(dirty_res, err)?;
        let mut nblocks = 0u32;
        check_status(sift_cpg_rel_nblocks((*src).heap, &mut nblocks, err))?;
        let vis = &raw const (*src).visibility;
        let mut av = [0u64; SIFT_PAGEMASK_WORDS];
        let sp = sb_pages() as u64;
        for u in 0..nsb {
            if !clean {
                break;
            }
            let sb = cseg_unit_sb(seg, u);
            let first = sb as u64 * sp;
            if first >= nblocks as u64 {
                return Ok(false);
            }
            let pages = sp.min(nblocks as u64 - first);
            check_status(vis_sb_mask_try(vis, sb, av.as_mut_ptr(), err))?;
            for p in (0..pages).step_by(64) {
                let rem = pages - p;
                let need = if rem >= 64 {
                    u64::MAX
                } else {
                    (1u64 << rem) - 1
                };
                if (av[(p / 64) as usize] & need) != need {
                    clean = false;
                }
            }
        }
        Ok(clean)
    }
}
pub unsafe fn sift_rs_col_gorder_clean(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if i >= (*src).nseg || ((*src).flags & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let c = (*src).seg.add(i as usize);
        if (*c).gclean == 0 {
            match gorder_clean_impl(src, c, err) {
                Ok(v) => (*c).gclean = if v { 1 } else { 2 },
                Err(st) => return st,
            }
        }
        *out = (*c).gclean == 1;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_col_gorder_exact(
    src: *mut crate::abi::src::SiftColSourceC,
    i: c_int,
    tid: u64,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<c_int, SiftStatus> {
            if i >= (*src).nseg || ((*src).flags & COLO_TABLE) != 0 {
                return Ok(-2);
            }
            let c = (*src).seg.add(i as usize);
            if (*c).gclean == 0 {
                (*c).gclean = if gorder_clean_impl(src, c, err)? {
                    1
                } else {
                    2
                };
            }
            if (*c).gclean == 1 {
                return Ok(1);
            }
            let seg = (*c).seg;
            let nsb = seg_nsb(&*seg);
            let keyed = cseg_keyed(seg_entry(seg));
            let blk = (tid >> 16) as u32;
            let sb = blk / sb_pages();
            let u = if !keyed {
                let mut guess = if nsb > 0 {
                    sb.wrapping_sub(cseg_unit_sb(seg, 0))
                } else {
                    0
                };
                if guess >= nsb || cseg_unit_sb(seg, guess) != sb {
                    guess = crate::seg::core::sift_cseg_unit_of_sb(seg, sb);
                }
                if guess >= nsb {
                    return Ok(-2);
                }
                guess
            } else {
                0
            };
            if (*c).gexact.is_null() {
                let gxcx = gexact_cx_impl(src, err)?;
                let mut xp = ptr::null_mut();
                check_status(alloc_zero_in_try(
                    gxcx,
                    (if keyed { 1 } else { nsb as usize }) * size_of::<GExactC>(),
                    &mut xp,
                    err,
                ))?;
                (*c).gexact = xp as *mut GExactC;
            }
            let x = (*c).gexact.add(u as usize);
            if (*x).state == 0 {
                let mut room = 0u32;
                let mut ok = true;
                (*x).state = 2;
                if !keyed {
                    let vis = &raw const (*src).visibility;
                    check_status(vis_sb_mask_try(vis, sb, (*x).av.as_mut_ptr(), err))?;
                }
                if segments_current_impl(src, err)? {
                    jitter();
                    let gxcx = gexact_cx_impl(src, err)?;
                    if !keyed {
                        try_res(
                            cseg_unit_dead_try(
                                seg,
                                u,
                                gxcx,
                                &mut (*x).dead,
                                &mut (*x).ndead,
                                &mut room,
                                &mut ok,
                            ),
                            err,
                        )?;
                    } else if !cseg_dead_fits(seg) {
                        ok = false;
                    } else {
                        let nw = col_nwords(nsb);
                        let mut dp = ptr::null_mut();
                        check_status(palloc_try(nw.max(1) * size_of::<u64>(), &mut dp, err))?;
                        let dirty = dp as *mut u64;
                        let body = (|| -> Result<(), SiftStatus> {
                            try_res(cseg_dirty_units_try(seg, dirty), err)?;
                            for k in 0..nsb {
                                if !ok {
                                    break;
                                }
                                if bit_test(dirty, k) {
                                    try_res(
                                        cseg_unit_dead_try(
                                            seg,
                                            k,
                                            gxcx,
                                            &mut (*x).dead,
                                            &mut (*x).ndead,
                                            &mut room,
                                            &mut ok,
                                        ),
                                        err,
                                    )?;
                                }
                            }
                            Ok(())
                        })();
                        let _ = pfree_try(dp, err);
                        body?;
                        if (*x).ndead > 1 {
                            crate::guard::opt_slice_mut((*x).dead, (*x).ndead as usize)
                                .sort_unstable();
                        }
                    }
                    if ok {
                        (*x).state = 1;
                    }
                }
            }
            if (*x).state != 1 {
                return Ok(-2);
            }
            if (*x).ndead > 0
                && crate::guard::opt_slice((*x).dead, (*x).ndead as usize)
                    .binary_search(&tid)
                    .is_ok()
            {
                return Ok(-1);
            }
            let mut av = [0u64; SIFT_PAGEMASK_WORDS];
            let pg = if keyed {
                if !vis_has_heap(&*src) {
                    return Ok(-2);
                }
                col_blocks_allvisible_impl(src, seg, &blk, 1, av.as_mut_ptr(), err)?;
                0u32
            } else {
                av = (*x).av;
                let p = blk - sb * sb_pages();
                if ((av[(p / 64) as usize] >> (p % 64)) & 1) == 0
                    && col_hf_page_clear_impl(src, seg, blk, err)?
                {
                    return Ok(1);
                }
                p
            };
            Ok(if ((av[(pg / 64) as usize] >> (pg % 64)) & 1) != 0 {
                1
            } else {
                0
            })
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
struct ValPair {
    seg: c_int,
    tid: u64,
    at: u32,
}
#[allow(clippy::too_many_arguments)]
unsafe fn unit_values(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    col: c_int,
    keys: *const u64,
    m: u32,
    val: *mut i64,
    st_arr: *mut u8,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (*(*seg_schema(seg)).cols.add(col as usize)).store != SIFT_COLS_INT {
            return Ok(false);
        }
        let mut v = <SiftCUnitViewC as FromZeros>::new_zeroed();
        let mut ok_view = false;
        try_res(cseg_unit_view_try(seg, u, &mut v, &mut ok_view), err)?;
        if !ok_view || v.keyed {
            return Ok(false);
        }
        let mut rp = ptr::null_mut();
        check_status(palloc_try(
            m.max(1) as usize * size_of::<u32>(),
            &mut rp,
            err,
        ))?;
        let rows = rp as *mut u32;
        let body = (|| -> Result<bool, SiftStatus> {
            let sb = ((*keys >> 16) as u32) / sb_pages();
            let found = crate::core::unit_read::sift_cunit_find_rows(
                &v,
                sb,
                sift_pg_base::guard::opt_slice(keys, m as usize),
                m,
                sift_pg_base::guard::opt_slice_mut(rows, m as usize),
            );
            if found != m {
                return Ok(false);
            }
            super::super::ggroups_gfree::fill_unit_chunk_if_present(seg, u, &v, col, err)?;
            let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
            let mut has = false;
            check_status(crate::core::unit_read::sift_rs_cunit_chunk(
                &v, col, &mut c, &mut has, err,
            ))?;
            if !has {
                sift_pg_base::zero::fill_bytes(st_arr, 2, m as usize);
            } else {
                if c.n != v.nrows {
                    return Ok(false);
                }
                check_status(cchunk_decode_try(&c, rows, m, val, err))?;
                for (k, &r) in sift_pg_base::guard::opt_slice(rows, m as usize)
                    .iter()
                    .enumerate()
                {
                    *st_arr.add(k) = if !c.ovf.is_null() && bit_test(c.ovf, r) {
                        0
                    } else if !c.nulls.is_null() && bit_test(c.nulls, r) {
                        2
                    } else {
                        1
                    };
                }
            }
            Ok(true)
        })();
        let _ = pfree_try(rp, err);
        body
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_gorder_values(
    src: *mut crate::abi::src::SiftColSourceC,
    col: c_int,
    seg_arr: *const c_int,
    tid: *const u64,
    n: u32,
    val: *mut i64,
    st_arr: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::zero::zero_slice(st_arr, n as usize);
        let n1 = (n as usize).max(1);
        let mut pr_p = ptr::null_mut();
        let mut uv_p = ptr::null_mut();
        let mut us_p = ptr::null_mut();
        let mut kp = ptr::null_mut();
        let body = (|| -> Result<(), SiftStatus> {
            check_status(palloc_try(n1 * size_of::<ValPair>(), &mut pr_p, err))?;
            check_status(palloc_try(
                (n as usize + SIFT_COL_PAD / 8) * size_of::<i64>(),
                &mut uv_p,
                err,
            ))?;
            check_status(palloc_try(n1, &mut us_p, err))?;
            check_status(palloc_try(n1 * size_of::<u64>(), &mut kp, err))?;
            let pr = pr_p as *mut ValPair;
            let uv = uv_p as *mut i64;
            let us = us_p as *mut u8;
            let keys = kp as *mut u64;
            for k in 0..n as usize {
                *pr.add(k) = ValPair {
                    seg: *seg_arr.add(k),
                    tid: *tid.add(k),
                    at: k as u32,
                };
            }
            sift_host::sort::sort_unstable(crate::guard::opt_slice_mut(pr, n as usize));
            let nseg: c_int = (*src).nseg;
            let segs: *mut ColCursorC = (*src).seg;
            let is_table = ((*src).flags & COLO_TABLE) != 0;
            let mut a = 0usize;
            loop {
                if a >= n as usize {
                    break;
                }
                let pa = *pr.add(a);
                let sb = ((pa.tid >> 16) as u32) / sb_pages();
                let (j, _) = gorder_src(src, pa.seg);
                let mut b = a;
                for idx in a..n as usize {
                    let pb = *pr.add(idx);
                    if pb.seg != pa.seg || ((pb.tid >> 16) as u32) / sb_pages() != sb {
                        break;
                    }
                    *keys.add(idx - a) = pb.tid;
                    b = idx + 1;
                }
                if j < nseg && !is_table {
                    let seg = (*segs.add(j as usize)).seg;
                    if !cseg_keyed(seg_entry(seg)) {
                        let u = crate::seg::core::sift_cseg_unit_of_sb(seg, sb);
                        if u < seg_nsb(&*seg)
                            && unit_values(seg, u, col, keys, (b - a) as u32, uv, us, err)?
                        {
                            for k in a..b {
                                let at = (*pr.add(k)).at as usize;
                                *val.add(at) = *uv.add(k - a);
                                *st_arr.add(at) = *us.add(k - a);
                            }
                        }
                    }
                }
                a = b;
            }
            Ok(())
        })();
        if !pr_p.is_null() {
            let _ = pfree_try(pr_p, err);
        }
        if !uv_p.is_null() {
            let _ = pfree_try(uv_p, err);
        }
        if !us_p.is_null() {
            let _ = pfree_try(us_p, err);
        }
        if !kp.is_null() {
            let _ = pfree_try(kp, err);
        }
        match body {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
