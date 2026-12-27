use crate::abi::pg_req::{ParallelPlanner, RootDescriptor, RootPage};
use crate::leaf::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI64, Ordering};
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::amscan::SiftOrdBoundC;
use crate::amscan::pg_ops::status_from_res;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::gorder::GWalkHostCbs;
use crate::root::pg_callbacks::{list_len, list_nth_ptr, rel_meta_info};
use crate::scan::{SIFT_GORD_PIN_MAX, SiftColZoneTestC};
use crate::store_ops::sift_f1_att_leaf;
use sift_pg_agg_exec::expr_str::CSiftAggCol;

pub(super) use sift_abi::pg::{
    DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

pub(super) use crate::abi::pg_req::{
    F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_OPER_EXPR as TAG_OPER_EXPR, F1A_TAG_PARAM as TAG_PARAM,
    F1A_TAG_SAO_EXPR as TAG_SAO_EXPR, F1A_TAG_VAR as TAG_VAR,
};
pub(super) use crate::abi::ws::{COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SIFT_CRUN_HEAD_MAX};
pub(super) use crate::engine::BT_EQUAL;
pub(super) use crate::scan::SIFT_CORDER_MAX_ROWS;
pub(super) use sift_pg_agg_exec::compat::agg_pwt_ffi::abi_par::{SIFT_CMP_GT, SIFT_TOURN_MAX_KEYS};
pub(super) use sift_pg_agg_exec::compat::agg1_exec_ffi::SIFT_AGG_MAX_KEYS;
pub(super) const GORD_ZONE_TESTS: usize = 8;
pub(super) const GORD_SCAN_MIN: u64 = 4096;
pub(super) const GORD_SCAN_MULT: u64 = 64;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_col_gorder_answered: AtomicI64;
}

#[inline]
pub(super) fn gord_answered(yes: bool) {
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
pub(super) struct SiftF1GOrdKeepC {
    pub cx: *mut HostMemCtx,
    pub reader: *mut c_void,
    pub index: u32,
    pub snapshot: *mut sift_abi::HostSnap,
}

#[repr(C)]
pub(super) struct SiftStoreQualsC {
    pub clauses: *mut c_void,
    pub estate: *mut sift_abi::PgExecutorState,
}

#[derive(Copy, Clone, Debug)]
pub(super) struct UCol {
    pub att: i16,
    pub typid: u32,
}

pub(super) struct WalkHost {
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
    pub quals: *mut c_void,
    pub econtext: *mut sift_abi::PgExprContext,
    pub uslot: *mut c_void,
    pub slot: *mut c_void,
    pub xslot: *mut c_void,
    pub fetch: *mut c_void,
    pub nblocks: u32,
}

#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
pub(super) fn int_key_type(t: u32) -> bool {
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
pub(super) fn key_datum(t: u32, k: i64) -> usize {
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

pub(super) unsafe fn int_leaf(
    lay: *const SiftSrcLayoutC,
    index: *mut HostRel,
    att: i16,
) -> Result<c_int, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    for c in 0..im.natts as usize {
        if unsafe { *im.indkey.add(c) } == att {
            let lp = unsafe { sift_f1_att_leaf(lay, (c + 1) as c_int) };
            if !lp.is_null() && int_key_type(unsafe { (*lp).typid }) {
                return Ok(unsafe { lp.offset_from((*lay).leaf) as c_int });
            }
            return Ok(-1);
        }
    }
    Ok(-1)
}

pub(super) fn btree_strategy(opno: u32, typid: u32) -> Result<i32, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 1, u32s_0: opno, u32s_2: typid).try_run()?
    };
    let opf = r.u32s_1;
    let rs = unsafe { pg::get_op_opfamily_strategy(opno, opf) }?;
    Ok(rs as i32)
}

pub(super) unsafe fn cmp_clause(
    n: *mut c_void,
    relid: u32,
    att: &mut i16,
    val: &mut i64,
) -> Result<i32, SiftError> {
    let ni = unsafe { pg::inspect_node(n) }.unwrap_or_default();
    if ni.0 != TAG_OPER_EXPR || unsafe { list_len(ni.3.cast()) } != 2 {
        return Ok(0);
    }
    let (a0, a1) = unsafe { (list_nth_ptr(ni.3.cast(), 0), list_nth_ptr(ni.3.cast(), 1)) };
    let i0 = unsafe { pg::inspect_node(a0) }.unwrap_or_default();
    let i1 = unsafe { pg::inspect_node(a1) }.unwrap_or_default();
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

pub(super) unsafe fn pin_values(
    n: *mut c_void,
    relid: u32,
    strat: i32,
    att: &mut i16,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
) -> Result<usize, SiftError> {
    let ni = unsafe { pg::inspect_node(n) }.unwrap_or_default();
    if ni.0 != TAG_SAO_EXPR {
        return Ok(usize::from(strat == BT_EQUAL));
    }
    let (a0, a1) = unsafe { (list_nth_ptr(ni.3.cast(), 0), list_nth_ptr(ni.3.cast(), 1)) };
    let vi = unsafe { pg::inspect_node(a0) }.unwrap_or_default();
    let ci = unsafe { pg::inspect_node(a1) }.unwrap_or_default();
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
    let el = rd.4.cast::<u64>();
    let nl = rd.5.cast::<bool>();
    for i in 0..nel {
        if unsafe { *nl.add(i) } {
            return Ok(0);
        }
        vals[i] = key_of(vi.1, unsafe { *el.add(i) });
    }
    *att = vi.8 as i16;
    Ok(nel)
}

pub(super) fn ucol_add(p: &mut WalkHost, att: i16) -> Result<bool, SiftError> {
    if p.ucol.iter().any(|u| u.att == att) {
        return Ok(true);
    }
    let leaf = unsafe { int_leaf(p.lay, p.index, att)? };
    if leaf < 0 {
        return Ok(false);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i32::from(att), p0: p.heap).try_run()? };
    p.ucol.push(UCol {
        att,
        typid: rtd.u32s_0,
    });
    p.ucol_leaf.push(leaf);
    Ok(true)
}

