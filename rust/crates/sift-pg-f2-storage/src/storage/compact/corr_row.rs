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
enum CorrRowSrc<'a> {
    Rb(&'a CSiftRowBuf),
    Snap(&'a CorrSnap),
}

fn emit_row_from_src(buf: &mut CorrRows, src: CorrRowSrc<'_>, r: usize, meta: (u64, u32, u16, u16)) {
    if !buf.enabled || buf.overflow {
        return;
    }
    unsafe {
        let ncols = match src {
            CorrRowSrc::Rb(rb) => rb.ncols as usize,
            CorrRowSrc::Snap(s) => s.ncols,
        };
        let mut hdr_flags = 0u16;
        let mut vals: Vec<CCorrVal> = Vec::with_capacity(ncols);
        let mut strs: Vec<u8> = Vec::new();
        for c in 0..ncols {
            let ck = match src {
                CorrRowSrc::Rb(rb) => *rb.kinds.add(c),
                CorrRowSrc::Snap(s) => s.kinds[c],
            };
            let group_span = |col: usize| -> Option<(usize, usize)> {
                match src {
                    CorrRowSrc::Rb(rb) => {
                        let est_c = if !rb.estart.is_null() { *rb.estart.add(col) } else { ptr::null_mut() };
                        (!est_c.is_null()).then(|| ((*est_c.add(r)) as usize, (*est_c.add(r + 1)) as usize))
                    }
                    CorrRowSrc::Snap(s) => s.estart[col].as_ref().map(|ep| (ep[r] as usize, ep[r + 1] as usize)),
                }
            };
            let is_null_at = |col: usize, idx: usize| -> bool {
                match src {
                    CorrRowSrc::Rb(rb) => {
                        let nlc = *rb.isnull.add(col);
                        !nlc.is_null() && *nlc.add(idx)
                    }
                    CorrRowSrc::Snap(s) => s.isnull[col].as_ref().is_some_and(|v| v[idx]),
                }
            };
            if let Some((e0, e1)) = group_span(c) {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let is_n = is_null_at(c, r);
                vals.push(CCorrVal {
                    leaf: c as u16,
                    kind: ck as u8,
                    isnull: SIFT_CORR_VAL_GROUP | if is_n { SIFT_CORR_VAL_NULL } else { 0 },
                    str_len: 0,
                    val: (e1 - e0) as i64,
                });
                continue;
            }
            let has_isnull = match src {
                CorrRowSrc::Rb(rb) => !(*rb.isnull.add(c)).is_null(),
                CorrRowSrc::Snap(s) => s.isnull[c].is_some(),
            };
            if !has_isnull || !corr_kind_ok(ck) {
                continue;
            }
            let par = match src {
                CorrRowSrc::Rb(rb) => {
                    if !rb.parent.is_null() {
                        *rb.parent.add(c)
                    } else {
                        -1
                    }
                }
                CorrRowSrc::Snap(s) => s.parent.as_ref().map_or(-1, |p| p[c]),
            };
            let (e0, e1, base_f) = if par >= 0 {
                hdr_flags |= SIFT_CORR_ROW_F_HAS_ELEMS;
                let Some((e0, e1)) = group_span(par as usize) else {
                    continue;
                };
                (e0, e1, SIFT_CORR_VAL_CHILD)
            } else {
                (r, r + 1, 0u8)
            };
            for idx in e0..e1 {
                let is_n = is_null_at(c, idx);
                let mut v = make_corr_val(c, ck, base_f, is_n);
                if !is_n {
                    if ck == (SIFT_CELL_F8 as i32) {
                        v.val = match src {
                            CorrRowSrc::Rb(rb) => (*(*rb.f.add(c)).add(idx)).to_bits() as i64,
                            CorrRowSrc::Snap(s) => s.f_cols[c][idx] as i64,
                        };
                    } else if ck == (SIFT_CELL_STR as i32) {
                        v.val = strs.len() as i64;
                        v.str_len = match src {
                            CorrRowSrc::Rb(rb) => {
                                let len = *(*rb.slen.add(c)).add(idx);
                                if len > 0 {
                                    let sp = (*(*rb.s.add(c)).add(idx)).cast::<u8>();
                                    strs.extend_from_slice(sift_pg_base::guard::opt_slice(sp, len as usize));
                                }
                                len
                            }
                            CorrRowSrc::Snap(s) => {
                                let sb = &s.s_cols[c][idx];
                                strs.extend_from_slice(sb);
                                sb.len() as u32
                            }
                        };
                    } else {
                        v.val = match src {
                            CorrRowSrc::Rb(rb) => *(*rb.i.add(c)).add(idx),
                            CorrRowSrc::Snap(s) => s.i_cols[c][idx],
                        };
                    }
                }
                vals.push(v);
            }
        }
        let (source_gen, src_granule, kind, flags) = meta;
        buf.push(
            hdr_flags,
            &vals,
            &strs,
            SiftTransformCorrection { source_gen, src_granule, kind, flags, ..Default::default() },
        );
    }
}

fn emit_row_from_rb(buf: &mut CorrRows, rb: &CSiftRowBuf, r: usize, src_gen: u64, granule: u32, kind: u16, flags: u16) {
    emit_row_from_src(buf, CorrRowSrc::Rb(rb), r, (src_gen, granule, kind, flags));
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
    emit_row_from_src(buf, CorrRowSrc::Snap(snap), r, (src_gen, granule, kind, flags));
}
pub(crate) fn corrections_for(rel: &HostRel) -> Result<CorrRows, sift_host::SiftError> {
    let enabled = sift_f2d_corr_row_enabled_try(rel)?;
    Ok(CorrRows { enabled, ..CorrRows::default() })
}
pub(crate) fn capture_before_fold(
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
    sift_corr_row_capture_dead(buf, rows, part_gen, granule, row0, dead);
    if buf.overflow
        || (!fold.is_none()
            && !crate::storage::compact::runner::pg_leaves::sift_f2c_hyb_fold_granule(fold, part_gen, granule))
    {
        return None;
    }
    sift_corr_row_snapshot_before_fold(buf, rows)
}
fn sift_corr_row_capture_dead(br: &mut CorrRows, one: &CSiftRowBuf, src_gen: u64, granule: u32, r0: u32, dead: &[u64]) {
    {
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
pub fn sift_corr_row_snapshot_before_fold(br: &CorrRows, one: &CSiftRowBuf) -> Option<CorrSnap> {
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
        for (c, &ep) in sift_pg_base::guard::opt_slice(est_p, ncols).iter().enumerate() {
            if !ep.is_null() {
                estart[c] = Some(sift_pg_base::guard::opt_slice(ep, n + 1).to_vec());
            }
        }
        let nls = sift_pg_base::guard::opt_slice(nl, ncols);
        let nels = sift_pg_base::guard::opt_slice(nel_p, ncols);
        let ivs = sift_pg_base::guard::opt_slice(iv, ncols);
        let fvs = sift_pg_base::guard::opt_slice(fv, ncols);
        let svs = sift_pg_base::guard::opt_slice(sv, ncols);
        let slvs = sift_pg_base::guard::opt_slice(slv, ncols);
        let mut i_cols = vec![Vec::new(); ncols];
        let mut f_cols = vec![Vec::new(); ncols];
        let mut s_cols = vec![Vec::new(); ncols];
        let mut isnull = vec![None; ncols];
        for c in 0..ncols {
            if estart[c].is_some() {
                if !nls[c].is_null() {
                    isnull[c] = Some(sift_pg_base::guard::opt_slice(nls[c], n).to_vec());
                }
                continue;
            }
            if !corr_kind_ok(kinds[c]) {
                continue;
            }
            let par = parent.as_ref().map_or(-1, |p| p[c]);
            let cnt = if par >= 0 { nels[par as usize] as usize } else { n };
            if cnt == 0 {
                continue;
            }
            let nl_vec = sift_pg_base::guard::opt_slice(nls[c], cnt).to_vec();
            if kinds[c] == (SIFT_CELL_F8 as i32) {
                f_cols[c] = sift_pg_base::guard::opt_slice(fvs[c], cnt).iter().map(|x| x.to_bits()).collect();
            } else if kinds[c] == (SIFT_CELL_STR as i32) {
                let (sslice, lslice) =
                    (sift_pg_base::guard::opt_slice(svs[c], cnt), sift_pg_base::guard::opt_slice(slvs[c], cnt));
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
                i_cols[c] = sift_pg_base::guard::opt_slice(ivs[c], cnt).to_vec();
            }
            isnull[c] = Some(nl_vec);
        }
        Some(CorrSnap { n, ncols, kinds, parent, estart, i_cols, f_cols, s_cols, isnull })
    }
}
fn val_changed(snap: &CorrSnap, after: &CSiftRowBuf, c: usize, ia: usize, ib: usize) -> bool {
    let Some(nlc) = snap.isnull[c].as_ref() else {
        return false;
    };
    unsafe {
        let ncols = after.ncols as usize;
        let anl = sift_pg_base::guard::opt_slice(after.isnull, ncols)[c];
        let a_null = sift_pg_base::guard::opt_slice(anl, ib + 1)[ib];
        if nlc[ia] != a_null {
            return true;
        }
        if nlc[ia] {
            return false;
        }
        let ck = snap.kinds[c];
        if ck == (SIFT_CELL_F8 as i32) {
            let af = sift_pg_base::guard::opt_slice(after.f, ncols)[c];
            return snap.f_cols[c][ia] != sift_pg_base::guard::opt_slice(af, ib + 1)[ib].to_bits();
        }
        if ck == (SIFT_CELL_STR as i32) {
            let asv = sift_pg_base::guard::opt_slice(after.s, ncols)[c];
            let aslv = sift_pg_base::guard::opt_slice(after.slen, ncols)[c];
            let alen = sift_pg_base::guard::opt_slice(aslv, ib + 1)[ib] as usize;
            if snap.s_cols[c][ia].len() != alen {
                return true;
            }
            if alen == 0 {
                return false;
            }
            let abytes =
                sift_pg_base::guard::opt_slice(sift_pg_base::guard::opt_slice(asv, ib + 1)[ib].cast::<u8>(), alen);
            return snap.s_cols[c][ia].as_slice() != abytes;
        }
        let ai = sift_pg_base::guard::opt_slice(after.i, ncols)[c];
        snap.i_cols[c][ia] != sift_pg_base::guard::opt_slice(ai, ib + 1)[ib]
    }
}
fn row_changed(snap: &CorrSnap, after: &CSiftRowBuf, r: usize) -> bool {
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
pub fn sift_corr_row_diff_after_fold(
    br: &mut CorrRows,
    snap: Option<&CorrSnap>,
    after: &CSiftRowBuf,
    src_gen: u64,
    granule: u32,
    r0: u32,
    dead: &[u64],
) {
    {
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

pub(crate) fn sift_corr_row_attach_draft(
    d: &mut CSiftTransformDraft,
    buf: &CorrRows,
) -> Result<(), sift_host::SiftError> {
    if buf.overflow {
        d.fold_overflow = true;
        d.flags &= !SIFT_XFORM_F_COMPLETE_CORR;
    } else if !buf.corrs.is_empty() {
        {
            append_corrections(d, &buf.corrs, &buf.payload)?
        };
    }
    Ok(())
}
