//! Rust implementation of Sift Join Filter (SIP) execution, parallel DSM
//! coordination, and EXPLAIN reporting migrated from `src/host_pg/agg_exec_inset_sip.c`.

use crate::abi::consts::{ACCESS_SHARE_LOCK, NO_LOCK};
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::{INT2OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::sip::sift_sip_insert_hash;
use crate::guard::{host_try, opt_slice};
use crate::ile_pg_entry;
use crate::r3_agv_ffi::sip::{
    CSiftAggBatch, CSiftAggSource, CSiftSipStats, sift_agg_sip_add_key, sift_agg_sip_finish,
    sift_agg_sip_start, sift_rs_agg_sip_wrap, sift_rs_sip_dsm_layout, sift_rs_sip_flush_stats,
    sift_rs_sip_load_totals, sift_rs_sip_next_active_row,
};
use crate::r3_f1_ws_ffi::abi::SiftParPlanC;
use crate::r3_f1_ws_ffi::abi_src::{SiftAggInColC, SiftAggInputC};

use super::pg_leaf::{
    get_base_type, ile_op, ile_op_bool, ile_op_ptr, ile_op_raw, list_nth, list_nth_int,
    mcxt_switch, pg_alloc_in, ptr_u64, u64_ptr,
};
use super::sip_plan::{sift_agg_sip_begin_attrs, sip_add_key_col_impl, sip_covered_impl};
use super::util::{rel_par_plan_impl, sift_agg_rel_open};
use crate::abi::consts::{SIFT_SIP_PRIV_DIM_QUALS, SIFT_SIP_PRIV_FACT_QUALS, UUID_LEN};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_SBBF_BLOCK_BYTES;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SIP_HDR_BYTES;

#[repr(C)]
#[derive(Copy, Clone)]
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

use crate::f2e_f2agg_ffi::agg_source_batch::bridge::CSiftSourceParState;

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
    own: *mut c_void,
    priv_list: *mut c_void,
    dimqual: *mut c_void,
    attnos: *mut i16,
    nattrs: c_int,
    slots: *mut c_int,
    cols: *mut SiftAggInColC,
    fetches: u64,
    fvals: *mut usize,
    fnull: *mut bool,
    cx: *mut c_void,
    par_cx: *mut c_void,
    sip: *mut c_void,
    par_sip: *mut c_void,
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
    if !p.is_null() {
        // SAFETY: `p` came from `Box::into_raw(Box<RsSipState>)`.
        let _ = unsafe { Box::from_raw(p.cast::<RsSipState>()) };
    }
}

