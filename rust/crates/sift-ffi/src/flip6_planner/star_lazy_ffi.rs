//! Full Rust implementation of `src/agg/star/lazy.h`, replacing `agg_plan_star_lazy.c`
//! (852 LOC) and backed by safe `sift_cost::star_lazy`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_cost::star_dim_cost::{STAR_MAX_KEYS, STAR_MAX_PAY};
use sift_cost::star_lazy::{
    LazyChainNode, LazySpecIr, classify_probed_chain, classify_unprobed_chain, cols_match_keys,
    index_matches_tiebreak, lazy_col_to_key_and_range_ok, lazy_fact_ratio_ok, lazy_heap_size_ok,
    lazy_key_type_ok, lazy_pick_fallback_decision, lazy_same_pay, lazy_shared_init_meta,
    lazy_shared_merge_pay, lazy_spec_equal, lazy_try_eligible,
};
use sift_host::SiftError;

use crate::agg2_planner_ffi::star_abi::{CSiftStarDim, CSiftStarShape};
use crate::agg2_planner_ffi::star_exec::sift_star_dim_init;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::CSiftAggExt;
use crate::r3_apv_ffi::s1_host::{
    S1Io, pg_list_op, s1_ast_6, s1_exec_6, s1_exec_q, s1_pg_call, s1_special_vars,
};
use crate::r3_core_ffi::host_cb::{pg_bool, pg_op};

const TAG_VAR: u64 = 1;
const TAG_PARAM: u64 = 3;
const TAG_OPEXPR: u64 = 4;
const PARAM_EXEC: u64 = 1;
const BT_GE_STRATEGY: u64 = 4;
const BT_LE_STRATEGY: u64 = 2;
const FORWARD_SCAN: i32 = 1;
const SKEY_BYTES: usize = 72;

/// C-ABI mirror of `LazySpec` (`src/agg/star/lazy_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRsLazySpecPrefix {
    pub heap_relid: u32,
    pub index_relid: u32,
    pub dir: i32,
    pub nkeys: i32,
    pub ntb: i32,
    pub nconst: i32,
    pub key_attnum: [i16; STAR_MAX_KEYS],
    pub key_typid: [u32; STAR_MAX_KEYS],
    pub key_coll: [u32; STAR_MAX_KEYS],
    pub key_cls: [u8; STAR_MAX_KEYS],
    pub tb_attnum: [i16; STAR_MAX_KEYS],
    pub tb_op: [u32; STAR_MAX_KEYS],
    pub tb_coll: [u32; STAR_MAX_KEYS],
    pub tb_nulls_first: [bool; STAR_MAX_KEYS],
    pub qual_nodes: *mut c_void,
}

impl From<SiftRsLazySpecPrefix> for LazySpecIr {
    fn from(s: SiftRsLazySpecPrefix) -> Self {
        Self {
            heap_relid: s.heap_relid,
            index_relid: s.index_relid,
            dir: s.dir,
            nkeys: s.nkeys,
            ntb: s.ntb,
            nconst: s.nconst,
            key_attnum: s.key_attnum,
            key_typid: s.key_typid,
            key_coll: s.key_coll,
            key_cls: s.key_cls,
            tb_attnum: s.tb_attnum,
            tb_op: s.tb_op,
            tb_coll: s.tb_coll,
            tb_nulls_first: s.tb_nulls_first,
        }
    }
}

/// C-ABI mirror of `LazyShared` (`src/agg/star/lazy_int.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CLazyShared {
    pub next: *mut CLazyShared,
    pub cx: *mut c_void,
    pub snapshot: *mut c_void,
    pub spec: SiftRsLazySpecPrefix,
    pub npay: c_int,
    pub pay_attnum: [i16; STAR_MAX_PAY],
    pub pay_cls: [u8; STAR_MAX_PAY],
    pub ht: *mut c_void,
    pub cap: u32,
    pub used: u32,
    pub arena: *mut i8,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub budget: u64,
}

thread_local! {
    static LAZY_SHARED_REGS: RefCell<Vec<(usize, Vec<usize>)>> = const { RefCell::new(Vec::new()) };
}

/// MemoryContextResetCallback invoked by PG when an `EState->es_query_cxt` resets.
///
/// # Safety
/// `arg` is the `EState *` key registered in `lazy_shared_bind`.
unsafe extern "C" fn lazy_shared_reg_gone(arg: *mut c_void) {
    let key = arg as usize;
    LAZY_SHARED_REGS.with(|cell| cell.borrow_mut().retain(|(k, _)| *k != key));
}

fn lazy_spec_eq(a: *const SiftRsLazySpecPrefix, b: *const SiftRsLazySpecPrefix, check_kcls: bool) -> Result<bool, SiftError> {
    // SAFETY: `a` and `b` are valid `SiftRsLazySpecPrefix` pointers.
    let (sa, sb) = unsafe { (*a, *b) };
    let qeq = pg_bool(3, sa.qual_nodes as usize as u64, sb.qual_nodes as usize as u64, 0)?;
    Ok(lazy_spec_equal(&sa.into(), &sb.into(), check_kcls, qeq))
}

fn collect_chain(mut ps: u64, probed: bool) -> Result<(Vec<u64>, Vec<LazyChainNode>), SiftError> {
    let mut pss = Vec::new();
    let mut nodes = Vec::new();
    while ps != 0 && pss.len() < 32 {
        let info = s1_exec_q(22, ps, 0, 0, 0, 0)?;
        let tag = (info[0] & 0xff) as u8;
        let flags = ((info[0] >> 8) & 0xff) as u8;
        pss.push(ps);
        nodes.push(LazyChainNode { tag, flags });
        if tag == 1 || tag == 2 || (!probed && (tag == 3 || tag == 4)) {
            break;
        }
        ps = if probed && tag == 5 {
            info[2]
        } else if info[3] != 0 {
            info[3]
        } else {
            info[1]
        };
    }
    Ok((pss, nodes))
}