pub(super) unsafe fn walk_shape_init(
    sh: &SiftF1GWalkShapeC,
    index: *mut HostRel,
) -> Result<Option<(*const SiftSrcLayoutC, c_int, i16, u32)>, SiftError> {
    let lead = unsafe { &*sh.key.add(sh.lead as usize) };
    let text = lead.typid == TEXTOID && sh.collid != 0;
    if sh.rows == 0
        || sh.rows > u64::from(SIFT_CORDER_MAX_ROWS)
        || !(int_key_type(lead.typid) || text)
    {
        return Ok(None);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rnh = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 0, p0: sh.clauses, u32s_0: sh.relid)
            .try_run()?
    };
    if rnh.b0 {
        return Ok(None);
    }
    let im = unsafe { rel_meta_info(index)? };
    for k in unsafe { sift_pg_base::guard::opt_slice(sh.key, sh.nkeys as usize) } {
        if k.attno > im.natts
            || k.jleaf != 0
            || k.jmember != 0
            || k.derive != 0
            || unsafe { *im.indkey.add((k.attno - 1) as usize) } == 0
        {
            return Ok(None);
        }
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let rlay = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: index, b0: false)
            .try_run()?
    };
    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
    let lp = unsafe { sift_f1_att_leaf(lay, lead.attno) };
    if lp.is_null() {
        return Ok(None);
    }
    let leaf = unsafe { lp.offset_from((*lay).leaf) as c_int };
    let hatt = unsafe { *im.indkey.add((lead.attno - 1) as usize) };
    let coll = if text { sh.collid } else { 0 };
    Ok(Some((lay, leaf, hatt, coll)))
}

