//! Write-buffer binding and `SharedBind` import for query plans.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CEvalNode, CPhraseCheck, CSharedBind, CSharedHit, CSiftPlan, CSiftWbufDoc, CWbufHit,
    CWbufTermEnt, CWbufTfs, EN_ALL, EN_AND, EN_LEAF, EN_NOT, EN_OR, SIFT_TIDPROBE_NO,
    r3_eval_dir_seg, r3_eval_matcher_match, r3_eval_mtab_inc, r3_eval_tidbridge_probe_tid,
    r3_eval_wbuf_bloom_has, r3_eval_wbuf_finish, r3_eval_wbuf_has_field_totals, r3_eval_wbuf_next,
    r3_eval_wbuf_open, sift_key_from_tid,
};
use crate::r3_bm25_ffi::host::{check_interrupts, r3_host_alloc, r3_host_pfree, set_err};
use crate::r3_bm25_ffi::seg_abi::SIFT_MAX_TERM_BYTES;

const SIFT_MAX_TF: u32 = 255;

#[inline]
fn bind_stats(p: &mut CSiftPlan, wbuf_ndocs: u64, wbuf_sum_dl: u64) {
    let sum = (p.seg_sum_dl + wbuf_sum_dl) as f64;
    p.stats.ndocs = (p.seg_ndocs + wbuf_ndocs) as f64;
    p.stats.avgdl = if p.stats.ndocs > 0.0 {
        sum / p.stats.ndocs
    } else {
        0.0
    };
}

unsafe fn node_may_match(
    p: &CSiftPlan,
    n: *const CEvalNode,
    bloom: *const u64,
    nwords: c_int,
) -> bool {
    // SAFETY: `n` and `p.leaves` are valid.
    unsafe {
        let node = &*n;
        match node.kind {
            EN_LEAF => {
                let l = &*p.leaves.add(node.leaf as usize);
                !l.m.is_null() || l.gram || r3_eval_wbuf_bloom_has(bloom, nwords, l.hash)
            }
            EN_NOT | EN_ALL => true,
            EN_AND => eval_bool_children(node, true, |ch| {
                (*ch).kind == EN_NOT || node_may_match(p, ch, bloom, nwords)
            }),
            EN_OR => eval_bool_children(node, false, |ch| node_may_match(p, ch, bloom, nwords)),
            _ => false,
        }
    }
}

unsafe fn eval_bool_children(
    node: &CEvalNode,
    is_and: bool,
    mut pred: impl FnMut(*const CEvalNode) -> bool,
) -> bool {
    // SAFETY: `node.child` covers `node.nchild` pointers.
    unsafe {
        for i in 0..(node.nchild as usize) {
            let ch = *node.child.add(i);
            if is_and {
                if !pred(ch) {
                    return false;
                }
            } else if pred(ch) {
                return true;
            }
        }
    }
    is_and
}

unsafe fn ensure_mtab_ent(
    lf: &mut CEvalLeaf,
    mcxt: *mut c_void,
    key: &[u8],
    slot: &mut *mut CWbufTermEnt,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if slot.is_null() {
        let mut kbuf = [0u8; SIFT_MAX_TERM_BYTES + 1];
        kbuf[..key.len()].copy_from_slice(key);
        // SAFETY: updates `lf.mtab` in `mcxt`.
        status_ok(unsafe {
            r3_eval_mtab_inc(&raw mut lf.mtab, mcxt, kbuf.as_ptr(), 0, false, slot, err)
        })?;
    }
    // SAFETY: `*slot` was initialized or already non-null.
    unsafe { (**slot).df += 1 };
    Ok(())
}

unsafe extern "C" fn wbuf_page_ok_cb(arg: *mut c_void, bloom: *const u64, nwords: c_int) -> bool {
    // SAFETY: `arg` points to `CSiftPlan`.
    unsafe {
        let p = &*arg.cast::<CSiftPlan>();
        node_may_match(p, p.root, bloom, nwords)
    }
}

unsafe extern "C" fn wbuf_scored_ok_cb(arg: *mut c_void, bloom: *const u64, nwords: c_int) -> bool {
    // SAFETY: `arg` points to `CSiftPlan`.
    unsafe {
        let p = &*arg.cast::<CSiftPlan>();
        for i in 0..(p.nleaves as usize) {
            let l = &*p.leaves.add(i);
            if l.scoring
                && (!l.m.is_null() || l.gram || r3_eval_wbuf_bloom_has(bloom, nwords, l.hash))
            {
                return true;
            }
        }
        p.complement && node_may_match(p, p.root, bloom, nwords)
    }
}