fn trace_var(mut ps: u64, stop: u64, mut resno: i16) -> Result<u64, SiftError> {
    let (inner_v, outer_v, _) = s1_special_vars()?;
    let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
    loop {
        let te = s1_exec_6(22, [ps, resno as u16 as u64, 0, 0, 0, 0], 1, 0)?[0];
        if te == 0 {
            return Ok(0);
        }
        let e = pg_op(5, pg_op(18, te, 0, 0)?, 0, 0)?;
        if e == 0 || pg_op(9, e, 0, 0)? != TAG_VAR {
            return Ok(0);
        }
        let vp = pg_op(10, e, 0, 0)?;
        let vno = (vp & 0xffff) as u32;
        let vatt = ((vp >> 16) & 0xffff) as i16;
        let vls = (vp >> 32) & 0xffff;
        let no_null = ((vp >> 48) & 1) != 0;
        if vls != 0 || !no_null {
            return Ok(0);
        }
        if ps == stop {
            return Ok(e);
        }
        let info = s1_exec_q(22, ps, 0, 0, 0, 0)?;
        if info[3] != 0 {
            let srel = (info[0] >> 16) as u32;
            if vno != srel {
                return Ok(0);
            }
            ps = info[3];
        } else if vno == outer16 && info[1] != 0 {
            ps = info[1];
        } else if vno == inner16 && info[2] != 0 {
            ps = info[2];
        } else {
            return Ok(0);
        }
        resno = vatt;
    }
}

fn match_ix(
    ix: u64,
    nk: i32,
    ka: &[i16],
    kt: &[u32],
    kc: &[u32],
    srel: u32,
    sq: u64,
    ic: &mut [i16; STAR_MAX_KEYS],
    eq: &mut [u32; STAR_MAX_KEYS],
    nco: Option<&mut i32>,
    csk: *mut u8,
) -> Result<bool, SiftError> {
    let hdr = s1_exec_6(22, [ix, 0, 0, 0, 0, 0], 2, 0)?;
    let nka = (hdr[0] & 0xffff_ffff) as i32;
    let ok_bt = (hdr[0] >> 32) != 0;
    if !ok_bt || nka < nk {
        return Ok(false);
    }
    let call_match = |off: i32, ic_p: &mut [i16; STAR_MAX_KEYS], eq_p: &mut [u32; STAR_MAX_KEYS]| -> Result<bool, SiftError> {
        let mut io = S1Io {
            a: [ix, off as u64, nk as u64, ka.as_ptr() as usize as u64, kt.as_ptr() as usize as u64, kc.as_ptr() as usize as u64],
            i: [2, 2, ic_p.as_mut_ptr() as usize as i64, eq_p.as_mut_ptr() as usize as i64],
            f: [0.0; 4],
            out: [0; 4],
        };
        Ok(crate::r3_apv_ffi::s1_host::s1_exec(22, &mut io)? != 0)
    };
    if call_match(0, ic, eq)? {
        if let Some(p) = nco {
            *p = 0;
        }
        return Ok(true);
    }
    let Some(nco_out) = nco else { return Ok(false) };
    if sq == 0 {
        return Ok(false);
    }
    // SAFETY: `indkey.values` covers `nka`.
    let indkey = unsafe { opt_slice(hdr[1] as usize as *const i16, nka as usize) };
    let (mut ixe, mut eidx, mut le) = (0u64, 0i64, false);
    let mut c = 0i32;
    while (c as usize) < STAR_MAX_KEYS && c + 1 + nk <= nka {
        let mut ie = 0u64;
        if indkey[c as usize] == 0 {
            if !le {
                ixe = s1_exec_6(22, [ix, 0, 0, 0, 0, 0], 2, 1)?[1];
                le = true;
            }
            if eidx >= pg_op(1, ixe, 0, 0)? as i64 {
                break;
            }
            ie = pg_op(4, pg_op(2, ixe, 0, eidx)?, 0, 0)?;
            eidx += 1;
            if srel != 1 {
                let _ = s1_ast_6(30, [ie, 1, u64::from(srel), 0, 0, 0], 18, 0)?;
            }
        }
        let sk_p = if csk.is_null() { 0 } else { csk as usize as u64 + (c as usize * SKEY_BYTES) as u64 };
        if s1_exec_6(22, [ix, c as u64, ie, u64::from(srel), sq, sk_p], 2, 3)?[0] == 0 {
            break;
        }
        if call_match(c + 1, ic, eq)? {
            *nco_out = c + 1;
            return Ok(true);
        }
        c += 1;
    }
    Ok(false)
}

