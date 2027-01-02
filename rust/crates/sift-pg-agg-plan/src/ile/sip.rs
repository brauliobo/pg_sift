use super::native;

use super::sip_plan::{sip_add_key_col_impl, sip_begin_attrs_vec, sip_covered_slice};
use super::util::{rel_open_impl, rel_par_plan_impl};
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_SBBF_BLOCK_BYTES, SIFT_SIP_HDR_BYTES, SIFT_SIP_PRIV_DIM_QUALS,
    SIFT_SIP_PRIV_FACT_QUALS, UUID_LEN,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::{
    SipBuilder, sift_rs_agg_sip_wrap, sift_rs_sip_dsm_layout, sift_rs_sip_flush_stats, sift_rs_sip_load_totals,
    sift_rs_sip_next_active_row, sift_sip_create, sift_sip_finalize,
};
use crate::ile::leaf;
use crate::ile::pg::{get_base_type, list_first, list_nth, list_nth_int, u64_ptr};
use crate::ile_pg_entry;
use core::ffi::{c_int, c_void};
use core::ptr::NonNull;
use core::sync::atomic::AtomicU64;
use core::{mem, ptr};
use sift_abi::pg::{INT2OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::core_sip::CSiftSipStats;
use sift_pg_agg_abi::core_sip_pg::{CSiftAggBatch, CSiftAggSource};
use sift_pg_agg_abi::f1_abi_src::{SiftAggInColC, SiftAggInputC};
use sift_pg_agg_abi::f1_abi_ws::SiftParPlanC;
use sift_pg_agg_abi::f2::agg_scan_batch::CSiftSourceParState;
use sift_pg_agg_exec::filter::sip::CSiftSipFilter;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned, planner};
type Scan<'a> = PgRef<'a, sift_abi::PgCustomScanState>;
type Estate<'a> = PgRef<'a, sift_abi::PgExecutorState>;
use sift_pg_base::zero::FromZeros;

#[repr(C)]
#[derive(Default)]
struct CSipParDsm {
    nrefs: u32,
    ref_bytes: u32,
    nstaged: u32,
    sip_off: usize,
    refs_off: usize,
    staged_off: usize,
    next_unit: u64,
    counters: [AtomicU64; 4],
}

const EMPTY_PAR_STATE: CSiftSourceParState = CSiftSourceParState {
    refs: ptr::null(),
    nrefs: 0,
    ref_bytes: 0,
    staged_dead: ptr::null(),
    nstaged: 0,
    next_unit: ptr::null_mut(),
};

struct RsSipState {
    priv_list: Option<NonNull<PgList>>,
    dimqual: Option<NonNull<sift_pg_sys::pg::ExprState>>,
    attnos: Vec<i16>,
    slots: Vec<c_int>,
    cols: Vec<SiftAggInColC>,
    fetches: u64,
    fvals: Vec<usize>,
    fnull: Vec<bool>,
    cx: Option<NonNull<sift_abi::HostMemCtx>>,
    par_cx: Option<NonNull<sift_abi::HostMemCtx>>,
    sip: Option<NonNull<CSiftSipFilter>>,
    par_sip: Option<NonNull<CSiftSipFilter>>,
    par_plan: SiftParPlanC,
    dsm_sip_off: usize,
    dsm_sip_sz: usize,
    dsm_refs_off: usize,
    dsm_staged_off: usize,
    dsm: Option<NonNull<CSipParDsm>>,
    par_state: CSiftSourceParState,
    par_totals: CSiftSipStats,
    stats: CSiftSipStats,
    has_par_totals: bool,
    stats_flushed: bool,
    in_batch: bool,
    ran: bool,
    src: Option<NonNull<CSiftAggSource>>,
    b: CSiftAggBatch,
    pos: u16,
}

