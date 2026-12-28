use crate::bm25_kern::SiftAttrCodes;
use crate::eval_abi::{CSiftFilterSB, CSiftPlan, CSiftTidBridgeSB};
use crate::host::{check_interrupts, pg_mcxt_delete};
use crate::kernels::sift_kern;
use crate::liveness::seg_page_mask_live_rs;
use crate::rank::terms::{
    LeafAccumArgs, STAT_BMW_KID_SKIPS, STAT_BRIDGE_DOCMAP_SKIPS, kids_mask, kids_skip, leaf_accum,
    term_block_tf, term_has, term_locate_bound, term_mask, zero_rows,
};
use crate::rank_abi::{
    BlockMask, RankDeadkeysTightenArgs, RankSeg, RankWork, Ranker, SIFT_ATTR_TABLE,
    rank_bridge_block_mask, rank_bridge_intersect_pages, rank_deadkeys_clear,
    rank_deadkeys_tighten, rank_hitspill_end, rank_seek_eq_cand, rank_stat_inc, sum_margin,
};
use crate::seg_abi::{
    CSiftAttrBlock, CSiftAttrTest, CSiftDocChunk, SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_IN,
    SIFT_AT_ISNULL, SIFT_AT_LE, SIFT_AT_LT, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_ATTR_RAW,
    SIFT_BLK_PAGES, SIFT_KERN_PAD, seg_sr_release,
};
use crate::segment::{
    seg_block_field_dl_rs, sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr,
    sift_rs_r3_seg_block_dl, sift_rs_r3_seg_nfields, sift_seg_attr_page_mask,
};
use crate::status::status_ok;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
fn attr_code(ab: &CSiftAttrBlock, v: i64) -> u64 {
    if v < ab.base {
        return 0;
    }
    let d = (v as u64).wrapping_sub(ab.base as u64);
    if d >= (1u64 << 62) { 1u64 << 62 } else { d + 1 }
}
fn attr_codes(at: &CSiftAttrTest, ab: &CSiftAttrBlock, wk: &mut RankWork) -> Option<SiftAttrCodes> {
    let top = ab.unk - 1;
    let v = attr_code(ab, at.v);
    let none = ab.unk + 1;
    let mut c = SiftAttrCodes {
        lo1: 1,
        hi1: top,
        lo2: none,
        hi2: none,
        unk: ab.unk,
        table: ptr::null(),
    };
    match at.op {
        SIFT_AT_EQ => {
            c.lo1 = v;
            c.hi1 = v;
        }
        SIFT_AT_LT => c.hi1 = v.saturating_sub(1),
        SIFT_AT_LE => c.hi1 = v,
        SIFT_AT_GT => c.lo1 = v + 1,
        SIFT_AT_GE => c.lo1 = v.max(1),
        SIFT_AT_NE => {
            c.hi1 = v.saturating_sub(1);
            c.lo2 = v + 1;
            c.hi2 = top;
        }
        SIFT_AT_ISNULL => {
            c.lo1 = 0;
            c.hi1 = 0;
        }
        SIFT_AT_IN | SIFT_AT_NOT_IN => {
            if at.op == SIFT_AT_NOT_IN && at.nset == 0 {
                c.lo1 = none;
                c.hi1 = none;
            } else {
                if ab.unk > SIFT_ATTR_TABLE as u64 {
                    return None;
                }
                let at_ptr: *const CSiftAttrTest = at;
                if wk.attab_test != at_ptr || wk.attab_base != ab.base || wk.attab_unk != ab.unk {
                    let is_in = at.op == SIFT_AT_IN;
                    let fill_len = (ab.unk as usize) + 1 + SIFT_KERN_PAD;
                    wk.attab[..fill_len].fill(u8::from(!is_in));
                    wk.attab[0] = 0;
                    wk.attab[ab.unk as usize] = 1;
                    unsafe {
                        for &sv in opt_slice(at.set, at.nset as usize) {
                            if sv >= ab.base {
                                let code = attr_code(ab, sv);
                                if code <= top {
                                    wk.attab[code as usize] = u8::from(is_in);
                                }
                            }
                        }
                    }
                    wk.attab_test = at_ptr;
                    wk.attab_base = ab.base;
                    wk.attab_unk = ab.unk;
                }
                c.table = wk.attab.as_ptr();
                return Some(c);
            }
        }
        _ => c.hi1 = ab.unk,
    }
    for (lo, hi) in [(&mut c.lo1, &mut c.hi1), (&mut c.lo2, &mut c.hi2)] {
        *hi = (*hi).min(ab.unk);
        if at.op != SIFT_AT_ISNULL {
            *lo = (*lo).max(1);
        }
        if *lo > *hi {
            *lo = none;
            *hi = none;
        }
    }
    Some(c)
}
fn res_pages(res: &BlockMask) -> u32 {
    let mut want = 0u32;
    for (pg, row) in res.iter().enumerate() {
        if row.iter().any(|&w| w != 0) {
            want |= 1u32 << pg;
        }
    }
    want
}
unsafe fn tighten_dirty_block(
    p: &CSiftPlan,
    rs: &mut RankSeg,
    dc: &CSiftDocChunk,
    b: usize,
    wk: &mut RankWork,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let seg = *p.seg.add(rs.s);
        let leaves = opt_slice(p.leaves, p.nleaves as usize);
        for (l, &first) in leaves.iter().zip(&rs.first) {
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(rs.s) as usize;
            for t in &mut rs.term[first..first + nt] {
                if !t.act
                    || !term_has(t, b)
                    || t.post_off == u64::MAX
                    || t.bb.is_null()
                    || t.eff_bb[b] == 0
                {
                    continue;
                }
                if !term_mask(&*t.g, b, &mut wk.tm) {
                    continue;
                }
                let mut need_tf = false;
                let (post_off, eff_b) = (t.post_off, t.eff_bb[b]);
                let mut new_b = eff_b;
                let call_tighten = |tf_ptr: *const u8,
                                    need_out: *mut bool,
                                    out_b: &mut u8,
                                    wk: &mut RankWork|
                 -> Result<(), SiftStatus> {
                    let st = rank_deadkeys_tighten(RankDeadkeysTightenArgs {
                        seg,
                        dc,
                        b: b as i32,
                        post_off,
                        k1: p.bm.k1,
                        bf: p.bm.b,
                        field: c_int::from(l.field),
                        cur_bound: eff_b,
                        tm: &wk.tm,
                        tmc: &raw mut wk.tmc,
                        tf: tf_ptr,
                        zero: wk.zero.as_ptr(),
                        need_tf: need_out,
                        out_bound: out_b,
                        err,
                    });
                    if st != SiftStatus::Ok {
                        Err(st)
                    } else {
                        Ok(())
                    }
                };
                call_tighten(ptr::null(), &raw mut need_tf, &mut new_b, wk)?;
                if need_tf {
                    let tf_ptr = term_block_tf(t, b, &mut wk.blk_tf, err)?;
                    call_tighten(tf_ptr, ptr::null_mut(), &mut new_b, wk)?;
                    t.eff_bb[b] = new_b;
                    rs.has_live_bounds = true;
                } else if new_b != eff_b {
                    t.eff_bb[b] = new_b;
                    rs.has_live_bounds = true;
                }
            }
        }
    }
    Ok(())
}
fn build_leaf_order_rest(r: &mut Ranker, nl: usize) -> usize {
    let mut n = 0usize;
    for i in 0..nl {
        if r.leafub[i] > 0.0 {
            r.ord[n] = i as i32;
            n += 1;
        }
    }
    let ub_slice = &r.leafub;
    sift_host::sort::sort_by(&mut r.ord[..n], &mut |&a, &b_l| {
        let ua = ub_slice[a as usize];
        let ubv = ub_slice[b_l as usize];
        if ua != ubv {
            if ua > ubv {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        } else {
            a.cmp(&b_l)
        }
    });
    let mut sum = 0.0f64;
    for k in (0..n).rev() {
        r.rest[k] = sum;
        sum += f64::from(r.leafub[r.ord[k] as usize]);
    }
    n
}
struct ScoreMaskAndSelectArgs<'a0, 'a1, 'a2> {
    p: &'a0 CSiftPlan,
    rs: &'a1 mut RankSeg,
    nl: usize,
    b: usize,
    theta: f32,
    use_cand: bool,
    wk: &'a2 mut RankWork,
    err: *mut SiftErrBuf,
}
unsafe fn score_mask_and_select(
    ScoreMaskAndSelectArgs {
        p,
        rs,
        nl,
        b,
        theta,
        use_cand,
        wk,
        err,
    }: ScoreMaskAndSelectArgs<'_, '_, '_>,
) -> Result<c_int, SiftStatus> {
    unsafe {
        let kern = &*sift_kern.load(AtomOrd::Acquire);
        let mask_ptr: *const [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES] = if use_cand {
            &raw const wk.cand
        } else {
            &raw const wk.res
        };
        zero_rows(&mut wk.scores, &*mask_ptr);
        for i in 0..nl {
            if (*p.leaves.add(i)).scoring {
                if (i & 63) == 0 {
                    check_interrupts(err)?;
                }
                let sc_p = wk.scores.as_mut_ptr();
                leaf_accum(LeafAccumArgs {
                    p,
                    rs,
                    leaf: i,
                    b,
                    cand_in: mask_ptr,
                    dst: sc_p,
                    wk,
                    err,
                })?;
            }
        }
        Ok((kern.select_gt)(
            wk.slot.as_mut_ptr(),
            wk.vals.as_mut_ptr(),
            wk.scores.as_ptr(),
            (*mask_ptr)[0].as_ptr(),
            SIFT_BLK_PAGES as i32,
            theta,
        ))
    }
}
pub(crate) struct ScoreBlockRsArgs<'a0, 'a1> {
    pub(crate) r: &'a0 mut Ranker,
    pub(crate) s: usize,
    pub(crate) g: *const SiftGrp,
    pub(crate) fs: *const CSiftFilterSB,
    pub(crate) bsb: *const CSiftTidBridgeSB,
    pub(crate) dc: &'a1 CSiftDocChunk,
    pub(crate) b: usize,
    pub(crate) theta: f32,
    pub(crate) live: u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn score_block_rs(
    ScoreBlockRsArgs {
        r,
        s,
        g,
        fs,
        bsb,
        dc,
        b,
        theta,
        live,
        err,
    }: ScoreBlockRsArgs<'_, '_>,
) -> Result<c_int, SiftStatus> {
    unsafe {
        check_interrupts(err)?;
        let p = &*r.plan;
        let seg = *p.seg.add(s);
        let nl = p.nleaves as usize;
        let n = build_leaf_order_rest(r, nl);
        let rs = &mut r.seg[s];
        let wk = &mut *r.wk;
        if g.is_null() {
            kids_skip(rs, theta, n, &r.ord, &r.rest, &r.leafub, true);
            kids_mask(rs, b, live, wk);
        } else if !term_mask(&*g, b, &mut wk.res) {
            wk.res = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
        }
        for pg in 0..SIFT_BLK_PAGES {
            if ((live >> pg) & 1) == 0 {
                wk.res[pg] = [0; SIFT_OFFMASK_WORDS];
            }
        }
        let dead_hit = rank_deadkeys_clear(seg, dc.sb, b as i32, &mut wk.res);
        if !fs.is_null() {
            sift_pg_core::sys::root::filter::sift_filter_block(
                p.filter.cast(),
                fs.cast(),
                b as i32,
                (&raw mut wk.flt).cast(),
            );
            let mut any = 0u64;
            for pg in 0..SIFT_BLK_PAGES {
                for k in 0..SIFT_OFFMASK_WORDS {
                    wk.res[pg][k] &= wk.flt[pg][k];
                    any |= wk.res[pg][k];
                }
            }
            if any == 0 {
                return Ok(0);
            }
        }
        if !bsb.is_null() {
            let bpages = rank_bridge_block_mask(p.bridge, bsb, b as i32, &raw mut wk.flt);
            let mut any = 0u64;
            for pg in 0..SIFT_BLK_PAGES {
                if ((bpages >> pg) & 1) != 0 {
                    for k in 0..SIFT_OFFMASK_WORDS {
                        wk.res[pg][k] &= wk.flt[pg][k];
                        any |= wk.res[pg][k];
                    }
                } else {
                    wk.res[pg] = [0; SIFT_OFFMASK_WORDS];
                }
            }
            if any == 0 {
                return Ok(0);
            }
        }
        if p.nattrs > 0 {
            let mut ncols = 0;
            status_ok(sift_rs_r3_seg_attr_ncols(seg, &raw mut ncols, err))?;
            let mut want_a = res_pages(&wk.res);
            let kern = &*sift_kern.load(AtomOrd::Acquire);
            for t in 0..(p.nattrs as usize) {
                if want_a == 0 || ncols == 0 {
                    break;
                }
                let at = &*p.attrs.add(t);
                if at.col >= ncols {
                    continue;
                }
                let mut ab = <CSiftAttrBlock as FromZeros>::new_zeroed();
                status_ok(sift_rs_r3_seg_block_attr(
                    seg,
                    dc,
                    b as i32,
                    want_a,
                    at.col,
                    &raw mut ab,
                    err,
                ))?;
                if ab.norows {
                    continue;
                }
                let codes_opt = if ab.width != c_int::from(SIFT_ATTR_RAW) {
                    attr_codes(at, &ab, wk)
                } else {
                    None
                };
                for pg in 0..SIFT_BLK_PAGES {
                    if ab.row[pg].is_null() {
                        continue;
                    }
                    if let Some(ref c) = codes_opt {
                        (kern.attr_mask)(
                            wk.res[pg].as_mut_ptr(),
                            ab.row[pg],
                            ab.width,
                            ab.nslots[pg],
                            c,
                        );
                    } else {
                        sift_seg_attr_page_mask(
                            &raw const ab,
                            pg as i32,
                            at,
                            wk.res[pg].as_mut_ptr(),
                            ptr::null_mut(),
                        );
                    }
                }
                want_a = res_pages(&wk.res);
            }
            if want_a == 0 {
                return Ok(0);
            }
        }
        let want = res_pages(&wk.res);
        if want == 0 {
            if dc.dirty || dead_hit {
                tighten_dirty_block(p, rs, dc, b, wk, err)?;
            }
            return Ok(0);
        }
        status_ok(sift_rs_r3_seg_block_dl(
            seg,
            dc,
            b as i32,
            want,
            wk.dl.as_mut_ptr(),
            err,
        ))?;
        let mut any = false;
        for pg in 0..SIFT_BLK_PAGES {
            if wk.dl[pg].is_null() {
                wk.dl[pg] = wk.zero.as_ptr();
            }
            let mut cand_pg = ((want >> pg) & 1) != 0;
            if dc.dirty && cand_pg {
                cand_pg = seg_page_mask_live_rs(
                    &mut *seg,
                    dc,
                    b * SIFT_BLK_PAGES + pg,
                    wk.res[pg].as_mut_ptr(),
                    err,
                )? != 0;
            }
            any |= cand_pg;
        }
        if !any {
            if dc.dirty || dead_hit {
                tighten_dirty_block(p, rs, dc, b, wk, err)?;
            }
            return Ok(0);
        }
        let kern = &*sift_kern.load(AtomOrd::Acquire);
        (kern.knorm)(
            wk.knorm.as_mut_ptr(),
            wk.dl.as_ptr(),
            wk.res[0].as_ptr(),
            SIFT_BLK_PAGES as i32,
            &raw const p.bm,
        );
        if p.fmask != 0 {
            let mut seg_nf = 0;
            status_ok(sift_rs_r3_seg_nfields(seg, &raw mut seg_nf, err))?;
            let kept = seg_nf > 0;
            for f in 0..(p.nfields as usize) {
                if ((p.fmask >> f) & 1) == 0 {
                    continue;
                }
                if !kept {
                    wk.lknorm[f] = wk.knorm.as_ptr();
                    continue;
                }
                let mut rows = [ptr::null::<u16>(); SIFT_BLK_PAGES];
                seg_block_field_dl_rs(&mut *seg, dc, b, want, f, rows.as_mut_ptr(), err)?;
                for rp in &mut rows {
                    if rp.is_null() {
                        *rp = wk.zero.as_ptr();
                    }
                }
                if let Some(fk_arr) = wk.fknorm[f].as_mut() {
                    let fk = fk_arr.0.as_mut_ptr();
                    (kern.knorm)(
                        fk,
                        rows.as_ptr(),
                        wk.res[0].as_ptr(),
                        SIFT_BLK_PAGES as i32,
                        &raw const p.bmf[f],
                    );
                    wk.lknorm[f] = fk;
                }
            }
        }
        let nsel = if n > 1 && theta > f32::NEG_INFINITY {
            let margin = sum_margin(n as i32, theta);
            zero_rows(&mut wk.part, &wk.res);
            let mut survived = true;
            for k in 0..(n - 1) {
                if (k & 63) == 0 {
                    check_interrupts(err)?;
                }
                let res_ptr = &raw const wk.res;
                let part_ptr = wk.part.as_mut_ptr();
                leaf_accum(LeafAccumArgs {
                    p,
                    rs,
                    leaf: r.ord[k] as usize,
                    b,
                    cand_in: res_ptr,
                    dst: part_ptr,
                    wk,
                    err,
                })?;
                let thr = (f64::from(theta) - r.rest[k] - f64::from(margin)) as f32;
                if (kern.prune_gt)(
                    wk.res[0].as_mut_ptr(),
                    wk.part.as_ptr(),
                    SIFT_BLK_PAGES as i32,
                    thr,
                ) == 0
                {
                    survived = false;
                    break;
                }
            }
            if !survived {
                0
            } else {
                let res_ptr = &raw const wk.res;
                let part_ptr = wk.part.as_mut_ptr();
                leaf_accum(LeafAccumArgs {
                    p,
                    rs,
                    leaf: r.ord[n - 1] as usize,
                    b,
                    cand_in: res_ptr,
                    dst: part_ptr,
                    wk,
                    err,
                })?;
                let is_canon = (1..n).all(|k| r.ord[k] >= r.ord[k - 1]);
                if is_canon {
                    (kern.select_gt)(
                        wk.slot.as_mut_ptr(),
                        wk.vals.as_mut_ptr(),
                        wk.part.as_ptr(),
                        wk.res[0].as_ptr(),
                        SIFT_BLK_PAGES as i32,
                        theta,
                    )
                } else {
                    let ncand = (kern.select_gt)(
                        wk.slot.as_mut_ptr(),
                        wk.vals.as_mut_ptr(),
                        wk.part.as_ptr(),
                        wk.res[0].as_ptr(),
                        SIFT_BLK_PAGES as i32,
                        theta - margin,
                    );
                    if ncand == 0 {
                        0
                    } else {
                        wk.cand = [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
                        let cand_flat = wk.cand[0].as_mut_ptr();
                        for j in 0..(ncand as usize) {
                            let sl = usize::from(wk.slot[j]);
                            *cand_flat.add(sl / 64) |= 1u64 << (sl % 64);
                        }
                        score_mask_and_select(ScoreMaskAndSelectArgs {
                            p,
                            rs,
                            nl,
                            b,
                            theta,
                            use_cand: true,
                            wk,
                            err,
                        })?
                    }
                }
            }
        } else {
            score_mask_and_select(ScoreMaskAndSelectArgs {
                p,
                rs,
                nl,
                b,
                theta,
                use_cand: false,
                wk,
                err,
            })?
        };
        if dc.dirty || dead_hit {
            tighten_dirty_block(p, rs, dc, b, wk, err)?;
        }
        Ok(nsel)
    }
}
pub(crate) struct RankSeekUnitPagesRsArgs<'a0, 'a1, 'a2> {
    pub(crate) r: &'a0 mut Ranker,
    pub(crate) s: usize,
    pub(crate) gid: u32,
    pub(crate) blk_mask: u32,
    pub(crate) theta: f32,
    pub(crate) fs: *const CSiftFilterSB,
    pub(crate) bsb: *const CSiftTidBridgeSB,
    pub(crate) gp: &'a1 mut *const SiftGrp,
    pub(crate) pages: &'a2 mut [u64; 4],
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn rank_seek_unit_pages_rs(
    RankSeekUnitPagesRsArgs {
        r,
        s,
        gid,
        blk_mask,
        theta,
        fs,
        bsb,
        gp,
        pages,
        err,
    }: RankSeekUnitPagesRsArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let p = &*r.plan;
        let seg = *p.seg.add(s);
        let mut cand = [0u64; 4];
        let cmask: *const u64 = if !fs.is_null() && !bsb.is_null() {
            if !rank_bridge_intersect_pages(bsb, (*fs).pages.as_ptr(), cand.as_mut_ptr()) {
                rank_stat_inc(STAT_BRIDGE_DOCMAP_SKIPS, 1);
                *gp = ptr::null();
                return Ok(false);
            }
            cand.as_ptr()
        } else if !fs.is_null() {
            (*fs).pages.as_ptr()
        } else if !bsb.is_null() {
            (*bsb).page_mask.as_ptr()
        } else {
            ptr::null()
        };
        let rs = &mut r.seg[s];
        let mut have;
        if !rs.ug.is_empty() {
            *gp = ptr::null();
            *pages = [0; 4];
            let mut nk = 0;
            let kid_ptr = crate::bitmap_api::sift_cur_or_kids(rs.root.cast(), &raw mut nk)
                .cast::<*mut core::ffi::c_void>();
            let (nl, mut all_kid) = (p.nleaves as usize, true);
            let mut leaf_has = vec![false; nl];
            for (i, has) in leaf_has.iter_mut().enumerate() {
                r.leafub[i] = 0.0;
                let l = &*p.leaves.add(i);
                if !l.scoring {
                    continue;
                }
                if !rs.leaf_kid[i] {
                    all_kid = false;
                }
                let nt = *l.nterms.add(s) as usize;
                let first = rs.first[i];
                for j in 0..nt {
                    let t = &mut rs.term[first + j];
                    if !t.live {
                        continue;
                    }
                    if !t.located {
                        term_locate_bound(seg, rs.has_live_bounds, t, gid, err)?;
                    }
                    if t.bb.is_null() {
                        continue;
                    }
                    let mut m = blk_mask;
                    while m != 0 {
                        let b = m.trailing_zeros() as usize;
                        if t.eff_bb[b] > 0 {
                            *has = true;
                            let v = t.ubw * f32::from(t.eff_bb[b]);
                            if v > r.leafub[i] {
                                r.leafub[i] = v;
                            }
                        }
                        m &= m - 1;
                    }
                }
            }
            let n = build_leaf_order_rest(r, nl);
            let rs = &mut r.seg[s];
            kids_skip(
                rs,
                if all_kid { theta } else { f32::NEG_INFINITY },
                n,
                &r.ord,
                &r.rest,
                &r.leafub,
                false,
            );
            for i in 0..(nk as usize) {
                let leaf = rs.kidleaf[i];
                if leaf >= 0 && (!leaf_has[leaf as usize] || rs.kidskip[i]) {
                    rs.ug[i] = ptr::null();
                    rank_stat_inc(STAT_BMW_KID_SKIPS, 1);
                    continue;
                }
                let mut ug_i = ptr::null();
                status_ok(rank_seek_eq_cand(
                    (*kid_ptr.add(i)).cast(),
                    gid,
                    cmask,
                    &raw mut ug_i,
                    err,
                ))?;
                rs.ug[i] = ug_i;
                if !ug_i.is_null() {
                    for (w, pw) in pages.iter_mut().enumerate() {
                        *pw |= (*ug_i).pages[w];
                    }
                }
            }
            have = (pages[0] | pages[1] | pages[2] | pages[3]) != 0;
        } else {
            let mut g = ptr::null();
            status_ok(rank_seek_eq_cand(
                rs.root.cast(),
                gid,
                cmask,
                &raw mut g,
                err,
            ))?;
            *gp = g;
            have = !g.is_null();
            if have {
                *pages = (*g).pages;
            }
        }
        if have && !cmask.is_null() {
            let mut any = 0u64;
            for (w, pw) in pages.iter_mut().enumerate() {
                *pw &= *cmask.add(w);
                any |= *pw;
            }
            have = any != 0;
        }
        if !have && !bsb.is_null() {
            rank_stat_inc(STAT_BRIDGE_DOCMAP_SKIPS, 1);
        }
        Ok(have)
    }
}
/* ---- Direct C-ABI lifecycle/setter exports ---- */
pub unsafe fn sift_rs_r3_rank_drop(r: *mut Ranker) {
    unsafe {
        if !r.is_null() {
            let mut boxed = Box::from_raw(r);
            if !boxed.spill.is_null() {
                rank_hitspill_end(boxed.spill);
                boxed.spill = ptr::null_mut();
            }
        }
    }
}
pub unsafe fn sift_rs_r3_rank_end(r: *mut Ranker) {
    if r.is_null() {
        return;
    }
    unsafe {
        let rk = &mut *r;
        rk.hot.clear();
        if !rk.spill.is_null() {
            rank_hitspill_end(rk.spill);
            rk.spill = ptr::null_mut();
            rk.spill_ready = false;
        }
        let p = &*rk.plan;
        for s in 0..(p.nsegs as usize) {
            seg_sr_release(&raw mut (*(*p.seg.add(s))).sr);
        }
        if !rk.tmpcx.is_null() {
            pg_mcxt_delete(rk.tmpcx);
            rk.tmpcx = ptr::null_mut();
        }
        sift_rs_r3_rank_drop(r);
    }
}
pub fn sift_rs_r3_rank_ties(r: &mut Ranker) {
    r.ties = true;
}
pub fn sift_rs_r3_rank_tied(r: &Ranker) -> bool {
    r.ties
}
pub unsafe fn sift_rs_r3_rank_group_floor(r: &mut Ranker, cell: *mut f32) {
    r.group_floor = cell;
}
