//! Full Rust implementation of `src/agg/star/ffi.h`, replacing `agg_plan_star_lazy.c`
//! (852 LOC) and backed by safe `sift_cost::star_lazy`.

#[cfg(feature = "host-pg")]
pub mod exec;

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_cost::star::dim_cost::STAR_MAX_PAY;
use sift_cost::star::lazy::LazyChainNode;
use sift_cost::star::lazy::LazySpecIr;
use sift_cost::star::lazy::classify_probed_chain;
use sift_cost::star::lazy::classify_unprobed_chain;
use sift_cost::star::lazy::cols_match_keys;
use sift_cost::star::lazy::index_matches_tiebreak;
use sift_cost::star::lazy::lazy_col_to_key_and_range_ok;
use sift_cost::star::lazy::lazy_fact_ratio_ok;
use sift_cost::star::lazy::lazy_heap_size_ok;
use sift_cost::star::lazy::lazy_key_type_ok;
use sift_cost::star::lazy::lazy_pick_fallback_decision;
use sift_cost::star::lazy::lazy_same_pay;
use sift_cost::star::lazy::lazy_shared_init_meta;
use sift_cost::star::lazy::lazy_shared_merge_pay;
use sift_cost::star::lazy::lazy_spec_equal;
use sift_cost::star::lazy::lazy_try_eligible;
use sift_host::SiftError;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::{pg_bool, pg_op};
use crate::plan::s1::host::{
    S1Io, pg_list_op, s1_ast_6, s1_exec_6, s1_exec_q, s1_pg_call, s1_special_vars,
};
use crate::plan::star::exec::sift_star_dim_init;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

use crate::plan::consts::{PARAM_EXEC_WORD as PARAM_EXEC, TAG_OPEXPR};
use crate::plan::consts::{TAG_PARAM, TAG_VAR};
const BT_GE_STRATEGY: u64 = 4;
const BT_LE_STRATEGY: u64 = 2;
use crate::plan::consts::FORWARD_SCAN_INT as FORWARD_SCAN;
use crate::plan::consts::SKEY_BYTES;

/// C-ABI mirror of `LazySpec` (`src/agg/star/ffi.h`).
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

/// C-ABI mirror of `LazyShared` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CLazyShared {
    pub next: *mut CLazyShared,
    pub cx: *mut c_void,
    pub snapshot: *mut sift_abi::HostSnap,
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

fn lazy_spec_eq(
    a: *const SiftRsLazySpecPrefix,
    b: *const SiftRsLazySpecPrefix,
    check_kcls: bool,
) -> Result<bool, SiftError> {
    // SAFETY: `a` and `b` are valid `SiftRsLazySpecPrefix` pointers.
    let (sa, sb) = unsafe { (*a, *b) };
    let qeq = pg_bool(
        3,
        sa.qual_nodes as usize as u64,
        sb.qual_nodes as usize as u64,
        0,
    )?;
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
    let call_match = |off: i32,
                      ic_p: &mut [i16; STAR_MAX_KEYS],
                      eq_p: &mut [u32; STAR_MAX_KEYS]|
     -> Result<bool, SiftError> {
        let mut io = S1Io {
            a: [
                ix,
                off as u64,
                nk as u64,
                ka.as_ptr() as usize as u64,
                kt.as_ptr() as usize as u64,
                kc.as_ptr() as usize as u64,
            ],
            i: [
                2,
                2,
                ic_p.as_mut_ptr() as usize as i64,
                eq_p.as_mut_ptr() as usize as i64,
            ],
            f: [0.0; 4],
            out: [0; 4],
        };
        Ok(crate::plan::s1::host::s1_exec(22, &mut io)? != 0)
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
        let sk_p = if csk.is_null() {
            0
        } else {
            csk as usize as u64 + (c as usize * SKEY_BYTES) as u64
        };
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

fn extract_tb(
    lz: u64,
    spec: &mut SiftRsLazySpecPrefix,
    sp: u64,
    scp: u64,
    srel: u32,
    start: i32,
) -> Result<bool, SiftError> {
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
        let _ = s1_exec_6(
            22,
            [
                lz,
                i as u64,
                u64::from(ops[k]),
                u64::from(colls[k]),
                u64::from(nfs[k]),
                0,
            ],
            3,
            0,
        )?;
    }
    Ok(true)
}

fn cols_match(
    spec: &SiftRsLazySpecPrefix,
    top: u64,
    scp: u64,
    srel: u32,
    cols_ptr: u64,
    nk: i32,
) -> Result<bool, SiftError> {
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
    Ok(cols_match_keys(
        &spec.key_attnum[..(nk as usize)],
        &atts[..(nk as usize)],
    ))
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
        && match_ix(
            pix,
            nk,
            &spec.key_attnum,
            &spec.key_typid,
            &spec.key_coll,
            srel,
            quals,
            &mut ic,
            &mut eq,
            Some(&mut spec.nconst),
            arrs[3] as usize as *mut u8,
        )?
    {
        // SAFETY: `idx_col`/`key_eq_proc` hold `STAR_MAX_KEYS`.
        unsafe {
            opt_slice_mut(arrs[1] as usize as *mut i16, STAR_MAX_KEYS).copy_from_slice(&ic);
            opt_slice_mut(arrs[2] as usize as *mut u32, STAR_MAX_KEYS).copy_from_slice(&eq);
        }
        let md = if wtb {
            tb_dir(pix, spec.nconst, spec)?
        } else {
            0
        };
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
            let mut pok =
                pred0 == 0 || (scix != 0 && s1_exec_q(20, ix, 0, 0, 0, 10)?[0] as u32 == scix);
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
            if pok
                && match_ix(
                    ix,
                    nk,
                    &spec.key_attnum,
                    &spec.key_typid,
                    &spec.key_coll,
                    srel,
                    quals,
                    &mut cc,
                    &mut ceq,
                    Some(&mut cnc),
                    csk.as_mut_ptr(),
                )?
            {
                let td = if wtb { tb_dir(ix, cnc, spec)? } else { 0 };
                let (keep, stop, clr, dir) = lazy_pick_fallback_decision(have, wtb, td);
                if keep {
                    let mut io = S1Io {
                        a: [
                            lz,
                            ix,
                            cc.as_ptr() as usize as u64,
                            ceq.as_ptr() as usize as u64,
                            cnc as u64,
                            csk.as_ptr() as usize as u64,
                        ],
                        i: [3, 4, i64::from(dir), 0],
                        f: [0.0; 4],
                        out: [0; 4],
                    };
                    let _ = crate::plan::s1::host::s1_exec(22, &mut io)?;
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
    let qst = if quals != 0 {
        s1_exec_q(3, quals, 0, 0, 0, 5)?[0]
    } else {
        0
    };
    let _ = s1_exec_6(22, [lz, qn, qst, 0, 0, 0], 3, 7)?;
    Ok(true)
}

pub use crate::plan::star::lazy::exec::{
    sift_star_lazy_close, sift_star_lazy_same, sift_star_lazy_same_pay,
};