impl RsSipState {
    fn private(&self) -> PgListRef<'_, sift_pg_sys::Node> {
        unsafe { PgListRef::from_raw(self.priv_list.map_or(ptr::null_mut(), |list| list.as_ptr().cast())) }
    }
    fn parameters(&self) -> PgIntList<'_> {
        list_first(self.private()).and_then(|list| list.cells()).unwrap_or_default()
    }
    fn new(
        priv_list: Option<NonNull<PgList>>,
        dimqual: Option<NonNull<sift_pg_sys::pg::ExprState>>,
        attnos: Vec<i16>,
    ) -> Self {
        let na = attnos.len();
        Self {
            priv_list,
            dimqual,
            attnos,
            slots: Vec::new(),
            cols: Vec::new(),
            fetches: 0,
            fvals: vec![0; na],
            fnull: vec![false; na],
            cx: None,
            par_cx: None,
            sip: None,
            par_sip: None,
            par_plan: SiftParPlanC {
                refs: ptr::null_mut(),
                nrefs: 0,
                ref_bytes: 0,
                staged_dead: ptr::null_mut(),
                nstaged: 0,
                pad_36: [0; 20],
            },
            dsm_sip_off: 0,
            dsm_sip_sz: 0,
            dsm_refs_off: 0,
            dsm_staged_off: 0,
            dsm: None,
            par_state: EMPTY_PAR_STATE,
            par_totals: CSiftSipStats::default(),
            stats: CSiftSipStats::default(),
            has_par_totals: false,
            stats_flushed: false,
            in_batch: false,
            ran: false,
            src: None,
            b: CSiftAggBatch {
                n: 0,
                _pad: [0; 6],
                col: ptr::null(),
                ncols: 0,
                _pad2: 0,
                mask: ptr::null(),
                tag: ptr::null(),
                _tail: [0; 8],
            },
            pos: 0,
        }
    }
}

/* ---- Shared public SIP helpers ---- */
#[allow(clippy::too_many_arguments)]
fn sip_emit_row_slices<'a>(
    slot: PgRef<'a, sift_abi::HostSlot>,
    src: PgRef<'_, CSiftAggSource>,
    b: &CSiftAggBatch,
    pos: &mut u16,
    attnos: &[i16],
    fvals: &mut [usize],
    fnull: &mut [bool],
    covered: Option<(&[c_int], &[SiftAggInColC])>,
    per_tuple_mcx: McxtRef<'_>,
    fetches: &mut u64,
) -> Result<Option<PgRef<'a, sift_abi::HostSlot>>, SiftError> {
    // SAFETY: `b`, `src`, `slot`, and `per_tuple_mcx` are live execution handles.
    unsafe {
        let r = sift_rs_sip_next_active_row(b.n, b.mask, pos);
        if r < 0 {
            return Ok(None);
        }
        let na = attnos.len();
        if fvals.len() != na
            || fnull.len() != na
            || covered.is_some_and(|(slots, cols)| slots.len() != na || cols.len() != na)
        {
            return Err(SiftError::invariant("incomplete attribute buffers"));
        }
        let vals_ptr = |fvals: &mut [usize]| if fvals.is_empty() { ptr::null_mut() } else { fvals.as_mut_ptr() };
        let null_ptr = |fnull: &mut [bool]| if fnull.is_empty() { ptr::null_mut() } else { fnull.as_mut_ptr() };
        if let Some((sl_s, col_s)) = covered {
            per_tuple_mcx.switch(|| -> Result<(), SiftError> {
                for i in 0..na {
                    let vec_p = b.col.add(sl_s[i] as usize);
                    let fv = native::bind(
                        5,
                        vec_p as *mut PgNode,
                        r as u64,
                        u64::from(col_s[i].typid),
                        i64::from(col_s[i].scale) as u64,
                        ptr::from_mut(&mut fnull[i]).cast(),
                        ptr::null_mut(),
                    )?;
                    fvals[i] = fv as usize;
                }
                Ok(())
            })?;
        } else {
            let ok = if b.tag.is_null() {
                false
            } else {
                let tag = *b.tag.add(r as usize);
                ((*src.as_ptr()).fetch)(
                    src.as_ptr(),
                    tag,
                    attnos.as_ptr(),
                    na as c_int,
                    vals_ptr(fvals),
                    null_ptr(fnull),
                )
            };
            if !ok {
                return Err(SiftError::invariant("a row of the filtered scan has no columns to fetch"));
            }
            *fetches += 1;
        }
        let (vals, nulls) = (vals_ptr(fvals).cast(), null_ptr(fnull).cast());
        native::slot_ptr(7, slot.as_ptr().cast(), attnos.as_ptr(), vals, nulls, na as u64)
            .map(|slot| PgRef::from_raw(slot.cast()))
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_sip_emit_row(
    slot: *mut sift_abi::HostSlot,
    src: *mut CSiftAggSource,
    b: *const CSiftAggBatch,
    pos: *mut u16,
    attnos: *const i16,
    nattrs: c_int,
    fvals: *mut usize,
    fnull: *mut bool,
    slots: *const c_int,
    cols: *const SiftAggInColC,
    per_tuple_mcx: *mut sift_abi::HostMemCtx,
    fetches: *mut u64,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let na = nattrs.max(0) as usize;
        // SAFETY: C caller provides valid pointers matching `nattrs`.
        unsafe {
            let covered = (!slots.is_null()).then(|| (opt_slice(slots, na), opt_slice(cols, na)));
            sip_emit_row_slices(
                planner::live(slot)?,
                planner::live(src)?,
                &*b,
                &mut *pos,
                opt_slice(attnos, na),
                opt_slice_mut(fvals, na),
                opt_slice_mut(fnull, na),
                covered,
                McxtRef::from_raw(per_tuple_mcx),
                &mut *fetches,
            )
            .map(|p| p.as_ptr().cast())
        }
    })
}