/* ---- Shared public SIP helpers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_wrap(
    cxt: *mut c_void,
    inner: *mut CSiftAggSource,
    sip: *const c_void,
    key_slot: c_int,
    stats: *mut CSiftSipStats,
) -> *mut CSiftAggSource {
    ile_pg_entry!(ptr::null_mut(), {
        let mut out: *mut CSiftAggSource = ptr::null_mut();
        host_try(|eb| {
            // SAFETY: caller provides valid pointers for `sift_rs_agg_sip_wrap`.
            unsafe { sift_rs_agg_sip_wrap(cxt.cast(), inner, sip, key_slot, stats, &mut out, eb) }
        })?;
        Ok(out)
    })
}

pub(crate) fn sip_emit_row_impl(
    slot: *mut c_void,
    src: *mut CSiftAggSource,
    b: *const CSiftAggBatch,
    pos: *mut u16,
    attnos: *const i16,
    nattrs: c_int,
    fvals: *mut usize,
    fnull: *mut bool,
    slots: *const c_int,
    cols: *const SiftAggInColC,
    per_tuple_mcx: *mut c_void,
    fetches: *mut u64,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `b` and `pos` are valid.
    let br = unsafe { &*b };
    let r = unsafe { sift_rs_sip_next_active_row(br.n, br.mask, pos) };
    if r < 0 {
        return Ok(ptr::null_mut());
    }
    let na = nattrs.max(0) as usize;
    if !slots.is_null() {
        let old = mcxt_switch(per_tuple_mcx)?;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: `slots` and `cols` have length `na`.
            let (sl_s, col_s) = unsafe { (opt_slice(slots, na), opt_slice(cols, na)) };
            for i in 0..na {
                // SAFETY: `br.col` holds `sl_s[i]`.
                let vec_p = unsafe { br.col.add(sl_s[i] as usize) };
                let fv = ile_op(
                    410,
                    &[
                        5,
                        ptr_u64(vec_p),
                        r as u64,
                        u64::from(col_s[i].typid),
                        i64::from(col_s[i].scale) as u64,
                        // SAFETY: `fnull` has `na` writable slots.
                        ptr_u64(unsafe { fnull.add(i) }),
                    ],
                )?;
                // SAFETY: `fvals` has `na` writable slots.
                unsafe { *fvals.add(i) = fv as usize };
            }
            Ok(())
        })();
        let _ = mcxt_switch(old);
        res?;
    } else {
        // SAFETY: `br.tag` and `(*src).fetch` are checked; fetch is invoked if non-null.
        let ok = if br.tag.is_null() {
            false
        } else {
            let tag = unsafe { *br.tag.add(r as usize) };
            unsafe { ((*src).fetch)(src, tag, attnos, nattrs, fvals, fnull) }
        };
        if !ok {
            return Err(SiftError::Invariant {
                msg: "a row of the filtered scan has no columns to fetch".to_owned(),
            });
        }
        // SAFETY: `fetches` is writable.
        unsafe { *fetches += 1 };
    }
    ile_op_ptr(
        413,
        &[
            7,
            ptr_u64(slot),
            ptr_u64(attnos),
            ptr_u64(fvals),
            ptr_u64(fnull),
            na as u64,
        ],
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_emit_row(
    slot: *mut c_void,
    src: *mut CSiftAggSource,
    b: *const CSiftAggBatch,
    pos: *mut u16,
    attnos: *const i16,
    nattrs: c_int,
    fvals: *mut usize,
    fnull: *mut bool,
    slots: *const c_int,
    cols: *const SiftAggInColC,
    per_tuple_mcx: *mut c_void,
    fetches: *mut u64,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        sip_emit_row_impl(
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
        )
    })
}

/* ---- SIP CustomScan executor callbacks ---- */

fn sip_hash_text(data: *const u8, len: usize) -> u64 {
    let bytes = unsafe { opt_slice(data, len) };
    let h = sift_ht::hash_lenpfx(bytes);
    sift_ht::hash1(h)
}