struct WbufTab {
    head: Vec<i32>,
    next: Vec<i32>,
    mask: u32,
    wild: Vec<usize>,
    gram: Vec<usize>,
    nexact: usize,
}

unsafe fn leaf_has_term(l: &CEvalLeaf, hash: u32, t: &[u8]) -> bool {
    if l.hash != hash {
        return false;
    }
    // SAFETY: `l.node` is valid.
    unsafe {
        let n = &*l.node;
        n.textlen as usize == t.len()
            && slice::from_raw_parts(n.text.cast::<u8>(), n.textlen as usize) == t
    }
}

unsafe fn wbuf_tab_build(p: &CSiftPlan) -> WbufTab {
    let nl = p.nleaves.max(0) as usize;
    let mut nexact = 0usize;
    let mut wild = Vec::new();
    let mut gram = Vec::new();
    // SAFETY: `p.leaves[0..nl]` is valid.
    unsafe {
        for i in 0..nl {
            let l = &*p.leaves.add(i);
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
        for (i, next_slot) in next.iter_mut().enumerate().take(nl) {
            let l = &*p.leaves.add(i);
            if !l.m.is_null() || l.gram {
                continue;
            }
            let n = &*l.node;
            let t = slice::from_raw_parts(n.text.cast::<u8>(), n.textlen as usize);
            let mut s = l.hash & mask;
            while head[s as usize] != 0 {
                let hi = (head[s as usize] - 1) as usize;
                if leaf_has_term(&*p.leaves.add(hi), l.hash, t) {
                    break;
                }
                s = (s + 1) & mask;
            }
            *next_slot = if head[s as usize] != 0 {
                head[s as usize] - 1
            } else {
                -1
            };
            head[s as usize] = (i + 1) as i32;
        }
        WbufTab {
            head,
            next,
            mask,
            wild,
            gram,
            nexact,
        }
    }
}

unsafe fn wbuf_tab_find(p: &CSiftPlan, tab: &WbufTab, hash: u32, t: &[u8]) -> i32 {
    let mut s = hash & tab.mask;
    while tab.head[s as usize] != 0 {
        let li = tab.head[s as usize] - 1;
        // SAFETY: `li` is a valid leaf index.
        if unsafe { leaf_has_term(&*p.leaves.add(li as usize), hash, t) } {
            return li;
        }
        s = (s + 1) & tab.mask;
    }
    -1
}

unsafe fn doc_matches(
    p: &CSiftPlan,
    n: *const CEvalNode,
    hit: &[bool],
    ph_ok: Option<&[bool]>,
) -> bool {
    // SAFETY: `n` and `p.phr` are valid.
    unsafe {
        let node = &*n;
        if node.phrase >= 0 {
            if let Some(ok) = ph_ok {
                return ok[node.phrase as usize];
            }
            if (*p.phr.add(node.phrase as usize)).exclude {
                return false;
            }
        }
        match node.kind {
            EN_ALL => true,
            EN_LEAF => hit[node.leaf as usize],
            EN_NOT => !doc_matches(p, *node.child, hit, ph_ok),
            EN_AND => eval_bool_children(node, true, |ch| doc_matches(p, ch, hit, ph_ok)),
            EN_OR => eval_bool_children(node, false, |ch| doc_matches(p, ch, hit, ph_ok)),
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
    pos_ptrs: &[*const u8],
    pos_lens: &[u16],
    pbs: &mut [Vec<u32>],
) -> bool {
    let nt = ph.nterms as usize;
    // SAFETY: `ph.leaf` and optional `ph.offs` hold `nt` elements.
    unsafe {
        let o0 = if !ph.offs.is_null() {
            *ph.offs as u32
        } else {
            0
        };
        for (j, pb) in pbs.iter_mut().enumerate().take(nt) {
            let lf = *ph.leaf.add(j) as usize;
            if !hit[lf] || pos_ptrs[lf].is_null() || pos_lens[lf] == 0 {
                return false;
            }
            let rec = slice::from_raw_parts(pos_ptrs[lf], pos_lens[lf] as usize);
            if !decode_wbuf_pos(rec, pb) {
                return false;
            }
        }
        for &p0 in &pbs[0] {
            if p0 < o0 {
                continue;
            }
            let base = p0 - o0;
            let mut all = true;
            for (j, pb) in pbs.iter().enumerate().take(nt).skip(1) {
                let oj = if !ph.offs.is_null() {
                    *ph.offs.add(j) as u32
                } else {
                    j as u32
                };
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

pub(crate) unsafe fn bind_wbuf_rs(
    p: &mut CSiftPlan,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p` and its state/leaves/phrases are valid.
    unsafe {
        let nl = p.nleaves.max(0) as usize;
        let tab = wbuf_tab_build(p);
        let mut hit = vec![false; nl];
        let mut ent: Vec<*mut CWbufTermEnt> = vec![ptr::null_mut(); nl];
        let mut best = vec![0u8; nl];
        let mut touched: Vec<i32> = Vec::with_capacity(nl);
        let mut pos_ptrs: Vec<*const u8> = vec![ptr::null(); nl];
        let mut pos_lens: Vec<u16> = vec![0u16; nl];
        let mut ph_ok = vec![false; p.nphr.max(0) as usize];
        let mut max_pterms = 0usize;
        for i in 0..(p.nphr as usize) {
            max_pterms = max_pterms.max((*p.phr.add(i)).nterms as usize);
        }
        let mut pbs: Vec<Vec<u32>> = (0..max_pterms).map(|_| Vec::new()).collect();
        let mut hits: Vec<CWbufHit> = Vec::new();
        let mut ndocs = 0u64;
        let mut sum_dl = 0u64;
        let mut dead_docs = 0u64;
        let mut dead_dl = 0u64;

        let dir = (*p.st).dir;
        let index = (*p.st).index;
        let fields = p.scoring && p.fmask != 0;
        let filter_cb: unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool = if p.scoring {
            wbuf_scored_ok_cb
        } else {
            wbuf_page_ok_cb
        };

        for wi in 0..(p.nwbuf as usize) {
            if p.capped {
                break;
            }
            let entry = r3_eval_dir_seg(dir, *p.wbufno.add(wi));
            let use_filter = !(fields && !r3_eval_wbuf_has_field_totals(entry));
            let mut reader: *mut c_void = ptr::null_mut();
            status_ok(r3_eval_wbuf_open(
                index,
                entry,
                p.mcxt,
                if use_filter { Some(filter_cb) } else { None },
                (p as *mut CSiftPlan).cast(),
                &raw mut reader,
                err,
            ))?;
            let mut doc = core::mem::zeroed::<CSiftWbufDoc>();
            let mut seen = 0u64;
            let scan_res = (|| -> Result<(), SiftStatus> {
                loop {
                    let mut ok = false;
                    status_ok(r3_eval_wbuf_next(reader, &raw mut doc, &raw mut ok, err))?;
                    if !ok {
                        break;
                    }
                    seen += 1;
                    if (seen & 1023) == 0 {
                        check_interrupts(err)?;
                    }
                    if doc.deleted {
                        dead_docs += 1;
                        dead_dl += u64::from(doc.dl);
                        continue;
                    }
                    if fields && !doc.field_dl.is_null() {
                        p.wbuf_fdocs += 1;
                        for f in 0..(doc.nfields as usize) {
                            p.wbuf_fsum[f] += u64::from(*doc.field_dl.add(f));
                        }
                    }
                    let key = sift_key_from_tid(doc.tid);
                    let cand = p.bridge.is_null()
                        || r3_eval_tidbridge_probe_tid(p.bridge, key) != SIFT_TIDPROBE_NO;
                    if cand || p.scoring {
                        hit.fill(false);
                        if p.nphr > 0 {
                            pos_ptrs.fill(ptr::null());
                        }
                        for &ti in &touched {
                            best[ti as usize] = 0;
                        }
                        touched.clear();
                        let mut tptr = doc.terms;
                        let mut pptr = doc.pos;
                        for j in 0..(doc.nterms as usize) {
                            check_interrupts(err)?;
                            let tlen = usize::from(*doc.len.add(j));
                            let tslice = slice::from_raw_parts(tptr, tlen);
                            let tf = *doc.tf.add(j);
                            let hval = *doc.hash.add(j);
                            if tab.nexact > 0 {
                                let mut k = wbuf_tab_find(p, &tab, hval, tslice);
                                while k >= 0 {
                                    let ku = k as usize;
                                    hit[ku] = true;
                                    if p.nphr > 0 && doc.has_pos && *doc.poslen.add(j) > 0 {
                                        pos_ptrs[ku] = pptr;
                                        pos_lens[ku] = *doc.poslen.add(j);
                                    }
                                    let lf = &mut *p.leaves.add(ku);
                                    if lf.scoring && p.scoring {
                                        ensure_mtab_ent(lf, p.mcxt, tslice, &mut ent[ku], err)?;
                                        if best[ku] == 0 {
                                            touched.push(k);
                                        }
                                        best[ku] = best[ku].max(tf);
                                    }
                                    k = tab.next[ku];
                                }
                            }
                            for &wi_l in &tab.wild {
                                let lf = &mut *p.leaves.add(wi_l);
                                let counts = lf.scoring && p.scoring;
                                if !counts && hit[wi_l] {
                                    continue;
                                }
                                let mut matched = false;
                                status_ok(r3_eval_matcher_match(
                                    lf.m,
                                    tptr,
                                    tlen as c_int,
                                    &raw mut matched,
                                    err,
                                ))?;
                                if !matched {
                                    continue;
                                }
                                hit[wi_l] = true;
                                if counts {
                                    let mut kbuf = [0u8; SIFT_MAX_TERM_BYTES + 1];
                                    kbuf[..tlen].copy_from_slice(tslice);
                                    status_ok(r3_eval_mtab_inc(
                                        &raw mut lf.mtab,
                                        p.mcxt,
                                        kbuf.as_ptr(),
                                        1,
                                        false,
                                        ptr::null_mut(),
                                        err,
                                    ))?;
                                    if best[wi_l] == 0 {
                                        touched.push(wi_l as i32);
                                    }
                                    best[wi_l] = best[wi_l].max(tf);
                                }
                            }
                            for &gi in &tab.gram {
                                let lf = &mut *p.leaves.add(gi);
                                let counts = lf.scoring && p.scoring;
                                let skip = usize::from(lf.field != 0);
                                let ntext = slice::from_raw_parts(
                                    (*lf.node).text.cast::<u8>(),
                                    (*lf.node).textlen as usize,
                                );
                                let plen = ntext.len().saturating_sub(skip + 1);
                                if (!counts && hit[gi]) || tlen <= skip || tlen < skip + plen {
                                    continue;
                                }
                                if skip != 0 && tslice[0] != ntext[0] {
                                    continue;
                                }
                                if tslice[skip] == 0x1E
                                    || tslice[skip..skip + plen] != ntext[skip + 1..skip + 1 + plen]
                                {
                                    continue;
                                }
                                if !hit[gi] {
                                    hit[gi] = true;
                                    if counts {
                                        ensure_mtab_ent(lf, p.mcxt, ntext, &mut ent[gi], err)?;
                                    }
                                }
                                if counts {
                                    if best[gi] == 0 {
                                        touched.push(gi as i32);
                                    }
                                    best[gi] = (u32::from(best[gi]) + u32::from(tf))
                                        .min(SIFT_MAX_TF)
                                        as u8;
                                }
                            }
                            tptr = tptr.add(tlen);
                            if doc.has_pos {
                                pptr = pptr.add(usize::from(*doc.poslen.add(j)));
                            }
                        }
                    }
                    if !cand || !doc_matches(p, p.root, &hit, None) {
                        continue;
                    }
                    let mut decided = false;
                    if p.nphr > 0 && doc.has_pos && !p.rescore {
                        decided = true;
                        for (ph_i, ok_slot) in ph_ok.iter_mut().enumerate().take(p.nphr as usize) {
                            *ok_slot = wbuf_phrase_holds(
                                &*p.phr.add(ph_i),
                                &hit,
                                &pos_ptrs,
                                &pos_lens,
                                &mut pbs,
                            );
                        }
                        let req_ok =
                            (0..(p.nphr as usize)).all(|i| !(*p.phr.add(i)).required || ph_ok[i]);
                        if !req_ok || !doc_matches(p, p.root, &hit, Some(&ph_ok)) {
                            continue;
                        }
                    }
                    if p.nphr > 0 && !decided {
                        p.wbuf_heap = true;
                    }
                    let tfs_ptr = if p.scoring {
                        let nf = if !doc.field_dl.is_null() {
                            usize::from(doc.nfields)
                        } else {
                            0
                        };
                        let nt = touched.len();
                        let sz = size_of::<CWbufTfs>()
                            + nf * size_of::<u16>()
                            + nt * (size_of::<i32>() + 1);
                        let mut raw_t: *mut c_void = ptr::null_mut();
                        status_ok(r3_host_alloc(p.mcxt, sz, false, false, &raw mut raw_t, err))?;
                        let r = raw_t.cast::<CWbufTfs>();
                        let leaf_dst = r.add(1).cast::<i32>();
                        let fdl_dst = leaf_dst.add(nt).cast::<u16>();
                        let tf_dst = fdl_dst.add(nf).cast::<u8>();
                        touched.sort_unstable();
                        for (idx, &ti) in touched.iter().enumerate() {
                            *leaf_dst.add(idx) = ti;
                            *tf_dst.add(idx) = best[ti as usize];
                        }
                        if nf > 0 {
                            ptr::copy_nonoverlapping(doc.field_dl, fdl_dst, nf);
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
                    hits.push(CWbufHit {
                        key,
                        score: 0.0,
                        needs_heap: p.nphr > 0 && !decided,
                        tfs: tfs_ptr,
                    });
                }
                Ok(())
            })();
            let mut rn = 0u64;
            let mut rsum = 0u64;
            let st_fin = r3_eval_wbuf_finish(
                reader,
                !p.no_reads,
                fields,
                &raw mut p.wbuf_fdocs,
                p.wbuf_fsum.as_mut_ptr(),
                &raw mut rn,
                &raw mut rsum,
                err,
            );
            scan_res?;
            if st_fin != SiftStatus::Ok {
                return Err(st_fin);
            }
            ndocs += rn;
            sum_dl += rsum;
        }

        if hits.len() > 1 {
            hits.sort_by_key(|h| h.key);
            let mut k = 1usize;
            for j in 1..hits.len() {
                if hits[j].key != hits[k - 1].key {
                    hits[k] = hits[j];
                    k += 1;
                } else {
                    hits[k - 1].needs_heap |= hits[j].needs_heap;
                    if !hits[j].tfs.is_null() {
                        r3_host_pfree(hits[j].tfs.cast());
                    }
                }
            }
            hits.truncate(k);
        }
        if !hits.is_empty() {
            let mut raw_h: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                p.mcxt,
                hits.len() * size_of::<CWbufHit>(),
                false,
                true,
                &raw mut raw_h,
                err,
            ))?;
            ptr::copy_nonoverlapping(hits.as_ptr(), raw_h.cast(), hits.len());
            p.mhit = raw_h.cast();
            p.nmhit = hits.len() as i64;
        }
        p.wbuf_ndocs = ndocs - dead_docs;
        p.wbuf_sum_dl = sum_dl - dead_dl;
        bind_stats(p, p.wbuf_ndocs, p.wbuf_sum_dl);
    }
    Ok(())
}

pub(crate) unsafe fn import_wbuf_rs(
    p: &mut CSiftPlan,
    h: &CSharedBind,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if h.nleaves != p.nleaves {
        return Err(set_err(
            err,
            SiftStatus::ErrInvariant,
            "sift: parallel participants bound different queries",
        ));
    }
    // SAFETY: `h` is followed by `dir_len` bytes, `nmhit` SharedHits, and leaf term counts.
    unsafe {
        let mut at = (h as *const CSharedBind).add(1).cast::<u8>().add(h.dir_len);
        p.wbuf_ndocs = h.wbuf_ndocs;
        p.wbuf_sum_dl = h.wbuf_sum_dl;
        p.wbuf_fdocs = h.wbuf_fdocs;
        p.wbuf_fsum = h.wbuf_fsum;
        p.nmhit = h.nmhit;
        let mut raw_h: *mut c_void = ptr::null_mut();
        status_ok(r3_host_alloc(
            p.mcxt,
            (h.nmhit.max(1) as usize) * size_of::<CWbufHit>(),
            false,
            true,
            &raw mut raw_h,
            err,
        ))?;
        p.mhit = raw_h.cast();
        for i in 0..(h.nmhit as usize) {
            let sh = ptr::read_unaligned(at.cast::<CSharedHit>());
            at = at.add(size_of::<CSharedHit>());
            *p.mhit.add(i) = CWbufHit {
                key: sh.key,
                score: sh.score,
                needs_heap: sh.needs_heap,
                tfs: ptr::null_mut(),
            };
            p.wbuf_heap |= sh.needs_heap;
        }
        for i in 0..(p.nleaves as usize) {
            let n = ptr::read_unaligned(at.cast::<i32>());
            at = at.add(size_of::<i32>());
            let lf = &mut *p.leaves.add(i);
            for _ in 0..n {
                let ent = ptr::read_unaligned(at.cast::<CWbufTermEnt>());
                at = at.add(size_of::<CWbufTermEnt>());
                status_ok(r3_eval_mtab_inc(
                    &raw mut lf.mtab,
                    p.mcxt,
                    ent.term.as_ptr(),
                    ent.df,
                    true,
                    ptr::null_mut(),
                    err,
                ))?;
            }
        }
        bind_stats(p, h.wbuf_ndocs, h.wbuf_sum_dl);
    }
    Ok(())
}
