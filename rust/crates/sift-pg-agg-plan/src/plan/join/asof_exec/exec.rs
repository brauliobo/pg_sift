//! CustomScan executor for ASOF Join.

use crate::plan::host::join as join_host;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_I32};
use sift_host::SiftError;
use sift_planner::join::asof_exec::AsofExecDriver;
use sift_planner::join::asof_exec::IntColSlice;
use sift_planner::join::asof_exec::asof_decode_plan_cols;
use sift_planner::join::asof_exec::asof_pack_dim_batch;
use sift_planner::join::asof_exec::asof_scatter_row;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::consts::{OID_DATE, OID_INT4};
use crate::plan::join::asof::{CSiftAsofBatch, CSiftAsofStream, sift_asof_stats};
use crate::plan::join::pg::cscan_end_owned;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_make_ptrs;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::list_nth_int;
use crate::plan::join::pg::mcxt_create_small;
use crate::plan::join::pg::mcxt_delete;
use crate::plan::join::pg::mcxt_reset;
use crate::plan::join::pg::opt_cstr;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_cfi;
use crate::plan::join::pg::pg_own_box;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use sift_abi::agg::SVEC_DATUM;
use sift_pg_agg_abi::acc_win_carry::CSiftAggBatch;
use sift_pg_agg_abi::input::{CSiftAggInCol, CSiftAggInput};
use sift_pg_agg_abi::vector::CSiftVec;

use crate::plan::consts::SIFT_AGG_MAX_COLS;

struct DimFeed {
    src: u64,
    kslot: usize,
    tslot: usize,
    nvalues: usize,
    at: [usize; SIFT_AGG_MAX_COLS],
    b: CSiftAggBatch,
    retained: u64,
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

struct AggAsofState {
    own_slot: *mut c_void,
    hdr: [i32; 13],
    nfetch: usize,
    dim: Vec<bool>,
    col: Vec<i16>,
    fetch: Vec<i16>,
    fetch_at: Vec<i32>,
    fps: u64,
    fslot: u64,
    first: u64,
    cur_slot: u64,
    cx: u64,
    row_cx: u64,
    drv: AsofExecDriver,
    feed: Option<Box<DimFeed>>,
    stream: u64,
    rest: u64,
    dvals: Vec<u64>,
    dnulls: Vec<bool>,
}

fn vec_int_slice<'a>(
    v: &'a CSiftVec,
    n: usize,
    words: usize,
) -> (IntColSlice<'a>, Option<&'a [u64]>) {
    // SAFETY: `v.data` and `v.valid` come from a live `CSiftAggBatch` covering `n`/`words`.
    let col = unsafe {
        match v.r#type {
            SVEC_I32 => IntColSlice::I32(opt_slice(v.data.cast::<i32>(), n)),
            SVEC_BOOL => IntColSlice::Bool(opt_slice(v.data.cast::<u8>(), n)),
            _ => IntColSlice::I64(opt_slice(v.data.cast::<i64>(), n)),
        }
    };
    let valid = if v.all_valid || v.valid.is_null() {
        None
    } else {
        // SAFETY: `v.valid` covers `words` u64s.
        Some(unsafe { opt_slice(v.valid, words) })
    };
    (col, valid)
}

