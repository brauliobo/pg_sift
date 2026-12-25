//! Blended IDF term weighing, write-buffer scoring, and C-ABI exports.

use crate::r3_bm25_ffi::status::status_ok;
use crate::st_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::eval_abi::{
    CEvalLeaf, CLeafTerm, CSharedBind, CSharedHit, CSiftIndexState, CSiftPlan, CTopTerms,
    CWbufTermEnt, r3_eval_bind_field_params, r3_eval_dir_bytes, r3_eval_dir_read,
    r3_eval_index_k1_b, r3_eval_mtab_count, r3_eval_mtab_dump, r3_eval_state_open_dir,
    r3_eval_wide_memo_store, r3_eval_wide_memo_warm,
};
use crate::r3_bm25_ffi::host::{r3_host_alloc, r3_host_pfree};
use crate::r3_bm25_ffi::kernels::{sift_kern_bm25_init, sift_kern_idf, sift_kern_term_weight};
use crate::r3_bm25_ffi::tail::{
    tail_top_install_rs, tail_wbuf_terms_rs, tail_weigh_top_rs, tail_wide_blended_df_rs,
};

use super::bind::{bind_wbuf_rs, import_wbuf_rs};

fn leaf_blended_df(ndocs: f64, ldf: &[f64]) -> f64 {
    if ldf.len() == 1 {
        return ldf[0];
    }
    if ndocs <= 0.0 || ldf.is_empty() {
        return 0.0;
    }
    let mut max_df = 0.0f64;
    let mut none = 0.0f64;
    for &d in ldf {
        if d >= ndocs {
            return ndocs;
        }
        if d > max_df {
            max_df = d;
        }
        none += (1.0 - d / ndocs).ln();
    }
    let df = ndocs * (1.0 - none.exp());
    df.max(max_df).min(ndocs)
}

