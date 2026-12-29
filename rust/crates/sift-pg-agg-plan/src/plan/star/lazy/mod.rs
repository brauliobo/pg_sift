#[cfg(feature = "host-pg")]
pub mod exec;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::pg_fields;
use crate::plan::consts::{PARAM_EXEC_WORD as PARAM_EXEC, TAG_OPEXPR};
use crate::plan::consts::{TAG_PARAM, TAG_VAR};
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_lazy;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::host::{s1_pg_call, s1_special_vars};
use crate::plan::s1::qual;
use crate::plan::star::exec::sift_star_dim_init;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_cost::star::dim_cost::{STAR_MAX_KEYS, STAR_MAX_PAY};
use sift_cost::star::lazy::{
    IndexMatchesTiebreakArgs, LazyChainNode, LazySpecIr, classify_probed_chain,
    classify_unprobed_chain, cols_match_keys, index_matches_tiebreak, lazy_col_to_key_and_range_ok,
    lazy_fact_ratio_ok, lazy_heap_size_ok, lazy_key_type_ok, lazy_pick_fallback_decision,
    lazy_same_pay, lazy_shared_init_meta, lazy_shared_merge_pay, lazy_spec_equal,
    lazy_try_eligible,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_core::sys::crt::host_cb as native_ast;
const BT_GE_STRATEGY: u64 = 4;
const BT_LE_STRATEGY: u64 = 2;
use crate::plan::consts::{FORWARD_SCAN_INT as FORWARD_SCAN, SKEY_BYTES};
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
sift_pg_base::pg_backend_local! {
    static LAZY_SHARED_REGS: RefCell<Vec<(usize, Vec<usize>)>> = const { RefCell::new(Vec::new()) };
    static LAZY_PERSIST_REGS: RefCell<Vec<PersistLazyEnt>> = const { RefCell::new(Vec::new()) };
}
pub(super) struct PersistLazyEnt {
    pub cx: *mut sift_abi::HostMemCtx,
    pub sh: *mut CLazyShared,
    pub userid: u32,
    pub rel_hash: u32,
    pub index_hash: u32,
    pub heap_loc: sift_abi::ffi::CRelFileLocator,
    pub btree_loc: sift_abi::ffi::CRelFileLocator,
    pub journal_index: u32,
    pub journal_loc: sift_abi::ffi::CRelFileLocator,
    pub stamp: sift_abi::ffi::CSiftConnStamp,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub stale: bool,
}
pub(crate) fn lazy_persist_inval(hash: u32) {
    LAZY_PERSIST_REGS.with(|cell| {
        for ent in cell.borrow_mut().iter_mut() {
            if hash == 0 || ent.rel_hash == hash || ent.index_hash == hash {
                ent.stale = true;
            }
        }
    });
}
#[inline]
pub(super) fn lazy_loc_eq(
    a: &sift_abi::ffi::CRelFileLocator,
    b: &sift_abi::ffi::CRelFileLocator,
) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
unsafe extern "C" fn lazy_shared_reg_gone(arg: *mut c_void) {
    let key = arg as usize;
    LAZY_SHARED_REGS.with(|cell| cell.borrow_mut().retain(|(k, _)| *k != key));
}
fn lazy_spec_eq(
    a: *const SiftRsLazySpecPrefix,
    b: *const SiftRsLazySpecPrefix,
    check_kcls: bool,
) -> Result<bool, SiftError> {
    let (sa, sb) = unsafe { (*a, *b) };
    let qeq = native_ast::equal(sa.qual_nodes as *const _, sb.qual_nodes as *const _)? != 0;
    Ok(lazy_spec_equal(&sa.into(), &sb.into(), check_kcls, qeq))
}
fn collect_chain(
    mut ps: *mut sift_abi::PgNode,
    probed: bool,
) -> Result<(Vec<*mut sift_abi::PgNode>, Vec<LazyChainNode>), SiftError> {
    let (mut pss, mut nodes) = (Vec::new(), Vec::new());
    while !ps.is_null() && pss.len() < 32 {
        let info = star_lazy::planstate_plan_fields(ps)?;
        let tag = (info.0 & 0xff) as u8;
        let flags = ((info.0 >> 8) & 0xff) as u8;
        pss.push(ps);
        nodes.push(LazyChainNode { tag, flags });
        if tag == 1 || tag == 2 || (!probed && (tag == 3 || tag == 4)) {
            break;
        }
        ps = if probed && tag == 5 {
            info.2 as usize as *mut sift_abi::PgNode
        } else if info.3 != 0 {
            info.3 as usize as *mut sift_abi::PgNode
        } else {
            info.1 as usize as *mut sift_abi::PgNode
        };
    }
    Ok((pss, nodes))
}
fn trace_var(
    mut ps: *mut sift_abi::PgNode,
    stop: *mut sift_abi::PgNode,
    mut resno: i16,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (inner_v, outer_v, _) = s1_special_vars()?;
    let (inner16, outer16) = (inner_v & 0xffff, outer_v & 0xffff);
    loop {
        let te = star_lazy::tle_by_resno(ps, resno as u16 as u64)?.cast::<PgNode>();
        if te.is_null() {
            return Ok(ptr::null_mut());
        }
        let e = pg_fields::strip((pg_fields::target_expr(te.cast_const())).cast_const())
            .cast::<PgNode>();
        if e.is_null() || pg_fields::tag(e.cast_const()) != TAG_VAR {
            return Ok(ptr::null_mut());
        }
        let vp = pg_fields::var_info(e.cast_const());
        let vno = (vp & 0xffff) as u32;
        let vatt = ((vp >> 16) & 0xffff) as i16;
        let vls = (vp >> 32) & 0xffff;
        let no_null = ((vp >> 48) & 1) != 0;
        if vls != 0 || !no_null {
            return Ok(ptr::null_mut());
        }
        if ps == stop {
            return Ok(e.cast());
        }
        let info = star_lazy::planstate_plan_fields(ps)?;
        if info.3 != 0 {
            let srel = (info.0 >> 16) as u32;
            if vno != srel {
                return Ok(ptr::null_mut());
            }
            ps = info.3 as usize as *mut sift_abi::PgNode;
        } else if vno == outer16 && info.1 != 0 {
            ps = info.1 as usize as *mut sift_abi::PgNode;
        } else if vno == inner16 && info.2 != 0 {
            ps = info.2 as usize as *mut sift_abi::PgNode;
        } else {
            return Ok(ptr::null_mut());
        }
        resno = vatt;
    }
}
struct MatchIxArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    ix: *mut sift_abi::PgNode,
    nk: i32,
    ka: &'a0 [i16],
    kt: &'a1 [u32],
    kc: &'a2 [u32],
    srel: u32,
    sq: *mut sift_abi::PgNode,
    ic: &'a3 mut [i16; STAR_MAX_KEYS],
    eq: &'a4 mut [u32; STAR_MAX_KEYS],
    nco: Option<&'a5 mut i32>,
    csk: *mut u8,
}
fn match_ix(
    MatchIxArgs {
        ix,
        nk,
        ka,
        kt,
        kc,
        srel,
        sq,
        ic,
        eq,
        nco,
        csk,
    }: MatchIxArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    let hdr = star_lazy::index_shape(ix)?;
    let nka = ((hdr.0 as usize as u64) & 0xffff_ffff) as i32;
    let ok_bt = ((hdr.0 as usize as u64) >> 32) != 0;
    if !ok_bt || nka < nk {
        return Ok(false);
    }
    let call_match = |off: i32,
                      ic_p: &mut [i16; STAR_MAX_KEYS],
                      eq_p: &mut [u32; STAR_MAX_KEYS]|
     -> Result<bool, SiftError> {
        Ok(star_lazy::match_index_keys(
            ix,
            off as u64,
            nk as u64,
            ka.as_ptr().cast_mut().cast::<c_void>().cast(),
            kt.as_ptr().cast_mut().cast::<c_void>().cast(),
            kc.as_ptr().cast_mut().cast::<c_void>().cast(),
            ic_p.as_mut_ptr() as usize as i64,
            eq_p.as_mut_ptr() as usize as i64,
        )? != 0)
    };
    if call_match(0, ic, eq)? {
        if let Some(p) = nco {
            *p = 0;
        }
        return Ok(true);
    }
    let Some(nco_out) = nco else { return Ok(false) };
    if sq.is_null() {
        return Ok(false);
    }
    let indkey = unsafe { opt_slice(hdr.1.cast::<i16>(), nka as usize) };
    let (mut ixe, mut eidx, mut le) = (ptr::null_mut::<PgList>(), 0i64, false);
    let mut c = 0i32;
    while (c as usize) < STAR_MAX_KEYS && c + 1 + nk <= nka {
        let mut ie = ptr::null_mut::<sift_abi::PgNode>();
        if indkey[c as usize] == 0 {
            if !le {
                ixe = star_lazy::index_expressions(ix)?.cast();
                le = true;
            }
            if eidx >= pg_fields::length(ixe.cast_const()) as i64 {
                break;
            }
            ie = (native_ast::copy((pg_fields::nth(ixe.cast_const(), eidx)).cast())? as usize
                as *mut sift_abi::PgNode)
                .cast();
            eidx += 1;
            if srel != 1 {
                let _ = qual::change_vars(ie.cast(), 1, u64::from(srel))?;
            }
        }
        let sk_p = if csk.is_null() {
            0
        } else {
            csk as usize as u64 + (c as usize * SKEY_BYTES) as u64
        };
        if star_lazy::star_lazy_match_const_col(
            ix,
            c as u64,
            ie.cast(),
            u64::from(srel),
            sq,
            sk_p as usize as *mut sift_abi::PgNode,
        )? == 0
        {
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
fn tb_dir(
    ix: *mut sift_abi::PgNode,
    nconst: i32,
    spec: &SiftRsLazySpecPrefix,
) -> Result<i32, SiftError> {
    let hdr = star_lazy::index_shape(ix)?;
    let nka = ((hdr.0 as usize as u64) & 0xffff_ffff) as i32;
    let off = (nconst + spec.nkeys) as usize;
    let ntb = spec.ntb;
    if ntb <= 0 || nka < (off as i32) + ntb {
        return Ok(0);
    }
    let n = ntb as usize;
    let mut st = [0i32; STAR_MAX_KEYS];
    for i in 0..n {
        st[i] = star_lazy::strategy(u64::from(spec.tb_op[i]), ix, (off + i) as u64)? as i32;
    }
    let (ik, io_s, ic) = unsafe {
        (
            opt_slice(hdr.1.cast::<i16>().add(off), n),
            opt_slice(hdr.2.cast::<i16>().add(off), n),
            opt_slice(hdr.3.cast::<u32>().add(off), n),
        )
    };
    Ok(index_matches_tiebreak(IndexMatchesTiebreakArgs {
        indnkeyatts: nka,
        nconst,
        nkeys: spec.nkeys,
        ntb,
        indkeys: ik,
        indopts: io_s,
        indcolls: ic,
        strats: &st[..n],
        tb_attnums: &spec.tb_attnum[..n],
        tb_colls: &spec.tb_coll[..n],
        tb_nulls_first: &spec.tb_nulls_first[..n],
    }))
}
fn extract_tb(
    lz: *mut sift_abi::PgNode,
    spec: &mut SiftRsLazySpecPrefix,
    sp: *mut sift_abi::PgNode,
    scp: *mut sift_abi::PgNode,
    srel: u32,
    start: i32,
) -> Result<bool, SiftError> {
    let si = star_lazy::star_lazy_planstate_plan_fields_1_4(sp)?;
    let num_cols = si.0 as i32;
    let ntb = num_cols - start;
    if ntb < 0 || (ntb as usize) > STAR_MAX_KEYS {
        return Ok(false);
    }
    let nf_p = star_lazy::star_lazy_planstate_plan_fields_1_5(sp)?.cast::<bool>();
    let (cols, ops, colls, nfs) = unsafe {
        (
            opt_slice(si.1 as usize as *const i16, num_cols as usize),
            opt_slice(si.2 as usize as *const u32, num_cols as usize),
            opt_slice(si.3 as usize as *const u32, num_cols as usize),
            opt_slice(nf_p, num_cols as usize),
        )
    };
    spec.ntb = ntb;
    for i in 0..(ntb as usize) {
        let k = start as usize + i;
        let tv = trace_var(sp, scp, cols[k])?;
        let v = star_lazy::star_lazy_resolve_ios_var(scp, tv)?.cast::<PgNode>();
        if v.is_null() {
            return Ok(false);
        }
        let vp = pg_fields::var_info(v.cast_const());
        let (vno, vatt) = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
        if vno != srel || vatt <= 0 {
            return Ok(false);
        }
        spec.tb_attnum[i] = vatt;
        spec.tb_op[i] = ops[k];
        spec.tb_coll[i] = colls[k];
        spec.tb_nulls_first[i] = nfs[k];
        let _ = star_lazy::sort_support(
            lz,
            i as u64,
            u64::from(ops[k]),
            u64::from(colls[k]),
            u64::from(nfs[k]),
        )?;
    }
    Ok(true)
}
fn cols_match(
    spec: &SiftRsLazySpecPrefix,
    top: *mut sift_abi::PgNode,
    scp: *mut sift_abi::PgNode,
    srel: u32,
    cols_ptr: u64,
    nk: i32,
) -> Result<bool, SiftError> {
    let mut atts = [0i16; STAR_MAX_KEYS];
    let cols = unsafe { opt_slice(cols_ptr as usize as *const i16, nk as usize) };
    for i in 0..(nk as usize) {
        let tv = trace_var(top, scp, cols[i])?;
        let v = star_lazy::star_lazy_resolve_ios_var(scp, tv)?.cast::<PgNode>();
        if v.is_null() {
            return Ok(false);
        }
        let vp = pg_fields::var_info(v.cast_const());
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
pub(crate) struct PickIxArgs<'a0> {
    pub(crate) lz: *mut sift_abi::PgNode,
    pub(crate) spec: &'a0 mut SiftRsLazySpecPrefix,
    pub(crate) heap: *mut sift_abi::PgNode,
    pub(crate) limit_ps: *mut sift_abi::PgNode,
    pub(crate) iss_ps: *mut sift_abi::PgNode,
    pub(crate) srel: u32,
    pub(crate) scix: u32,
    pub(crate) pix: *mut sift_abi::PgNode,
    pub(crate) fb: bool,
    pub(crate) wtb: bool,
    pub(crate) quals: *mut PgNode,
}
fn pick_ix(
    PickIxArgs {
        lz,
        spec,
        heap,
        limit_ps,
        iss_ps,
        srel,
        scix,
        pix,
        fb,
        wtb,
        quals,
    }: PickIxArgs<'_>,
) -> Result<bool, SiftError> {
    let arrs = star_lazy::starlazy_idx_col_fields(lz)?;
    let (mut have, mut tbm) = (false, false);
    let nk = spec.nkeys;
    let mut ic = [0i16; STAR_MAX_KEYS];
    let mut eq = [0u32; STAR_MAX_KEYS];
    if !pix.is_null()
        && match_ix(MatchIxArgs {
            ix: pix,
            nk,
            ka: &spec.key_attnum,
            kt: &spec.key_typid,
            kc: &spec.key_coll,
            srel,
            sq: quals.cast(),
            ic: &mut ic,
            eq: &mut eq,
            nco: Some(&mut spec.nconst),
            csk: arrs[3].cast(),
        })?
    {
        unsafe {
            opt_slice_mut(arrs[1].cast::<i16>(), STAR_MAX_KEYS).copy_from_slice(&ic);
            opt_slice_mut(arrs[2].cast::<u32>(), STAR_MAX_KEYS).copy_from_slice(&eq);
        }
        let md = if wtb {
            tb_dir(pix, spec.nconst, spec)?
        } else {
            0
        };
        have = true;
        let _ = star_lazy::set_starlazy_heap_fields(lz, heap, pix, limit_ps, iss_ps)?;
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
            let _ =
                star_lazy::set_starlazy_heap_fields(lz, heap, ptr::null_mut(), limit_ps, iss_ps)?;
            spec.dir = FORWARD_SCAN;
        }
        let ixl = star_leaves::relation_indexes(heap)?.cast::<PgList>();
        let nix = pg_fields::length(ixl.cast_const()) as i64;
        for i in 0..nix {
            let ioid = star_leaves::index_oid_at(ixl.cast(), i)? as u32;
            if !pix.is_null() && ioid == scix {
                continue;
            }
            let ix = star_leaves::index_open(u64::from(ioid))?.0;
            let pred0 = star_leaves::index_predicate(ix)?.cast::<PgNode>();
            let mut pok =
                pred0.is_null() || (scix != 0 && star_leaves::relation_info(ix)? as u32 == scix);
            if !pok && !quals.is_null() {
                let pred = native_ast::copy(pred0.cast_const())? as usize as *mut sift_abi::PgNode;
                if srel != 1 {
                    let _ = qual::change_vars(pred, 1, u64::from(srel))?;
                }
                pok = star_lazy::implied(pred, quals.cast())? != 0;
            }
            let mut cc = [0i16; STAR_MAX_KEYS];
            let mut ceq = [0u32; STAR_MAX_KEYS];
            let mut csk = [0u8; STAR_MAX_KEYS * SKEY_BYTES];
            let mut cnc = 0i32;
            if pok
                && match_ix(MatchIxArgs {
                    ix,
                    nk,
                    ka: &spec.key_attnum,
                    kt: &spec.key_typid,
                    kc: &spec.key_coll,
                    srel,
                    sq: quals.cast(),
                    ic: &mut cc,
                    eq: &mut ceq,
                    nco: Some(&mut cnc),
                    csk: csk.as_mut_ptr(),
                })?
            {
                let td = if wtb { tb_dir(ix, cnc, spec)? } else { 0 };
                let (keep, stop, clr, dir) = lazy_pick_fallback_decision(have, wtb, td);
                if keep {
                    star_lazy::set_lazy_index(
                        lz,
                        ix,
                        cc.as_ptr().cast_mut().cast::<c_void>().cast(),
                        ceq.as_ptr().cast_mut().cast::<c_void>().cast(),
                        cnc as u64,
                        csk.as_ptr().cast_mut().cast::<c_void>().cast(),
                        i64::from(dir),
                    )?;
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
            let _ = star_leaves::index_close(ix)?;
        }
        let _ = ast::free_list(ixl.cast())?;
        if !have {
            return Ok(false);
        }
    }
    let qn = native_ast::copy(quals.cast_const())? as usize as *mut sift_abi::PgNode;
    if srel != 1 && !qn.is_null() {
        let _ = qual::change_vars(qn, u64::from(srel), 1)?;
    }
    let qst = if !quals.is_null() {
        crate::plan::host::pg::init_qual(quals.cast(), ptr::null_mut())?
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    let _ = star_lazy::set_starlazy_spec_qual_nodes_fields(lz, qn, qst, 0, 0, 0)?;
    Ok(true)
}
pub use crate::plan::star::lazy::exec::{
    sift_star_lazy_close, sift_star_lazy_same, sift_star_lazy_same_pay,
};
