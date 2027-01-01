use super::xform::draft::{CSiftTransformDraft, append_corrections};
use crate::f2::storage::abi::base::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::abi::structs::CSiftRowBuf;
use core::ptr;
use sift_abi::HostRel;

pub use sift_f2_compact::compact_corr_row_records::CorrRows;
use sift_f2_compact::compact_corr_row_records::{
    CCorrVal, SIFT_CORR_ROW_F_HAS_ELEMS, SIFT_CORR_VAL_CHILD, SIFT_CORR_VAL_GROUP, SIFT_CORR_VAL_NULL,
};
use sift_f2_wire::transform_log::{
    SIFT_XFORM_CORR_F_CD, SIFT_XFORM_CORR_F_DV, SIFT_XFORM_CORR_PREAGG_ADD, SIFT_XFORM_CORR_PREAGG_SUB,
    SIFT_XFORM_F_COMPLETE_CORR, SiftTransformCorrection,
};
#[derive(Debug)]
pub struct CorrSnap {
    n: usize,
    ncols: usize,
    kinds: Vec<i32>,
    parent: Option<Vec<i16>>,
    estart: Vec<Option<Vec<u32>>>,
    i_cols: Vec<Vec<i64>>,
    f_cols: Vec<Vec<u64>>,
    s_cols: Vec<Vec<Vec<u8>>>,
    isnull: Vec<Option<Vec<bool>>>,
}
use crate::f2::storage::build::delta_hooks::sift_f2d_corr_row_enabled_try;