/* ---- SIP CustomScan executor callbacks ---- */
fn sip_hash_text(data: &[u8]) -> u64 {
    sift_ht::hash1(sift_ht::hash_lenpfx(data))
}

fn sip_build<'a>(
    st: &RsSipState,
    css: Scan<'_>,
    estate: Estate<'_>,
    cxt: McxtRef<'a>,
    key_type: u32,
    max_bytes: u64,
) -> Result<Option<PgRef<'a, CSiftSipFilter>>, SiftError> {
    // SAFETY: `css`, `estate`, `cxt`, and `st.priv_list`/`st.dimqual` are live PG executor handles.
    unsafe {
        let ints = st.parameters();
        let dim_oid = list_nth_int(ints, 2) as u32;
        let key_att = list_nth_int(ints, 5) as i16;
        let est_rows = f64::from(list_nth_int(ints, 6));
        let dim = native::close_ptr(0, u64::from(dim_oid), ACCESS_SHARE_LOCK as u64)?;
        let csw = native::custom_state_raw(css.as_ptr().cast(), 0, ptr::null_mut())?;
        let ec = u64_ptr::<c_void>(csw[5]);
        let esw = native::custom_state_raw(estate.as_ptr().cast(), 3, ptr::null_mut())?;
        let snap = u64_ptr::<c_void>(esw[1]);
        let scan = native::slot_ptr(0, dim, snap, ptr::null_mut(), ptr::null_mut(), 0)?;
        let slot = native::slot_ptr(1, dim, 0, ptr::null_mut(), ptr::null_mut(), 0)?;
        let sip = sift_sip_create(cxt.as_ptr().cast(), key_type, est_rows.max(1.0) as u64, max_bytes);
        let dw = native::close_raw(4, dim, 0)?;
        let at_oid = native::close_raw(5, dw[2], i64::from(key_att) as u64)?[0] as u32;
        let typid = get_base_type(at_oid)?;
        let per_tuple = McxtRef::from_raw(native::custom_state_ptr(ec.cast(), 4, ptr::null_mut())?.cast());
        if let Some(mut builder) = SipBuilder::from_raw(sip) {
            while native::slot_bool(2, scan, slot, ptr::null_mut(), ptr::null_mut(), 0)? {
                if !native::slot_bool(
                    3,
                    ec.cast(),
                    slot,
                    st.dimqual.map_or(ptr::null_mut(), |qual| qual.as_ptr().cast()),
                    ptr::null_mut(),
                    0,
                )? {
                    leaf::reset_tuple(ec.cast_const().cast())?;
                    continue;
                }
                per_tuple.switch(|| -> Result<(), SiftError> {
                    let gw = native::slot_raw(4, slot, i64::from(key_att) as u64, ptr::null_mut(), ptr::null_mut(), 0)?;
                    if gw[1] == 0 {
                        let d = gw[0];
                        if typid == TEXTOID || typid == VARCHAROID {
                            let h = crate::ile::pg::with_packed_bytes(d as usize, sip_hash_text)?;
                            builder.insert_hash(h);
                        } else if typid == UUIDOID {
                            let up = sift_pg_sys::pg::DatumGetPointer::<u8>(d as usize);
                            let h = sift_ht::hash_bytes(opt_slice(up, UUID_LEN));
                            builder.insert_hash(h);
                        } else {
                            let k = if typid == INT2OID {
                                i64::from(d as i16)
                            } else if typid == INT8OID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID {
                                d as i64
                            } else {
                                i64::from(d as i32)
                            };
                            builder.insert_i64(k);
                        }
                    }
                    Ok(())
                })?;
                leaf::reset_tuple(ec.cast_const().cast())?;
            }
        }
        leaf::end_scan(slot.cast(), scan)?;
        leaf::close_table(dim, NO_LOCK as u64)?;
        sift_sip_finalize(sip);
        Ok(PgRef::from_raw(sip.cast()))
    }
}

