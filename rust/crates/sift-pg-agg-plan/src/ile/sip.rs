use super::native;
use super::sip_plan::{sift_agg_sip_begin_attrs, sip_add_key_col_impl, sip_covered_impl};
use super::util::{rel_par_plan_impl, sift_agg_rel_open};
use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use crate::abi::consts::{SIFT_SBBF_BLOCK_BYTES, SIFT_SIP_HDR_BYTES};
use crate::abi::consts::{SIFT_SIP_PRIV_DIM_QUALS, SIFT_SIP_PRIV_FACT_QUALS, UUID_LEN};
use crate::guard::opt_slice;
use crate::hooks::sift_sip_insert_hash;
use crate::hooks::{
    sift_agg_sip_add_key, sift_agg_sip_finish, sift_agg_sip_start, sift_rs_agg_sip_wrap,
    sift_rs_sip_dsm_layout, sift_rs_sip_flush_stats, sift_rs_sip_load_totals,
    sift_rs_sip_next_active_row,
};
use crate::ile::leaf;
use crate::ile::pg::{get_base_type, list_nth, list_nth_int, pg_alloc_in, u64_ptr};
use crate::ile_pg_entry;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::pg::{INT2OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_agg_abi::core_sip::CSiftSipStats;
use sift_pg_agg_abi::core_sip_pg::{CSiftAggBatch, CSiftAggSource};
use sift_pg_agg_abi::f1_abi_src::{SiftAggInColC, SiftAggInputC};
use sift_pg_agg_abi::f1_abi_ws::SiftParPlanC;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSipParDsm {
    nrefs: u32,
    ref_bytes: u32,
    nstaged: u32,
    sip_off: usize,
    refs_off: usize,
    staged_off: usize,
    next_unit: u64,
    counters: [u64; 4],
}
use sift_pg_agg_abi::f2::agg_scan_batch::CSiftSourceParState;
#[inline]
fn empty_par_state() -> CSiftSourceParState {
    CSiftSourceParState {
        refs: ptr::null(),
        nrefs: 0,
        ref_bytes: 0,
        staged_dead: ptr::null(),
        nstaged: 0,
        next_unit: ptr::null_mut(),
    }
}
struct RsSipState {
    own: *mut sift_abi::PgNode,
    priv_list: *mut sift_abi::PgList,
    dimqual: *mut sift_abi::PgNode,
    attnos: *mut i16,
    nattrs: c_int,
    slots: *mut c_int,
    cols: *mut SiftAggInColC,
    fetches: u64,
    fvals: *mut usize,
    fnull: *mut bool,
    cx: *mut sift_abi::PgNode,
    par_cx: *mut sift_abi::HostMemCtx,
    sip: *mut sift_abi::PgNode,
    par_sip: *mut sift_abi::PgNode,
    par_plan: SiftParPlanC,
    dsm_sip_off: usize,
    dsm_sip_sz: usize,
    dsm_refs_off: usize,
    dsm_staged_off: usize,
    dsm: *mut CSipParDsm,
    par_state: CSiftSourceParState,
    par_totals: CSiftSipStats,
    stats: CSiftSipStats,
    has_par_totals: bool,
    stats_flushed: bool,
    in_batch: bool,
    ran: bool,
    src: *mut CSiftAggSource,
    b: CSiftAggBatch,
    pos: u16,
}
impl RsSipState {
    fn new_empty() -> Self {
        Self {
            own: ptr::null_mut(),
            priv_list: ptr::null_mut(),
            dimqual: ptr::null_mut(),
            attnos: ptr::null_mut(),
            nattrs: 0,
            slots: ptr::null_mut(),
            cols: ptr::null_mut(),
            fetches: 0,
            fvals: ptr::null_mut(),
            fnull: ptr::null_mut(),
            cx: ptr::null_mut(),
            par_cx: ptr::null_mut(),
            sip: ptr::null_mut(),
            par_sip: ptr::null_mut(),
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
            dsm: ptr::null_mut(),
            par_state: empty_par_state(),
            par_totals: CSiftSipStats::default(),
            stats: CSiftSipStats::default(),
            has_par_totals: false,
            stats_flushed: false,
            in_batch: false,
            ran: false,
            src: ptr::null_mut(),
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
unsafe extern "C" fn drop_sip_state_mem(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsSipState>()) };
}
/* ---- Shared public SIP helpers ---- */
pub fn sip_emit_row_impl(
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
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let br = &*b;
        let r = sift_rs_sip_next_active_row(br.n, br.mask, pos);
        if r < 0 {
            return Ok(ptr::null_mut());
        }
        let na = nattrs.max(0) as usize;
        if !slots.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tuple_mcx);
            let res = (|| -> Result<(), SiftError> {
                let (sl_s, col_s) = (opt_slice(slots, na), opt_slice(cols, na));
                for i in 0..na {
                    let vec_p = br.col.add(sl_s[i] as usize);
                    let fv = native::bind(
                        5,
                        vec_p.cast_mut().cast(),
                        r as u64,
                        u64::from(col_s[i].typid),
                        i64::from(col_s[i].scale) as u64,
                        fnull.add(i).cast(),
                        ptr::null_mut(),
                    )?;
                    *fvals.add(i) = fv as usize;
                }
                Ok(())
            })();
            drop(_old_mcxt);
            res?;
        } else {
            let ok = if br.tag.is_null() {
                false
            } else {
                let tag = *br.tag.add(r as usize);
                ((*src).fetch)(src, tag, attnos, nattrs, fvals, fnull)
            };
            if !ok {
                return Err(SiftError::invariant(
                    "a row of the filtered scan has no columns to fetch",
                ));
            }
            *fetches += 1;
        }
        native::slot_ptr(
            7,
            slot.cast(),
            attnos.cast_mut().cast::<c_void>(),
            fvals.cast(),
            fnull as *mut _,
            na as u64,
        )
    }
}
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
        (sip_emit_row_impl(
            slot,
            src,
            b,
            pos,
            attnos,
            nattrs,
            fvals,
            fnull,
            slots,
            cols,
            per_tuple_mcx,
            fetches,
        ))
        .map(|p| p.cast())
    })
}
/* ---- SIP CustomScan executor callbacks ---- */
fn sip_hash_text(data: &[u8]) -> u64 {
    let bytes = data;
    let h = sift_ht::hash_lenpfx(bytes);
    sift_ht::hash1(h)
}
fn sip_build(
    st: &RsSipState,
    css: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    cxt: *mut sift_abi::PgNode,
    key_type: u32,
    max_bytes: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let ints = list_nth(st.priv_list.cast(), 0);
        let dim_oid = list_nth_int(ints.cast(), 2) as u32;
        let key_att = list_nth_int(ints.cast(), 5) as i16;
        let est_rows = f64::from(list_nth_int(ints.cast(), 6));
        let dim = native::close_ptr(0, u64::from(dim_oid), ACCESS_SHARE_LOCK as u64)?;
        let csw = native::custom_state_raw(css, 0, ptr::null_mut())?;
        let ec = u64_ptr::<c_void>(csw[5]);
        let esw = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?;
        let snap = u64_ptr::<c_void>(esw[1]);
        let scan = native::slot_ptr(0, dim, snap, ptr::null_mut(), ptr::null_mut(), 0)?;
        let slot = native::slot_ptr(1, dim, 0, ptr::null_mut(), ptr::null_mut(), 0)?;
        let sip = sift_agg_sip_start(cxt.cast(), key_type, est_rows, max_bytes);
        let dw = native::close_raw(4, dim, 0)?;
        let at_oid = native::close_raw(5, dw[2], i64::from(key_att) as u64)?[0] as u32;
        let typid = get_base_type(at_oid)?;
        let per_tuple = native::custom_state_ptr(ec.cast(), 4, ptr::null_mut())?;
        while native::slot_bool(2, scan, slot, ptr::null_mut(), ptr::null_mut(), 0)? {
            if !native::slot_bool(3, ec.cast(), slot, st.dimqual, ptr::null_mut(), 0)? {
                leaf::reset_tuple(ec.cast_const().cast())?;
                continue;
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast());
            let res = (|| -> Result<(), SiftError> {
                let gw = native::slot_raw(
                    4,
                    slot,
                    i64::from(key_att) as u64,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                )?;
                if gw[1] == 0 {
                    let d = gw[0];
                    if typid == TEXTOID || typid == VARCHAROID {
                        let tw = native::packed_raw(d)?;
                        let h = sip_hash_text(opt_slice(u64_ptr(tw[0]), tw[1] as usize));
                        sift_sip_insert_hash(sip.cast(), h);
                    } else if typid == UUIDOID {
                        let up = native::uuid_ptr(d)?.cast::<u8>();
                        let h = sift_ht::hash_bytes(opt_slice(up, UUID_LEN));
                        sift_sip_insert_hash(sip.cast(), h);
                    } else {
                        let k = if typid == INT2OID {
                            i64::from(d as i16)
                        } else if typid == INT8OID
                            || typid == TIMESTAMPOID
                            || typid == TIMESTAMPTZOID
                        {
                            d as i64
                        } else {
                            i64::from(d as i32)
                        };
                        sift_agg_sip_add_key(sip, k);
                    }
                }
                Ok(())
            })();
            drop(_old_mcxt);
            res?;
            leaf::reset_tuple(ec.cast_const().cast())?;
        }
        leaf::end_scan(slot.cast(), scan)?;
        leaf::close_table(dim, NO_LOCK as u64)?;
        sift_agg_sip_finish(sip);
        Ok(sip.cast())
    }
}
fn sip_bind_dsm(st: &mut RsSipState, dsm: *mut CSipParDsm) {
    unsafe {
        let d = &mut *dsm;
        let base = dsm.cast::<u8>();
        st.dsm = dsm;
        st.sip = base.add(d.sip_off).cast();
        st.par_state = CSiftSourceParState {
            refs: if d.nrefs > 0 {
                base.add(d.refs_off).cast()
            } else {
                ptr::null()
            },
            nrefs: d.nrefs,
            ref_bytes: d.ref_bytes,
            staged_dead: if d.nstaged > 0 {
                base.add(d.staged_off).cast()
            } else {
                ptr::null()
            },
            nstaged: d.nstaged,
            next_unit: &raw mut d.next_unit,
        };
    }
}
fn sip_flush_par(st: &mut RsSipState) {
    if st.dsm.is_null() || st.stats_flushed {
        return;
    }
    unsafe { sift_rs_sip_flush_stats((*st.dsm).counters.as_mut_ptr(), &st.stats) };
    st.stats_flushed = true;
}
fn sip_key_input(
    st: &RsSipState,
    css: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    enter: bool,
    inp: &mut SiftAggInputC,
) -> Result<c_int, SiftError> {
    let ints = list_nth(st.priv_list.cast(), 0);
    let src_oid = list_nth_int(ints.cast(), 0) as u32;
    let fact_rti = list_nth_int(ints.cast(), 1) as u32;
    let fact_key = list_nth_int(ints.cast(), 4) as i16;
    let is_table = list_nth_int(ints.cast(), 7) != 0;
    let source = native::explain_ptr(
        0,
        u64::from(src_oid),
        u64::from(is_table),
        ACCESS_SHARE_LOCK as u64,
        ptr::from_mut(inp).cast::<c_void>(),
    )?;
    if enter {
        let snap = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?[1];
        leaf::enter_source(source, u64::from(is_table), snap)?;
    }
    leaf::bind_input(ptr::from_mut(inp).cast(), estate)?;
    leaf::close_source(source, u64::from(is_table), NO_LOCK as u64)?;
    let cur_rel = u64_ptr::<c_void>(native::custom_state_raw(css, 0, ptr::null_mut())?[2]);
    let desc = native::close_raw(4, cur_rel, 0)?[2];
    let key_typid = native::close_raw(5, desc, i64::from(fact_key) as u64)?[0];
    let mv = native::var_ptr(
        u64::from(fact_rti),
        i64::from(fact_key) as u64,
        key_typid,
        (-1i32) as i64 as u64,
        0,
        0,
    )?;
    sip_add_key_col_impl(inp, mv)
}
fn sip_run(
    st: &mut RsSipState,
    css: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    unsafe {
        let ints = list_nth(st.priv_list.cast(), 0);
        let pushed = list_nth(st.priv_list.cast(), SIFT_SIP_PRIV_FACT_QUALS);
        let src_oid = list_nth_int(ints.cast(), 0) as u32;
        let fact_rti = list_nth_int(ints.cast(), 1) as u32;
        let covered_flag = list_nth_int(ints.cast(), 8) != 0;
        let mut inp: SiftAggInputC = FromZeros::new_zeroed();
        let slot = sip_key_input(st, css, estate, st.dsm.is_null(), &mut inp)?;
        let esw = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?;
        st.cx = native::reset_ptr(0, esw[0], 0)?;
        if covered_flag {
            let na = st.nattrs.max(1) as usize;
            st.slots = pg_alloc_in(st.cx.cast(), na * mem::size_of::<c_int>(), false)?.cast();
            st.cols =
                pg_alloc_in(st.cx.cast(), na * mem::size_of::<SiftAggInColC>(), false)?.cast();
            let cur_rel = u64_ptr::<c_void>(native::custom_state_raw(css, 0, ptr::null_mut())?[2]);
            let cur_oid = native::close_raw(4, cur_rel, 0)?[0] as u32;
            if !sip_covered_impl(&mut inp, fact_rti, cur_oid, st.attnos, st.nattrs, st.slots)? {
                return Err(SiftError::invariant(format!(
                    "relation {src_oid} does not give the columns its plan reads from it"
                )));
            }
            for i in 0..(st.nattrs.max(0) as usize) {
                let sidx = *st.slots.add(i) as usize;
                *st.cols.add(i) = inp.col[sidx];
            }
        }
        let mut quals_buf = [0u64; 5202]; // >= sizeof(SiftAggVexpr) (41616 bytes)
        let compiled = slot >= 0
            && native::bind_bool(
                4,
                st.cx,
                pushed,
                u64::from(fact_rti),
                esw[2],
                (&raw mut inp).cast(),
                quals_buf.as_mut_ptr().cast(),
            )?;
        if !compiled {
            return Err(SiftError::invariant(format!(
                "the filtered scan of relation {src_oid} is not compiled"
            )));
        }
        if st.dsm.is_null() {
            let budget = leaf::sip_budget()?;
            st.sip = sip_build(
                st,
                css,
                estate,
                st.cx,
                inp.col[slot as usize].r#type as u32,
                budget,
            )?;
        }
        st.stats = CSiftSipStats::default();
        st.stats_flushed = false;
        st.ran = true;
        if native::explain_bool(4, st.sip, 0, 0, 0)? {
            return Ok(());
        }
        inp.sip = st.sip.cast_const().cast();
        inp.sip_slot = slot;
        inp.sip_stats = (&raw mut st.stats).cast();
        if !st.dsm.is_null() {
            inp.par = (&raw const st.par_state).cast();
        }
        let inner = sift_agg_rel_open(
            estate,
            &inp,
            if pushed.is_null() {
                ptr::null()
            } else {
                quals_buf.as_ptr().cast()
            },
            false,
        )
        .cast::<CSiftAggSource>();
        let wrapped = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_rs_agg_sip_wrap(
                st.cx.cast(),
                inner,
                st.sip.cast_const().cast(),
                slot,
                &mut st.stats,
                output,
                eb,
            )
        })?;
        st.src = wrapped;
        Ok(())
    }
}
fn sip_release(st: &mut RsSipState) -> Result<(), SiftError> {
    if !st.src.is_null() {
        unsafe { ((*st.src).close)(st.src) };
    }
    if !st.cx.is_null() {
        leaf::delete_context(st.cx)?;
    }
    st.src = ptr::null_mut();
    if st.dsm.is_null() {
        st.sip = ptr::null_mut();
    }
    st.cx = ptr::null_mut();
    st.slots = ptr::null_mut();
    st.cols = ptr::null_mut();
    st.in_batch = false;
    st.ran = false;
    Ok(())
}
pub unsafe extern "C" fn sift_ile_sip_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    let node = node.cast::<c_void>();
    unsafe {
        ile_pg_entry!((), {
            let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
            let cs = u64_ptr::<c_void>(csw[1]);
            let cur_rel = u64_ptr::<c_void>(csw[2]);
            let priv_l = u64_ptr::<c_void>(csw[6]);
            let qcx = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?[0] as usize
                as *mut sift_abi::PgNode;
            let mut st = Box::new(RsSipState::new_empty());
            st.priv_list = priv_l.cast();
            let dim_q = list_nth(priv_l.cast_const().cast(), SIFT_SIP_PRIV_DIM_QUALS);
            st.dimqual = native::custom_state_ptr(dim_q, 5, ptr::null_mut())?;
            sift_agg_sip_begin_attrs(
                cur_rel,
                cs,
                &mut st.attnos,
                &mut st.nattrs,
                &mut st.fvals,
                &mut st.fnull,
            );
            let raw = Box::into_raw(st);
            let own = native::owned_ptr(
                qcx,
                raw as *mut _,
                (drop_sip_state_mem as *const ()).cast_mut().cast(),
                0,
            )?;
            (*raw).own = own;
            leaf::set_scan(node.cast(), raw.cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_ile_sip_next(
    ss: *mut sift_abi::handles::ScanState,
) -> *mut sift_abi::HostSlot {
    sift_pg_base::ffi_catch_or!(core::ptr::null_mut(), {
        let ss = ss.cast::<c_void>();
        ile_pg_entry!(ptr::null_mut(), {
            let csw = native::custom_state_raw(ss.cast(), 0, ptr::null_mut())?;
            let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
            let estate = u64_ptr::<c_void>(csw[3]);
            let scan_slot = u64_ptr::<c_void>(csw[4]);
            let per_tuple = native::custom_state_ptr(
                csw[5] as usize as *mut sift_abi::PgNode,
                4,
                ptr::null_mut(),
            )?;
            if !st.ran {
                sip_run(st, ss.cast(), estate.cast())?;
            }
            while !st.src.is_null() {
                if !st.in_batch {
                    if !unsafe { ((*st.src).next)(st.src, &mut st.b) } {
                        sip_flush_par(st);
                        return Ok(ptr::null_mut());
                    }
                    st.in_batch = true;
                    st.pos = 0;
                }
                let res = sip_emit_row_impl(
                    scan_slot.cast(),
                    st.src,
                    &st.b,
                    &mut st.pos,
                    st.attnos,
                    st.nattrs,
                    st.fvals,
                    st.fnull,
                    st.slots,
                    st.cols,
                    per_tuple.cast(),
                    &mut st.fetches,
                )?;
                if !res.is_null() {
                    return Ok(res.cast());
                }
                st.in_batch = false;
            }
            sip_flush_par(st);
            Ok(ptr::null_mut())
        })
    })
}
fn sip_release_reset(st: &mut RsSipState) -> Result<(), SiftError> {
    sip_release(st)?;
    st.dsm = ptr::null_mut();
    st.sip = ptr::null_mut();
    st.par_state = empty_par_state();
    Ok(())
}
pub unsafe extern "C" fn sift_ile_sip_end(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        ile_pg_entry!((), {
            let rsp = u64_ptr::<RsSipState>(
                native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0],
            );
            if rsp.is_null() {
                return Ok(());
            }
            let st = &mut *rsp;
            sip_release_reset(st)?;
            if !st.par_cx.is_null() {
                leaf::delete_context(st.par_cx.cast())?;
                st.par_cx = ptr::null_mut();
            }
            if !st.own.is_null() {
                leaf::disown(st.own)?;
            }
            leaf::set_scan(node.cast(), ptr::null_mut())?;
            sift_pg_base::guard::drop_raw_box(rsp);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_ile_sip_rescan(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let rsp =
            u64_ptr::<RsSipState>(native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0]);
        if !rsp.is_null() {
            let st = unsafe { &mut *rsp };
            st.stats_flushed = false;
            sip_release(st)?;
        }
        leaf::rescan_custom(node.cast_const().cast())?;
        Ok(())
    })
}
pub unsafe extern "C" fn sift_ile_sip_par_estimate(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_abi::handles::ParallelContext,
) -> usize {
    sift_pg_base::ffi_catch_or!(0, {
        unsafe {
            let node = node.cast::<c_void>();
            ile_pg_entry!(0, {
                let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
                if csw[7] == 0 {
                    return Ok(0);
                }
                let st = &mut *u64_ptr::<RsSipState>(csw[0]);
                let estate = u64_ptr::<c_void>(csw[3]);
                let qcx = native::custom_state_raw(estate.cast(), 3, ptr::null_mut())?[0];
                st.par_cx = native::reset_ptr(0, qcx, 1)?.cast();
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.par_cx);
                let res = (|| -> Result<usize, SiftError> {
                    let mut inp: SiftAggInputC = FromZeros::new_zeroed();
                    let slot = sip_key_input(st, node.cast(), estate.cast(), true, &mut inp)?;
                    if slot < 0 {
                        return Err(SiftError::invariant(
                            "parallel join filter key column missing",
                        ));
                    }
                    let budget = leaf::sip_budget()?;
                    st.par_sip = sip_build(
                        st,
                        node.cast(),
                        estate.cast(),
                        st.par_cx.cast(),
                        inp.col[slot as usize].r#type as u32,
                        budget,
                    )?;
                    st.par_plan = SiftParPlanC {
                        refs: ptr::null_mut(),
                        nrefs: 0,
                        ref_bytes: 0,
                        staged_dead: ptr::null_mut(),
                        nstaged: 0,
                        pad_36: [0; 20],
                    };
                    rel_par_plan_impl(estate.cast(), &inp, (&raw mut st.par_plan).cast())?;
                    let n_blocks = native::explain_raw(5, st.par_sip, 0, 0, 0)?[0] as u32;
                    Ok({
                        sift_rs_sip_dsm_layout(
                            sift_pg_agg_exec::filter::sip_pg::SiftRsSipDsmLayoutArgs {
                                dsm_hdr_sz: mem::size_of::<CSipParDsm>(),
                                n_blocks,
                                nrefs: st.par_plan.nrefs as u32,
                                ref_bytes: st.par_plan.ref_bytes as u32,
                                nstaged: st.par_plan.nstaged,
                                sip_off_out: &mut st.dsm_sip_off,
                                sip_sz_out: &mut st.dsm_sip_sz,
                                refs_off_out: &mut st.dsm_refs_off,
                                staged_off_out: &mut st.dsm_staged_off,
                            },
                        )
                    })
                })();
                drop(_old_mcxt);
                res
            })
        }
    })
}
pub unsafe extern "C" fn sift_ile_sip_par_init(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_abi::handles::ParallelContext,
    coord: *mut c_void,
) {
    sift_pg_base::ffi_catch_or!((), {
        let node = node.cast::<c_void>();
        ile_pg_entry!((), {
            let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
            if csw[7] == 0 {
                return Ok(());
            }
            let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
            let dsm = coord.cast::<CSipParDsm>();
            unsafe {
                *dsm = CSipParDsm::default();
                (*dsm).nrefs = st.par_plan.nrefs as u32;
                (*dsm).ref_bytes = st.par_plan.ref_bytes as u32;
                (*dsm).nstaged = st.par_plan.nstaged;
                (*dsm).sip_off = st.dsm_sip_off;
                (*dsm).refs_off = st.dsm_refs_off;
                (*dsm).staged_off = st.dsm_staged_off;
                let base = coord.cast::<u8>();
                sift_pg_base::guard::copy_opt(
                    st.par_sip.cast::<u8>(),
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
            }
            sip_bind_dsm(st, dsm);
            if !st.par_cx.is_null() {
                leaf::delete_context(st.par_cx.cast())?;
                st.par_cx = ptr::null_mut();
            }
            Ok(())
        })
    })
}
pub unsafe extern "C" fn sift_ile_sip_par_reinit(
    node: *mut sift_abi::PgCustomScanState,
    _pcxt: *mut sift_abi::handles::ParallelContext,
    coord: *mut c_void,
) {
    sift_pg_base::ffi_catch_or!((), {
        let node = node.cast::<c_void>();
        unsafe {
            ile_pg_entry!((), {
                let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
                if csw[7] == 0 {
                    return Ok(());
                }
                let st = &mut *u64_ptr::<RsSipState>(csw[0]);
                let dsm = coord.cast::<CSipParDsm>();
                let estate = u64_ptr::<c_void>(csw[3]);
                let shared = (coord.cast::<u8>().add((*dsm).sip_off)).cast::<c_void>();
                let sw = native::explain_raw(5, shared, 0, 0, 0)?;
                let sh_blocks = sw[0] as u32;
                let sh_ktype = sw[1] as u32;
                let cx = native::reset_ptr(1, 1, 0)?;
                let sip = sip_build(
                    st,
                    node.cast(),
                    estate.cast(),
                    cx,
                    sh_ktype,
                    (sh_blocks as u64) * (SIFT_SBBF_BLOCK_BYTES as u64),
                )?;
                let nb = native::explain_raw(5, sip, 0, 0, 0)?[0] as u32;
                if nb != sh_blocks {
                    let _ = leaf::delete_context(cx);
                    return Err(SiftError::invariant(format!(
                        "the join filter of a rescan has {nb} blocks, its segment {sh_blocks}"
                    )));
                }
                let bytes = SIFT_SIP_HDR_BYTES + (nb as usize) * SIFT_SBBF_BLOCK_BYTES;
                sift_pg_base::guard::copy_opt(sip.cast::<u8>(), shared.cast::<u8>(), bytes);
                leaf::delete_context(cx)?;
                sip_bind_dsm(st, dsm);
                (*dsm).next_unit = 0;
                (*dsm).counters = [0; 4];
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
    sift_pg_base::ffi_catch_or!((), {
        let node = node.cast::<c_void>();
        ile_pg_entry!((), {
            let csw = native::custom_state_raw(node.cast(), 0, ptr::null_mut())?;
            if csw[7] != 0 {
                let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
                sip_bind_dsm(st, coord.cast());
            }
            Ok(())
        })
    })
}
pub unsafe extern "C" fn sift_ile_sip_par_shutdown(node: *mut sift_abi::PgCustomScanState) {
    unsafe {
        ile_pg_entry!((), {
            let rsp = u64_ptr::<RsSipState>(
                native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0],
            );
            if rsp.is_null() {
                return Ok(());
            }
            let st = &mut *rsp;
            if st.dsm.is_null() {
                return Ok(());
            }
            sip_flush_par(st);
            sift_rs_sip_load_totals((*st.dsm).counters.as_ptr(), &mut st.par_totals);
            st.has_par_totals = true;
            sip_release_reset(st)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_ile_sip_explain(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    let node = node.cast::<c_void>();
    ile_pg_entry!((), {
        let rsp =
            u64_ptr::<RsSipState>(native::custom_state_raw(node.cast(), 0, ptr::null_mut())?[0]);
        let st = unsafe { &*rsp };
        let ss = if st.has_par_totals {
            &st.par_totals
        } else {
            &st.stats
        };
        let ints = list_nth(st.priv_list.cast(), 0);
        let src_oid = list_nth_int(ints.cast(), 0) as u32;
        let dim_oid = list_nth_int(ints.cast(), 2) as u32;
        let is_table = list_nth_int(ints.cast(), 7) != 0;
        native::explain(6, es, 0, u64::from(src_oid), u64::from(is_table))?;
        leaf::explain_lookup(es, dim_oid)?;
        if st.ran || st.has_par_totals {
            leaf::explain_keys(es)?;
            if native::explain_bool(6, es, 5, 0, 0)? && !st.has_par_totals {
                leaf::explain_fetches(es, st.fetches)?;
            }
            if ss.granules_pruned > 0 {
                native::explain(
                    6,
                    es,
                    4,
                    c"Granules Pruned".as_ptr().cast_mut().cast::<c_void>(),
                    ss.granules_pruned,
                )?;
            }
            native::explain(
                6,
                es,
                4,
                c"Rows Before Join Filter"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>(),
                ss.rows_in,
            )?;
            native::explain(
                6,
                es,
                4,
                c"Rows After Join Filter"
                    .as_ptr()
                    .cast_mut()
                    .cast::<c_void>(),
                ss.rows_out,
            )?;
        }
        Ok(())
    })
}