fn sip_build(
    st: &RsSipState,
    css: *mut c_void,
    estate: *mut c_void,
    cxt: *mut c_void,
    key_type: u32,
    max_bytes: u64,
) -> Result<*mut c_void, SiftError> {
    let ints = list_nth(st.priv_list, 0)?;
    let dim_oid = list_nth_int(ints, 2)? as u32;
    let key_att = list_nth_int(ints, 5)? as i16;
    let est_rows = f64::from(list_nth_int(ints, 6)?);
    let dim = ile_op_ptr(411, &[0, u64::from(dim_oid), (ACCESS_SHARE_LOCK as u64)])?;
    let csw = ile_op_raw(412, &[ptr_u64(css), 0])?;
    let ec = u64_ptr::<c_void>(csw[5]);
    let esw = ile_op_raw(412, &[ptr_u64(estate), 3])?;
    let snap = u64_ptr::<c_void>(esw[1]);
    let scan = ile_op_ptr(413, &[0, ptr_u64(dim), ptr_u64(snap)])?;
    let slot = ile_op_ptr(413, &[1, ptr_u64(dim)])?;
    // SAFETY: `cxt` is a valid PG MemoryContext.
    let sip = unsafe { sift_agg_sip_start(cxt, key_type, est_rows, max_bytes) };
    let dw = ile_op_raw(411, &[4, ptr_u64(dim)])?;
    let at_oid = ile_op_raw(411, &[5, dw[2], i64::from(key_att) as u64])?[0] as u32;
    let typid = get_base_type(at_oid)?;
    let per_tuple = ile_op_ptr(412, &[ptr_u64(ec), 4])?;

    while ile_op_bool(413, &[2, ptr_u64(scan), ptr_u64(slot)])? {
        if !ile_op_bool(413, &[3, ptr_u64(ec), ptr_u64(slot), ptr_u64(st.dimqual)])? {
            ile_op(413, &[5, ptr_u64(ec)])?;
            continue;
        }
        let old = mcxt_switch(per_tuple)?;
        let res = (|| -> Result<(), SiftError> {
            let gw = ile_op_raw(413, &[4, ptr_u64(slot), i64::from(key_att) as u64])?;
            if gw[1] == 0 {
                let d = gw[0];
                if typid == TEXTOID || typid == VARCHAROID {
                    let tw = ile_op_raw(314, &[d])?;
                    let h = sip_hash_text(u64_ptr(tw[0]), tw[1] as usize);
                    // SAFETY: `sip` is valid.
                    unsafe { sift_sip_insert_hash(sip.cast(), h) };
                } else if typid == UUIDOID {
                    let up = ile_op_ptr(315, &[d])?.cast::<u8>();
                    // SAFETY: UUID is 16 bytes.
                    let h = sift_ht::hash_bytes(unsafe { opt_slice(up, UUID_LEN) });
                    unsafe { sift_sip_insert_hash(sip.cast(), h) };
                } else {
                    let k = if typid == INT2OID {
                        i64::from(d as i16)
                    } else if typid == INT8OID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID {
                        d as i64
                    } else {
                        i64::from(d as i32)
                    };
                    // SAFETY: `sip` is valid.
                    unsafe { sift_agg_sip_add_key(sip, k) };
                }
            }
            Ok(())
        })();
        let _ = mcxt_switch(old);
        res?;
        ile_op(413, &[5, ptr_u64(ec)])?;
    }
    ile_op(413, &[6, ptr_u64(slot), ptr_u64(scan)])?;
    ile_op(411, &[1, ptr_u64(dim), (NO_LOCK as u64)])?;
    // SAFETY: `sip` is valid.
    unsafe { sift_agg_sip_finish(sip) };
    Ok(sip)
}

fn sip_bind_dsm(st: &mut RsSipState, dsm: *mut CSipParDsm) {
    // SAFETY: `dsm` points to valid shared memory header.
    let d = unsafe { &mut *dsm };
    let base = dsm.cast::<u8>();
    st.dsm = dsm;
    // SAFETY: offsets were computed by `sift_rs_sip_dsm_layout`.
    st.sip = unsafe { base.add(d.sip_off) }.cast();
    st.par_state = CSiftSourceParState {
        refs: if d.nrefs > 0 {
            unsafe { base.add(d.refs_off) }.cast()
        } else {
            ptr::null()
        },
        nrefs: d.nrefs,
        ref_bytes: d.ref_bytes,
        staged_dead: if d.nstaged > 0 {
            unsafe { base.add(d.staged_off) }.cast()
        } else {
            ptr::null()
        },
        nstaged: d.nstaged,
        next_unit: &raw mut d.next_unit,
    };
}

fn sip_flush_par(st: &mut RsSipState) {
    if st.dsm.is_null() || st.stats_flushed {
        return;
    }
    // SAFETY: `dsm` and `stats` are valid.
    unsafe { sift_rs_sip_flush_stats((*st.dsm).counters.as_mut_ptr(), &st.stats) };
    st.stats_flushed = true;
}