unsafe fn weigh_leaf(
    p: &mut CSiftPlan,
    leaf_idx: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.leaves[leaf_idx]` is valid.
    unsafe {
        let l_ptr = p.leaves.add(leaf_idx);
        let l = &mut *l_ptr;
        let mut tt = CTopTerms {
            e: 0,
            n: 0,
            t: ptr::null_mut(),
        };
        let mut all_ptr: *mut *mut CLeafTerm = ptr::null_mut();
        let mut n_all = 0usize;
        let df_blend = if !l.wide.is_null() {
            if !l.deferred {
                tail_wide_blended_df_rs(p, l, None, None, err)?
            } else {
                let mut warm_df = 0.0f64;
                if r3_eval_wide_memo_warm(p, l, &raw mut warm_df) {
                    warm_df
                } else {
                    let mut nterms = 0u64;
                    let df = tail_weigh_top_rs(p, l, &mut tt, Some(&mut nterms), err)?;
                    r3_eval_wide_memo_store(p, l, df, l.all_mb, nterms);
                    df
                }
            }
        } else {
            let mut seg_n = 0usize;
            for s in 0..(p.nsegs as usize) {
                seg_n += *l.nterms.add(s) as usize;
            }
            let wb_n = r3_eval_mtab_count(l.mtab).max(0) as usize;
            let total = (seg_n + wb_n).max(1);
            let mut raw_a: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                p.mcxt,
                total * size_of::<*mut CLeafTerm>(),
                false,
                true,
                &raw mut raw_a,
                err,
            ))?;
            all_ptr = raw_a.cast();
            let mut idx = 0usize;
            for s in 0..(p.nsegs as usize) {
                let nt = *l.nterms.add(s) as usize;
                let ts = *l.terms.add(s);
                for j in 0..nt {
                    *all_ptr.add(idx) = ts.add(j);
                    idx += 1;
                }
            }
            idx += tail_wbuf_terms_rs(l, all_ptr.add(idx), err)? as usize;
            n_all = idx;
            let all_slice = slice::from_raw_parts_mut(all_ptr, n_all);
            all_slice.sort_by(|&a, &b| {
                let sa = slice::from_raw_parts((*a).term.cast::<u8>(), (*a).len as usize);
                let sb = slice::from_raw_parts((*b).term.cast::<u8>(), (*b).len as usize);
                sa.cmp(sb)
            });
            let mut ldf = Vec::with_capacity(n_all);
            let mut i = 0usize;
            while i < n_all {
                let si = slice::from_raw_parts(
                    (*all_slice[i]).term.cast::<u8>(),
                    (*all_slice[i]).len as usize,
                );
                let mut df = 0.0f64;
                let mut j = i;
                while j < n_all {
                    let sj = slice::from_raw_parts(
                        (*all_slice[j]).term.cast::<u8>(),
                        (*all_slice[j]).len as usize,
                    );
                    if sj != si {
                        break;
                    }
                    df += f64::from((*all_slice[j]).info.ldf);
                    j += 1;
                }
                if df > 0.0 {
                    ldf.push(df);
                }
                i = j;
            }
            leaf_blended_df(p.stats.ndocs, &ldf)
        };
        let w = sift_kern_term_weight(
            (*l.node).boost,
            sift_kern_idf(p.stats.ndocs, df_blend),
            p.bm.k1,
        );
        if !l.wide.is_null() {
            let t = crate::r3_bm25_ffi::host::host_alloc_typed::<CLeafTerm>(
                p.mcxt, 1, true, false, err,
            )?;
            (*t).term = l.wide;
            (*t).len = l.widelen;
            (*t).w = w;
            l.wide_w = w;
            if l.deferred {
                if !l.warm {
                    tail_top_install_rs(p, l, &mut tt, w, err)?;
                }
            } else {
                for s in 0..(p.nsegs as usize) {
                    if *l.nterms.add(s) > 0 {
                        (*(*l.terms.add(s))).w = w;
                    }
                }
            }
            l.uniq = crate::r3_bm25_ffi::host::host_alloc_typed::<*mut CLeafTerm>(
                p.mcxt, 1, false, false, err,
            )?;
            *l.uniq = t;
            l.nuniq = 1;
            return Ok(());
        }
        l.uniq = all_ptr;
        let mut i = 0usize;
        while i < n_all {
            let ti = *all_ptr.add(i);
            let si = slice::from_raw_parts((*ti).term.cast::<u8>(), (*ti).len as usize);
            let mut j = i;
            while j < n_all {
                let tj = *all_ptr.add(j);
                let sj = slice::from_raw_parts((*tj).term.cast::<u8>(), (*tj).len as usize);
                if sj != si {
                    break;
                }
                (*tj).w = w;
                j += 1;
            }
            *all_ptr.add(l.nuniq as usize) = ti;
            l.nuniq += 1;
            i = j;
        }
    }
    Ok(())
}

pub(crate) unsafe fn bind_scoring_rs(
    p: &mut CSiftPlan,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `p.st` and `p.leaves` are valid.
    unsafe {
        let mut k1 = 0.0f32;
        let mut b = 0.0f32;
        r3_eval_index_k1_b((*p.st).index, &raw mut k1, &raw mut b);
        let avgdl = if p.stats.avgdl > 0.0 {
            p.stats.avgdl as f32
        } else {
            1.0f32
        };
        sift_kern_bm25_init(&raw mut p.bm, k1, b, avgdl);
        r3_eval_bind_field_params(p, k1, b);
        for i in 0..(p.nleaves as usize) {
            if (*p.leaves.add(i)).scoring {
                weigh_leaf(p, i, err)?;
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn score_wbuf_rs(p: &mut CSiftPlan) {
    // SAFETY: `p.mhit` and `p.leaves` are valid.
    unsafe {
        for i in 0..(p.nmhit as usize) {
            let h = &mut *p.mhit.add(i);
            let r = &*h.tfs;
            let knorm = p.bm.c0 + p.bm.c1 * f32::from(r.dl);
            let mut score = 0.0f32;
            for x in 0..(r.n as usize) {
                let l = &*p.leaves.add(*r.leaf.add(x) as usize);
                let w = if l.nuniq > 0 { (*(*l.uniq)).w } else { 0.0f32 };
                let tf = f32::from(*r.tf.add(x));
                let k = if l.field != 0 && !r.field_dl.is_null() && l.field <= r.nfields {
                    let f = usize::from(l.field - 1);
                    p.bmf[f].c0 + p.bmf[f].c1 * f32::from(*r.field_dl.add(f))
                } else {
                    knorm
                };
                score += w * (tf / (tf + k));
            }
            h.score = score;
        }
    }
}

/* ---- Direct infallible C-ABI exports ---- */

/// Exported directly as `sift_shared_dir`.
///
/// # Safety
/// `shared` must point to a `SharedBind` snapshot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_dir(shared: *const c_void) -> *const c_void {
    // SAFETY: directory immediately follows `CSharedBind`.
    unsafe { shared.cast::<u8>().add(size_of::<CSharedBind>()).cast() }
}

/// Exported directly as `score_wbuf`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn score_wbuf(p: *mut CSiftPlan) {
    // SAFETY: forwarded to `score_wbuf_rs`.
    unsafe { score_wbuf_rs(&mut *p) };
}

/// Exported directly as `leaf_weighed`.
///
/// # Safety
/// `l` and `term[0..len]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn leaf_weighed(
    l: *const CEvalLeaf,
    term: *const c_char,
    len: c_int,
) -> *const CLeafTerm {
    // SAFETY: `l.uniq[0..l.nuniq]` is sorted ascending by term bytes.
    unsafe {
        let leaf = &*l;
        let uniq = slice::from_raw_parts(leaf.uniq, leaf.nuniq.max(0) as usize);
        let key = slice::from_raw_parts(term.cast::<u8>(), len.max(0) as usize);
        let idx = uniq
            .binary_search_by(|&lt| {
                let s = slice::from_raw_parts((*lt).term.cast::<u8>(), (*lt).len as usize);
                s.cmp(key)
            })
            .unwrap_or(0);
        uniq[idx]
    }
}

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_bind_wbuf(
    p: *mut CSiftPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `bind_wbuf_rs`.
    unsafe { bind_wbuf_rs(&mut *p, err).err().unwrap_or(SiftStatus::Ok) }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_import_wbuf(
    p: *mut CSiftPlan,
    h: *const CSharedBind,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `import_wbuf_rs`.
    unsafe {
        import_wbuf_rs(&mut *p, &*h, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_bind_scoring(
    p: *mut CSiftPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `bind_scoring_rs`.
    unsafe {
        bind_scoring_rs(&mut *p, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_plan_export(
    p: *const CSiftPlan,
    len_out: *mut usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    unsafe {
        let plan = &*p;
        let dir = (*plan.st).dir;
        let dir_len = r3_eval_dir_bytes(dir);
        let h = CSharedBind {
            dir_len,
            seg_ndocs: plan.seg_ndocs,
            seg_sum_dl: plan.seg_sum_dl,
            wbuf_ndocs: plan.wbuf_ndocs,
            wbuf_sum_dl: plan.wbuf_sum_dl,
            seg_fdocs: plan.seg_fdocs,
            seg_fsum: plan.seg_fsum,
            wbuf_fdocs: plan.wbuf_fdocs,
            wbuf_fsum: plan.wbuf_fsum,
            nmhit: plan.nmhit,
            nleaves: plan.nleaves,
        };
        let mut total =
            size_of::<CSharedBind>() + dir_len + (plan.nmhit as usize) * size_of::<CSharedHit>();
        for i in 0..(plan.nleaves as usize) {
            let n = r3_eval_mtab_count((*plan.leaves.add(i)).mtab).max(0) as usize;
            total += size_of::<i32>() + n * size_of::<CWbufTermEnt>();
        }
        let mut raw: *mut c_void = ptr::null_mut();
        st_try!(r3_host_alloc(
            ptr::null_mut(),
            total,
            false,
            true,
            &raw mut raw,
            err
        ));
        let mut at = raw.cast::<u8>();
        ptr::copy_nonoverlapping((&raw const h).cast(), at, size_of::<CSharedBind>());
        at = at.add(size_of::<CSharedBind>());
        ptr::copy_nonoverlapping(dir.cast::<u8>(), at, dir_len);
        at = at.add(dir_len);
        for i in 0..(plan.nmhit as usize) {
            let mh = &*plan.mhit.add(i);
            let sh = CSharedHit {
                key: mh.key,
                score: mh.score,
                needs_heap: mh.needs_heap,
            };
            ptr::copy_nonoverlapping((&raw const sh).cast(), at, size_of::<CSharedHit>());
            at = at.add(size_of::<CSharedHit>());
        }
        for i in 0..(plan.nleaves as usize) {
            let mtab = (*plan.leaves.add(i)).mtab;
            let n = r3_eval_mtab_count(mtab).max(0);
            ptr::copy_nonoverlapping((&raw const n).cast(), at, size_of::<i32>());
            at = at.add(size_of::<i32>());
            if n > 0 {
                let mut tmp = vec![core::mem::zeroed::<CWbufTermEnt>(); n as usize];
                let got = r3_eval_mtab_dump(mtab, tmp.as_mut_ptr(), n) as usize;
                ptr::copy_nonoverlapping(
                    tmp.as_ptr().cast::<u8>(),
                    at,
                    got * size_of::<CWbufTermEnt>(),
                );
                at = at.add(got * size_of::<CWbufTermEnt>());
            }
        }
        *len_out = total;
        *out = raw;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_dir_export(
    dir: *const c_void,
    len_out: *mut usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dir` is valid.
    unsafe {
        let dir_len = r3_eval_dir_bytes(dir);
        let mut h = core::mem::zeroed::<CSharedBind>();
        h.dir_len = dir_len;
        let total = size_of::<CSharedBind>() + dir_len;
        let mut raw: *mut c_void = ptr::null_mut();
        st_try!(r3_host_alloc(
            ptr::null_mut(),
            total,
            false,
            false,
            &raw mut raw,
            err
        ));
        let dst = raw.cast::<u8>();
        ptr::copy_nonoverlapping((&raw const h).cast(), dst, size_of::<CSharedBind>());
        ptr::copy_nonoverlapping(dir.cast::<u8>(), dst.add(size_of::<CSharedBind>()), dir_len);
        *len_out = total;
        *out = raw;
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_index_dir_export(
    index: *mut c_void,
    len_out: *mut usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads directory, exports it, frees temp dir.
    unsafe {
        let mut dir: *mut c_void = ptr::null_mut();
        st_try!(r3_eval_dir_read(index, &raw mut dir, err));
        let st = sift_rs_r3_dir_export(dir, len_out, out, err);
        r3_host_pfree(dir);
        st
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_state_open_shared(
    index: *mut c_void,
    mcxt: *mut c_void,
    shared: *const c_void,
    out: *mut *mut CSiftIndexState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `r3_eval_state_open_dir`.
    unsafe {
        let dir = if shared.is_null() {
            ptr::null()
        } else {
            sift_shared_dir(shared)
        };
        r3_eval_state_open_dir(index, mcxt, dir, out, err)
    }
}