#[inline]
fn corr_kind_ok(k: i32) -> bool {
    k == (SIFT_CELL_INT as i32) || k == (SIFT_CELL_F8 as i32) || k == (SIFT_CELL_STR as i32)
}
#[inline]
fn bits_dead(dead: &[u64], row: usize) -> bool {
    !dead.is_empty() && dead[row / 64] & (1 << (row % 64)) != 0
}
#[inline]
fn make_corr_val(leaf: usize, ck: i32, base_f: u8, is_n: bool) -> CCorrVal {
    CCorrVal {
        leaf: leaf as u16,
        kind: ck as u8,
        isnull: base_f | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
        str_len: 0,
        val: 0,
    }
}
unsafe fn emit_row_from_rb(
    buf: &mut CorrRows,
    rb: &CSiftRowBuf,
    r: usize,
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    unsafe {
        if !buf.enabled || buf.overflow {
            return;
        }
        let ncols = rb.ncols as usize;
        let mut hdr_flags = 0u16;
        let mut vals: Vec<CCorrVal> = Vec::with_capacity(ncols);
        let mut strs: Vec<u8> = Vec::new();
        for c in 0..ncols {
            let est_c = if !rb.estart.is_null() { *rb.estart.add(c) } else { ptr::null_mut() };
            if !est_c.is_null() {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let (cnt, nlc) = (*est_c.add(r + 1) - *est_c.add(r), *rb.isnull.add(c));
                let is_n = !nlc.is_null() && *nlc.add(r);
                vals.push(CCorrVal {
                    leaf: c as u16,
                    kind: (*rb.kinds.add(c)) as u8,
                    isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                    str_len: 0,
                    val: i64::from(cnt),
                });
                continue;
            }
            let (nlc, ck) = (*rb.isnull.add(c), *rb.kinds.add(c));
            if nlc.is_null() || !corr_kind_ok(ck) {
                continue;
            }
            let par = if !rb.parent.is_null() { *rb.parent.add(c) } else { -1 };
            let (e0, e1, base_f) = if par >= 0 {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let ep = *rb.estart.add(par as usize);
                ((*ep.add(r)) as usize, (*ep.add(r + 1)) as usize, SIFT_CORR_VAL_CHILD)
            } else {
                (r, r + 1, 0u8)
            };
            for idx in e0..e1 {
                let is_n = *nlc.add(idx);
                let mut v = make_corr_val(c, ck, base_f, is_n);
                if !is_n {
                    if ck == (SIFT_CELL_F8 as i32) {
                        v.val = (*(*rb.f.add(c)).add(idx)).to_bits() as i64;
                    } else if ck == (SIFT_CELL_STR as i32) {
                        let len = *(*rb.slen.add(c)).add(idx);
                        v.str_len = len;
                        v.val = strs.len() as i64;
                        if len > 0 {
                            let sp = (*(*rb.s.add(c)).add(idx)).cast::<u8>();
                            strs.extend_from_slice(sift_pg_base::guard::opt_slice(sp, len as usize));
                        }
                    } else {
                        v.val = *(*rb.i.add(c)).add(idx);
                    }
                }
                vals.push(v);
            }
        }
        buf.push(
            hdr_flags,
            &vals,
            &strs,
            SiftTransformCorrection { source_gen: src_gen, src_granule: granule, kind, flags, ..Default::default() },
        );
    }
}
fn emit_row_from_snap(
    buf: &mut CorrRows,
    snap: &CorrSnap,
    r: usize,
    src_gen: u64,
    granule: u32,
    kind: u16,
    flags: u16,
) {
    if !buf.enabled || buf.overflow {
        return;
    }
    let mut hdr_flags = 0u16;
    let mut vals: Vec<CCorrVal> = Vec::with_capacity(snap.ncols);
    let mut strs: Vec<u8> = Vec::new();
    for c in 0..snap.ncols {
        if let Some(ref est) = snap.estart[c] {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            let cnt = est[r + 1] - est[r];
            let is_n = snap.isnull[c].as_ref().is_some_and(|v| v[r]);
            vals.push(CCorrVal {
                leaf: c as u16,
                kind: snap.kinds[c] as u8,
                isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                str_len: 0,
                val: i64::from(cnt),
            });
            continue;
        }
        let Some(ref nlc) = snap.isnull[c] else {
            continue;
        };
        let ck = snap.kinds[c];
        if !corr_kind_ok(ck) {
            continue;
        }
        let par = snap.parent.as_ref().map_or(-1, |p| p[c]);
        let (e0, e1, base_f) = if par >= 0 {
            hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
            let Some(ep) = snap.estart[par as usize].as_ref() else {
                continue;
            };
            (ep[r] as usize, ep[r + 1] as usize, SIFT_CORR_VAL_CHILD)
        } else {
            (r, r + 1, 0u8)
        };
        for (idx, &is_n) in nlc.iter().enumerate().take(e1).skip(e0) {
            let mut v = make_corr_val(c, ck, base_f, is_n);
            if !is_n {
                if ck == (SIFT_CELL_F8 as i32) {
                    v.val = snap.f_cols[c][idx] as i64;
                } else if ck == (SIFT_CELL_STR as i32) {
                    let sb = &snap.s_cols[c][idx];
                    v.str_len = sb.len() as u32;
                    v.val = strs.len() as i64;
                    strs.extend_from_slice(sb);
                } else {
                    v.val = snap.i_cols[c][idx];
                }
            }
            vals.push(v);
        }
    }
    buf.push(
        hdr_flags,
        &vals,
        &strs,
        SiftTransformCorrection { source_gen: src_gen, src_granule: granule, kind, flags, ..Default::default() },
    );
}
pub(crate) unsafe fn corrections_for(rel: &HostRel) -> Result<CorrRows, sift_host::SiftError> {
    let enabled = unsafe { sift_f2d_corr_row_enabled_try(rel) }?;
    Ok(CorrRows { enabled, ..CorrRows::default() })
}
pub(crate) unsafe fn capture_before_fold(
    buf: &mut CorrRows,
    rows: &CSiftRowBuf,
    part_gen: u64,
    granule: u32,
    row0: u32,
    dead: &[u64],
    fold: super::CompactFold,
) -> Option<CorrSnap> {
    if !buf.enabled || buf.overflow || rows.rows() == 0 {
        return None;
    }
    unsafe {
        sift_corr_row_capture_dead(buf, rows, part_gen, granule, row0, dead);
        if buf.overflow
            || (!fold.is_none() && !crate::storage::root::stor::sift_f2d_fold_folds_granule(fold, part_gen, granule))
        {
            return None;
        }
        sift_corr_row_snapshot_before_fold(buf, rows)
    }
}
unsafe fn sift_corr_row_capture_dead(
    br: &mut CorrRows,
    one: &CSiftRowBuf,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: &[u64],
) {
    unsafe {
        if dead.is_empty() {
            return;
        }
        let n = one.rows();
        for r in 0..n {
            if bits_dead(dead, r0 as usize + r) {
                emit_row_from_rb(br, one, r, src_gen, granule, SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_CORR_F_DV);
            }
        }
    }
}
pub unsafe fn sift_corr_row_snapshot_before_fold(br: &CorrRows, one: &CSiftRowBuf) -> Option<CorrSnap> {
    unsafe {
        let n = one.rows();
        if !br.enabled || br.overflow || n == 0 {
            return None;
        }
        let ncols = one.ncols as usize;
        let (kinds_p, par_p, est_p, nel_p) = (one.kinds, one.parent, one.estart, one.nelem);
        let (iv, fv, sv, slv, nl) = (one.i, one.f, one.s, one.slen, one.isnull);
        let kinds = sift_pg_base::guard::opt_slice(kinds_p, ncols).to_vec();
        let parent = if !par_p.is_null() { Some(sift_pg_base::guard::opt_slice(par_p, ncols).to_vec()) } else { None };
        let mut estart = vec![None; ncols];
        if !est_p.is_null() {
            for (c, slot) in estart.iter_mut().enumerate() {
                let ep = *est_p.add(c);
                if !ep.is_null() {
                    *slot = Some(sift_pg_base::guard::opt_slice(ep, n + 1).to_vec());
                }
            }
        }
        let mut i_cols = vec![Vec::new(); ncols];
        let mut f_cols = vec![Vec::new(); ncols];
        let mut s_cols = vec![Vec::new(); ncols];
        let mut isnull = vec![None; ncols];
        for c in 0..ncols {
            if estart[c].is_some() {
                let nlc = *nl.add(c);
                if !nlc.is_null() {
                    isnull[c] = Some(sift_pg_base::guard::opt_slice(nlc, n).to_vec());
                }
                continue;
            }
            if !corr_kind_ok(kinds[c]) {
                continue;
            }
            let par = parent.as_ref().map_or(-1, |p| p[c]);
            let cnt = if par >= 0 { (*nel_p.add(par as usize)) as usize } else { n };
            if cnt == 0 {
                continue;
            }
            let nlc = *nl.add(c);
            let nl_vec = sift_pg_base::guard::opt_slice(nlc, cnt).to_vec();
            if kinds[c] == (SIFT_CELL_F8 as i32) {
                let fslice = sift_pg_base::guard::opt_slice(*fv.add(c), cnt);
                f_cols[c] = fslice.iter().map(|x| x.to_bits()).collect();
            } else if kinds[c] == (SIFT_CELL_STR as i32) {
                let (sslice, lslice) =
                    (sift_pg_base::guard::opt_slice(*sv.add(c), cnt), sift_pg_base::guard::opt_slice(*slv.add(c), cnt));
                let mut v = Vec::with_capacity(cnt);
                for r in 0..cnt {
                    if !nl_vec[r] && lslice[r] > 0 {
                        v.push(sift_pg_base::guard::opt_slice(sslice[r].cast::<u8>(), lslice[r] as usize).to_vec());
                    } else {
                        v.push(Vec::new());
                    }
                }
                s_cols[c] = v;
            } else {
                i_cols[c] = sift_pg_base::guard::opt_slice(*iv.add(c), cnt).to_vec();
            }
            isnull[c] = Some(nl_vec);
        }
        Some(CorrSnap { n, ncols, kinds, parent, estart, i_cols, f_cols, s_cols, isnull })
    }
}
unsafe fn val_changed(snap: &CorrSnap, after: &CSiftRowBuf, c: usize, ia: usize, ib: usize) -> bool {
    unsafe {
        let Some(nlc) = snap.isnull[c].as_ref() else {
            return false;
        };
        let ar = after;
        let anl = *ar.isnull.add(c);
        let a_null = *anl.add(ib);
        if nlc[ia] != a_null {
            return true;
        }
        if nlc[ia] {
            return false;
        }
        let ck = snap.kinds[c];
        if ck == (SIFT_CELL_F8 as i32) {
            let af = *ar.f.add(c);
            return snap.f_cols[c][ia] != (*af.add(ib)).to_bits();
        }
        if ck == (SIFT_CELL_STR as i32) {
            let (asv, aslv) = (*ar.s.add(c), *ar.slen.add(c));
            let alen = (*aslv.add(ib)) as usize;
            if snap.s_cols[c][ia].len() != alen {
                return true;
            }
            if alen == 0 {
                return false;
            }
            let abytes = sift_pg_base::guard::opt_slice((*asv.add(ib)).cast::<u8>(), alen);
            return snap.s_cols[c][ia].as_slice() != abytes;
        }
        let ai = *ar.i.add(c);
        snap.i_cols[c][ia] != *ai.add(ib)
    }
}
unsafe fn row_changed(snap: &CorrSnap, after: &CSiftRowBuf, r: usize) -> bool {
    unsafe {
        let ar = after;
        let aest = ar.estart.cast::<*const u32>();
        let anl = ar.isnull.cast::<*const bool>();
        for c in 0..snap.ncols {
            if let Some(ref est) = snap.estart[c] {
                let cn_a = est[r + 1] - est[r];
                let cn_b = if !aest.is_null() {
                    let ep = *aest.add(c);
                    if !ep.is_null() { *ep.add(r + 1) - *ep.add(r) } else { 0 }
                } else {
                    0
                };
                if cn_a != cn_b {
                    return true;
                }
                if let Some(ref snl) = snap.isnull[c] {
                    let anlc = *anl.add(c);
                    if !anlc.is_null() && snl[r] != *anlc.add(r) {
                        return true;
                    }
                }
                continue;
            }
            if snap.isnull[c].is_none() {
                continue;
            }
            let par = snap.parent.as_ref().map_or(-1, |p| p[c]);
            if par >= 0 {
                let g = par as usize;
                let Some(est) = snap.estart[g].as_ref() else {
                    continue;
                };
                let a0 = est[r] as usize;
                let a1 = est[r + 1] as usize;
                let b0 = (*(*aest.add(g)).add(r)) as usize;
                for k in 0..(a1 - a0) {
                    if val_changed(snap, after, c, a0 + k, b0 + k) {
                        return true;
                    }
                }
                continue;
            }
            if val_changed(snap, after, c, r, r) {
                return true;
            }
        }
        false
    }
}
pub unsafe fn sift_corr_row_diff_after_fold(
    br: &mut CorrRows,
    snap: Option<&CorrSnap>,
    after: &CSiftRowBuf,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: &[u64],
) {
    unsafe {
        let Some(snap) = snap else { return };
        if br.enabled && !br.overflow && after.rows() == snap.n {
            for r in 0..snap.n {
                if bits_dead(dead, r0 as usize + r) {
                    continue;
                }
                if !row_changed(snap, after, r) {
                    continue;
                }
                emit_row_from_snap(br, snap, r, src_gen, granule, SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_CORR_F_CD);
                emit_row_from_rb(br, after, r, src_gen, granule, SIFT_XFORM_CORR_PREAGG_ADD, SIFT_XFORM_CORR_F_CD);
            }
        }
    }
}

pub(crate) unsafe fn sift_corr_row_attach_draft(
    d: &mut CSiftTransformDraft,
    buf: &CorrRows,
) -> Result<(), sift_host::SiftError> {
    if buf.overflow {
        d.fold_overflow = true;
        d.flags &= !SIFT_XFORM_F_COMPLETE_CORR;
    } else if !buf.corrs.is_empty() {
        unsafe { append_corrections(d, &buf.corrs, &buf.payload)? };
    }
    Ok(())
}