fn sip_key_input(
    st: &RsSipState,
    css: *mut c_void,
    estate: *mut c_void,
    enter: bool,
    inp: &mut SiftAggInputC,
) -> Result<c_int, SiftError> {
    let ints = list_nth(st.priv_list, 0)?;
    let src_oid = list_nth_int(ints, 0)? as u32;
    let fact_rti = list_nth_int(ints, 1)? as u32;
    let fact_key = list_nth_int(ints, 4)? as i16;
    let is_table = list_nth_int(ints, 7)? != 0;
    let source = ile_op_ptr(
        414,
        &[
            0,
            u64::from(src_oid),
            u64::from(is_table),
            (ACCESS_SHARE_LOCK as u64),
            ptr_u64(inp),
        ],
    )?;
    if enter {
        let snap = ile_op_raw(412, &[ptr_u64(estate), 3])?[1];
        ile_op(414, &[1, ptr_u64(source), u64::from(is_table), snap])?;
    }
    ile_op(410, &[3, ptr_u64(inp), ptr_u64(estate)])?;
    ile_op(
        414,
        &[2, ptr_u64(source), u64::from(is_table), (NO_LOCK as u64)],
    )?;
    let cur_rel = u64_ptr::<c_void>(ile_op_raw(412, &[ptr_u64(css), 0])?[2]);
    let desc = ile_op_raw(411, &[4, ptr_u64(cur_rel)])?[2];
    let key_typid = ile_op_raw(411, &[5, desc, i64::from(fact_key) as u64])?[0];
    let mv = ile_op_ptr(
        11,
        &[
            u64::from(fact_rti),
            i64::from(fact_key) as u64,
            key_typid,
            (-1i32) as i64 as u64,
            0,
            0,
        ],
    )?;
    sip_add_key_col_impl(inp, mv)
}

