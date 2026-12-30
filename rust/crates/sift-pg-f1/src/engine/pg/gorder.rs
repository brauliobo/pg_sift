pub(crate) use crate::abi::pg_req::F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO;
pub(crate) use crate::abi::pg_req::F1A_TAG_CONST as TAG_CONST;
pub(crate) use crate::abi::pg_req::F1A_TAG_OPER_EXPR as TAG_OPER_EXPR;
pub(crate) use crate::abi::pg_req::F1A_TAG_PARAM as TAG_PARAM;
pub(crate) use crate::abi::pg_req::F1A_TAG_SAO_EXPR as TAG_SAO_EXPR;
pub(crate) use crate::abi::pg_req::F1A_TAG_VAR as TAG_VAR;
use crate::abi::pg_req::{ParallelPlanner, RootDescriptor, RootPage};
pub(crate) use crate::abi::ws::{COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SIFT_CRUN_HEAD_MAX};
use crate::amscan::SiftOrdBoundC;
use crate::amscan::pg::status_from_res;
use crate::core::store_card::SiftSrcLayoutC;
pub(crate) use crate::engine::BT_EQUAL;
use crate::engine::gorder::GWalkHostCbs;
use crate::leaf::pg;
use crate::root::pg_callbacks::{list_len, list_pair, rel_meta_info};
pub(crate) use crate::scan::SIFT_CORDER_MAX_ROWS;
use crate::scan::{SIFT_GORD_PIN_MAX, SiftColZoneTestC};
use crate::store_run::sift_f1_att_leaf;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::pg::{
    DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_par::{SIFT_CMP_GT, SIFT_TOURN_MAX_KEYS};
pub(crate) use sift_pg_agg_exec::compat::agg1_exec_ffi::SIFT_AGG_MAX_KEYS;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg_leaf;
pub(crate) const GORD_ZONE_TESTS: usize = 8;
pub(crate) const GORD_SCAN_MIN: u64 = 4096;
pub(crate) const GORD_SCAN_MULT: u64 = 64;
#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_col_gorder_answered: AtomicI64;
}
#[inline]
pub(crate) fn gord_answered(yes: bool) {
    #[cfg(feature = "testing")]
    if yes {
        unsafe { sift_col_gorder_answered.fetch_add(1, Ordering::Relaxed) };
    }
    #[cfg(not(feature = "testing"))]
    let _ = yes;
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftF1GWalkShapeC {
    pub nkeys: c_int,
    pub key: *const CSiftAggCol,
    pub lead: c_int,
    pub collid: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub rows: u64,
    pub skip: u64,
    pub clauses: *mut sift_abi::PgList,
    pub relid: u32,
}
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftF1GWinnersC {
    pub nkeys: c_int,
    pub n: u32,
    pub room: u32,
    pub skipped: u64,
    pub val: *mut usize,
    pub nul: *mut bool,
    pub tid: *mut u64,
    pub examined: u64,
    pub fetched: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRowsKeepC {
    pub cx: *mut HostMemCtx,
    pub state: *mut c_void,
}
#[repr(C)]
pub(crate) struct SiftF1GOrdKeepC {
    pub cx: *mut HostMemCtx,
    pub reader: *mut c_void,
    pub index: u32,
    pub snapshot: *mut sift_abi::HostSnap,
}
#[repr(C)]
pub(super) struct SiftStoreQualsC {
    pub clauses: *mut sift_abi::PgList,
    pub estate: *mut sift_abi::PgExecutorState,
}
#[derive(Copy, Clone, Debug)]
pub(crate) struct UCol {
    pub att: i16,
    pub typid: u32,
}
pub(crate) struct WalkHost {
    pub sh: *const SiftF1GWalkShapeC,
    pub lay: *const SiftSrcLayoutC,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snapshot: *mut sift_abi::HostSnap,
    pub heap_att: i16,
    pub typid: u32,
    pub collid: u32,
    pub bound: SiftOrdBoundC,
    pub bounded: Vec<*mut c_void>,
    pub pinned: Vec<*mut c_void>,
    pub zone: [SiftColZoneTestC; GORD_ZONE_TESTS],
    pub nzone: c_int,
    pub att: [i16; SIFT_AGG_MAX_KEYS],
    pub byval: [bool; SIFT_AGG_MAX_KEYS],
    pub typlen: [i16; SIFT_AGG_MAX_KEYS],
    pub ucol: Vec<UCol>,
    pub ucol_leaf: Vec<c_int>,
    pub ukeys: bool,
    pub uquals: bool,
    pub quals: *mut sift_abi::PgList,
    pub econtext: *mut sift_abi::PgExprContext,
    pub uslot: *mut c_void,
    pub slot: *mut sift_abi::HostSlot,
    pub xslot: *mut c_void,
    pub fetch: *mut sift_abi::handles::IndexFetchTableData,
    pub nblocks: u32,
}
#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}
#[inline]
pub(crate) fn int_key_type(t: u32) -> bool {
    oid_is_int(t) || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}
#[inline]
fn key_of(t: u32, d: u64) -> i64 {
    match t {
        INT2OID => (d as i16) as i64,
        INT4OID | DATEOID => (d as i32) as i64,
        _ => d as i64,
    }
}
#[inline]
pub(crate) fn key_datum(t: u32, k: i64) -> usize {
    match t {
        INT2OID => (k as i16) as u16 as usize,
        INT4OID | DATEOID => (k as i32) as u32 as usize,
        _ => k as usize,
    }
}
#[inline]
fn bt_commute(strat: i32) -> i32 {
    match strat {
        1 => 5,
        2 => 4,
        3 => 3,
        4 => 2,
        5 => 1,
        _ => 0,
    }
}
pub(crate) unsafe fn int_leaf(
    lay: *const SiftSrcLayoutC,
    index: *mut HostRel,
    att: i16,
) -> Result<c_int, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    for (c, &k) in unsafe { opt_slice(im.indkey, im.natts as usize) }
        .iter()
        .enumerate()
    {
        if k == att {
            let lp = unsafe { sift_f1_att_leaf(lay, (c + 1) as i32) };
            if unsafe { lp.as_ref() }.is_some_and(|lr| int_key_type(lr.typid)) {
                return Ok(unsafe { lp.offset_from((&*lay).leaf) as i32 });
            }
            return Ok(-1);
        }
    }
    Ok(-1)
}
pub(crate) fn btree_strategy(opno: u32, typid: u32) -> Result<i32, SiftError> {
    let r = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 1, u32s_0: opno, u32s_2: typid).try_run()?
    };
    let opf = r.u32s_1;
    let rs = unsafe { pg::get_op_opfamily_strategy(opno, opf) }?;
    Ok(rs as i32)
}
pub(crate) unsafe fn cmp_clause(
    n: *mut sift_abi::PgNode,
    relid: u32,
    att: &mut i16,
    val: &mut i64,
) -> Result<i32, SiftError> {
    let ni = unsafe { pg::inspect_node(n.cast()) }.unwrap_or_default();
    if ni.0 != TAG_OPER_EXPR || unsafe { list_len(ni.3.cast()) } != 2 {
        return Ok(0);
    }
    let (a0, a1) = unsafe { list_pair(ni.3.cast()) };
    let i0 = unsafe { pg::inspect_node(a0.cast()) }.unwrap_or_default();
    let i1 = unsafe { pg::inspect_node(a1.cast()) }.unwrap_or_default();
    let swap = i0.0 == TAG_CONST;
    let (vi, ci) = if swap { (&i1, &i0) } else { (&i0, &i1) };
    if vi.0 != TAG_VAR
        || ci.0 != TAG_CONST
        || vi.7 != relid as i32
        || vi.9 != 0
        || ci.4
        || !int_key_type(vi.1)
        || !(ci.1 == vi.1 || (oid_is_int(ci.1) && oid_is_int(vi.1)))
    {
        return Ok(0);
    }
    let strat = btree_strategy(ni.1, vi.1)?;
    *att = vi.8 as i16;
    *val = key_of(ci.1, ci.6);
    Ok(if strat != 0 && swap {
        bt_commute(strat)
    } else {
        strat
    })
}
pub(crate) unsafe fn pin_values(
    n: *mut c_void,
    relid: u32,
    strat: i32,
    att: &mut i16,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
) -> Result<usize, SiftError> {
    let ni = unsafe { pg::inspect_node(n.cast()) }.unwrap_or_default();
    if ni.0 != TAG_SAO_EXPR {
        return Ok(usize::from(strat == BT_EQUAL));
    }
    let (a0, a1) = unsafe { list_pair(ni.3.cast()) };
    let vi = unsafe { pg::inspect_node(a0.cast()) }.unwrap_or_default();
    let ci = unsafe { pg::inspect_node(a1.cast()) }.unwrap_or_default();
    if !ni.4
        || vi.0 != TAG_VAR
        || ci.0 != TAG_CONST
        || vi.7 != relid as i32
        || vi.9 != 0
        || ci.4
        || !int_key_type(vi.1)
    {
        return Ok(0);
    }
    let ret = unsafe { pg::get_element_type(ci.1) }?;
    if ret != vi.1 || btree_strategy(ni.1, vi.1)? != BT_EQUAL {
        return Ok(0);
    }
    let rd = unsafe { pg::datum_get_array_type_p(ci.6, true) }?;
    let nel = rd.6.max(0) as usize;
    if nel == 0 || nel > SIFT_GORD_PIN_MAX {
        return Ok(0);
    }
    let el: *const u64 = rd.4.cast();
    let nl: *const bool = rd.5.cast();
    for (i, (&is_null, &ev)) in unsafe { opt_slice(nl, nel).iter().zip(opt_slice(el, nel)) }
        .enumerate()
    {
        if is_null {
            return Ok(0);
        }
        vals[i] = key_of(vi.1, ev);
    }
    *att = vi.8 as i16;
    Ok(nel)
}
pub(crate) fn ucol_add(p: &mut WalkHost, att: i16) -> Result<bool, SiftError> {
    if p.ucol.iter().any(|u| u.att == att) {
        return Ok(true);
    }
    let leaf = unsafe { int_leaf(p.lay, p.index, att)? };
    if leaf < 0 {
        return Ok(false);
    }
    let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(att), p0: p.heap).try_run()? };
    p.ucol.push(UCol {
        att,
        typid: rtd.u32s_0,
    });
    p.ucol_leaf.push(leaf);
    Ok(true)
}
pub(crate) unsafe fn walk_shape_init(
    sh: &SiftF1GWalkShapeC,
    index: *mut HostRel,
) -> Result<Option<(*const SiftSrcLayoutC, c_int, i16, u32)>, SiftError> {
    let sh_keys = unsafe { opt_slice(sh.key, sh.nkeys.max(0) as usize) };
    let lead = &sh_keys[sh.lead as usize];
    let text = lead.typid == TEXTOID && sh.collid != 0;
    if sh.rows == 0
        || sh.rows > u64::from(SIFT_CORDER_MAX_ROWS)
        || !(int_key_type(lead.typid) || text)
    {
        return Ok(None);
    }
    let rnh = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 0, p0: sh.clauses, u32s_0: sh.relid)
            .try_run()?
    };
    if rnh.b0 {
        return Ok(None);
    }
    let im = unsafe { rel_meta_info(index)? };
    let indkey_sl = unsafe { opt_slice(im.indkey, im.natts as usize) };
    for k in sh_keys {
        if k.attno > im.natts
            || k.jleaf != 0
            || k.jmember != 0
            || k.derive != 0
            || indkey_sl[(k.attno - 1) as usize] == 0
        {
            return Ok(None);
        }
    }
    let rlay = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: index, b0: false)
            .try_run()?
    };
    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
    let lp = unsafe { sift_f1_att_leaf(lay, lead.attno) };
    if lp.is_null() {
        return Ok(None);
    }
    let leaf = unsafe { lp.offset_from((&*lay).leaf) as i32 };
    let hatt = indkey_sl[(lead.attno - 1) as usize];
    let coll = if text { sh.collid } else { 0 };
    Ok(Some((lay, leaf, hatt, coll)))
}
unsafe fn gw_prepare_quals(
    hp: *mut c_void,
    grouped: c_int,
    has_quals: *mut bool,
    uquals: *mut bool,
    nucol: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &mut *hp.cast::<WalkHost>() };
            let sh = unsafe { &*p.sh };
            let mut rest: *mut c_void = ptr::null_mut();
            for q in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sh.clauses.cast()) } {
                let mut said = p.bounded.contains(&q);
                for i in 0..p.bound.npin as usize {
                    if !said && p.bound.pinleaf[i] == grouped && p.pinned[i] == q {
                        said = true;
                    }
                }
                if !said {
                    let ra = unsafe { pg::scan_lappend(rest.cast(), q) }?;
                    rest = ra.cast();
                }
            }
            if !rest.is_null() {
                let rpull =
                    unsafe { pg::pull_varattnos(core::ptr::null_mut(), rest.cast(), sh.relid) }?;
                let atts = rpull;
                for a in unsafe { sift_pg_base::pg::ast::bms_iter(atts.cast()) } {
                    let att = (a + FIRST_LOW_INVALID_ATTNO) as i16;
                    if att != p.heap_att {
                        p.uquals &= ucol_add(p, att)?;
                    }
                }
                let req = unsafe {
                    pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: rest)
                        .try_run()?
                };
                p.quals = req.p1.cast();
                p.econtext = req.p2.cast();
            }
            unsafe {
                *has_quals = !p.quals.is_null();
                *uquals = p.uquals;
                *nucol = p.ucol.len() as i32;
            }
            Ok(())
        })(),
        eb,
    )
}
unsafe fn gw_fetch_confirm(
    hp: *mut c_void,
    entry: *const CItemPointerData,
    isnull: bool,
    key: i64,
    check: bool,
    str_p: *const c_char,
    slen: u32,
    fetched: *mut bool,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_res(
            (|| -> Result<(), SiftError> {
                let p = &mut *hp.cast::<WalkHost>();
                let found = p.fetch_entry(&*entry, p.slot)?;
                *fetched = found;
                if !found {
                    *ok = false;
                    return Ok(());
                }
                let rg = pg_leaf!(RootPage; i32s_0: 10, p0: p.slot, i32s_2: i32::from(p.heap_att))
                    .try_run()?;
                let hnull = rg.b0;
                let ans = if hnull != isnull || hnull {
                    hnull == isnull
                } else if p.collid != 0 {
                    let rt = pg::scan_datum_get_text_pp(rg.u64s_0)?;
                    rt.1 == slen
                        && crate::guard::opt_slice(rt.0.cast::<u8>(), slen as usize)
                            == crate::guard::opt_slice(str_p.cast::<u8>(), slen as usize)
                } else if !check {
                    true
                } else {
                    let rik = pg::int_key(p.typid, rg.u64s_0)?;
                    rik == key
                };
                *ok = ans;
                Ok(())
            })(),
            eb,
        )
    }
}
unsafe fn gw_fetch_exact(
    hp: *mut c_void,
    entry: *const CItemPointerData,
    fetched: *mut bool,
    slot_out: *mut *mut sift_abi::HostSlot,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_res(
            (|| -> Result<(), SiftError> {
                let (p, t) = (&mut *hp.cast::<WalkHost>(), &*entry);
                let found = p.fetch_entry(t, p.xslot.cast())?;
                *fetched = found;
                if !found {
                    let im = rel_meta_info(p.index)?;
                    let blk = entry_block(t);
                    return Err(SiftError::invariant(format!(
                        "the heap holds no row at the address ({blk},{}) of an exact entry of index {}",
                        t.ip_posid, im.oid
                    )));
                }
                *slot_out = p.xslot.cast();
                Ok(())
            })(),
            eb,
        )
    }
}
unsafe fn gw_eval_qual(
    hp: *mut c_void,
    sp: *mut sift_abi::HostSlot,
    pass: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*hp.cast::<WalkHost>() };
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 1, p0: p.quals, p1: p.econtext, p2: if !sp.is_null() { sp } else { p.slot });
    let res = unsafe { r.try_call() };
    if res.is_ok() {
        unsafe { *pass = r.b0 };
    }
    status_from_res(res, eb)
}
unsafe fn gw_fill_unit(
    hp: *mut c_void,
    lead_isnull: bool,
    lead_key: i64,
    lead_str: *const u8,
    lead_slen: u32,
    uv: *const i64,
    ust: *const u8,
    m: u32,
    kk: u32,
    slot_out: *mut *mut sift_abi::HostSlot,
) {
    unsafe {
        let p = &*hp.cast::<WalkHost>();
        let mut rs = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: p.uslot);
        let _ = rs.try_call();
        let vals: *mut usize = rs.p1.cast();
        let nulls: *mut bool = rs.p2.cast();
        let natts = rs.i32s_2 as usize;
        {
            let vals_sl = opt_slice_mut(vals, natts);
            let nulls_sl = opt_slice_mut(nulls, natts);
            nulls_sl.fill(true);
            let lead_idx = (p.heap_att - 1) as usize;
            nulls_sl[lead_idx] = lead_isnull;
            vals_sl[lead_idx] = if lead_isnull {
                0
            } else if p.collid != 0 {
                let rt = pg::f4_datum(
                    0,
                    false,
                    0.0,
                    true,
                    lead_str.cast(),
                    lead_slen,
                    false,
                    0,
                )
                .unwrap_or_default();
                rt as usize
            } else {
                key_datum(p.typid, lead_key)
            };
            let tot = p.ucol.len() * (m as usize);
            let ust_sl = opt_slice(ust, tot);
            let uv_sl = opt_slice(uv, tot);
            for (c, uc) in p.ucol.iter().enumerate() {
                let at = c * (m as usize) + (kk as usize);
                let isn = ust_sl[at] == 2;
                let u_idx = (uc.att - 1) as usize;
                nulls_sl[u_idx] = isn;
                vals_sl[u_idx] = if isn {
                    0
                } else {
                    key_datum(uc.typid, uv_sl[at])
                };
            }
            let mut rsv = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: p.uslot, b2: true);
            let _ = rsv.try_call();
            *slot_out = p.uslot.cast();
        }
    }
}
unsafe fn gw_extract_keys(
    hp: *mut c_void,
    sp: *mut sift_abi::HostSlot,
    val: *mut usize,
    nul: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &*hp.cast::<WalkHost>() };
            let slot = if !sp.is_null() { sp } else { p.slot };
            let nkeys = unsafe { (&*p.sh).nkeys } as usize;
            let nul_sl = unsafe { opt_slice_mut(nul, nkeys) };
            let val_sl = unsafe { opt_slice_mut(val, nkeys) };
            for j in 0..nkeys {
                let rg = unsafe {
                    pg_leaf!(RootPage; i32s_0: 10, p0: slot, i32s_2: i32::from(p.att[j]))
                        .try_run()?
                };
                nul_sl[j] = rg.b0;
                val_sl[j] = if rg.b0 {
                    0
                } else {
                    let rc = unsafe {
                        pg::f4_datum(
                            rg.u64s_0,
                            false,
                            0.0,
                            false,
                            core::ptr::null_mut(),
                            0,
                            p.byval[j],
                            i32::from(p.typlen[j]),
                        )?
                    };
                    rc as usize
                };
            }
            Ok(())
        })(),
        eb,
    )
}
unsafe fn gw_lead_datum(
    hp: *mut c_void,
    isnull: bool,
    key: i64,
    str_p: *const u8,
    slen: u32,
    val: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_res(
            (|| -> Result<(), SiftError> {
                let p = &*hp.cast::<WalkHost>();
                let d = if isnull {
                    0
                } else if p.collid != 0 {
                    let rt =
                        pg::f4_datum(0, false, 0.0, true, str_p.cast(), slen, false, 0)?;
                    rt as usize
                } else {
                    key_datum(p.typid, key)
                };
                *val = d;
                Ok(())
            })(),
            eb,
        )
    }
}
pub(crate) static GW_CBS: GWalkHostCbs = GWalkHostCbs {
    prepare_quals: gw_prepare_quals,
    fetch_confirm: gw_fetch_confirm,
    fetch_exact_slot: gw_fetch_exact,
    eval_cur_slot_qual: gw_eval_qual,
    fill_unit_slot: gw_fill_unit,
    extract_keys: gw_extract_keys,
    lead_datum: gw_lead_datum,
};
impl WalkHost {
    unsafe fn fetch_entry(
        &self,
        t: &CItemPointerData,
        slot: *mut sift_abi::HostSlot,
    ) -> Result<bool, SiftError> {
        let blk = entry_block(t);
        if blk >= self.nblocks {
            return Ok(false);
        }
        let rf = unsafe {
            pg_leaf!(RootPage; i32s_0: 9, p0: self.fetch, p1: self.snapshot, p2: slot, u32s_0: blk, u32s_1: u32::from(t.ip_posid)).try_run()?
        };
        Ok(rf.b0)
    }
}
fn entry_block(t: &CItemPointerData) -> u32 {
    (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo)
}
