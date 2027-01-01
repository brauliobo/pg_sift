use crate::bm25_kern::SiftAttrCodes;
use crate::caches_api::{deadkeys_live_block, deadkeys_tighten_bound, sift_deadkeys_clear};
use crate::eval_abi::{CSiftFilterSB, CSiftPlan, CSiftTidBridgeSB};
use crate::host::ContextBox;
use crate::host::{check_interrupts_err, pg_mcxt_delete};
use crate::kernels::sift_kern;
use crate::liveness::seg_page_mask_live_rs;
use crate::rank::terms::{
    STAT_BMW_KID_SKIPS, STAT_BRIDGE_DOCMAP_SKIPS, ScorePass, kids_mask, kids_skip, leaf_accum, term_block_tf,
    term_group, term_locate_bound, term_mask, zero_rows,
};
use crate::rank_abi::{
    BlockMask, RankSeg, RankWork, Ranker, SIFT_ATTR_TABLE, rank_bridge_block_mask, rank_bridge_intersect_pages,
    rank_hitspill_end, rank_seek_eq_cand, rank_stat_inc, sum_margin,
};
use crate::seg_abi::{
    CSiftAttrBlock, CSiftAttrTest, CSiftDocChunk, SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_IN, SIFT_AT_ISNULL,
    SIFT_AT_LE, SIFT_AT_LT, SIFT_AT_NE, SIFT_AT_NOT_IN, SIFT_ATTR_RAW, SIFT_BLK_PAGES, SIFT_KERN_PAD, seg_sr_release,
};
use crate::seg_abi::{OffsetMask, PageMask};
use crate::segment::{
    attr_ncols, block_attr, seg_block_dl_rs, seg_block_field_dl_rs, seg_nfields_rs, sift_seg_attr_page_mask,
};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering as AtomOrd;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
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
    let mut c = SiftAttrCodes { lo1: 1, hi1: top, lo2: none, hi2: none, unk: ab.unk, table: ptr::null() };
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
                        for &sv in opt_slice(at.set, at.nset.max(0) as usize) {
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
    p: &mut CSiftPlan,
    rs: &mut RankSeg,
    dc: &CSiftDocChunk,
    b: usize,
    wk: &mut RankWork,
) -> Result<(), SiftError> {
    unsafe {
        let seg = p.segments.get_mut(rs.s);
        let leaves = opt_slice(p.leaves, p.nleaves.max(0) as usize);
        for (l, &first) in leaves.iter().zip(&rs.first) {
            if !l.scoring {
                continue;
            }
            let nt = *l.nterms.add(rs.s) as usize;
            for t in &mut rs.term[first..first + nt] {
                if !t.act || t.post_off == u64::MAX || !t.present || t.eff_bb[b] == 0 {
                    continue;
                }
                let Some(g) = term_group(t, b).copied() else { continue };
                if !term_mask(&g, b, &mut wk.tm) {
                    continue;
                }
                let Some(pages) = deadkeys_live_block(seg, dc, b, &wk.tm, &mut wk.tmc)? else { continue };
                let (post_off, bound) = (t.post_off, t.eff_bb[b]);
                let tf = if pages == 0 { None } else { term_block_tf(t, &g, b, &mut wk.blk_tf)? };
                t.eff_bb[b] = deadkeys_tighten_bound(
                    seg, dc, b as i32, post_off, &p.bm, l.field, bound, &wk.tm, &wk.tmc, pages, tf, &wk.zero,
                )?;
                rs.has_live_bounds = true;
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
            if ua > ubv { core::cmp::Ordering::Less } else { core::cmp::Ordering::Greater }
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
#[allow(clippy::too_many_arguments)]
unsafe fn score_mask_and_select(
    p: &CSiftPlan,
    rs: &mut RankSeg,
    nl: usize,
    b: usize,
    theta: f32,
    use_cand: bool,
    wk: &mut RankWork,
) -> Result<c_int, SiftError> {
    unsafe {
        let kern = &*sift_kern.load(AtomOrd::Acquire);
        zero_rows(&mut wk.scores, if use_cand { &wk.cand } else { &wk.res });
        for i in 0..nl {
            if (*p.leaves.add(i)).scoring {
                if (i & 63) == 0 {
                    check_interrupts_err()?;
                }
                let pass = if use_cand { ScorePass::Candidates } else { ScorePass::Survivors };
                leaf_accum(p, rs, i, b, pass, wk)?;
            }
        }
        Ok((kern.select_gt)(
            wk.slot.as_mut_ptr(),
            wk.vals.as_mut_ptr(),
            wk.scores.as_ptr(),
            if use_cand { &wk.cand } else { &wk.res }.as_flattened().as_ptr(),
            SIFT_BLK_PAGES as i32,
            theta,
        ))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn score_block_rs(
    r: &mut Ranker,
    s: usize,
    g: Option<&SiftGrp>,
    fs: Option<&CSiftFilterSB>,
    bsb: Option<&CSiftTidBridgeSB>,
    dc: &CSiftDocChunk,
    b: usize,
    theta: f32,
    live: u32,
) -> Result<c_int, SiftError> {
    unsafe {
        check_interrupts_err()?;
        let p = &mut *r.plan;
        let seg = p.segments.get_mut(s);
        let nl = p.nleaves as usize;
        let n = build_leaf_order_rest(r, nl);
        let rs = &mut r.seg[s];
        let wk = &mut *r.wk;
        if let Some(g) = g {
            if !term_mask(g, b, &mut wk.res) {
                wk.res = [OffsetMask::default(); SIFT_BLK_PAGES];
            }
        } else {
            kids_skip(rs, theta, n, &r.ord, &r.rest, &r.leafub, true);
            kids_mask(rs, b, live, wk);
        }
        for pg in 0..SIFT_BLK_PAGES {
            if ((live >> pg) & 1) == 0 {
                wk.res[pg] = OffsetMask::default();
            }
        }
        let dead_hit = sift_deadkeys_clear(seg, dc.sb, b as i32, &mut wk.res);
        if let Some(fs) = fs {
            sift_pg_core::sys::root::filter::sift_filter_block(
                p.filter.cast(),
                ptr::from_ref(fs).cast(),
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
        if let Some(bsb) = bsb {
            let bpages = rank_bridge_block_mask(&*p.bridge, bsb, b as i32, &mut wk.flt);
            let mut any = 0u64;
            for pg in 0..SIFT_BLK_PAGES {
                if ((bpages >> pg) & 1) != 0 {
                    for k in 0..SIFT_OFFMASK_WORDS {
                        wk.res[pg][k] &= wk.flt[pg][k];
                        any |= wk.res[pg][k];
                    }
                } else {
                    wk.res[pg] = OffsetMask::default();
                }
            }
            if any == 0 {
                return Ok(0);
            }
        }
        if p.nattrs > 0 {
            let ncols = attr_ncols(seg)?;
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
                block_attr(seg, dc, b as i32, want_a, at.col, &mut ab)?;
                if ab.norows {
                    continue;
                }
                let codes_opt = if ab.width != c_int::from(SIFT_ATTR_RAW) { attr_codes(at, &ab, wk) } else { None };
                for pg in 0..SIFT_BLK_PAGES {
                    if ab.row[pg].is_null() {
                        continue;
                    }
                    if let Some(ref c) = codes_opt {
                        (kern.attr_mask)(wk.res[pg].as_mut_ptr(), ab.row[pg], ab.width, ab.nslots[pg], c);
                    } else {
                        sift_seg_attr_page_mask(&raw const ab, pg as i32, at, wk.res[pg].as_mut_ptr(), ptr::null_mut());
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
                tighten_dirty_block(p, rs, dc, b, wk)?;
            }
            return Ok(0);
        }
        seg_block_dl_rs(seg, dc, b, want, wk.dl.as_mut_ptr())?;
        let mut any = false;
        for pg in 0..SIFT_BLK_PAGES {
            if wk.dl[pg].is_null() {
                wk.dl[pg] = wk.zero.as_ptr();
            }
            let mut cand_pg = ((want >> pg) & 1) != 0;
            if dc.dirty && cand_pg {
                cand_pg = seg_page_mask_live_rs(seg, dc, b * SIFT_BLK_PAGES + pg, &mut wk.res[pg])? != 0;
            }
            any |= cand_pg;
        }
        if !any {
            if dc.dirty || dead_hit {
                tighten_dirty_block(p, rs, dc, b, wk)?;
            }
            return Ok(0);
        }
        let kern = &*sift_kern.load(AtomOrd::Acquire);
        (kern.knorm)(wk.knorm.as_mut_ptr(), wk.dl.as_ptr(), wk.res[0].as_ptr(), SIFT_BLK_PAGES as i32, &raw const p.bm);
        if p.fmask != 0 {
            let seg_nf = seg_nfields_rs(seg)?;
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
                seg_block_field_dl_rs(seg, dc, b, want, f, rows.as_mut_ptr())?;
                for rp in &mut rows {
                    if rp.is_null() {
                        *rp = wk.zero.as_ptr();
                    }
                }
                if let Some(fk_arr) = wk.fknorm[f].as_mut() {
                    let fk = fk_arr.0.as_mut_ptr();
                    (kern.knorm)(fk, rows.as_ptr(), wk.res[0].as_ptr(), SIFT_BLK_PAGES as i32, &raw const p.bmf[f]);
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
                    check_interrupts_err()?;
                }
                leaf_accum(p, rs, r.ord[k] as usize, b, ScorePass::Partial, wk)?;
                let thr = (f64::from(theta) - r.rest[k] - f64::from(margin)) as f32;
                if (kern.prune_gt)(wk.res[0].as_mut_ptr(), wk.part.as_ptr(), SIFT_BLK_PAGES as i32, thr) == 0 {
                    survived = false;
                    break;
                }
            }
            if !survived {
                0
            } else {
                leaf_accum(p, rs, r.ord[n - 1] as usize, b, ScorePass::Partial, wk)?;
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
                        wk.cand = [OffsetMask::default(); SIFT_BLK_PAGES];
                        let cand_flat = wk.cand[0].as_mut_ptr();
                        for j in 0..(ncand as usize) {
                            let sl = usize::from(wk.slot[j]);
                            *cand_flat.add(sl / 64) |= 1u64 << (sl % 64);
                        }
                        score_mask_and_select(p, rs, nl, b, theta, true, wk)?
                    }
                }
            }
        } else {
            score_mask_and_select(p, rs, nl, b, theta, false, wk)?
        };
        if dc.dirty || dead_hit {
            tighten_dirty_block(p, rs, dc, b, wk)?;
        }
        Ok(nsel)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rank_seek_unit_pages_rs(
    r: &mut Ranker,
    s: usize,
    gid: u32,
    blk_mask: u32,
    theta: f32,
    fs: Option<&CSiftFilterSB>,
    bsb: Option<&CSiftTidBridgeSB>,
    gp: &mut Option<SiftGrp>,
    pages: &mut PageMask,
) -> bool {
    unsafe {
        let p = &mut *r.plan;
        let seg = p.segments.get_mut(s);
        let mut cand = PageMask::default();
        let cmask = match (fs, bsb) {
            (Some(filter), Some(bridge)) => {
                if !rank_bridge_intersect_pages(bridge, &filter.pages, &mut cand) {
                    rank_stat_inc(STAT_BRIDGE_DOCMAP_SKIPS, 1);
                    *gp = None;
                    return false;
                }
                Some(&cand)
            }
            (Some(filter), None) => Some(&filter.pages),
            (None, Some(bridge)) => Some(&bridge.page_mask),
            (None, None) => None,
        };
        let rs = &mut r.seg[s];
        let link = rs.root;
        let Some(mut root) = link.get() else { return false };
        let mut have;
        if !rs.ug.is_empty() {
            *gp = None;
            pages.fill(0);
            let kids = crate::bitmap_api::sift_cur_or_kids(root.read());
            let (nl, mut all_kid) = (p.nleaves as usize, true);
            r.leaf_has.resize(nl, false);
            r.leaf_has.fill(false);
            for (i, has) in r.leaf_has.iter_mut().enumerate() {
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
                        term_locate_bound(seg, rs.has_live_bounds, t, gid);
                    }
                    if !t.present {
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
            kids_skip(rs, if all_kid { theta } else { f32::NEG_INFINITY }, n, &r.ord, &r.rest, &r.leafub, false);
            for (i, &kid) in kids.iter().enumerate() {
                let leaf = rs.kidleaf[i];
                if leaf >= 0 && (!r.leaf_has[leaf as usize] || rs.kidskip[i]) {
                    rs.ug[i] = None;
                    rank_stat_inc(STAT_BMW_KID_SKIPS, 1);
                    continue;
                }
                let group = rank_seek_eq_cand(&mut *kid.0.as_ptr(), gid, cmask);
                rs.ug[i] = group.copied();
                if let Some(group) = group {
                    for (pw, bits) in pages.iter_mut().zip(group.pages) {
                        *pw |= bits;
                    }
                }
            }
            have = pages.iter().any(|&word| word != 0);
        } else {
            let group = rank_seek_eq_cand(root.write(), gid, cmask);
            *gp = group.copied();
            have = group.is_some();
            if let Some(group) = group {
                pages.copy_from_slice(&group.pages[..crate::seg_abi::SIFT_PAGEMASK_WORDS]);
            }
        }
        if have && let Some(mask) = cmask {
            let mut any = 0u64;
            for (pw, &mask) in pages.iter_mut().zip(mask) {
                *pw &= mask;
                any |= *pw;
            }
            have = any != 0;
        }
        if !have && bsb.is_some() {
            rank_stat_inc(STAT_BRIDGE_DOCMAP_SKIPS, 1);
        }
        have
    }
}
/* ---- Direct C-ABI lifecycle/setter exports ---- */
impl Drop for Ranker {
    fn drop(&mut self) {
        if !self.spill.is_null() {
            // SAFETY: the ranker owns its spill and clears the pointer wherever it ends the spill earlier.
            unsafe { rank_hitspill_end(self.spill) };
        }
    }
}
/// Ends a search before its context does.
///
/// # Safety
/// `rank` came from `rank_begin` and has not ended yet.
pub(crate) unsafe fn rank_end(mut rank: ContextBox<Ranker>) {
    unsafe {
        let rk = &mut *rank;
        let p = &mut *rk.plan;
        for s in 0..p.segments.len() {
            seg_sr_release(&mut p.segments.get_mut(s).sr);
        }
        if !rk.tmpcx.is_null() {
            pg_mcxt_delete(rk.tmpcx);
            rk.tmpcx = ptr::null_mut();
        }
        rank.finish();
    }
}