fn sip_bind_dsm(st: &mut RsSipState, dsm: PgRef<'_, CSipParDsm>) {
    // SAFETY: `dsm` points to an initialized DSM segment live until parallel shutdown.
    unsafe {
        let dsm = dsm.as_ptr();
        let base = dsm.cast::<u8>();
        st.dsm = NonNull::new(dsm);
        st.sip = NonNull::new(base.add((*dsm).sip_off).cast());
        st.par_state = CSiftSourceParState {
            refs: if (*dsm).nrefs > 0 { base.add((*dsm).refs_off).cast() } else { ptr::null() },
            nrefs: (*dsm).nrefs,
            ref_bytes: (*dsm).ref_bytes,
            staged_dead: if (*dsm).nstaged > 0 { base.add((*dsm).staged_off).cast() } else { ptr::null() },
            nstaged: (*dsm).nstaged,
            next_unit: &raw mut (*dsm).next_unit,
        };
    }
}

fn sip_flush_par(st: &mut RsSipState) {
    let Some(dsm) = st.dsm.filter(|_| !st.stats_flushed) else {
        return;
    };
    // SAFETY: the segment stays attached as long as the state points to it.
    sift_rs_sip_flush_stats(unsafe { &(*dsm.as_ptr()).counters }, &st.stats);
    st.stats_flushed = true;
}

fn sip_key_input(
    st: &RsSipState,
    css: Scan<'_>,
    estate: Estate<'_>,
    enter: bool,
    inp: &mut SiftAggInputC,
) -> Result<c_int, SiftError> {
    let ints = st.parameters();
    let src_oid = list_nth_int(ints, 0) as u32;
    let fact_rti = list_nth_int(ints, 1) as u32;
    let fact_key = list_nth_int(ints, 4) as i16;
    let is_table = list_nth_int(ints, 7) != 0;
    let source = native::explain_ptr(
        0,
        u64::from(src_oid),
        u64::from(is_table),
        ACCESS_SHARE_LOCK as u64,
        ptr::from_mut(inp).cast::<c_void>(),
    )?;
    if enter {
        let snap = native::custom_state_raw(estate.as_ptr().cast(), 3, ptr::null_mut())?[1];
        leaf::enter_source(source, u64::from(is_table), snap)?;
    }
    leaf::bind_input(ptr::from_mut(inp).cast(), estate.as_ptr())?;
    leaf::close_source(source, u64::from(is_table), NO_LOCK as u64)?;
    let cur_rel = u64_ptr::<c_void>(native::custom_state_raw(css.as_ptr().cast(), 0, ptr::null_mut())?[2]);
    let desc = native::close_raw(4, cur_rel, 0)?[2];
    let key_typid = native::close_raw(5, desc, i64::from(fact_key) as u64)?[0];
    let mv = native::var_ptr(u64::from(fact_rti), i64::from(fact_key) as u64, key_typid, (-1i32) as i64 as u64, 0, 0)?;
    // SAFETY: makeVar returned the fact key.
    sip_add_key_col_impl(inp, unsafe { planner::live(mv)? })
}