fn sip_run(st: &mut RsSipState, css: *mut c_void, estate: *mut c_void) -> Result<(), SiftError> {
    let ints = list_nth(st.priv_list, 0)?;
    let pushed = list_nth(st.priv_list, SIFT_SIP_PRIV_FACT_QUALS)?;
    let src_oid = list_nth_int(ints, 0)? as u32;
    let fact_rti = list_nth_int(ints, 1)? as u32;
    let covered_flag = list_nth_int(ints, 8)? != 0;
    // SAFETY: zero-initialized `SiftAggInputC` matches `{0}` in C.
    let mut inp: SiftAggInputC = unsafe { core::mem::zeroed() };
    let slot = sip_key_input(st, css, estate, st.dsm.is_null(), &mut inp)?;
    let esw = ile_op_raw(412, &[ptr_u64(estate), 3])?;
    st.cx = ile_op_ptr(405, &[0, esw[0], 0])?;
    if covered_flag {
        let na = st.nattrs.max(1) as usize;
        st.slots = pg_alloc_in(st.cx, na * core::mem::size_of::<c_int>(), false)?.cast();
        st.cols = pg_alloc_in(st.cx, na * core::mem::size_of::<SiftAggInColC>(), false)?.cast();
        let cur_rel = u64_ptr::<c_void>(ile_op_raw(412, &[ptr_u64(css), 0])?[2]);
        let cur_oid = ile_op_raw(411, &[4, ptr_u64(cur_rel)])?[0] as u32;
        if !sip_covered_impl(&mut inp, fact_rti, cur_oid, st.attnos, st.nattrs, st.slots)? {
            return Err(SiftError::Invariant {
                msg: format!("relation {src_oid} does not give the columns its plan reads from it"),
            });
        }
        for i in 0..(st.nattrs.max(0) as usize) {
            // SAFETY: `st.slots[i]` is valid and `st.cols` has `na` entries.
            unsafe {
                let sidx = *st.slots.add(i) as usize;
                *st.cols.add(i) = inp.col[sidx];
            }
        }
    }
    let mut quals_buf = [0u64; 5202]; // >= sizeof(SiftAggVexpr) (41616 bytes)
    let compiled = slot >= 0
        && ile_op_bool(
            410,
            &[
                4,
                ptr_u64(st.cx),
                ptr_u64(pushed),
                u64::from(fact_rti),
                esw[2],
                ptr_u64(&mut inp),
                ptr_u64(quals_buf.as_mut_ptr()),
            ],
        )?;
    if !compiled {
        return Err(SiftError::Invariant {
            msg: format!("the filtered scan of relation {src_oid} is not compiled"),
        });
    }
    if st.dsm.is_null() {
        let budget = ile_op(414, &[3])?;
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
    if ile_op_bool(414, &[4, ptr_u64(st.sip)])? {
        return Ok(());
    }
    inp.sip = st.sip.cast_const();
    inp.sip_slot = slot;
    inp.sip_stats = (&raw mut st.stats).cast();
    if !st.dsm.is_null() {
        inp.par = (&raw const st.par_state).cast();
    }
    // SAFETY: calls our own `sift_agg_rel_open` and `sift_agg_sip_wrap`.
    let inner = unsafe {
        sift_agg_rel_open(
            estate,
            &inp,
            if pushed.is_null() {
                ptr::null()
            } else {
                quals_buf.as_ptr().cast()
            },
            false,
        )
    }
    .cast::<CSiftAggSource>();
    let mut wrapped: *mut CSiftAggSource = ptr::null_mut();
    host_try(|eb| {
        // SAFETY: `st.cx`, `inner`, `st.sip`, `st.stats` are valid.
        unsafe {
            sift_rs_agg_sip_wrap(
                st.cx.cast(),
                inner,
                st.sip,
                slot,
                &mut st.stats,
                &mut wrapped,
                eb,
            )
        }
    })?;
    st.src = wrapped;
    Ok(())
}

fn sip_release(st: &mut RsSipState) -> Result<(), SiftError> {
    if !st.src.is_null() {
        // SAFETY: `st.src` is an open `CSiftAggSource`.
        unsafe { ((*st.src).close)(st.src) };
    }
    if !st.cx.is_null() {
        ile_op(405, &[3, ptr_u64(st.cx)])?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_begin(
    node: *mut c_void,
    estate: *mut c_void,
    _eflags: c_int,
) {
    ile_pg_entry!((), {
        let csw = ile_op_raw(412, &[ptr_u64(node), 0])?;
        let cs = u64_ptr::<c_void>(csw[1]);
        let cur_rel = u64_ptr::<c_void>(csw[2]);
        let priv_l = u64_ptr::<c_void>(csw[6]);
        let qcx = ile_op_raw(412, &[ptr_u64(estate), 3])?[0];
        let mut st = Box::new(RsSipState::new_empty());
        st.priv_list = priv_l;
        let dim_q = list_nth(priv_l, SIFT_SIP_PRIV_DIM_QUALS)?;
        st.dimqual = ile_op_ptr(412, &[ptr_u64(dim_q), 5])?;
        // SAFETY: calls our own `sift_agg_sip_begin_attrs`.
        unsafe {
            sift_agg_sip_begin_attrs(
                cur_rel,
                cs,
                &mut st.attnos,
                &mut st.nattrs,
                &mut st.fvals,
                &mut st.fnull,
            );
        }
        let raw = Box::into_raw(st);
        let own = ile_op_ptr(
            404,
            &[
                qcx,
                ptr_u64(raw),
                drop_sip_state_mem as *const () as usize as u64,
                0,
            ],
        )?;
        // SAFETY: `raw` is live.
        unsafe { (*raw).own = own };
        ile_op(412, &[ptr_u64(node), 1, ptr_u64(raw)])?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_next(ss: *mut c_void) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let csw = ile_op_raw(412, &[ptr_u64(ss), 0])?;
        // SAFETY: `csw[0]` is `SipState.rs` from `sift_ile_sip_begin`.
        let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
        let estate = u64_ptr::<c_void>(csw[3]);
        let scan_slot = u64_ptr::<c_void>(csw[4]);
        let per_tuple = ile_op_ptr(412, &[csw[5], 4])?;
        if !st.ran {
            sip_run(st, ss, estate)?;
        }
        while !st.src.is_null() {
            if !st.in_batch {
                // SAFETY: `st.src` is an open `CSiftAggSource`.
                if !unsafe { ((*st.src).next)(st.src, &mut st.b) } {
                    sip_flush_par(st);
                    return Ok(ptr::null_mut());
                }
                st.in_batch = true;
                st.pos = 0;
            }
            let res = sip_emit_row_impl(
                scan_slot,
                st.src,
                &st.b,
                &mut st.pos,
                st.attnos,
                st.nattrs,
                st.fvals,
                st.fnull,
                st.slots,
                st.cols,
                per_tuple,
                &mut st.fetches,
            )?;
            if !res.is_null() {
                return Ok(res);
            }
            st.in_batch = false;
        }
        sip_flush_par(st);
        Ok(ptr::null_mut())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_end(node: *mut c_void) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<RsSipState>(ile_op_raw(412, &[ptr_u64(node), 0])?[0]);
        if rsp.is_null() {
            return Ok(());
        }
        // SAFETY: `rsp` came from `sift_ile_sip_begin`.
        let st = unsafe { &mut *rsp };
        sip_release(st)?;
        st.dsm = ptr::null_mut();
        st.sip = ptr::null_mut();
        st.par_state = empty_par_state();
        if !st.par_cx.is_null() {
            ile_op(405, &[3, ptr_u64(st.par_cx)])?;
            st.par_cx = ptr::null_mut();
        }
        if !st.own.is_null() {
            ile_op(404, &[ptr_u64(st.own), 0, 0, 1])?;
        }
        ile_op(412, &[ptr_u64(node), 1, 0])?;
        // SAFETY: ownership disarmed and slot cleared; drop Box.
        unsafe { drop(Box::from_raw(rsp)) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_rescan(node: *mut c_void) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<RsSipState>(ile_op_raw(412, &[ptr_u64(node), 0])?[0]);
        if !rsp.is_null() {
            // SAFETY: `rsp` is valid.
            let st = unsafe { &mut *rsp };
            st.stats_flushed = false;
            sip_release(st)?;
        }
        ile_op(412, &[ptr_u64(node), 6])?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_par_estimate(node: *mut c_void, _pcxt: *mut c_void) -> usize {
    ile_pg_entry!(0, {
        let csw = ile_op_raw(412, &[ptr_u64(node), 0])?;
        if csw[7] == 0 {
            return Ok(0);
        }
        // SAFETY: `csw[0]` is `SipState.rs`.
        let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
        let estate = u64_ptr::<c_void>(csw[3]);
        let qcx = ile_op_raw(412, &[ptr_u64(estate), 3])?[0];
        st.par_cx = ile_op_ptr(405, &[0, qcx, 1])?;
        let old = mcxt_switch(st.par_cx)?;
        let res = (|| -> Result<usize, SiftError> {
            // SAFETY: zero-initialized `SiftAggInputC`.
            let mut inp: SiftAggInputC = unsafe { core::mem::zeroed() };
            let slot = sip_key_input(st, node, estate, true, &mut inp)?;
            if slot < 0 {
                return Err(SiftError::Invariant {
                    msg: "parallel join filter key column missing".to_owned(),
                });
            }
            let budget = ile_op(414, &[3])?;
            st.par_sip = sip_build(
                st,
                node,
                estate,
                st.par_cx,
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
            rel_par_plan_impl(estate, &inp, (&raw mut st.par_plan).cast())?;
            let n_blocks = ile_op_raw(414, &[5, ptr_u64(st.par_sip)])?[0] as u32;
            // SAFETY: out pointers are valid.
            Ok(unsafe {
                sift_rs_sip_dsm_layout(
                    core::mem::size_of::<CSipParDsm>(),
                    n_blocks,
                    st.par_plan.nrefs as u32,
                    st.par_plan.ref_bytes as u32,
                    st.par_plan.nstaged,
                    &mut st.dsm_sip_off,
                    &mut st.dsm_sip_sz,
                    &mut st.dsm_refs_off,
                    &mut st.dsm_staged_off,
                )
            })
        })();
        let _ = mcxt_switch(old);
        res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_par_init(
    node: *mut c_void,
    _pcxt: *mut c_void,
    coord: *mut c_void,
) {
    ile_pg_entry!((), {
        let csw = ile_op_raw(412, &[ptr_u64(node), 0])?;
        if csw[7] == 0 {
            return Ok(());
        }
        // SAFETY: `csw[0]` is `SipState.rs`; `coord` is DSM segment.
        let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
        let dsm = coord.cast::<CSipParDsm>();
        unsafe {
            ptr::write_bytes(dsm, 0, 1);
            (*dsm).nrefs = st.par_plan.nrefs as u32;
            (*dsm).ref_bytes = st.par_plan.ref_bytes as u32;
            (*dsm).nstaged = st.par_plan.nstaged;
            (*dsm).sip_off = st.dsm_sip_off;
            (*dsm).refs_off = st.dsm_refs_off;
            (*dsm).staged_off = st.dsm_staged_off;
            let base = coord.cast::<u8>();
            ptr::copy_nonoverlapping(
                st.par_sip.cast::<u8>(),
                base.add((*dsm).sip_off),
                st.dsm_sip_sz,
            );
            if (*dsm).nrefs > 0 {
                ptr::copy_nonoverlapping(
                    st.par_plan.refs.cast::<u8>(),
                    base.add((*dsm).refs_off),
                    ((*dsm).nrefs as usize) * ((*dsm).ref_bytes as usize),
                );
            }
            if (*dsm).nstaged > 0 {
                ptr::copy_nonoverlapping(
                    st.par_plan.staged_dead.cast::<u8>(),
                    base.add((*dsm).staged_off),
                    ((*dsm).nstaged as usize) * core::mem::size_of::<u64>(),
                );
            }
        }
        sip_bind_dsm(st, dsm);
        if !st.par_cx.is_null() {
            ile_op(405, &[3, ptr_u64(st.par_cx)])?;
            st.par_cx = ptr::null_mut();
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_par_reinit(
    node: *mut c_void,
    _pcxt: *mut c_void,
    coord: *mut c_void,
) {
    ile_pg_entry!((), {
        let csw = ile_op_raw(412, &[ptr_u64(node), 0])?;
        if csw[7] == 0 {
            return Ok(());
        }
        // SAFETY: `csw[0]` is `SipState.rs`; `coord` is DSM segment.
        let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
        let dsm = coord.cast::<CSipParDsm>();
        let estate = u64_ptr::<c_void>(csw[3]);
        // SAFETY: `dsm` header is valid.
        let shared = unsafe { coord.cast::<u8>().add((*dsm).sip_off) }.cast::<c_void>();
        let sw = ile_op_raw(414, &[5, ptr_u64(shared)])?;
        let sh_blocks = sw[0] as u32;
        let sh_ktype = sw[1] as u32;
        let cx = ile_op_ptr(405, &[1, 1])?;
        let sip = sip_build(
            st,
            node,
            estate,
            cx,
            sh_ktype,
            (sh_blocks as u64) * (SIFT_SBBF_BLOCK_BYTES as u64),
        )?;
        let nb = ile_op_raw(414, &[5, ptr_u64(sip)])?[0] as u32;
        if nb != sh_blocks {
            let _ = ile_op(405, &[3, ptr_u64(cx)]);
            return Err(SiftError::Invariant {
                msg: format!(
                    "the join filter of a rescan has {nb} blocks, its segment {sh_blocks}"
                ),
            });
        }
        let bytes = SIFT_SIP_HDR_BYTES + (nb as usize) * SIFT_SBBF_BLOCK_BYTES;
        // SAFETY: `sip` and `shared` both have `bytes` valid memory.
        unsafe { ptr::copy_nonoverlapping(sip.cast::<u8>(), shared.cast::<u8>(), bytes) };
        ile_op(405, &[3, ptr_u64(cx)])?;
        sip_bind_dsm(st, dsm);
        // SAFETY: `dsm` is writable in leader during reinit.
        unsafe {
            (*dsm).next_unit = 0;
            (*dsm).counters = [0; 4];
        }
        st.has_par_totals = false;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_par_worker(
    node: *mut c_void,
    _toc: *mut c_void,
    coord: *mut c_void,
) {
    ile_pg_entry!((), {
        let csw = ile_op_raw(412, &[ptr_u64(node), 0])?;
        if csw[7] != 0 {
            // SAFETY: `csw[0]` is `SipState.rs`.
            let st = unsafe { &mut *u64_ptr::<RsSipState>(csw[0]) };
            sip_bind_dsm(st, coord.cast());
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_par_shutdown(node: *mut c_void) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<RsSipState>(ile_op_raw(412, &[ptr_u64(node), 0])?[0]);
        if rsp.is_null() {
            return Ok(());
        }
        // SAFETY: `rsp` is valid.
        let st = unsafe { &mut *rsp };
        if st.dsm.is_null() {
            return Ok(());
        }
        sip_flush_par(st);
        // SAFETY: `st.dsm` and `st.par_totals` are valid.
        unsafe { sift_rs_sip_load_totals((*st.dsm).counters.as_ptr(), &mut st.par_totals) };
        st.has_par_totals = true;
        sip_release(st)?;
        st.dsm = ptr::null_mut();
        st.sip = ptr::null_mut();
        st.par_state = empty_par_state();
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_sip_explain(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut c_void,
) {
    ile_pg_entry!((), {
        let rsp = u64_ptr::<RsSipState>(ile_op_raw(412, &[ptr_u64(node), 0])?[0]);
        // SAFETY: `rsp` is valid.
        let st = unsafe { &*rsp };
        let ss = if st.has_par_totals {
            &st.par_totals
        } else {
            &st.stats
        };
        let ints = list_nth(st.priv_list, 0)?;
        let src_oid = list_nth_int(ints, 0)? as u32;
        let dim_oid = list_nth_int(ints, 2)? as u32;
        let is_table = list_nth_int(ints, 7)? != 0;
        ile_op(
            414,
            &[6, ptr_u64(es), 0, u64::from(src_oid), u64::from(is_table)],
        )?;
        ile_op(414, &[6, ptr_u64(es), 1, u64::from(dim_oid)])?;
        if st.ran || st.has_par_totals {
            ile_op(414, &[6, ptr_u64(es), 2])?;
            if ile_op_bool(414, &[6, ptr_u64(es), 5])? && !st.has_par_totals {
                ile_op(414, &[6, ptr_u64(es), 3, st.fetches])?;
            }
            if ss.granules_pruned > 0 {
                ile_op(
                    414,
                    &[
                        6,
                        ptr_u64(es),
                        4,
                        c"Granules Pruned".as_ptr() as usize as u64,
                        ss.granules_pruned,
                    ],
                )?;
            }
            ile_op(
                414,
                &[
                    6,
                    ptr_u64(es),
                    4,
                    c"Rows Before Join Filter".as_ptr() as usize as u64,
                    ss.rows_in,
                ],
            )?;
            ile_op(
                414,
                &[
                    6,
                    ptr_u64(es),
                    4,
                    c"Rows After Join Filter".as_ptr() as usize as u64,
                    ss.rows_out,
                ],
            )?;
        }
        Ok(())
    })
}
