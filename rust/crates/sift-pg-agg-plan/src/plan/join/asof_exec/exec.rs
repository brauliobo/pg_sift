use super::sort::PairSort;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::bridge::support::err_internal;
use crate::plan::consts::{OID_DATE, OID_INT4, SIFT_AGG_MAX_COLS};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::asof::{
    CSiftAsofBatch, CSiftAsofSpec, CSiftAsofStream, SIFT_ASOF_ACT_DONE, SIFT_ASOF_ACT_ERR_DIM_ORDER,
    SIFT_ASOF_ACT_ERR_FACT_ORDER, SIFT_ASOF_ACT_NEED_RETAIN, sift_rs_asof_probe_step,
};
use crate::plan::join::pg::ScanOutput;
use crate::plan::join::pg::{
    JoinScanStep, cscan_end_owned, mcxt_create_small, mcxt_delete, mcxt_reset, opt_cstr, pg_own_box,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_I32};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_win_carry::CSiftAggBatch;
use sift_pg_agg_abi::input::{CSiftAggInCol, CSiftAggInput};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
use sift_planner::join::asof_exec::{
    AsofExecDriver, IntColSlice, asof_decode_plan_cols, asof_pack_dim_batch, asof_scatter_row,
};
use sift_planner::join::exec::CSiftAsofHit;
struct DimFeed {
    stream: CSiftAsofStream,
    src: *mut PgNode,
    kslot: usize,
    tslot: usize,
    nvalues: usize,
    ncols: usize,
    at: [usize; SIFT_AGG_MAX_COLS],
    b: CSiftAggBatch,
    retained: *mut PgNode,
    generation: u64,
    tag: [u64; SIFT_VEC_LEN],
    kvalid: [u64; SIFT_VEC_WORDS],
    tvalid: [u64; SIFT_VEC_WORDS],
    col: [CSiftAggInCol; SIFT_AGG_MAX_COLS],
    saved: [u64; SIFT_AGG_MAX_COLS],
    saved_null: [bool; SIFT_AGG_MAX_COLS],
    key: [i64; SIFT_VEC_LEN],
    ts: [i64; SIFT_VEC_LEN],
}
sift_pg_base::from_zeros!(DimFeed);
struct AggAsofState {
    own_slot: *mut PgNode,
    hdr: [i32; 13],
    nfetch: usize,
    dim: Vec<bool>,
    col: Vec<i16>,
    fetch: Vec<i16>,
    fetch_at: Vec<i32>,
    fps: *mut PgNode,
    fslot: *mut PgNode,
    first: *mut PgNode,
    cur_slot: *mut PgNode,
    cx: *mut PgNode,
    row_cx: *mut PgNode,
    drv: AsofExecDriver,
    feed: Option<Box<DimFeed>>,
    rest: Option<PairSort>,
    dvals: Vec<u64>,
    dnulls: Vec<bool>,
}
fn vec_int_slice<'a>(v: &'a CSiftVec, n: usize, words: usize) -> (IntColSlice<'a>, Option<&'a [u64]>) {
    unsafe {
        let col = {
            match v.ty() {
                SVEC_I32 => IntColSlice::I32({
                    let ptr: *const i32 = v.data_mut_ptr().cast();
                    opt_slice(ptr, n)
                }),
                SVEC_BOOL => IntColSlice::Bool(opt_slice(v.data_mut_ptr().cast::<u8>(), n)),
                _ => IntColSlice::I64({
                    let ptr: *const i64 = v.data_mut_ptr().cast();
                    opt_slice(ptr, n)
                }),
            }
        };
        let valid =
            if v.all_valid || v.valid_mut_ptr().is_null() { None } else { Some(opt_slice(v.valid_mut_ptr(), words)) };
        (col, valid)
    }
}
fn dim_next(f: &mut DimFeed, out: &mut CSiftAsofBatch) -> Result<u64, SiftError> {
    unsafe {
        loop {
            f.generation += 1;
            if !join_host::ext::source_next(f.src.cast(), (&raw mut f.b).cast())? {
                return Ok(0);
            }
            let n_raw = f.b.n;
            let nr = n_raw as usize;
            let iw = n_raw.div_ceil(64) as usize;
            let cols = opt_slice(f.b.col, f.ncols);
            let (kcol, kval) = vec_int_slice(&cols[f.kslot], nr, iw);
            let (tcol, tval) = vec_int_slice(&cols[f.tslot], nr, iw);
            let mask_opt = if f.b.mask.is_null() { None } else { Some(opt_slice(f.b.mask, iw)) };
            let n = asof_pack_dim_batch(
                u32::from(n_raw),
                mask_opt,
                kcol,
                kval,
                tcol,
                tval,
                f.generation,
                &mut f.key,
                &mut f.ts,
                &mut f.tag,
                &mut f.kvalid,
                &mut f.tvalid,
            );
            if n > 0 {
                *out = CSiftAsofBatch {
                    n,
                    key: f.key.as_ptr(),
                    ts: f.ts.as_ptr(),
                    key_valid: f.kvalid.as_ptr(),
                    ts_valid: f.tvalid.as_ptr(),
                    tag: f.tag.as_ptr(),
                };
                return Ok(1);
            }
        }
    }
}
fn dim_values(f: &DimFeed, row: u32, values: &mut [u64], nulls: &mut [bool], retain: bool) -> Result<(), SiftError> {
    let cols = unsafe { opt_slice(f.b.col, f.ncols) };
    for i in 0..f.nvalues {
        let v = &cols[f.at[i]];
        let d = join_host::complex::tail::vec_datum_res(
            ptr::from_ref(v).cast(),
            u64::from(row),
            u64::from(f.col[i].typid),
            i64::from(f.col[i].scale) as u64,
        )?;
        values[i] = d.0;
        nulls[i] = d.1 != 0;
        if retain && !nulls[i] && v.ty() == SVEC_DATUM {
            let ti = join_host::complex::type_layout(u64::from(f.col[i].typid))?;
            values[i] = join_host::copy_datum(values[i], ti.1, ti.0)?;
        }
    }
    Ok(())
}
fn dim_retain(f: &mut DimFeed, tag: u64) -> Result<(), SiftError> {
    if f.nvalues > 0 {
        mcxt_reset(unsafe { PgRef::from_raw(f.retained.cast()) })?;
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(f.retained.cast()) };
        let mut sv = [0u64; SIFT_AGG_MAX_COLS];
        let mut sn = [false; SIFT_AGG_MAX_COLS];
        dim_values(f, tag as u32, &mut sv, &mut sn, true)?;
        f.saved[..f.nvalues].copy_from_slice(&sv[..f.nvalues]);
        f.saved_null[..f.nvalues].copy_from_slice(&sn[..f.nvalues]);
    }
    Ok(())
}
fn extract_kt(st: &AggAsofState, slot: PgRef<'_, sift_pg_sys::pg::Node>) -> Result<(i64, bool, i64, bool), SiftError> {
    let kt = st.hdr[10] as u32;
    let tt = st.hdr[11] as u32;
    let sl = crate::plan::host::pg::slot_info(slot.as_ptr().cast(), 1)?;
    let vals = sl.values.cast::<usize>();
    let nulls = sl.nulls.cast::<bool>();
    let ki = (st.hdr[8] - 1) as usize;
    let ti = (st.hdr[9] - 1) as usize;
    let len = ki.max(ti) + 1;
    let (nulls, vals) = unsafe { (crate::guard::opt_slice(nulls, len), crate::guard::opt_slice(vals, len)) };
    let (kn, tn, kv, tv) = (nulls[ki], nulls[ti], vals[ki], vals[ti]);
    let k = if kn {
        0
    } else if kt == OID_INT4 || kt == OID_DATE {
        i64::from(kv as u32 as i32)
    } else {
        kv as i64
    };
    let ts = if tn {
        0
    } else if tt == OID_INT4 || tt == OID_DATE {
        i64::from(tv as u32 as i32)
    } else {
        tv as i64
    };
    Ok((k, kn, ts, tn))
}
fn merge_open(st: &mut AggAsofState, estate_r: PgRef<'_, sift_pg_sys::pg::Node>) -> Result<(), SiftError> {
    let estate: *mut PgNode = estate_r.as_ptr().cast();
    let mut inp: CSiftAggInput = FromZeros::new_zeroed();
    let ioid = st.hdr[3] as u32;
    let ist = st.hdr[5] != 0;
    let rel = join_host::open_table_or_index(u64::from(ioid), u64::from(!ist))?;
    let snap = join_host::structs::tail::executor(crate::pg::planner_node(&estate), 0)?.1;
    crate::ile::keys_src::source_enter_impl(unsafe { &*rel.cast() }, ist, unsafe { &*snap.cast() })?;
    unsafe {
        if ist {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_init_table(&raw mut inp, rel.cast()))?;
        } else {
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_init_rel(&raw mut inp, rel.cast()))?;
        }
        crate::plan::host::pg::relation_close(rel, sift_pg_base::pg::LockMode::NO_LOCK)?;
    }
    let make_dim_var = |att: i32, ty: i32| {
        join_host::complex::make_var(1, att as u64, ty as u32 as u64, (-1i32) as u32 as u64, 0).map(|v| v[0])
    };
    let kv = make_dim_var(st.hdr[6], st.hdr[10])?;
    let tv = make_dim_var(st.hdr[7], st.hdr[11])?;
    let (kslot, tslot) = unsafe {
        let ks = sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_input_add_var(&raw mut inp, crate::pg::node_ptr(kv).cast())
        })?;
        let ts = sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_input_add_var(&raw mut inp, crate::pg::node_ptr(tv).cast())
        })?;
        (ks, ts)
    };
    if kslot < 0 || tslot < 0 {
        return Err(SiftError::invariant(format!("the asof join of relation {ioid} does not read its keys")));
    }
    let mut feed: Box<DimFeed> = Box::new(FromZeros::new_zeroed());
    feed.kslot = kslot as usize;
    feed.tslot = tslot as usize;
    feed.nvalues = st.nfetch;
    if st.nfetch > 0 {
        let dim_oid = if ist { u64::from(ioid) } else { crate::plan::host::pg::index_relation(u64::from(ioid), 0)? };
        let dim = crate::plan::host::pg::table_open(dim_oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let desc = crate::pg::node_ptr(
            join_host::structs::tail::relation_info(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(dim.cast()) })?
                [1],
        );
        for i in 0..st.nfetch {
            let attno = st.fetch[i];
            let a = join_host::structs::tail::attribute(
                unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(desc.cast()) },
                (attno - 1) as u64,
            )?;
            let fv =
                crate::pg::node_ptr(join_host::complex::make_var(1, i64::from(attno) as u64, a[0], a[1], a[2])?[0]);
            let sl = unsafe {
                sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_input_add_value(&raw mut inp, fv.cast()))?
            };
            if sl < 0 {
                return Err(SiftError::invariant(format!(
                    "the asof join of relation {dim_oid} does not read attribute {attno}"
                )));
            }
            feed.at[i] = sl as usize;
            feed.col[i] = inp.col[sl as usize];
        }
        crate::plan::host::pg::table_close(dim, sift_pg_base::pg::LockMode::NO_LOCK)?;
        if let Some(cx) = unsafe { PgRef::from_raw(st.cx.cast()) } {
            feed.retained = mcxt_create_small(cx, c"sift asof candidate")?.into_raw().cast();
        }
    }
    feed.ncols = inp.ncols as usize;
    feed.src = unsafe {
        crate::ile::util::rel_open_impl(
            sift_pg_base::pg::planner::live(estate)?,
            &*ptr::from_ref(&inp).cast(),
            None,
            true,
        )?
        .map_or(ptr::null_mut(), |src| src.as_ptr().cast())
    };
    feed.stream.spec = CSiftAsofSpec { dir: st.hdr[0] as u32, strict: st.hdr[1] != 0 };
    st.feed = Some(feed);
    Ok(())
}
fn sorted_rows(st: &AggAsofState) -> Result<&PairSort, SiftError> {
    st.rest.as_ref().ok_or_else(|| SiftError::invariant("the asof join sorted no rows"))
}
fn asof_probe(feed: &mut DimFeed, key: i64, key_null: bool, ts: i64, ts_null: bool) -> Result<CSiftAsofHit, SiftError> {
    let (act, mut hit) = feed.stream.begin_probe(key, key_null, ts, ts_null);
    if act == SIFT_ASOF_ACT_ERR_FACT_ORDER {
        return Err(err_internal(
            "asof join: the fact rows are not in the order of (k, ts); use sift_asof_match_arrays",
        ));
    }
    if act == SIFT_ASOF_ACT_DONE {
        return Ok(hit);
    }
    loop {
        let mut tag = 0;
        match sift_rs_asof_probe_step(&mut feed.stream, key, ts, &mut hit, &mut tag) {
            SIFT_ASOF_ACT_DONE => return Ok(hit),
            SIFT_ASOF_ACT_ERR_DIM_ORDER => {
                return Err(err_internal("asof join: the dim rows are not in the order of (k, ts)"));
            }
            SIFT_ASOF_ACT_NEED_RETAIN => dim_retain(feed, tag)?,
            _ => {
                let mut batch = CSiftAsofBatch::default();
                if dim_next(feed, &mut batch)? == 0 {
                    feed.stream.eof = true;
                    batch.n = 0;
                }
                feed.stream.b = batch;
                feed.stream.pos = 0;
            }
        }
    }
}
fn merge_close(st: &mut AggAsofState) -> Result<(), SiftError> {
    if let Some(feed) = st.feed.take() {
        st.drv.add_stats(feed.stream.st);
        join_host::ext::source_close(feed.src.cast())?;
        mcxt_delete(unsafe { PgRef::from_raw(feed.retained.cast()) })?;
    }
    Ok(())
}
fn merge_row(
    st: &mut AggAsofState,
    estate: PgRef<'_, sift_pg_sys::pg::Node>,
    scan_slot_r: PgRef<'_, sift_pg_sys::pg::Node>,
    slot_r: PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    let (scan_slot, slot): (*mut PgNode, *mut PgNode) = (scan_slot_r.as_ptr().cast(), slot_r.as_ptr().cast());
    if st.feed.is_none() {
        merge_open(st, estate)?;
    }
    let (k, kn, ts, tn) = extract_kt(st, slot_r)?;
    let feed = st.feed.as_mut().ok_or_else(|| SiftError::invariant("the asof join has no open feed"))?;
    let hit = asof_probe(feed, k, kn, ts, tn)?;
    crate::plan::host::pg::ast_check_stack()?;
    let found = hit.found;
    if !found && st.hdr[2] == 0 {
        return Ok(false);
    }
    mcxt_reset(unsafe { PgRef::from_raw(st.row_cx.cast()) })?;
    let use_saved = found && st.nfetch > 0 && (hit.tag >> 32) != feed.generation;
    if found && st.nfetch > 0 && !use_saved {
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx.cast()) };
        dim_values(feed, hit.tag as u32, &mut st.dvals, &mut st.dnulls, false)?;
    }
    crate::plan::host::pg::clear_tuple(scan_slot)?;
    let fsl = crate::plan::host::pg::slot_info(slot, 0)?;
    let osl = crate::plan::host::pg::slot_info(scan_slot, 0)?;
    let nfact = (fsl.natts) as usize;
    let nout = st.hdr[12].max(0) as usize;
    let (dvals, dnulls): (&[u64], &[bool]) = if use_saved {
        (&feed.saved[..st.nfetch], &feed.saved_null[..st.nfetch])
    } else {
        (&st.dvals[..st.nfetch], &st.dnulls[..st.nfetch])
    };
    unsafe {
        asof_scatter_row(
            &st.dim[..nout],
            &st.col[..nout],
            &st.fetch_at[..nout],
            found,
            {
                let ptr: *const u64 = fsl.values.cast();
                opt_slice(ptr, nfact)
            },
            opt_slice(fsl.nulls.cast::<bool>(), nfact),
            dvals,
            dnulls,
            {
                let ptr: *mut u64 = osl.values.cast();
                opt_slice_mut(ptr, nout)
            },
            opt_slice_mut(osl.nulls.cast::<bool>(), nout),
        );
    }
    Ok(!crate::plan::host::pg::store_virtual(scan_slot)?.is_null())
}
fn asof_release(
    st: &mut AggAsofState,
    scan_slot: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    drop_slots: bool,
) -> Result<(), SiftError> {
    merge_close(st)?;
    if let Some(sort) = st.rest.take() {
        sort.end()?;
    }
    crate::plan::host::pg::clear_tuple(st.first)?;
    if let Some(slot) = scan_slot {
        crate::plan::host::pg::clear_tuple(slot.as_ptr().cast())?;
    }
    if !st.cx.is_null() {
        mcxt_delete(unsafe { PgRef::from_raw(st.cx.cast()) })?;
        st.cx = ptr::null_mut();
        st.row_cx = ptr::null_mut();
    }
    st.cur_slot = ptr::null_mut();
    st.drv.reset();
    if drop_slots {
        crate::plan::host::pg::drop_slot(st.first)?;
        crate::plan::host::pg::drop_slot(st.fslot)?;
        crate::plan::host::pg::end_node(st.fps)?;
    }
    Ok(())
}
pub fn asof_cscan_exec<'pg>(
    op: JoinScanStep,
    node_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    a_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    b_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    flags: c_int,
) -> Result<ScanOutput<'pg>, SiftError> {
    let (node, a, b) = (
        node_r.as_ptr().cast::<PgNode>(),
        a_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>()),
        b_r.map_or(ptr::null_mut(), |r| r.as_ptr().cast::<PgNode>()),
    );
    unsafe {
        match op {
            JoinScanStep::Begin => {
                let plan =
                    join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(node.cast()))?.1;
                let p2 = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(plan.cast()))?;
                let ints = client::list_node(p2.3.cast(), 0).cast::<c_void>();
                let ia: Vec<i32> = sift_pg_base::pg::ast::list_iter_int(ints.cast()).collect();
                let mut hdr = [0i32; 13];
                hdr.copy_from_slice(&ia[..13]);
                let fps = crate::plan::join::pg::start_child(node_r, PgRef::from_raw(p2.2), a_r, flags)?.as_ptr();
                let nout = hdr[12].max(0) as usize;
                let mut dim = vec![false; nout.max(1)];
                let mut col = vec![0i16; nout.max(1)];
                let mut fetch = vec![0i16; nout.max(1)];
                let mut fetch_at = vec![0i32; nout.max(1)];
                let (lookahead, nfetch_i) = asof_decode_plan_cols(
                    &ia,
                    nout,
                    &mut dim[..nout],
                    &mut col[..nout],
                    &mut fetch[..nout],
                    &mut fetch_at[..nout],
                );
                let nfetch = nfetch_i.max(0) as usize;
                let rdesc = join_host::result_desc(PgRef::from_raw(fps))?;
                let fslot = crate::plan::host::pg::single_slot(rdesc, 1)?;
                let first = crate::plan::host::pg::single_slot(rdesc, 1)?;
                let qcx = join_host::structs::tail::executor(sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()), 0)?
                    .0
                    .cast();
                let (raw, slot) = pg_own_box(
                    qcx,
                    AggAsofState {
                        own_slot: ptr::null_mut(),
                        hdr,
                        nfetch,
                        dim,
                        col,
                        fetch,
                        fetch_at,
                        fps,
                        fslot,
                        first,
                        cur_slot: ptr::null_mut(),
                        cx: ptr::null_mut(),
                        row_cx: ptr::null_mut(),
                        drv: AsofExecDriver::new(lookahead),
                        feed: None,
                        rest: None,
                        dvals: vec![0u64; nfetch.max(1)],
                        dnulls: vec![false; nfetch.max(1)],
                    },
                )?;
                (*raw).own_slot = slot.cast();
                join_host::structs::tail::update_state(node, raw.cast(), 2)?[0];
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Next => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let estate =
                    join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(node.cast()))?.2;
                let st = &mut *cs[2].cast::<AggAsofState>();
                let mut act = st.drv.next_action();
                while act != 0 {
                    crate::plan::host::pg::ast_check_stack()?;
                    if (1..=3).contains(&act) {
                        if act == 3 {
                            crate::plan::host::pg::clear_tuple(st.first)?;
                        }
                        let sr = crate::plan::host::pg::proc_node(st.fps)?;
                        st.cur_slot = sr.slot;
                        let eof = !sr.is_null.is_null();
                        let (mut k, mut kn, mut ts, mut tn) = (0i64, false, 0i64, false);
                        if !eof {
                            if act == 1 {
                                let qcx = join_host::structs::tail::executor(
                                    sift_pg_base::pg::borrow::PgRef::from_raw(estate.cast()),
                                    0,
                                )?
                                .0;
                                st.cx =
                                    crate::plan::host::pg::create_context(qcx, c"sift agg run".as_ptr().cast())?.cast();
                                if let Some(cx) = PgRef::from_raw(st.cx.cast()) {
                                    st.row_cx = mcxt_create_small(cx, c"sift agg tuple")?.into_raw().cast();
                                }
                                join_host::copy_slot(PgRef::from_raw(st.first), PgRef::from_raw(st.cur_slot))?;
                            }
                            let src_slot = if act == 1 { st.first } else { st.cur_slot };
                            if let Some(sr) = PgRef::from_raw(src_slot.cast()) {
                                (k, kn, ts, tn) = extract_kt(st, sr)?;
                            }
                        }
                        act = st.drv.on_event(act - 1, eof, k, kn, ts, tn);
                    } else if act == 4 || act == 5 {
                        if st.rest.is_none() {
                            let typs = [st.hdr[10] as u32, st.hdr[11] as u32];
                            let mut ops = [0u64; 2];
                            for i in 0..2 {
                                ops[i] = join_host::complex::type_cache(u64::from(typs[i]))?.1;
                                if ops[i] == 0 {
                                    let tn_ptr = join_host::format_type(u64::from(typs[i]))?;
                                    let tn = (opt_cstr(tn_ptr.cast::<c_char>())).unwrap_or("?");
                                    return Err(SiftError::unsupported(
                                        format!("could not identify a less-than operator for type {tn}"),
                                        "Create a default btree operator class for the type.",
                                    ));
                                }
                            }
                            let rdesc = join_host::result_desc(PgRef::from_raw(st.fps))?;
                            let columns = [st.hdr[8] as i16, st.hdr[9] as i16];
                            let sort =
                                PairSort::begin(PgRef::from_raw(rdesc), columns, [ops[0] as u32, ops[1] as u32])?;
                            st.rest = Some(sort);
                        };
                        let src_slot = if act == 4 { st.first } else { st.cur_slot };
                        sorted_rows(st)?.put(PgRef::from_raw(src_slot))?;
                        if act == 4 {
                            crate::plan::host::pg::clear_tuple(st.first)?;
                        }
                        act = st.drv.next_action();
                    } else if (6..=9).contains(&act) {
                        let Some(estate_r) = PgRef::from_raw(estate.cast()) else {
                            return Ok(ScanOutput::Done);
                        };
                        if act == 6 {
                            merge_close(st)?;
                            sorted_rows(st)?.perform()?;
                            merge_open(st, estate_r)?;
                        } else if act == 7 {
                            if !sorted_rows(st)?.next(PgRef::from_raw(st.fslot))? {
                                act = st.drv.on_event(3, true, 0, false, 0, false);
                            } else if let (Some(sc), Some(fs)) =
                                (PgRef::from_raw(cs[0].cast()), PgRef::from_raw(st.fslot.cast()))
                            {
                                if merge_row(st, estate_r, sc, fs)? {
                                    return Ok({ PgRef::from_raw(cs[0]) }.into());
                                }
                            }
                            continue;
                        } else {
                            let src_slot = if act == 8 { st.first } else { st.cur_slot };
                            if let (Some(sc), Some(ss)) =
                                (PgRef::from_raw(cs[0].cast()), PgRef::from_raw(src_slot.cast()))
                            {
                                if merge_row(st, estate_r, sc, ss)? {
                                    return Ok({ PgRef::from_raw(cs[0]) }.into());
                                }
                            }
                        }
                        act = st.drv.next_action();
                    } else {
                        merge_close(st)?;
                        return Ok(ScanOutput::Done);
                    }
                }
                Ok(ScanOutput::Done)
            }
            JoinScanStep::End => cscan_end_owned::<AggAsofState, _>(node_r, |scan_slot, st| {
                asof_release(st, scan_slot, true)?;
                Ok({ PgRef::from_raw(st.own_slot) })
            }),
            JoinScanStep::Rescan => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggAsofState>();
                asof_release(st, PgRef::from_raw(cs[0].cast()), false)?;
                crate::plan::host::inlines::sift_cscan_rescan(PgRef::from_raw(node))?;
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Explain => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &*cs[2].cast::<AggAsofState>();
                sift_pg_base::pg::pg_try_call(|| {
                    join_host::ext::sift_agg_explain_index(b.cast(), st.hdr[3] as u32, st.hdr[5] != 0)
                })?;
                let dir_c = if AsofExecDriver::dir_label(st.hdr[0] as u32) == "Backward" {
                    c"Backward".as_ptr()
                } else {
                    c"Forward".as_ptr()
                };
                join_host::explain_text(b_r, c"Match Direction", dir_c)?;
                join_host::explain_bool(b_r, c"Strict Match", st.hdr[1] != 0)?;
                let live = st.feed.as_ref().map(|f| f.stream.st);
                let (s, show) = st.drv.explain_stats(live);
                if show {
                    for (lbl, val) in
                        [(c"Fact Rows", s.fact_rows), (c"Lookup Rows Read", s.dim_rows), (c"Rows Matched", s.matched)]
                    {
                        sift_pg_base::pg::pg_try_call(|| {
                            join_host::ext::sift_agg_explain_count(b.cast(), lbl.as_ptr().cast_mut(), val as i64)
                        })?;
                    }
                }
                Ok(ScanOutput::Done)
            }
            _ => Ok(ScanOutput::Done),
        }
    }
}