fn sip_run(st: &mut RsSipState, css: Scan<'_>, estate: Estate<'_>) -> Result<(), SiftError> {
    unsafe {
        let ints = st.parameters();
        let pushed = list_nth(st.private(), SIFT_SIP_PRIV_FACT_QUALS).as_ptr().cast::<sift_abi::PgNode>();
        let src_oid = list_nth_int(ints, 0) as u32;
        let fact_rti = list_nth_int(ints, 1) as u32;
        let covered_flag = list_nth_int(ints, 8) != 0;
        let mut inp: SiftAggInputC = FromZeros::new_zeroed();
        let slot = sip_key_input(st, css, estate, st.dsm.is_none(), &mut inp)?;
        let esw = native::custom_state_raw(estate.as_ptr().cast(), 3, ptr::null_mut())?;
        let cx = native::reset_ptr(0, esw[0], 0)?;
        st.cx = NonNull::new(cx.cast());
        if covered_flag {
            let na = st.attnos.len();
            st.slots = vec![0; na];
            let cur_rel = u64_ptr::<c_void>(native::custom_state_raw(css.as_ptr().cast(), 0, ptr::null_mut())?[2]);
            let cur_oid = native::close_raw(4, cur_rel, 0)?[0] as u32;
            if !sip_covered_slice(&mut inp, fact_rti, cur_oid, &st.attnos, &mut st.slots)? {
                return Err(SiftError::invariant(format!(
                    "relation {src_oid} does not give the columns its plan reads from it"
                )));
            }
            st.cols = st.slots.iter().map(|&sidx| inp.col[sidx as usize]).collect();
        } else {
            st.slots.clear();
            st.cols.clear();
        }
        let mut quals_buf = [0u64; 5202]; // >= sizeof(SiftAggVexpr) (41616 bytes)
        let compiled = slot >= 0
            && native::bind_bool(
                4,
                cx,
                pushed,
                u64::from(fact_rti),
                esw[2],
                (&raw mut inp).cast(),
                quals_buf.as_mut_ptr().cast(),
            )?;
        if !compiled {
            return Err(SiftError::invariant(format!("the filtered scan of relation {src_oid} is not compiled")));
        }
        if st.dsm.is_none() {
            let budget = leaf::sip_budget()?;
            // SAFETY: `css`, `estate`, and `st.cx` are live PG handles.
            st.sip = NonNull::new(
                sip_build(st, css, estate, McxtRef::from_raw(cx.cast()), inp.col[slot as usize].r#type as u32, budget)?
                    .as_ptr(),
            );
        }
        st.stats = CSiftSipStats::default();
        st.stats_flushed = false;
        st.ran = true;
        let sip = st.sip.map_or(ptr::null_mut(), NonNull::as_ptr);
        if native::explain_bool(4, sip, 0, 0, 0)? {
            return Ok(());
        }
        inp.sip = sip.cast_const().cast();
        inp.sip_slot = slot;
        inp.sip_stats = (&raw mut st.stats).cast();
        if st.dsm.is_some() {
            inp.par = (&raw const st.par_state).cast();
        }
        let inner = rel_open_impl(
            estate,
            &inp,
            if pushed.is_null() { None } else { PgRef::from_raw(quals_buf.as_ptr().cast()) },
            false,
        )?
        .as_ptr()
        .cast::<CSiftAggSource>();
        // SAFETY: `st.cx`, `inner`, `st.sip`, and `st.stats` are live for the scan lifetime.
        st.src = NonNull::new(sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_rs_agg_sip_wrap(cx.cast(), inner, sip.cast_const().cast(), slot, &mut st.stats, output, eb)
        })?);
        Ok(())
    }
}

fn sip_release(st: &mut RsSipState) -> Result<(), SiftError> {
    if let Some(src) = st.src.take() {
        // SAFETY: `st.src` was opened by `sift_rs_agg_sip_wrap` and has not been closed.
        unsafe { ((*src.as_ptr()).close)(src.as_ptr()) };
    }
    if let Some(cx) = st.cx {
        leaf::delete_context(cx.as_ptr().cast())?;
    }
    if st.dsm.is_none() {
        st.sip = None;
    }
    st.cx = None;
    st.slots.clear();
    st.cols.clear();
    st.in_batch = false;
    st.ran = false;
    Ok(())
}