fn tb_dir(ix: u64, nconst: i32, spec: &SiftRsLazySpecPrefix) -> Result<i32, SiftError> {
    let hdr = s1_exec_6(22, [ix, 0, 0, 0, 0, 0], 2, 0)?;
    let nka = (hdr[0] & 0xffff_ffff) as i32;
    let off = (nconst + spec.nkeys) as usize;
    let ntb = spec.ntb;
    if ntb <= 0 || nka < (off as i32) + ntb {
        return Ok(0);
    }
    let n = ntb as usize;
    let mut st = [0i32; STAR_MAX_KEYS];
    for i in 0..n {
        st[i] = s1_exec_q(22, u64::from(spec.tb_op[i]), ix, (off + i) as u64, 0, 12)?[0] as i32;
    }
    // SAFETY: index arrays cover `nka >= off + n`.
    let (ik, io_s, ic) = unsafe {
        (
            opt_slice((hdr[1] as usize as *const i16).add(off), n),
            opt_slice((hdr[2] as usize as *const i16).add(off), n),
            opt_slice((hdr[3] as usize as *const u32).add(off), n),
        )
    };
    Ok(index_matches_tiebreak(
        nka,
        nconst,
        spec.nkeys,
        ntb,
        ik,
        io_s,
        ic,
        &st[..n],
        &spec.tb_attnum[..n],
        &spec.tb_coll[..n],
        &spec.tb_nulls_first[..n],
    ))
}

fn extract_tb(lz: u64, spec: &mut SiftRsLazySpecPrefix, sp: u64, scp: u64, srel: u32, start: i32) -> Result<bool, SiftError> {
    let si = s1_exec_6(22, [sp, 0, 0, 0, 0, 0], 1, 4)?;
    let num_cols = si[0] as i32;
    let ntb = num_cols - start;
    if ntb < 0 || (ntb as usize) > STAR_MAX_KEYS {
        return Ok(false);
    }
    let nf_p = s1_exec_6(22, [sp, 0, 0, 0, 0, 0], 1, 5)?[0] as usize as *const bool;
    // SAFETY: `Sort` arrays cover `num_cols`.
    let (cols, ops, colls, nfs) = unsafe {
        (
            opt_slice(si[1] as usize as *const i16, num_cols as usize),
            opt_slice(si[2] as usize as *const u32, num_cols as usize),
            opt_slice(si[3] as usize as *const u32, num_cols as usize),
            opt_slice(nf_p, num_cols as usize),
        )
    };
    spec.ntb = ntb;
    for i in 0..(ntb as usize) {
        let k = start as usize + i;
        let tv = trace_var(sp, scp, cols[k])?;
        let v = s1_exec_q(22, scp, tv, 0, 0, 8)?[0];
        if v == 0 {
            return Ok(false);
        }
        let vp = pg_op(10, v, 0, 0)?;
        let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
        if vno != srel || vatt <= 0 {
            return Ok(false);
        }
        spec.tb_attnum[i] = vatt;
        spec.tb_op[i] = ops[k];
        spec.tb_coll[i] = colls[k];
        spec.tb_nulls_first[i] = nfs[k];
        let _ = s1_exec_6(22, [lz, i as u64, u64::from(ops[k]), u64::from(colls[k]), u64::from(nfs[k]), 0], 3, 0)?;
    }
    Ok(true)
}

fn cols_match(spec: &SiftRsLazySpecPrefix, top: u64, scp: u64, srel: u32, cols_ptr: u64, nk: i32) -> Result<bool, SiftError> {
    let mut atts = [0i16; STAR_MAX_KEYS];
    // SAFETY: `cols_ptr` covers `nk`.
    let cols = unsafe { opt_slice(cols_ptr as usize as *const i16, nk as usize) };
    for i in 0..(nk as usize) {
        let tv = trace_var(top, scp, cols[i])?;
        let v = s1_exec_q(22, scp, tv, 0, 0, 8)?[0];
        if v == 0 {
            return Ok(false);
        }
        let vp = pg_op(10, v, 0, 0)?;
        if (vp & 0xffff) as u32 != srel {
            return Ok(false);
        }
        atts[i] = ((vp >> 16) & 0xffff) as i16;
    }
    Ok(cols_match_keys(&spec.key_attnum[..(nk as usize)], &atts[..(nk as usize)]))
}