unsafe extern "C" fn gw_prepare_quals(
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
            let nc = unsafe { list_len(sh.clauses) };
            for ci in 0..nc {
                let q = unsafe { list_nth_ptr(sh.clauses, ci) };
                let mut said = p.bounded.contains(&q);
                for i in 0..p.bound.npin as usize {
                    if !said && p.bound.pinleaf[i] == grouped && p.pinned[i] == q {
                        said = true;
                    }
                }
                if !said {
                    let ra = unsafe { pg::scan_lappend(rest, q) }?;
                    rest = ra;
                }
            }
            if !rest.is_null() {
                let rpull = unsafe { pg::pull_varattnos(core::ptr::null_mut(), rest, sh.relid) }?;
                let atts = rpull;
                let mut a = -1;
                loop {
                    let rn = unsafe { pg::bms_next_member(atts, a) };
                    a = rn;
                    if a < 0 {
                        break;
                    }
                    let att = (a + FIRST_LOW_INVALID_ATTNO) as i16;
                    if att != p.heap_att {
                        p.uquals &= ucol_add(p, att)?;
                    }
                }
                // SAFETY: caller upholds PG leaf call invariants.
                let req = unsafe {
                    pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 0, p0: rest)
                        .try_run()?
                };
                p.quals = req.p1;
                p.econtext = req.p2.cast();
            }
            unsafe {
                *has_quals = !p.quals.is_null();
                *uquals = p.uquals;
                *nucol = p.ucol.len() as c_int;
            }
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_fetch_confirm(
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
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &mut *hp.cast::<WalkHost>() };
            let found = unsafe { p.fetch_entry(&*entry, p.slot)? };
            unsafe { *fetched = found };
            if !found {
                unsafe { *ok = false };
                return Ok(());
            }
            // SAFETY: caller upholds PG leaf call invariants.
            let rg = unsafe {
                pg_leaf!(RootPage; i32s_0: 10, p0: p.slot, i32s_2: i32::from(p.heap_att))
                    .try_run()?
            };
            let hnull = rg.b0;
            let ans = if hnull != isnull || hnull {
                hnull == isnull
            } else if p.collid != 0 {
                let rt = unsafe { pg::scan_datum_get_text_pp(rg.u64s_0) }?;
                rt.1 == slen
                    && unsafe {
                        core::slice::from_raw_parts(rt.0.cast::<u8>(), slen as usize)
                            == core::slice::from_raw_parts(str_p.cast::<u8>(), slen as usize)
                    }
            } else if !check {
                true
            } else {
                let rik = unsafe { pg::int_key(p.typid, rg.u64s_0) }?;
                rik == key
            };
            unsafe { *ok = ans };
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_fetch_exact(
    hp: *mut c_void,
    entry: *const CItemPointerData,
    fetched: *mut bool,
    slot_out: *mut *mut sift_abi::HostSlot,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let (p, t) = unsafe { (&mut *hp.cast::<WalkHost>(), &*entry) };
            let found = unsafe { p.fetch_entry(t, p.xslot)? };
            unsafe { *fetched = found };
            if !found {
                let im = unsafe { rel_meta_info(p.index)? };
                let blk = entry_block(t);
                return Err(SiftError::Invariant {
                    msg: format!(
                        "the heap holds no row at the address ({blk},{}) of an exact entry of index {}",
                        t.ip_posid, im.oid
                    ),
                });
            }
            unsafe { *slot_out = p.xslot.cast() };
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_eval_qual(
    hp: *mut c_void,
    sp: *mut c_void,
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

unsafe extern "C" fn gw_fill_unit(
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
    let p = unsafe { &*hp.cast::<WalkHost>() };
    let mut rs = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: p.uslot);
    let _ = unsafe { rs.try_call() };
    let vals = rs.p1.cast::<usize>();
    let nulls = rs.p2.cast::<bool>();
    let natts = rs.i32s_2 as usize;
    unsafe {
        ptr::write_bytes(nulls, 1, natts);
        *nulls.add((p.heap_att - 1) as usize) = lead_isnull;
        *vals.add((p.heap_att - 1) as usize) = if lead_isnull {
            0
        } else if p.collid != 0 {
            let rt = pg::f4_datum(
                0,
                false,
                0.0,
                true,
                lead_str.cast_mut().cast(),
                lead_slen,
                false,
                0,
            )
            .unwrap_or_default();
            rt as usize
        } else {
            key_datum(p.typid, lead_key)
        };
        for (c, uc) in p.ucol.iter().enumerate() {
            let at = c * (m as usize) + (kk as usize);
            let isn = *ust.add(at) == 2;
            *nulls.add((uc.att - 1) as usize) = isn;
            *vals.add((uc.att - 1) as usize) = if isn {
                0
            } else {
                key_datum(uc.typid, *uv.add(at))
            };
        }
        let mut rsv = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: p.uslot, b2: true);
        let _ = rsv.try_call();
        *slot_out = p.uslot.cast();
    }
}

unsafe extern "C" fn gw_extract_keys(
    hp: *mut c_void,
    sp: *mut c_void,
    val: *mut usize,
    nul: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &*hp.cast::<WalkHost>() };
            let slot = if !sp.is_null() { sp } else { p.slot };
            let nkeys = unsafe { (*p.sh).nkeys } as usize;
            for j in 0..nkeys {
                // SAFETY: caller upholds PG leaf call invariants.
                let rg = unsafe {
                    pg_leaf!(RootPage; i32s_0: 10, p0: slot, i32s_2: i32::from(p.att[j]))
                        .try_run()?
                };
                unsafe {
                    *nul.add(j) = rg.b0;
                    *val.add(j) = if rg.b0 {
                        0
                    } else {
                        let rc = pg::f4_datum(
                            rg.u64s_0,
                            false,
                            0.0,
                            false,
                            core::ptr::null_mut(),
                            0,
                            p.byval[j],
                            i32::from(p.typlen[j]),
                        )?;
                        rc as usize
                    };
                }
            }
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_lead_datum(
    hp: *mut c_void,
    isnull: bool,
    key: i64,
    str_p: *const u8,
    slen: u32,
    val: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &*hp.cast::<WalkHost>() };
            let d = if isnull {
                0
            } else if p.collid != 0 {
                let rt = unsafe {
                    pg::f4_datum(0, false, 0.0, true, str_p.cast_mut().cast(), slen, false, 0)
                }?;
                rt as usize
            } else {
                key_datum(p.typid, key)
            };
            unsafe { *val = d };
            Ok(())
        })(),
        eb,
    )
}

pub(super) static GW_CBS: GWalkHostCbs = GWalkHostCbs {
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
        slot: *mut c_void,
    ) -> Result<bool, SiftError> {
        let blk = entry_block(t);
        if blk >= self.nblocks {
            return Ok(false);
        }
        // SAFETY: caller upholds PG leaf call invariants.
        let rf = unsafe {
            pg_leaf!(RootPage; i32s_0: 9, p0: self.fetch, p1: self.snapshot, p2: slot, u32s_0: blk, u32s_1: u32::from(t.ip_posid)).try_run()?
        };
        Ok(rf.b0)
    }
}

fn entry_block(t: &CItemPointerData) -> u32 {
    (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo)
}