pub extern "C" fn sift_ile_sip_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
        let cs = u64_ptr::<c_void>(csw[1]);
        let cur_rel = u64_ptr::<c_void>(csw[2]);
        let priv_l = u64_ptr::<c_void>(csw[6]);
        let qcx = crate::pg::node_ptr(native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?[0]);
        let private = priv_l.cast();
        let dim_q = list_nth(crate::pg::planner_list(&private), SIFT_SIP_PRIV_DIM_QUALS);
        let dimqual = native::custom_state_ptr(dim_q.as_ptr().cast(), 5, ptr::null_mut())?;
        // SAFETY: the scan owns its open relation, plan and query context throughout initialization.
        let (attnos, context) = unsafe {
            (sip_begin_attrs_vec(planner::live(cur_rel)?, planner::live(cs)?)?, McxtRef::from_raw(qcx.cast()))
        };
        let st = RsSipState::new(NonNull::new(priv_l.cast()), NonNull::new(dimqual.cast()), attnos);
        let owned = context.own(st)?;
        leaf::set_scan(node.cast(), owned.as_opaque().cast())?;
        Ok(())
    })
}
pub unsafe extern "C" fn sift_ile_sip_next(ss: *mut sift_pg_sys::pg::ScanState) -> *mut sift_abi::HostSlot {
    let ss = ss.cast::<c_void>();
    ile_pg_entry!(ptr::null_mut(), {
        let csw = native::custom_state_raw(ss.cast(), 0, ptr::null_mut())?;
        // SAFETY: `csw[0]` holds the `PgOwned<RsSipState>` installed by `sift_ile_sip_begin`.
        unsafe {
            let mut owned = PgOwned::<RsSipState>::from_opaque(u64_ptr(csw[0]))?;
            let st = owned.get().ok_or_else(|| SiftError::invariant("sip state already closed"))?;
            let estate = u64_ptr::<c_void>(csw[3]);
            let scan_slot = u64_ptr::<c_void>(csw[4]);
            let per_tuple = native::custom_state_ptr(crate::pg::node_ptr(csw[5]), 4, ptr::null_mut())?;
            if !st.ran {
                sip_run(st, planner::live(ss)?, planner::live(estate)?)?;
            }
            while let Some(src) = st.src {
                if !st.in_batch {
                    if !((*src.as_ptr()).next)(src.as_ptr(), &mut st.b) {
                        sip_flush_par(st);
                        return Ok(ptr::null_mut());
                    }
                    st.in_batch = true;
                    st.pos = 0;
                }
                let covered = (!st.cols.is_empty()).then_some((st.slots.as_slice(), st.cols.as_slice()));
                let res = sip_emit_row_slices(
                    planner::live(scan_slot)?,
                    planner::live(src.as_ptr())?,
                    &st.b,
                    &mut st.pos,
                    &st.attnos,
                    &mut st.fvals,
                    &mut st.fnull,
                    covered,
                    McxtRef::from_raw(per_tuple.cast()),
                    &mut st.fetches,
                )?;
                if let Some(slot) = res {
                    return Ok(slot.as_ptr());
                }
                st.in_batch = false;
            }
            sip_flush_par(st);
            Ok(ptr::null_mut())
        }
    })
}

fn sip_release_reset(st: &mut RsSipState) -> Result<(), SiftError> {
    // SAFETY: caller owns live `st`.
    sip_release(st)?;
    st.dsm = None;
    st.sip = None;
    st.par_state = EMPTY_PAR_STATE;
    Ok(())
}

pub extern "C" fn sift_ile_sip_end(node: *mut sift_abi::PgCustomScanState) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<c_void>(native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0]);
        if rsp.is_null() {
            return Ok(());
        }
        // SAFETY: `rsp` holds the `PgOwned<RsSipState>` installed by `sift_ile_sip_begin`.
        unsafe {
            let owned = PgOwned::<RsSipState>::from_opaque(rsp)?;
            if let Some(mut st) = owned.take() {
                sip_release_reset(&mut st)?;
                if let Some(context) = st.par_cx {
                    leaf::delete_context(context.as_ptr().cast())?;
                    st.par_cx = None;
                }
            }
        }
        leaf::set_scan(node.cast(), ptr::null_mut())?;
        Ok(())
    })
}

pub extern "C" fn sift_ile_sip_rescan(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let rsp = u64_ptr::<c_void>(native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0]);
        if !rsp.is_null() {
            // SAFETY: `rsp` holds the `PgOwned<RsSipState>` installed by `sift_ile_sip_begin`.
            unsafe {
                let mut owned = PgOwned::<RsSipState>::from_opaque(rsp)?;
                if let Some(st) = owned.get() {
                    st.stats_flushed = false;
                    sip_release(st)?;
                }
            }
        }
        leaf::rescan_custom(node.cast_const().cast())?;
        Ok(())
    })
}

fn with_sip_state<T>(raw: u64, f: impl FnOnce(&mut RsSipState) -> Result<T, SiftError>) -> Result<T, SiftError> {
    // SAFETY: caller provides a live `PgOwned<RsSipState>` installed by `sift_ile_sip_begin`.
    let mut owned = unsafe { PgOwned::<RsSipState>::from_opaque(u64_ptr(raw))? };
    let st = owned.get().ok_or_else(|| SiftError::invariant("sip state already closed"))?;
    f(st)
}

