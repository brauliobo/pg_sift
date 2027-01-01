use super::bind::bind_stats;
use crate::consts::SIFT_WBUF_FORMAT_FIELDS;
use crate::eval_abi::{
    CEvalLeaf, CEvalNode, CPhraseCheck, CSiftPlan, CWbufHit, CWbufTermEnt, CWbufTfs, EN_ALL, EN_AND, EN_LEAF, EN_NOT,
    EN_OR, SIFT_TIDPROBE_NO, eval_dir_seg, eval_mtab_inc, eval_tidbridge_probe_tid,
};
use crate::host::{alloc_typed, check_interrupts_err, pg_alloc_res, pg_pfree};
use crate::planner_maintenance::wread::WbufReader;
use crate::seg_abi::SIFT_MAX_TERM_BYTES;
use crate::text_index::TextIndex;
use crate::views::{Bm25PlanView, EvalNodeView, QNodeView};
use core::mem::size_of;
use core::ops::Range;
use core::ptr;
use sift_bm25::wbuf_asm::WbufBloom;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
const SIFT_MAX_TF: u32 = 255;
fn eval_bool_children(node: EvalNodeView<'_>, is_and: bool, mut pred: impl FnMut(*const CEvalNode) -> bool) -> bool {
    for &ch in node.children {
        if is_and {
            if !pred(ch) {
                return false;
            }
        } else if pred(ch) {
            return true;
        }
    }
    is_and
}
/// # Safety
/// The leaves of `p` and the nodes under `node` are valid.
unsafe fn node_may_match(p: &CSiftPlan, node: &CEvalNode, bloom: WbufBloom<'_>) -> bool {
    // SAFETY: the caller's.
    unsafe {
        let pv = Bm25PlanView::from_ref(p);
        let nv = EvalNodeView::from_ref(node);
        match nv.kind() {
            EN_LEAF => {
                let l = &pv.leaves[nv.leaf()];
                !l.m.is_null() || l.gram || bloom.has(l.hash)
            }
            EN_NOT | EN_ALL => true,
            EN_AND => eval_bool_children(nv, true, |ch| (&*ch).kind == EN_NOT || node_may_match(p, &*ch, bloom)),
            EN_OR => eval_bool_children(nv, false, |ch| node_may_match(p, &*ch, bloom)),
            _ => false,
        }
    }
}
unsafe fn ensure_mtab_ent(
    lf: &mut CEvalLeaf,
    mcxt: Option<&sift_abi::HostMemCtx>,
    key: &[u8],
    slot: &mut *mut CWbufTermEnt,
) {
    unsafe {
        if slot.is_null() {
            let mut kbuf = [0u8; SIFT_MAX_TERM_BYTES + 1];
            kbuf[..key.len()].copy_from_slice(key);
            *slot = eval_mtab_inc(&raw mut lf.mtab, mcxt, kbuf.as_ptr(), 0, false);
        }
        (**slot).df += 1;
    }
}
/// Whether a page with this filter can hold a match, or a document that the scores count.
///
/// # Safety
/// The leaves and the nodes of `p` are valid.
unsafe fn page_wanted(p: &CSiftPlan, bloom: WbufBloom<'_>) -> bool {
    // SAFETY: the caller's.
    let (leaves, root) = unsafe { (Bm25PlanView::from_ref(p).leaves, &*p.root) };
    let scored = |l: &CEvalLeaf| l.scoring && (!l.m.is_null() || l.gram || bloom.has(l.hash));
    // SAFETY: the caller's.
    (p.scoring && leaves.iter().any(scored))
        || ((!p.scoring || p.complement) && unsafe { node_may_match(p, root, bloom) })
}
struct WbufTab {
    head: Vec<i32>,
    next: Vec<i32>,
    mask: u32,
    wild: Vec<usize>,
    gram: Vec<usize>,
    nexact: usize,
}
fn leaf_has_term(l: &CEvalLeaf, hash: u32, t: &[u8]) -> bool {
    if l.hash != hash {
        return false;
    }
    unsafe {
        let n = &*l.node;
        n.textlen as usize == t.len() && sift_pg_base::guard::opt_slice(n.text.cast::<u8>(), n.textlen as usize) == t
    }
}
fn wbuf_tab_build(p: &CSiftPlan) -> WbufTab {
    // SAFETY: `p.leaves` and each leaf's `node` are initialized for `p.nleaves` entries.
    let pv = unsafe { Bm25PlanView::from_ref(p) };
    let nl = pv.leaves.len();
    let (mut nexact, mut wild, mut gram) = (0usize, Vec::new(), Vec::new());
    for (i, l) in pv.leaves.iter().enumerate() {
        if !l.m.is_null() {
            wild.push(i);
        } else if l.gram {
            gram.push(i);
        } else {
            nexact += 1;
        }
    }
    let mut size = 8u32;
    while (size as usize) < 2 * nexact {
        size *= 2;
    }
    let mask = size - 1;
    let mut head = vec![0i32; size as usize];
    let mut next = vec![-1i32; nl];
    for (i, (next_slot, l)) in next.iter_mut().zip(pv.leaves.iter()).enumerate() {
        if !l.m.is_null() || l.gram {
            continue;
        }
        // SAFETY: exact leaf has a valid `node` and `text` slice.
        let qv = unsafe { QNodeView::from_ref(&*l.node) };
        let t = qv.text;
        let mut s = l.hash & mask;
        while head[s as usize] != 0 {
            let hi = (head[s as usize] - 1) as usize;
            if leaf_has_term(&pv.leaves[hi], l.hash, t) {
                break;
            }
            s = (s + 1) & mask;
        }
        *next_slot = if head[s as usize] != 0 { head[s as usize] - 1 } else { -1 };
        head[s as usize] = (i + 1) as i32;
    }
    WbufTab { head, next, mask, wild, gram, nexact }
}
fn wbuf_tab_find(p: &CSiftPlan, tab: &WbufTab, hash: u32, t: &[u8]) -> i32 {
    // SAFETY: `p.leaves` is valid for `p.nleaves`.
    let leaves = unsafe { Bm25PlanView::from_ref(p) }.leaves;
    let mut s = hash & tab.mask;
    while tab.head[s as usize] != 0 {
        let li = tab.head[s as usize] - 1;
        if leaf_has_term(&leaves[li as usize], hash, t) {
            return li;
        }
        s = (s + 1) & tab.mask;
    }
    -1
}
fn doc_matches(p: &CSiftPlan, node: &CEvalNode, hit: &[bool], ph_ok: Option<&[bool]>) -> bool {
    // SAFETY: caller guarantees `p` and `node` tree pointers are valid.
    unsafe {
        let pv = Bm25PlanView::from_ref(p);
        let nv = EvalNodeView::from_ref(node);
        if nv.phrase() >= 0 {
            if let Some(ok) = ph_ok {
                return ok[nv.phrase() as usize];
            }
            if pv.phr[nv.phrase() as usize].exclude {
                return false;
            }
        }
        match nv.kind() {
            EN_ALL => true,
            EN_LEAF => hit[nv.leaf()],
            EN_NOT => !doc_matches(p, &*nv.children[0], hit, ph_ok),
            EN_AND => eval_bool_children(nv, true, |ch| doc_matches(p, &*ch, hit, ph_ok)),
            EN_OR => eval_bool_children(nv, false, |ch| doc_matches(p, &*ch, hit, ph_ok)),
            _ => false,
        }
    }
}
fn get_varint64(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut acc = 0u64;
    for (idx, &b) in bytes.get(*pos..)?.iter().enumerate() {
        let shift = idx * 7;
        if shift >= 64 {
            return None;
        }
        acc |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            *pos += idx + 1;
            return Some(acc);
        }
    }
    None
}
fn decode_wbuf_pos(rec: &[u8], out: &mut Vec<u32>) -> bool {
    out.clear();
    if rec.is_empty() {
        return false;
    }
    let mut i = 0usize;
    let Some(v0) = get_varint64(rec, &mut i) else {
        return false;
    };
    let mut pos = (v0 >> 1) as u32;
    let cnt = if (v0 & 1) != 0 {
        let Some(v1) = get_varint64(rec, &mut i) else {
            return false;
        };
        (v1 as usize) + 2
    } else {
        1
    };
    out.reserve(cnt);
    out.push(pos);
    for _ in 1..cnt {
        let Some(d) = get_varint64(rec, &mut i) else {
            return false;
        };
        pos = pos.wrapping_add((d as u32) + 1);
        out.push(pos);
    }
    true
}
unsafe fn wbuf_phrase_holds(
    ph: &CPhraseCheck,
    hit: &[bool],
    pos: &[u8],
    pos_at: &[Range<usize>],
    pbs: &mut [Vec<u32>],
) -> bool {
    let nt = ph.nterms as usize;
    unsafe {
        let ph_offs = opt_slice(ph.offs, nt);
        let ph_leaf = opt_slice(ph.leaf, nt);
        let o0 = ph_offs.first().map_or(0, |&v| v as u32);
        for (j, pb) in pbs.iter_mut().enumerate().take(nt) {
            let lf = ph_leaf[j] as usize;
            if !hit[lf] || !decode_wbuf_pos(&pos[pos_at[lf].clone()], pb) {
                return false;
            }
        }
        for &p0 in &pbs[0] {
            if p0 < o0 {
                continue;
            }
            let (base, mut all) = (p0 - o0, true);
            for (j, pb) in pbs.iter().enumerate().take(nt).skip(1) {
                let oj = ph_offs.get(j).map_or(j as u32, |&v| v as u32);
                if pb.binary_search(&(base + oj)).is_err() {
                    all = false;
                    break;
                }
            }
            if all {
                return true;
            }
        }
        false
    }
}
pub(crate) fn bind_wbuf_rs(p: &mut CSiftPlan) -> Result<(), SiftError> {
    unsafe {
        let nl = p.nleaves.max(0) as usize;
        let tab = wbuf_tab_build(p);
        let mut hit = vec![false; nl];
        let mut ent: Vec<*mut CWbufTermEnt> = vec![ptr::null_mut(); nl];
        let mut best = vec![0u8; nl];
        let mut touched: Vec<i32> = Vec::with_capacity(nl);
        let mut pos_at = vec![0..0; nl];
        let nphr = p.nphr.max(0) as usize;
        let mut ph_ok = vec![false; nphr];
        let max_pterms = opt_slice(p.phr, nphr).iter().fold(0usize, |m, ph| m.max(ph.nterms as usize));
        let mut pbs: Vec<Vec<u32>> = (0..max_pterms).map(|_| Vec::new()).collect();
        let mut hits: Vec<CWbufHit> = Vec::new();
        let (mut ndocs, mut sum_dl, mut dead_docs, mut dead_dl) = (0u64, 0u64, 0u64, 0u64);
        let (dir, index) = ((&*p.st).dir, (&*p.st).index);
        let fields = p.scoring && p.fmask != 0;
        let nwbuf = p.nwbuf.max(0) as usize;
        for wi in 0..nwbuf {
            if p.capped {
                break;
            }
            let entry = &*eval_dir_seg(dir, opt_slice(p.wbufno, nwbuf)[wi]);
            let filtered = !fields || u16::from(entry.format) >= SIFT_WBUF_FORMAT_FIELDS;
            let mut docs = WbufReader::open(TextIndex::from_raw(index), entry, p.nphr > 0)?;
            let mut seen = 0u64;
            loop {
                let Some(doc) = docs.next_in(&mut |bloom| !filtered || page_wanted(p, bloom))? else {
                    break;
                };
                seen += 1;
                if (seen & 1023) == 0 {
                    check_interrupts_err()?;
                }
                if doc.deleted {
                    dead_docs += 1;
                    dead_dl += u64::from(doc.dl);
                    continue;
                }
                if fields && !doc.field_dl.is_empty() {
                    p.wbuf_fdocs += 1;
                    for (dst, fdl) in p.wbuf_fsum.iter_mut().zip(doc.field_lens()) {
                        *dst += u64::from(fdl);
                    }
                }
                let key = doc.key;
                let cand = p.bridge.is_null() || eval_tidbridge_probe_tid(p.bridge, key) != SIFT_TIDPROBE_NO;
                if cand || p.scoring {
                    hit.fill(false);
                    if p.nphr > 0 {
                        pos_at.fill(0..0);
                    }
                    for &ti in &touched {
                        best[ti as usize] = 0;
                    }
                    touched.clear();
                    let leaves = opt_slice_mut(p.leaves, nl);
                    let mut pos_end = 0usize;
                    for (j, t) in doc.terms().enumerate() {
                        if (j & 1023) == 1023 {
                            check_interrupts_err()?;
                        }
                        let (tslice, tf, hval) = (t.term, t.tf, t.hash);
                        let (tlen, pos_start) = (tslice.len(), pos_end);
                        pos_end += t.pos.len();
                        if tab.nexact > 0 {
                            let mut k = wbuf_tab_find(p, &tab, hval, tslice);
                            while k >= 0 {
                                let ku = k as usize;
                                hit[ku] = true;
                                if !t.pos.is_empty() {
                                    pos_at[ku] = pos_start..pos_end;
                                }
                                let lf = &mut leaves[ku];
                                if lf.scoring && p.scoring {
                                    ensure_mtab_ent(lf, p.mcxt.as_ref(), tslice, &mut ent[ku]);
                                    if best[ku] == 0 {
                                        touched.push(k);
                                    }
                                    best[ku] = best[ku].max(tf);
                                }
                                k = tab.next[ku];
                            }
                        }
                        for &wi_l in &tab.wild {
                            let lf = &mut leaves[wi_l];
                            let counts = lf.scoring && p.scoring;
                            if !counts && hit[wi_l] {
                                continue;
                            }
                            if !(*lf.m).matches(tslice)? {
                                continue;
                            }
                            hit[wi_l] = true;
                            if counts {
                                let mut kbuf = [0u8; SIFT_MAX_TERM_BYTES + 1];
                                kbuf[..tlen].copy_from_slice(tslice);
                                let _ = eval_mtab_inc(&raw mut lf.mtab, p.mcxt.as_ref(), kbuf.as_ptr(), 1, false);
                                if best[wi_l] == 0 {
                                    touched.push(wi_l as i32);
                                }
                                best[wi_l] = best[wi_l].max(tf);
                            }
                        }
                        for &gi in &tab.gram {
                            let lf = &mut leaves[gi];
                            let counts = lf.scoring && p.scoring;
                            let skip = usize::from(lf.field != 0);
                            let node_ref = &*lf.node;
                            let ntext = opt_slice(node_ref.text.cast::<u8>(), node_ref.textlen as usize);
                            let plen = ntext.len().saturating_sub(skip + 1);
                            if (!counts && hit[gi]) || tlen <= skip || tlen < skip + plen {
                                continue;
                            }
                            if skip != 0 && tslice[0] != ntext[0] {
                                continue;
                            }
                            if tslice[skip] == 0x1E || tslice[skip..skip + plen] != ntext[skip + 1..skip + 1 + plen] {
                                continue;
                            }
                            if !hit[gi] {
                                hit[gi] = true;
                                if counts {
                                    ensure_mtab_ent(lf, p.mcxt.as_ref(), ntext, &mut ent[gi]);
                                }
                            }
                            if counts {
                                if best[gi] == 0 {
                                    touched.push(gi as i32);
                                }
                                best[gi] = (u32::from(best[gi]) + u32::from(tf)).min(SIFT_MAX_TF) as u8;
                            }
                        }
                    }
                }
                if !cand || !doc_matches(p, &*p.root, &hit, None) {
                    continue;
                }
                let mut decided = false;
                if p.nphr > 0 && doc.has_pos && !p.rescore {
                    decided = true;
                    let phrases = opt_slice(p.phr, nphr);
                    for (ph, ok_slot) in phrases.iter().zip(ph_ok.iter_mut()) {
                        *ok_slot = wbuf_phrase_holds(ph, &hit, doc.pos, &pos_at, &mut pbs);
                    }
                    let req_ok = phrases.iter().zip(ph_ok.iter()).all(|(ph, &ok)| !ph.required || ok);
                    if !req_ok || !doc_matches(p, &*p.root, &hit, Some(&ph_ok)) {
                        continue;
                    }
                }
                if p.nphr > 0 && !decided {
                    p.wbuf_heap = true;
                }
                let tfs_ptr = if p.scoring {
                    let nf = doc.field_dl.len();
                    let nt = touched.len();
                    let sz = size_of::<CWbufTfs>() + nf * size_of::<u16>() + nt * (size_of::<i32>() + 1);
                    let r = pg_alloc_res::<CWbufTfs>(p.mcxt.as_ref(), sz, false, false)?;
                    let leaf_dst = r.add(1).cast::<i32>();
                    let fdl_dst = leaf_dst.add(nt).cast::<u16>();
                    let tf_dst = fdl_dst.add(nf).cast::<u8>();
                    let leaf_sl = opt_slice_mut(leaf_dst, nt);
                    let tf_sl = opt_slice_mut(tf_dst, nt);
                    touched.sort_unstable();
                    for (idx, &ti) in touched.iter().enumerate() {
                        leaf_sl[idx] = ti;
                        tf_sl[idx] = best[ti as usize];
                    }
                    for (dst, dl) in opt_slice_mut(fdl_dst, nf).iter_mut().zip(doc.field_lens()) {
                        *dst = dl;
                    }
                    *r = CWbufTfs {
                        dl: doc.dl,
                        nfields: nf as u8,
                        n: nt as i32,
                        field_dl: if nf > 0 { fdl_dst } else { ptr::null() },
                        leaf: leaf_dst,
                        tf: tf_dst,
                    };
                    r
                } else {
                    ptr::null_mut()
                };
                hits.push(CWbufHit { key, score: 0.0, needs_heap: p.nphr > 0 && !decided, tfs: tfs_ptr });
            }
            let read = docs.totals();
            ndocs += read.ndocs;
            sum_dl += read.sum_dl;
            if fields {
                p.wbuf_fdocs += read.skipped_fdocs;
                p.wbuf_fsum.iter_mut().zip(read.skipped_fsum).for_each(|(sum, skipped)| *sum += skipped);
            }
            if !p.no_reads {
                docs.note_walked()?;
            }
        }
        if hits.len() > 1 {
            sift_host::sort::sort_by_key(&mut hits[..], |h| h.key);
            let mut k = 1usize;
            for j in 1..hits.len() {
                if hits[j].key != hits[k - 1].key {
                    hits[k] = hits[j];
                    k += 1;
                } else {
                    hits[k - 1].needs_heap |= hits[j].needs_heap;
                    if !hits[j].tfs.is_null() {
                        pg_pfree(hits[j].tfs);
                    }
                }
            }
            hits.truncate(k);
        }
        if !hits.is_empty() {
            let raw_h = alloc_typed::<CWbufHit>(p.mcxt.as_ref(), hits.len(), false, true)?;
            sift_pg_base::guard::write_slice(raw_h, hits.as_ref());
            p.mhit = raw_h;
            p.nmhit = hits.len() as i64;
        }
        p.wbuf_ndocs = ndocs - dead_docs;
        p.wbuf_sum_dl = sum_dl - dead_dl;
        bind_stats(p, p.wbuf_ndocs, p.wbuf_sum_dl);
    }
    Ok(())
}