pub fn cb_dim_next(ctx: *mut c_void, out_ptr: u64) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let f = &mut *ctx.cast::<DimFeed>();
        loop {
            f.generation += 1;
            if join_host::ext::group(f.src, u64_pm(&mut f.b), 6, &[])?[0] == 0 {
                return Ok(0);
            }
            let n_raw = f.b.n;
            let nr = n_raw as usize;
            let iw = n_raw.div_ceil(64) as usize;
            let (kcol, kval) = vec_int_slice(&*f.b.col.add(f.kslot), nr, iw);
            let (tcol, tval) = vec_int_slice(&*f.b.col.add(f.tslot), nr, iw);
            let mask_opt = if f.b.mask.is_null() {
                None
            } else {
                Some(opt_slice(f.b.mask, iw))
            };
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
                *p_u64::<CSiftAsofBatch>(out_ptr) = CSiftAsofBatch {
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

fn dim_values(
    f: &DimFeed,
    row: u32,
    values: &mut [u64],
    nulls: &mut [bool],
    retain: bool,
) -> Result<(), SiftError> {
    for i in 0..f.nvalues {
        // SAFETY: `f.at[i] < f.b.ncols`.
        let v = unsafe { &*f.b.col.add(f.at[i]) };
        let d = join_host::complex::tail::lookup(
            u64_p(v),
            u64::from(row),
            5,
            &[u64::from(f.col[i].typid), i64::from(f.col[i].scale) as u64],
        )?;
        values[i] = d[0];
        nulls[i] = d[1] != 0;
        if retain && !nulls[i] && v.r#type == SVEC_DATUM {
            let ti = join_host::complex::type_info(u64::from(f.col[i].typid), 0, 0, &[])?;
            values[i] = join_host::memory(values[i], ti[1], 0, &[ti[0]])?[0];
        }
    }
    Ok(())
}

pub fn cb_dim_retain(ctx: *mut c_void, tag: u64) -> Result<(), SiftError> {
    // SAFETY: `ctx` is a valid `*mut DimFeed`.
    let f = unsafe { &mut *ctx.cast::<DimFeed>() };
    if f.nvalues > 0 {
        mcxt_reset(f.retained)?;
        let old = join_host::memory(f.retained, 0, 2, &[])?[0];
        let mut sv = [0u64; SIFT_AGG_MAX_COLS];
        let mut sn = [false; SIFT_AGG_MAX_COLS];
        dim_values(f, tag as u32, &mut sv, &mut sn, true)?;
        f.saved[..f.nvalues].copy_from_slice(&sv[..f.nvalues]);
        f.saved_null[..f.nvalues].copy_from_slice(&sn[..f.nvalues]);
        join_host::memory(old, 0, 2, &[])?[0];
    }
    Ok(())
}

fn extract_kt(st: &AggAsofState, slot: u64) -> Result<(i64, bool, i64, bool), SiftError> {
    let kt = st.hdr[10] as u32;
    let tt = st.hdr[11] as u32;
    let sl = join_host::complex::tail::execute(slot, 1, 3, &[])?;
    let vals = pc_u64::<usize>(sl[0]);
    let nulls = pc_u64::<bool>(sl[1]);
    let ki = (st.hdr[8] - 1) as usize;
    let ti = (st.hdr[9] - 1) as usize;
    // SAFETY: `ki`, `ti` are valid 0-based attribute indices on `slot`.
    let (kn, tn, kv, tv) =
        unsafe { (*nulls.add(ki), *nulls.add(ti), *vals.add(ki), *vals.add(ti)) };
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

fn merge_open(st: &mut AggAsofState, estate: u64) -> Result<(), SiftError> {
    // SAFETY: zero-initialized `CSiftAggInput` is valid.
    let mut inp: CSiftAggInput = unsafe { core::mem::zeroed() };
    let ioid = st.hdr[3] as u32;
    let ist = st.hdr[5] != 0;
    let rel = join_host::open_relation(u64::from(ioid), u64::from(!ist), 0)?[0];
    let snap = join_host::structs::tail::executor(estate, 0)?[1];
    join_host::ext::tail::source(rel, u64::from(ist), 0, &[snap])?[0];
    join_host::ext::tail::source(u64_pm(&mut inp), rel, if ist { 1 } else { 3 }, &[])?[0];
    join_host::close_relation(rel, 0, 2)?[0];
    let make_dim_var = |att: i32, ty: i32| {
        join_host::complex::ast(
            1,
            att as u64,
            2,
            &[ty as u32 as u64, (-1i32) as u32 as u64, 0, 0],
        )
        .map(|v| v[0])
    };
    let kv = make_dim_var(st.hdr[6], st.hdr[10])?;
    let tv = make_dim_var(st.hdr[7], st.hdr[11])?;
    let kslot = join_host::ext::group(u64_pm(&mut inp), kv, 5, &[0])?[0] as i64 as i32;
    let tslot = join_host::ext::group(u64_pm(&mut inp), tv, 5, &[0])?[0] as i64 as i32;
    if kslot < 0 || tslot < 0 {
        return Err(SiftError::invariant(format!(
            "the asof join of relation {ioid} does not read its keys"
        )));
    }
    // SAFETY: zero-initialized `DimFeed` is valid.
    let mut feed: Box<DimFeed> = Box::new(unsafe { core::mem::zeroed() });
    feed.kslot = kslot as usize;
    feed.tslot = tslot as usize;
    feed.nvalues = st.nfetch;
    if st.nfetch > 0 {
        let dim_oid = if ist {
            u64::from(ioid)
        } else {
            join_host::open_relation(u64::from(ioid), 0, 1)?[0]
        };
        let dim = join_host::open_relation(dim_oid, 0, 0)?[0];
        let desc = join_host::structs::tail::relation_info(dim)?[1];
        for i in 0..st.nfetch {
            let attno = st.fetch[i];
            let a = join_host::structs::tail::attribute(desc, (attno - 1) as u64)?;
            let fv =
                join_host::complex::ast(1, i64::from(attno) as u64, 2, &[a[0], a[1], a[2], 0])?[0];
            let sl = join_host::ext::group(u64_pm(&mut inp), fv, 5, &[1])?[0] as i64 as i32;
            if sl < 0 {
                return Err(SiftError::invariant(format!(
                    "the asof join of relation {dim_oid} does not read attribute {attno}"
                )));
            }
            feed.at[i] = sl as usize;
            feed.col[i] = inp.col[sl as usize];
        }
        join_host::close_relation(dim, 0, 0)?[0];
        feed.retained = mcxt_create_small(st.cx, c"sift asof candidate")?;
    }
    feed.src = join_host::ext::group(estate, u64_pm(&mut inp), 4, &[1])?[0];
    let fptr = u64_pm(&mut *feed);
    st.stream = join_host::ext::parallel_join(
        st.cx,
        st.hdr[0] as u32 as u64,
        0,
        &[u64::from(st.hdr[1] != 0), fptr],
    )?[0];
    st.feed = Some(feed);
    Ok(())
}

fn merge_close(st: &mut AggAsofState) -> Result<(), SiftError> {
    if st.stream == 0 {
        return Ok(());
    }
    // SAFETY: `st.stream` is a live `CSiftAsofStream*`.
    let sp = unsafe { sift_asof_stats(pc_u64::<CSiftAsofStream>(st.stream)) };
    // SAFETY: `sp` is valid for `st.stream`.
    st.drv.add_stats(unsafe { *sp });
    join_host::ext::tail::source(st.stream, 0, 5, &[])?[0];
    st.stream = 0;
    if let Some(feed) = st.feed.take() {
        join_host::ext::tail::source(feed.src, 0, 4, &[])?[0];
        mcxt_delete(feed.retained)?;
    }
    Ok(())
}

fn merge_row(
    st: &mut AggAsofState,
    estate: u64,
    scan_slot: u64,
    slot: u64,
) -> Result<bool, SiftError> {
    if st.stream == 0 {
        merge_open(st, estate)?;
    }
    let (k, kn, ts, tn) = extract_kt(st, slot)?;
    let hit = join_host::complex::tail::lookup(
        st.stream,
        k as u64,
        6,
        &[ts as u64, u64::from(kn) | (u64::from(tn) << 1)],
    )?;
    pg_cfi(false)?;
    let found = hit[0] != 0;
    if !found && st.hdr[2] == 0 {
        return Ok(false);
    }
    mcxt_reset(st.row_cx)?;
    let mut use_saved = false;
    if found && st.nfetch > 0 {
        if let Some(ref feed) = st.feed {
            if (hit[1] >> 32) == feed.generation {
                let old = join_host::memory(st.row_cx, 0, 2, &[])?[0];
                dim_values(feed, hit[1] as u32, &mut st.dvals, &mut st.dnulls, false)?;
                join_host::memory(old, 0, 2, &[])?[0];
            } else {
                use_saved = true;
            }
        }
    }
    join_host::finish_slot(scan_slot, 0, 1, &[])?[0];
    let fsl = join_host::complex::tail::execute(slot, 0, 3, &[])?;
    let osl = join_host::complex::tail::execute(scan_slot, 0, 3, &[])?;
    let nfact = fsl[3] as usize;
    let nout = st.hdr[12].max(0) as usize;
    let (dvals, dnulls): (&[u64], &[bool]) = if use_saved {
        let f = st
            .feed
            .as_ref()
            .map(|b| (&b.saved[..st.nfetch], &b.saved_null[..st.nfetch]));
        f.unwrap_or((&[], &[]))
    } else {
        (&st.dvals[..st.nfetch], &st.dnulls[..st.nfetch])
    };
    // SAFETY: PG TupleTableSlot arrays cover `nfact` and `nout`.
    unsafe {
        asof_scatter_row(
            &st.dim[..nout],
            &st.col[..nout],
            &st.fetch_at[..nout],
            found,
            opt_slice(pc_u64::<u64>(fsl[0]), nfact),
            opt_slice(pc_u64::<bool>(fsl[1]), nfact),
            dvals,
            dnulls,
            opt_slice_mut(p_u64::<u64>(osl[0]), nout),
            opt_slice_mut(p_u64::<bool>(osl[1]), nout),
        );
    }
    Ok(join_host::slot(scan_slot, 0, 1)?[0] != 0)
}

fn asof_release(st: &mut AggAsofState, scan_slot: u64, drop_slots: bool) -> Result<(), SiftError> {
    merge_close(st)?;
    if st.rest != 0 {
        join_host::close_relation(st.rest, 0, 5)?[0];
        st.rest = 0;
    }
    join_host::finish_slot(st.first, 0, 1, &[])?[0];
    join_host::finish_slot(scan_slot, 0, 1, &[])?[0];
    if st.cx != 0 {
        mcxt_delete(st.cx)?;
        st.cx = 0;
        st.row_cx = 0;
    }
    st.cur_slot = 0;
    st.drv.reset();
    if drop_slots {
        join_host::finish_slot(st.first, 0, 0, &[])?[0];
        join_host::finish_slot(st.fslot, 0, 0, &[])?[0];
        join_host::finish_node(st.fps, 0, 0, &[])?[0];
    }
    Ok(())
}

pub fn asof_cscan_exec(op: u32, node: u64, a: u64, b: u64, flags: c_int) -> Result<u64, SiftError> {
    match op {
        1 => {
            // asof_begin
            let plan = join_host::structs::tail::plan_state(node)?[1];
            let p2 = join_host::structs::tail::scan(plan)?;
            let ints = list_nth(p2[3], 0)?;
            let nints = list_len(ints)?;
            let mut ia = Vec::with_capacity(nints.max(13));
            for i in 0..nints {
                ia.push(list_nth_int(ints, i)?);
            }
            let mut hdr = [0i32; 13];
            hdr.copy_from_slice(&ia[..13]);
            let fps =
                join_host::execute_node(list_nth(p2[2], 0)?, a, 0, &[i64::from(flags) as u64])?[0];
            join_host::structs::tail::update_state(node, list_make_ptrs(&[fps])?, 1)?[0];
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
            let rdesc = join_host::execute_node(fps, 0, 1, &[])?[0];
            let fslot = join_host::slot(rdesc, 1, 0)?[0];
            let first = join_host::slot(rdesc, 1, 0)?[0];
            let qcx = join_host::structs::tail::executor(a, 0)?[0];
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
                    cur_slot: 0,
                    cx: 0,
                    row_cx: 0,
                    drv: AsofExecDriver::new(lookahead),
                    feed: None,
                    stream: 0,
                    rest: 0,
                    dvals: vec![0u64; nfetch.max(1)],
                    dnulls: vec![false; nfetch.max(1)],
                },
            )?;
            // SAFETY: `raw` is freshly created by `pg_own_box`.
            unsafe { (*raw).own_slot = slot };
            join_host::structs::tail::update_state(node, u64_pm(raw), 2)?[0];
            Ok(0)
        }
        2 => {
            // asof_next
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            let estate = join_host::structs::tail::plan_state(node)?[2];
            // SAFETY: `cs[2]` is our live `AggAsofState*`.
            let st = unsafe { &mut *p_u64::<AggAsofState>(cs[2]) };
            let mut act = st.drv.next_action();
            while act != 0 {
                pg_cfi(false)?;
                if (1..=3).contains(&act) {
                    if act == 3 {
                        join_host::finish_slot(st.first, 0, 1, &[])?[0];
                    }
                    let sr = join_host::complex::tail::execute(st.fps, 0, 0, &[])?;
                    st.cur_slot = sr[0];
                    let eof = sr[1] != 0;
                    let (mut k, mut kn, mut ts, mut tn) = (0i64, false, 0i64, false);
                    if !eof {
                        if act == 1 {
                            let qcx = join_host::structs::tail::executor(estate, 0)?[0];
                            st.cx =
                                join_host::memory(qcx, u64_p(c"sift agg run".as_ptr()), 3, &[0])?
                                    [0];
                            st.row_cx = mcxt_create_small(st.cx, c"sift agg tuple")?;
                            join_host::finish_slot(st.first, st.cur_slot, 2, &[])?[0];
                        }
                        let src_slot = if act == 1 { st.first } else { st.cur_slot };
                        (k, kn, ts, tn) = extract_kt(st, src_slot)?;
                    }
                    act = st.drv.on_event(act - 1, eof, k, kn, ts, tn);
                } else if act == 4 || act == 5 {
                    if st.rest == 0 {
                        let typs = [st.hdr[10] as u32, st.hdr[11] as u32];
                        let mut ops = [0u64; 2];
                        for i in 0..2 {
                            ops[i] =
                                join_host::complex::type_info(u64::from(typs[i]), 0, 1, &[])?[1];
                            if ops[i] == 0 {
                                let tn_ptr =
                                    join_host::operator_family(u64::from(typs[i]), 0, 6, &[])?[0];
                                // SAFETY: `format_type_be` returns a valid C string.
                                let tn =
                                    unsafe { opt_cstr(pc_u64::<c_char>(tn_ptr)) }.unwrap_or("?");
                                return Err(SiftError::unsupported(
                                    format!(
                                        "could not identify a less-than operator for type {tn}"
                                    ),
                                    "",
                                ));
                            }
                        }
                        let rdesc = join_host::execute_node(st.fps, 0, 1, &[])?[0];
                        st.rest = join_host::complex::tail::execute(
                            rdesc,
                            0,
                            6,
                            &[st.hdr[8] as u64, st.hdr[9] as u64, ops[0], ops[1]],
                        )?[0];
                    }
                    let src_slot = if act == 4 { st.first } else { st.cur_slot };
                    join_host::close_relation(st.rest, src_slot, 3)?[0];
                    if act == 4 {
                        join_host::finish_slot(st.first, 0, 1, &[])?[0];
                    }
                    act = st.drv.next_action();
                } else if (6..=9).contains(&act) {
                    if act == 6 {
                        merge_close(st)?;
                        join_host::close_relation(st.rest, 0, 4)?[0];
                        merge_open(st, estate)?;
                    } else if act == 7 {
                        if join_host::open_relation(st.rest, st.fslot, 2)?[0] == 0 {
                            act = st.drv.on_event(3, true, 0, false, 0, false);
                        } else if merge_row(st, estate, cs[0], st.fslot)? {
                            return Ok(cs[0]);
                        }
                        continue;
                    } else {
                        let src_slot = if act == 8 { st.first } else { st.cur_slot };
                        if merge_row(st, estate, cs[0], src_slot)? {
                            return Ok(cs[0]);
                        }
                    }
                    act = st.drv.next_action();
                } else {
                    merge_close(st)?;
                    return Ok(0);
                }
            }
            Ok(0)
        }
        3 => cscan_end_owned::<AggAsofState, _>(node, |scan_slot, raw| {
            // SAFETY: `raw` is our live `AggAsofState*`.
            let st = unsafe { &mut *raw };
            asof_release(st, scan_slot, true)?;
            Ok(st.own_slot)
        }),
        4 => {
            // asof_rescan
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            // SAFETY: `cs[2]` is our live `AggAsofState*`.
            let st = unsafe { &mut *p_u64::<AggAsofState>(cs[2]) };
            asof_release(st, cs[0], false)?;
            join_host::ext::tail::result(node, 0, 8, &[])?[0];
            Ok(0)
        }
        5 => {
            // asof_explain
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            // SAFETY: `cs[2]` is our live `AggAsofState*`.
            let st = unsafe { &*pc_u64::<AggAsofState>(cs[2]) };
            join_host::ext::tail::explain_join(
                b,
                st.hdr[3] as u32 as u64,
                0,
                &[u64::from(st.hdr[5] != 0)],
            )?[0];
            let dir_c = if AsofExecDriver::dir_label(st.hdr[0] as u32) == "Backward" {
                c"Backward".as_ptr()
            } else {
                c"Forward".as_ptr()
            };
            join_host::explain(b, u64_p(c"Match Direction".as_ptr()), 0, &[u64_p(dir_c)])?[0];
            join_host::explain(
                b,
                u64_p(c"Strict Match".as_ptr()),
                1,
                &[u64::from(st.hdr[1] != 0)],
            )?[0];
            let live = if st.stream != 0 {
                // SAFETY: `st.stream` is a live `CSiftAsofStream*`.
                Some(unsafe { *sift_asof_stats(pc_u64::<CSiftAsofStream>(st.stream)) })
            } else {
                None
            };
            let (s, show) = st.drv.explain_stats(live);
            if show {
                join_host::ext::tail::explain_count(b, c"Fact Rows", s.fact_rows)?;
                join_host::ext::tail::explain_count(b, c"Lookup Rows Read", s.dim_rows)?;
                join_host::ext::tail::explain_count(b, c"Rows Matched", s.matched)?;
            }
            Ok(0)
        }
        _ => Ok(0),
    }
}