pub unsafe extern "C" fn sift_ile_sip_par_estimate(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_pg_sys::pg::ParallelContext,
) -> usize {
    let node = node.cast::<c_void>();
    ile_pg_entry!(0, {
        let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
        if csw[7] == 0 {
            return Ok(0);
        }
        // SAFETY: `csw[0]` holds a live `PgOwned<RsSipState>`; `par_cx` is created under `qcx`.
        unsafe {
            with_sip_state(csw[0], |st| {
                let estate = u64_ptr::<c_void>(csw[3]);
                let qcx = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?[0];
                let context = native::reset_ptr(0, qcx, 1)?;
                st.par_cx = NonNull::new(context.cast());
                McxtRef::from_raw(context.cast()).switch(|| -> Result<usize, SiftError> {
                    let mut inp: SiftAggInputC = FromZeros::new_zeroed();
                    let slot = sip_key_input(st, planner::live(node)?, planner::live(estate)?, true, &mut inp)?;
                    if slot < 0 {
                        return Err(SiftError::invariant("parallel join filter key column missing"));
                    }
                    let budget = leaf::sip_budget()?;
                    st.par_sip = NonNull::new(
                        sip_build(
                            st,
                            planner::live(node)?,
                            planner::live(estate)?,
                            McxtRef::from_raw(context.cast()),
                            inp.col[slot as usize].r#type as u32,
                            budget,
                        )?
                        .as_ptr(),
                    );
                    st.par_plan = SiftParPlanC {
                        refs: ptr::null_mut(),
                        nrefs: 0,
                        ref_bytes: 0,
                        staged_dead: ptr::null_mut(),
                        nstaged: 0,
                        pad_36: [0; 20],
                    };
                    rel_par_plan_impl(planner::live(estate)?, &inp, &mut st.par_plan)?;
                    let n_blocks =
                        native::explain_raw(5, st.par_sip.map_or(ptr::null_mut(), NonNull::as_ptr), 0, 0, 0)?[0] as u32;
                    let layout = sift_rs_sip_dsm_layout(
                        mem::size_of::<CSipParDsm>(),
                        n_blocks,
                        st.par_plan.nrefs as u32,
                        st.par_plan.ref_bytes as u32,
                        st.par_plan.nstaged,
                    );
                    st.dsm_sip_off = layout.sip_off;
                    st.dsm_sip_sz = layout.sip_sz;
                    st.dsm_refs_off = layout.refs_off;
                    st.dsm_staged_off = layout.staged_off;
                    Ok(layout.total)
                })
            })
        }
    })
}

pub unsafe extern "C" fn sift_ile_sip_par_init(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_pg_sys::pg::ParallelContext,
    coord: *mut c_void,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
        if csw[7] == 0 {
            return Ok(());
        }
        // SAFETY: `csw[0]` holds a live `PgOwned<RsSipState>`; `coord` has room for `sift_ile_sip_par_estimate`.
        unsafe {
            with_sip_state(csw[0], |st| {
                let dsm = coord.cast::<CSipParDsm>();
                *dsm = CSipParDsm::default();
                (*dsm).nrefs = st.par_plan.nrefs as u32;
                (*dsm).ref_bytes = st.par_plan.ref_bytes as u32;
                (*dsm).nstaged = st.par_plan.nstaged;
                (*dsm).sip_off = st.dsm_sip_off;
                (*dsm).refs_off = st.dsm_refs_off;
                (*dsm).staged_off = st.dsm_staged_off;
                let base = coord.cast::<u8>();
                sift_pg_base::guard::copy_opt(
                    st.par_sip.map_or(ptr::null_mut(), NonNull::as_ptr).cast::<u8>(),
                    base.add((*dsm).sip_off),
                    st.dsm_sip_sz,
                );
                if (*dsm).nrefs > 0 {
                    sift_pg_base::guard::copy_opt(
                        st.par_plan.refs.cast::<u8>(),
                        base.add((*dsm).refs_off),
                        ((*dsm).nrefs as usize) * ((*dsm).ref_bytes as usize),
                    );
                }
                if (*dsm).nstaged > 0 {
                    sift_pg_base::guard::copy_opt(
                        st.par_plan.staged_dead.cast::<u8>(),
                        base.add((*dsm).staged_off),
                        ((*dsm).nstaged as usize) * mem::size_of::<u64>(),
                    );
                }
                sip_bind_dsm(st, planner::live(dsm)?);
                if let Some(context) = st.par_cx {
                    leaf::delete_context(context.as_ptr().cast())?;
                    st.par_cx = None;
                }
                Ok(())
            })
        }
    })
}