fn pick_ix(
    lz: u64,
    spec: &mut SiftRsLazySpecPrefix,
    heap: u64,
    limit_ps: u64,
    iss_ps: u64,
    srel: u32,
    scix: u32,
    pix: u64,
    fb: bool,
    wtb: bool,
    quals: u64,
) -> Result<bool, SiftError> {
    let arrs = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?;
    let (mut have, mut tbm) = (false, false);
    let nk = spec.nkeys;
    let mut ic = [0i16; STAR_MAX_KEYS];
    let mut eq = [0u32; STAR_MAX_KEYS];
    if pix != 0
        && match_ix(pix, nk, &spec.key_attnum, &spec.key_typid, &spec.key_coll, srel, quals, &mut ic, &mut eq, Some(&mut spec.nconst), arrs[3] as usize as *mut u8)?
    {
        // SAFETY: `idx_col`/`key_eq_proc` hold `STAR_MAX_KEYS`.
        unsafe {
            opt_slice_mut(arrs[1] as usize as *mut i16, STAR_MAX_KEYS).copy_from_slice(&ic);
            opt_slice_mut(arrs[2] as usize as *mut u32, STAR_MAX_KEYS).copy_from_slice(&eq);
        }
        let md = if wtb { tb_dir(pix, spec.nconst, spec)? } else { 0 };
        have = true;
        let _ = s1_exec_6(22, [lz, heap, pix, limit_ps, iss_ps, 0], 3, 6)?;
        if md != 0 {
            spec.dir = md;
            spec.ntb = 0;
            tbm = true;
        }
    }
    if !fb {
        if !have {
            return Ok(false);
        }
    } else if !have || (wtb && !tbm) {
        if !have {
            let _ = s1_exec_6(22, [lz, heap, 0, limit_ps, iss_ps, 0], 3, 6)?;
            spec.dir = FORWARD_SCAN;
        }
        let ixl = s1_exec_q(20, heap, 0, 0, 0, 8)?[0];
        let nix = pg_op(1, ixl, 0, 0)? as i64;
        for i in 0..nix {
            let ioid = s1_exec_6(20, [ixl, 0, 0, 0, 0, 0], 9, i)?[0] as u32;
            if pix != 0 && ioid == scix {
                continue;
            }
            let ix = s1_exec_6(20, [u64::from(ioid), 0, 0, 0, 0, 0], 4, 1)?[0];
            let pred0 = s1_exec_q(20, ix, 0, 0, 0, 7)?[0];
            let mut pok = pred0 == 0 || (scix != 0 && s1_exec_q(20, ix, 0, 0, 0, 10)?[0] as u32 == scix);
            if !pok && quals != 0 {
                let pred = pg_op(4, pred0, 0, 0)?;
                if srel != 1 {
                    let _ = s1_ast_6(30, [pred, 1, u64::from(srel), 0, 0, 0], 18, 0)?;
                }
                pok = s1_exec_q(22, pred, quals, 0, 0, 10)?[0] != 0;
            }
            let mut cc = [0i16; STAR_MAX_KEYS];
            let mut ceq = [0u32; STAR_MAX_KEYS];
            let mut csk = [0u8; STAR_MAX_KEYS * SKEY_BYTES];
            let mut cnc = 0i32;
            if pok && match_ix(ix, nk, &spec.key_attnum, &spec.key_typid, &spec.key_coll, srel, quals, &mut cc, &mut ceq, Some(&mut cnc), csk.as_mut_ptr())? {
                let td = if wtb { tb_dir(ix, cnc, spec)? } else { 0 };
                let (keep, stop, clr, dir) = lazy_pick_fallback_decision(have, wtb, td);
                if keep {
                    let mut io = S1Io {
                        a: [lz, ix, cc.as_ptr() as usize as u64, ceq.as_ptr() as usize as u64, cnc as u64, csk.as_ptr() as usize as u64],
                        i: [3, 4, i64::from(dir), 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = crate::r3_apv_ffi::s1_host::s1_exec(22, &mut io)?;
                    have = true;
                    if clr {
                        spec.ntb = 0;
                    }
                    if stop {
                        break;
                    }
                    continue;
                }
            }
            let _ = s1_exec_6(20, [0, 0, ix, 0, 0, 0], 4, 4)?;
        }
        let _ = pg_list_op(9, [ixl, 0, 0, 0, 0, 0])?;
        if !have {
            return Ok(false);
        }
    }
    let qn = pg_op(4, quals, 0, 0)?;
    if srel != 1 && qn != 0 {
        let _ = s1_ast_6(30, [qn, u64::from(srel), 1, 0, 0, 0], 18, 0)?;
    }
    let qst = if quals != 0 { s1_exec_q(3, quals, 0, 0, 0, 5)?[0] } else { 0 };
    let _ = s1_exec_6(22, [lz, qn, qst, 0, 0, 0], 3, 7)?;
    Ok(true)
}

fn lazy_shared_bind(lz: u64, estate: u64, budget: u64) -> Result<(), SiftError> {
    if estate == 0 {
        return Ok(());
    }
    let qcx = s1_exec_q(20, estate, 0, 0, 0, 18)?[0];
    if qcx == 0 {
        return Ok(());
    }
    let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
    let lz_spec = m1[1] as usize as *const SiftRsLazySpecPrefix;
    let m8 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 8)?;
    let npay = (m8[0] & 0xffff_ffff) as usize;
    let pay_att_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16;
    let lz_snap = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 10)?[1];
    let key = estate as usize;
    let mut ptrs = Vec::new();
    let mut found = false;
    LAZY_SHARED_REGS.with(|cell| {
        if let Some((_, list)) = cell.borrow().iter().find(|(k, _)| *k == key) {
            found = true;
            ptrs.extend(list.iter().rev().copied());
        }
    });
    if !found {
        let _ = s1_exec_6(22, [qcx, estate, lazy_shared_reg_gone as *const () as usize as u64, 0, 0, 0], 4, 3)?;
    }
    let mut lz_att = [0i16; STAR_MAX_PAY];
    let mut lz_cls = [0u8; STAR_MAX_PAY];
    // SAFETY: `pay_att_p` covers `npay`.
    lz_att[..npay].copy_from_slice(unsafe { opt_slice(pay_att_p, npay) });
    for p in 0..npay {
        lz_cls[p] = ((s1_exec_6(22, [lz, p as u64, 0, 0, 0, 0], 4, 7)?[0] >> 16) & 0xff) as u8;
    }
    let mut chosen = 0u64;
    let mut hit = false;
    let mut pay_mask = 0u32;
    let mut pay_map = [0i8; STAR_MAX_PAY];
    for cand in ptrs {
        // SAFETY: `cand` is a live `CLazyShared*` owned by `qcx`.
        let c = unsafe { &mut *(cand as *mut CLazyShared) };
        if (c.snapshot as usize as u64) != lz_snap || !lazy_spec_eq(&c.spec, lz_spec, true)? {
            continue;
        }
        let cur = c.npay as usize;
        if let Some(m) = lazy_shared_merge_pay(&c.pay_attnum[..cur], &c.pay_cls[..cur], &lz_att[..npay], &lz_cls[..npay]) {
            c.pay_attnum[cur..(cur + m.nadd)].copy_from_slice(&m.add_att[..m.nadd]);
            c.pay_cls[cur..(cur + m.nadd)].copy_from_slice(&m.add_cls[..m.nadd]);
            c.npay = m.new_npay as c_int;
            pay_map[..npay].copy_from_slice(&m.pay_map[..npay]);
            pay_mask = m.pay_mask;
            hit = true;
            chosen = cand as u64;
            break;
        }
    }
    if chosen == 0 {
        let (mask, eff) = lazy_shared_init_meta(npay, budget);
        let old = s1_exec_q(1, qcx, 0, 0, 0, 7)?[0];
        let sh_u64 = s1_exec_q(1, qcx, size_of::<CLazyShared>() as u64, 0, 0, 1)?[0];
        // SAFETY: `sh_u64` is freshly zero-allocated `CLazyShared`.
        let sh = unsafe { &mut *(sh_u64 as usize as *mut CLazyShared) };
        sh.cx = qcx as usize as *mut c_void;
        sh.snapshot = lz_snap as usize as *mut c_void;
        // SAFETY: `lz_spec` is valid.
        sh.spec = unsafe { *lz_spec };
        sh.spec.qual_nodes = pg_op(4, sh.spec.qual_nodes as usize as u64, 0, 0)? as usize as *mut c_void;
        sh.npay = npay as c_int;
        sh.pay_attnum[..npay].copy_from_slice(&lz_att[..npay]);
        sh.pay_cls[..npay].copy_from_slice(&lz_cls[..npay]);
        sh.cap = 64;
        sh.ht = s1_exec_q(1, qcx, (64 * size_of::<crate::r3_ajsp_ffi::star_lazy_probe::CLazySharedEnt>()) as u64, 0, 0, 1)?[0] as usize as *mut c_void;
        sh.arena_cap = 1024;
        sh.arena = s1_exec_q(1, qcx, 1024, 0, 0, 0)?[0] as usize as *mut i8;
        sh.budget = eff;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        for (p, slot) in pay_map.iter_mut().take(npay).enumerate() {
            *slot = p as i8;
        }
        pay_mask = mask;
        chosen = sh_u64;
        LAZY_SHARED_REGS.with(|cell| {
            let mut regs = cell.borrow_mut();
            if let Some((_, list)) = regs.iter_mut().find(|(k, _)| *k == key) {
                list.push(chosen as usize);
            } else {
                regs.push((key, vec![chosen as usize]));
            }
        });
    }
    // SAFETY: `shared_pay_map` covers `npay`.
    unsafe { opt_slice_mut(m8[2] as usize as *mut i8, npay).copy_from_slice(&pay_map[..npay]) };
    let qn = unsafe { (*lz_spec).qual_nodes } as usize as u64;
    let qst = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 4, 4)?[3];
    let _ = s1_exec_6(22, [lz, qn, qst, chosen, u64::from(hit), u64::from(pay_mask)], 3, 7)?;
    Ok(())
}

pub(crate) fn star_lazy_try(
    ps: u64,
    x_u64: u64,
    d: i32,
    budget: u64,
    unfiltered_fact_rows: f64,
    fact: u64,
    cx: u64,
    dim_u64: u64,
) -> Result<bool, SiftError> {
    if ps == 0 {
        return Ok(false);
    }
    // SAFETY: `x_u64` is a valid `CSiftAggExt`.
    let x = unsafe { &*(x_u64 as usize as *const CSiftAggExt) };
    let xd = &x.dim[d as usize];
    if xd.nkeys < 1 || (xd.nkeys as usize) > STAR_MAX_KEYS {
        return Ok(false);
    }
    let nk = xd.nkeys as usize;
    let lzcx = s1_exec_q(1, cx, c"sift star lazy lookup".as_ptr() as usize as u64, 0, 0, 4)?[0];
    let old = s1_exec_q(1, lzcx, 0, 0, 0, 7)?[0];
    let lz = s1_exec_6(22, [0, lzcx, 0, 0, 0, 0], 3, 11)?[0];
    let m1 = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 1)?;
    let _ = s1_exec_6(22, [x_u64, budget, m1[3], 0, 0, 0], 13, i64::from(d))?;
    let mut kcls = [0u32; STAR_MAX_KEYS];
    let mut knat = [false; STAR_MAX_KEYS];
    for k in 0..nk {
        let ki = s1_exec_6(22, [lz, k as u64, 0, 0, 0, 0], 4, 7)?[0];
        kcls[k] = ki as u8 as u32;
        knat[k] = ((ki >> 8) & 1) != 0;
    }
    // SAFETY: `m1[3]` starts with `CSiftStarShape`.
    let sh = unsafe { &*(m1[3] as usize as *const CSiftStarShape) };
    let skip_unsafe = s1_exec_q(22, ps, u64::from(xd.probed), fact, 0, 7)?[0] != 0;
    if !lazy_try_eligible(
        xd.mode as u8,
        xd.null_safe,
        xd.nkeys,
        !x.on[d as usize].is_null(),
        xd.guard_dims,
        sh.date_to_ts_mask,
        sh.dim_date_to_ts_mask,
        &kcls[..nk],
        &knat[..nk],
        skip_unsafe,
    ) {
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        let _ = s1_exec_q(1, lzcx, 0, 0, 0, 3)?;
        return Ok(false);
    }
    let pcx = s1_exec_q(1, lzcx, c"sift star lazy probe".as_ptr() as usize as u64, 0, 0, 4)?[0];
    let estate = s1_exec_q(20, ps, 0, 0, 0, 15)?[0];
    // Set `cx/dim_cx/probe_cx/snapshot/orig_budget` (`snapshot` fetched inside `star_lazy_init_ctx`).
    let _ = s1_exec_6(22, [lz, lzcx, cx, pcx, ps, budget], 4, 0)?;
    let _ = s1_exec_6(22, [lz, xd.npay as u64, 0, 0, 0, 0], 4, 6)?;
    // SAFETY: `m1[1]` is `&mut lz->spec`.
    let spec = unsafe { &mut *(m1[1] as usize as *mut SiftRsLazySpecPrefix) };
    spec.nkeys = xd.nkeys;
    for k in 0..nk {
        spec.key_cls[k] = kcls[k] as u8;
    }
    let pay_att_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *mut i16;
    let mut ok = false;
    let mut heap = 0u64;
    if xd.probed {
        let (inner_v, outer_v, _) = s1_special_vars()?;
        let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
        let (pss, nodes) = collect_chain(ps, true)?;
        if let Some(ch) = classify_probed_chain(&nodes) {
            let join = pss[ch.join_idx];
            let limit_ps = pss[ch.limit_idx];
            let sort_ps = if ch.sort_idx >= 0 { pss[ch.sort_idx as usize] } else { 0 };
            let inner = pss[ch.scan_idx];
            let outer_j = s1_exec_q(22, join, 0, 0, 0, 0)?[1];
            let veto = outer_j != 0 && s1_exec_6(22, [outer_j, 0, 0, 0, 0, 0], 1, 1)?[0] != 0;
            if !veto {
                let sc2 = s1_exec_6(22, [inner, 0, 0, 0, 0, 0], 1, 2)?;
                let srel = sc2[0] as u32;
                heap = sc2[2];
                let sc3 = s1_exec_6(22, [inner, 0, 0, 0, 0, 0], 1, 3)?;
                let pix = sc3[0];
                spec.dir = sc3[3] as u32 as i32;
                let (iqo, pq) = if sc3[2] != 0 && s1_exec_q(22, inner, 0, 0, 0, 0)?[0] & 0xff == 2 {
                    let pq0 = s1_exec_6(20, [inner, 0, 0, 0, 0, 0], 1, 1)?[0];
                    (s1_exec_q(22, sc3[1], sc3[2], 0, 0, 9)?[0], s1_exec_q(22, pq0, sc3[2], 0, 0, 9)?[0])
                } else {
                    (sc3[1], sc3[2])
                };
                let nest_params = s1_exec_6(22, [join, 0, 0, 0, 0, 0], 1, 2)?[1];
                let nnp = pg_op(1, nest_params, 0, 0)? as i64;
                let mut quals = 0u64;
                let mut mk = 0u32;
                for qi in 0..(pg_op(1, iqo, 0, 0)? as i64) {
                    let q = pg_op(2, iqo, 0, qi)?;
                    let mut isk = false;
                    if pg_op(9, q, 0, 0)? == TAG_OPEXPR {
                        let args = pg_op(12, q, 0, 1)?;
                        if pg_op(1, args, 0, 0)? == 2 {
                            let opno = pg_op(12, q, 0, 0)? as u32;
                            for side in 0..2 {
                                if isk { break; }
                                let v = pg_op(5, pg_op(2, args, 0, side)?, 0, 0)?;
                                let prm = pg_op(5, pg_op(2, args, 0, 1 - side)?, 0, 0)?;
                                if prm == 0 || pg_op(9, prm, 0, 0)? != TAG_PARAM || v == 0 || pg_op(9, v, 0, 0)? != TAG_VAR {
                                    continue;
                                }
                                let pp = pg_op(19, prm, 0, 0)?;
                                if (pp & 0xff) != PARAM_EXEC { continue; }
                                let pid = ((pp >> 8) & 0xffff) as i16 as i32;
                                let vp = pg_op(10, v, 0, 0)?;
                                let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                                let vt = pg_op(10, v, 0, 1)? as u32;
                                if vno != srel || vatt <= 0 || opno != s1_exec_q(22, u64::from(vt), 0, 0, 0, 11)?[0] as u32 {
                                    continue;
                                }
                                let mut nlp_att = -1i16;
                                for ni in 0..nnp {
                                    let nli = s1_exec_6(22, [pg_op(2, nest_params, 0, ni)?, 0, 0, 0, 0, 0], 1, 7)?;
                                    if nli[0] as i32 == pid {
                                        nlp_att = nli[1] as i16;
                                        break;
                                    }
                                }
                                if nlp_att < 0 { continue; }
                                for k in 0..nk {
                                    let kv = trace_var(ps, join, xd.kcol[k])?;
                                    if kv != 0 {
                                        let kvp = pg_op(10, kv, 0, 0)?;
                                        if (kvp & 0xffff) as u32 == outer16 && ((kvp >> 16) & 0xffff) as i16 == nlp_att {
                                            spec.key_attnum[k] = vatt;
                                            spec.key_typid[k] = pg_op(6, u64::from(vt), 0, 3)? as u32;
                                            spec.key_coll[k] = pg_op(10, v, 0, 2)? as u32;
                                            mk |= 1u32 << k;
                                            isk = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !isk {
                        quals = pg_list_op(3, [quals, q, 0, 0, 0, 0])?;
                    }
                }
                ok = mk == (1u32 << nk) - 1;
                for k in 0..nk {
                    ok &= lazy_key_type_ok(spec.key_typid[k]);
                }
                let inner_j = s1_exec_q(22, join, 0, 0, 0, 0)?[2];
                for p in 0..(xd.npay as usize) {
                    if !ok { break; }
                    let v0 = trace_var(ps, join, xd.pcol[p])?;
                    if v0 == 0 || (pg_op(10, v0, 0, 0)? & 0xffff) as u32 != inner16 {
                        ok = false;
                        break;
                    }
                    let v1 = trace_var(inner_j, inner, ((pg_op(10, v0, 0, 0)? >> 16) & 0xffff) as i16)?;
                    let v = s1_exec_q(22, inner, v1, 0, 0, 8)?[0];
                    if v == 0 { ok = false; break; }
                    let vp = pg_op(10, v, 0, 0)?;
                    let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                    if vno != srel || vatt <= 0 { ok = false; } else {
                        // SAFETY: `p < STAR_MAX_PAY`.
                        unsafe { *pay_att_p.add(p) = vatt };
                    }
                }
                quals = pg_list_op(6, [quals, pg_list_op(7, [pq, 0, 0, 0, 0, 0])?, 0, 0, 0, 0])?;
                if ok && sort_ps != 0 {
                    ok = extract_tb(lz, spec, sort_ps, inner, srel, 0)?;
                }
                if ok {
                    let scix = s1_exec_q(20, pix, 0, 0, 0, 10)?[0] as u32;
                    ok = pick_ix(lz, spec, heap, limit_ps, inner, srel, scix, pix, true, sort_ps != 0, quals)?;
                }
            }
        }
    } else {
        let (pss, nodes) = collect_chain(ps, false)?;
        if let Some(ch) = classify_unprobed_chain(&nodes, xd.first_row) {
            let ups = if ch.uniq_idx >= 0 { pss[ch.uniq_idx as usize] } else { 0 };
            let sps = if ch.sort_idx >= 0 { pss[ch.sort_idx as usize] } else { 0 };
            let cur = pss[ch.scan_idx];
            let sc2 = s1_exec_6(22, [cur, 0, 0, 0, 0, 0], 1, 2)?;
            let srel = sc2[0] as u32;
            heap = sc2[2];
            if heap != 0 {
                let hsz = s1_exec_6(22, [heap, 0, 0, 0, 0, 0], 2, 5)?;
                ok = lazy_heap_size_ok(f64::from_bits(hsz[1]), hsz[0] as u32);
            }
            for k in 0..nk {
                if !ok { break; }
                let v = s1_exec_q(22, cur, trace_var(ps, cur, xd.kcol[k])?, 0, 0, 8)?[0];
                if v == 0 { ok = false; break; }
                let vp = pg_op(10, v, 0, 0)?;
                let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                let bt = pg_op(6, pg_op(10, v, 0, 1)?, 0, 3)? as u32;
                if vno != srel || vatt <= 0 || !lazy_key_type_ok(bt) {
                    ok = false;
                } else {
                    spec.key_attnum[k] = vatt;
                    spec.key_typid[k] = bt;
                    spec.key_coll[k] = pg_op(10, v, 0, 2)? as u32;
                }
            }
            for p in 0..(xd.npay as usize) {
                if !ok { break; }
                let v = s1_exec_q(22, cur, trace_var(ps, cur, xd.pcol[p])?, 0, 0, 8)?[0];
                if v == 0 { ok = false; break; }
                let vp = pg_op(10, v, 0, 0)?;
                let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                if vno != srel || vatt <= 0 { ok = false; } else {
                    // SAFETY: `p < STAR_MAX_PAY`.
                    unsafe { *pay_att_p.add(p) = vatt };
                }
            }
            if ok && ups != 0 {
                let ui = s1_exec_6(22, [ups, 0, 0, 0, 0, 0], 1, 6)?;
                if ui[0] as i32 != xd.nkeys || !cols_match(spec, ups, cur, srel, ui[1], xd.nkeys)? {
                    ok = false;
                }
            }
            if ok && sps != 0 {
                let si = s1_exec_6(22, [sps, 0, 0, 0, 0, 0], 1, 4)?;
                ok = (si[0] as i32) >= xd.nkeys && cols_match(spec, sps, cur, srel, si[1], xd.nkeys)? && extract_tb(lz, spec, sps, cur, srel, xd.nkeys)?;
            }
            if ok {
                let cur_tag = s1_exec_q(22, cur, 0, 0, 0, 0)?[0] & 0xff;
                let sc3 = s1_exec_6(22, [cur, 0, 0, 0, 0, 0], 1, 3)?;
                let mut quals = pg_list_op(7, [s1_exec_6(20, [cur, 0, 0, 0, 0, 0], 1, 1)?[0], 0, 0, 0, 0, 0])?;
                let mut scix = 0u32;
                if cur_tag == 1 {
                    quals = pg_list_op(6, [quals, pg_list_op(7, [sc3[1], 0, 0, 0, 0, 0])?, 0, 0, 0, 0])?;
                    scix = s1_exec_q(20, sc3[0], 0, 0, 0, 10)?[0] as u32;
                } else if cur_tag == 2 {
                    quals = s1_exec_q(22, quals, sc3[2], 0, 0, 9)?[0];
                    quals = pg_list_op(6, [quals, s1_exec_q(22, sc3[1], sc3[2], 0, 0, 9)?[0], 0, 0, 0, 0])?;
                    scix = s1_exec_q(20, sc3[0], 0, 0, 0, 10)?[0] as u32;
                } else if cur_tag == 4 {
                    quals = pg_list_op(6, [quals, pg_list_op(7, [sc3[1], 0, 0, 0, 0, 0])?, 0, 0, 0, 0])?;
                    if sc3[3] != 0 {
                        scix = s1_exec_q(20, sc3[3], 0, 0, 0, 10)?[0] as u32;
                    }
                }
                if ups != 0 && sps == 0 {
                    if sc3[0] == 0 {
                        ok = false;
                    } else {
                        spec.dir = sc3[3] as u32 as i32;
                        ok = pick_ix(lz, spec, heap, 0, 0, srel, scix, sc3[0], false, false, quals)?;
                    }
                } else {
                    ok = pick_ix(lz, spec, heap, 0, 0, srel, scix, 0, true, spec.ntb > 0, quals)?;
                }
            }
        }
    }
    let reltuples = if heap != 0 { f64::from_bits(s1_exec_6(22, [heap, 0, 0, 0, 0, 0], 2, 5)?[1]) } else { 0.0 };
    if !ok || !lazy_fact_ratio_ok(unfiltered_fact_rows, reltuples) {
        let _ = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 3)?;
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
        return Ok(false);
    }
    let ix_rel = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 10)?[2];
    spec.heap_relid = s1_exec_q(20, heap, 0, 0, 0, 10)?[0] as u32;
    spec.index_relid = s1_exec_q(20, ix_rel, 0, 0, 0, 10)?[0] as u32;
    let idx_col_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 5)?[1] as usize as *const i16;
    let lc = (spec.nconst + spec.nkeys - 1) as usize;
    let indopt = unsafe { *opt_slice(s1_exec_6(22, [ix_rel, 0, 0, 0, 0, 0], 2, 0)?[2] as usize as *const i16, lc + 1).get_unchecked(lc) };
    let mut col_to_key = [0u8; STAR_MAX_KEYS];
    let (ok_r, lk) = lazy_col_to_key_and_range_ok(
        spec.dir,
        spec.nconst,
        spec.nkeys,
        // SAFETY: `idx_col_p` covers `nk`.
        unsafe { opt_slice(idx_col_p, nk) },
        &kcls[..nk],
        indopt,
        &mut col_to_key[..nk],
    );
    let c2k_p = s1_exec_6(22, [lz, 0, 0, 0, 0, 0], 3, 8)?[1] as usize as *mut u8;
    // SAFETY: `c2k_p` covers `nk`.
    unsafe { opt_slice_mut(c2k_p, nk).copy_from_slice(&col_to_key[..nk]) };
    if ok_r {
        let kt = spec.key_typid[lk];
        let ge = s1_exec_6(22, [ix_rel, lc as u64, u64::from(kt), BT_GE_STRATEGY, 0, 0], 2, 4)?[0];
        let le = s1_exec_6(22, [ix_rel, lc as u64, u64::from(kt), BT_LE_STRATEGY, 0, 0], 2, 4)?[0];
        if ge != 0 && le != 0 {
            let _ = s1_exec_6(22, [lz, ge, le, 0, 0, 0], 3, 9)?;
        }
    }
    lazy_shared_bind(lz, estate, budget)?;
    let sh_ptr = s1_exec_6(22, [lz, ps, cx, dim_u64, u64::from(xd.probed), 0], 3, 2)?[0];
    let _ = s1_exec_q(1, cx, 0, 0, 0, 7)?;
    // SAFETY: `dim_u64` and `sh_ptr` are valid pointers.
    unsafe {
        let dim = &mut *(dim_u64 as usize as *mut CSiftStarDim);
        sift_star_dim_init(dim, sh_ptr as usize as *const CSiftStarShape);
        dim.dense = false;
        dim.unique_keys = true;
        dim.finished = true;
        dim.lazy = lz as usize as *mut c_void;
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(true)
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_try(
    ps: *mut c_void,
    x: *const c_void,
    d: c_int,
    budget: u64,
    unfiltered_fact_rows: f64,
    fact: *const c_void,
    cx: *mut c_void,
    dim: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            star_lazy_try(
                ps as usize as u64,
                x as usize as u64,
                d,
                budget,
                unfiltered_fact_rows,
                fact as usize as u64,
                cx as usize as u64,
                dim as usize as u64,
            )
        })
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_close(lz: *mut c_void) {
    if !lz.is_null() {
        // SAFETY: forwards to guarded Rust implementation.
        unsafe { s1_pg_call((), || { let _ = s1_exec_6(22, [lz as usize as u64, 0, 0, 0, 0, 0], 3, 3)?; Ok(()) }) };
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_same(a: *const c_void, b: *const c_void) -> bool {
    if a.is_null() || b.is_null() {
        return a == b;
    }
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let sa = s1_exec_6(22, [a as usize as u64, 0, 0, 0, 0, 0], 3, 1)?[1] as usize as *const SiftRsLazySpecPrefix;
            let sb = s1_exec_6(22, [b as usize as u64, 0, 0, 0, 0, 0], 3, 1)?[1] as usize as *const SiftRsLazySpecPrefix;
            lazy_spec_eq(sa, sb, false)
        })
    }
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_lazy_same_pay(a: *const c_void, pa: c_int, b: *const c_void, pb: c_int) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: forwards to guarded Rust implementation.
    unsafe {
        s1_pg_call(false, || {
            let (au, bu) = (a as usize as u64, b as usize as u64);
            let na = (s1_exec_6(22, [au, 0, 0, 0, 0, 0], 3, 8)?[0] & 0xffff_ffff) as i32;
            let nb = (s1_exec_6(22, [bu, 0, 0, 0, 0, 0], 3, 8)?[0] & 0xffff_ffff) as i32;
            let aa = if pa >= 0 && pa < na {
                *(s1_exec_6(22, [au, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16).add(pa as usize)
            } else { 0 };
            let ab = if pb >= 0 && pb < nb {
                *(s1_exec_6(22, [bu, 0, 0, 0, 0, 0], 3, 5)?[0] as usize as *const i16).add(pb as usize)
            } else { 0 };
            Ok(lazy_same_pay(na, pa, aa, nb, pb, ab))
        })
    }
}