pub unsafe extern "C" fn sift_ile_sip_par_reinit(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_pg_sys::pg::ParallelContext,
    coord: *mut c_void,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
        if csw[7] == 0 {
            return Ok(());
        }
        // SAFETY: `csw[0]` holds a live `PgOwned<RsSipState>`; `coord` holds an initialized `CSipParDsm`.
        unsafe {
            with_sip_state(csw[0], |st| {
                let dsm = coord.cast::<CSipParDsm>();
                let estate = u64_ptr::<c_void>(csw[3]);
                let shared = (coord.cast::<u8>().add((*dsm).sip_off)).cast::<c_void>();
                let sw = native::explain_raw(5, shared, 0, 0, 0)?;
                let (sh_blocks, sh_ktype) = (sw[0] as u32, sw[1] as u32);
                let cx = native::reset_ptr(1, 1, 0)?;
                let sip = sip_build(
                    st,
                    planner::live(node)?,
                    planner::live(estate)?,
                    McxtRef::from_raw(cx.cast()),
                    sh_ktype,
                    (sh_blocks as u64) * (SIFT_SBBF_BLOCK_BYTES as u64),
                )?;
                let nb = native::explain_raw(5, sip.as_ptr(), 0, 0, 0)?[0] as u32;
                if nb != sh_blocks {
                    let _ = leaf::delete_context(cx);
                    return Err(SiftError::invariant(format!(
                        "the join filter of a rescan has {nb} blocks, its segment {sh_blocks}"
                    )));
                }
                let bytes = SIFT_SIP_HDR_BYTES + (nb as usize) * SIFT_SBBF_BLOCK_BYTES;
                sift_pg_base::guard::copy_opt(sip.as_ptr().cast::<u8>(), shared.cast::<u8>(), bytes);
                leaf::delete_context(cx)?;
                sip_bind_dsm(st, planner::live(dsm)?);
                (*dsm).next_unit = 0;
                (*dsm).counters = Default::default();
                st.has_par_totals = false;
                Ok(())
            })
        }
    })
}

pub unsafe extern "C" fn sift_ile_sip_par_worker(
    node: *mut sift_abi::PgCustomScanState,
    _toc: *mut c_void,
    coord: *mut c_void,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
        if csw[7] != 0 {
            // SAFETY: `csw[0]` holds a live `PgOwned<RsSipState>` and `coord` is a live DSM segment.
            unsafe {
                let mut owned = PgOwned::<RsSipState>::from_opaque(u64_ptr(csw[0]))?;
                if let Some(st) = owned.get() {
                    sip_bind_dsm(st, planner::live(coord)?);
                }
            }
        }
        Ok(())
    })
}

pub extern "C" fn sift_ile_sip_par_shutdown(node: *mut sift_abi::PgCustomScanState) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<c_void>(native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0]);
        if rsp.is_null() {
            return Ok(());
        }
        // SAFETY: `rsp` holds a live `PgOwned<RsSipState>`; `st.dsm` is live until shutdown completes.
        unsafe {
            let mut owned = PgOwned::<RsSipState>::from_opaque(rsp)?;
            let Some(st) = owned.get() else {
                return Ok(());
            };
            let Some(dsm) = st.dsm else {
                return Ok(());
            };
            sip_flush_par(st);
            sift_rs_sip_load_totals(&(*dsm.as_ptr()).counters, &mut st.par_totals);
            st.has_par_totals = true;
            sip_release_reset(st)?;
        }
        Ok(())
    })
}

pub unsafe extern "C" fn sift_ile_sip_explain(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut PgList,
    es: *mut sift_abi::PgExplainState,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let raw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0];
        // SAFETY: `raw` holds a live `PgOwned<RsSipState>`.
        {
            with_sip_state(raw, |st| {
                let ss = if st.has_par_totals { &st.par_totals } else { &st.stats };
                let ints = st.parameters();
                let src_oid = list_nth_int(ints, 0) as u32;
                let dim_oid = list_nth_int(ints, 2) as u32;
                let is_table = list_nth_int(ints, 7) != 0;
                native::explain(6, es, 0, u64::from(src_oid), u64::from(is_table))?;
                leaf::explain_lookup(es, dim_oid)?;
                if st.ran || st.has_par_totals {
                    leaf::explain_keys(es)?;
                    if native::explain_bool(6, es, 5, 0, 0)? && !st.has_par_totals {
                        leaf::explain_fetches(es, st.fetches)?;
                    }
                    if ss.granules_pruned > 0 {
                        native::explain(6, es, 4, c"Granules Pruned".as_ptr(), ss.granules_pruned)?;
                    }
                    native::explain(6, es, 4, c"Rows Before Join Filter".as_ptr(), ss.rows_in)?;
                    native::explain(6, es, 4, c"Rows After Join Filter".as_ptr(), ss.rows_out)?;
                }
                Ok(())
            })
        }
    })
}
