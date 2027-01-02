use crate::abi::bm::SIFT_SCOPE_JOURNALS;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::text_datum_bytes;
use crate::col::pg_prim::{sift_cpg_f8_datum, sift_cpg_get_attname, sift_cpg_tid_datum, sift_cpg_tuple_form_datum};
pub use crate::col::scope::decl::SiftScopeLegC;
pub use crate::col::scope::journal::SiftConnStampC;
use crate::common::put_row;
use crate::conn::sift_conn_why_name;
use crate::consts::{MAINT_HALF, SIFT_CONN_OK};
use crate::core::SiftColBatchC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg::maint::decode_unit;
use core::ffi::{c_int, c_void};
use sift_abi::col::SIFT_COLD_SCOPE;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::CallArgs;
use sift_scope_plan::legs::{
    ScopeCounts, scope_changed_price, scope_entity_price, scope_refresh_price, scope_units_price,
};
pub fn sift_rs_test_scope_expand_emit(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    rows: &[u32],
    keys: &[i64],
) -> Result<(), SiftError> {
    for (&r, &k) in rows.iter().zip(keys) {
        put_row(rsi, [r as usize, k as usize], [false, false])?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_scope_entries(
    rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    batch: *mut SiftColBatchC,
    visible_only: bool,
    vis_fetch_cb: Option<
        unsafe extern "C" fn(
            ctx: *mut c_void,
            tid: *mut CItemPointerData,
            ok: *mut bool,
            err: *mut SiftErrBuf,
        ) -> SiftStatus,
    >,
    vis_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        // SAFETY: the caller passes open relation and context, `nsegs` entries and a batch of its own.
        let (rsi, index, mcxt, segs, batch) = {
            let segs = sift_pg_base::guard::opt_slice(segs, nsegs.max(0) as usize);
            (&mut *rsi, &*index, &*mcxt, segs, &mut *batch)
        };
        let visible = |tid: &mut CItemPointerData| -> Result<bool, SiftError> {
            if !visible_only {
                return Ok(true);
            }
            let mut ok = false;
            if let Some(fetch) = vis_fetch_cb {
                // SAFETY: the callback gets the context it was handed over with.
                host_result!(fetch(vis_ctx, tid, &mut ok))?;
            }
            Ok(ok)
        };
        sift_pg_base::guard::run_ffi(err, || scope_entries(rsi, index, mcxt, segs, batch, visible))
    }
}
fn scope_entries(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    index: &HostRel,
    mcxt: &HostMemCtx,
    segs: &[SiftSegEntry],
    batch: &mut SiftColBatchC,
    visible: impl Fn(&mut CItemPointerData) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: an opened segment and the batch decoded from it hold the arrays that their counts say.
    unsafe {
        for e in segs {
            if e.kind != SIFT_SEG_IMMUTABLE || (e.flags & SIFT_SEG_SCOPE) == 0 {
                continue;
            }
            let seg = cseg_open_impl(index, e, mcxt)?;
            let res = (|| -> Result<(), SiftError> {
                let sg = &*seg;
                let sc = &*sg.schema;
                for u in 0..sg.nsb {
                    decode_unit(seg, u, batch, None, None)?;
                    let b = &*batch;
                    for (r, &k) in sift_pg_base::guard::opt_slice(b.keys, b.nrows as usize).iter().enumerate() {
                        let mut tid = CItemPointerData {
                            bi_hi: ((k >> 32) & 0xFFFF) as u16,
                            bi_lo: ((k >> 16) & 0xFFFF) as u16,
                            ip_posid: (k & 0xFFFF) as u16,
                        };
                        if !visible(&mut tid)? {
                            continue;
                        }
                        let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
                        let mut ord = 0i32;
                        for c in 0..(sc.ncols()) {
                            let def = &sc.cols()[c];
                            if (def.flags & SIFT_COLD_SCOPE) == 0 {
                                continue;
                            }
                            let col = &crate::guard::opt_slice(b.col, c + 1)[c];
                            let is_null = col.nulls.get(r as u32);
                            if !is_null {
                                let td = sift_cpg_tid_datum(blk, tid.ip_posid)?;
                                let kv = crate::guard::opt_slice(col.key, r + 1)[r];
                                put_row(
                                    rsi,
                                    [e.seg_gen as usize, u as usize, td, ord as u32 as usize, kv as usize],
                                    [false; 5],
                                )?;
                            }
                            ord += 1;
                        }
                    }
                }
                Ok(())
            })();
            let close_r = cseg_close_impl(seg);
            res.and(close_r)?;
        }
        Ok(())
    }
}
pub fn sift_rs_test_scope_floor_emit(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    njournals: &[c_int],
    floors: &[SiftConnStampC],
) -> Result<(), SiftError> {
    for (s, &nj) in njournals.iter().enumerate() {
        for j in 0..nj.max(0) as usize {
            let st = &floors[s * SIFT_SCOPE_JOURNALS + j];
            put_row(rsi, [s, j, st.lineage as usize, st.xmin as usize], [false; 4])?;
        }
    }
    Ok(())
}
pub fn sift_rs_test_scope_stamps_emit(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    why: c_int,
    st: &[SiftConnStampC],
) -> Result<(), SiftError> {
    let why_d = text_datum_bytes(sift_conn_why_name(why).to_bytes())?;
    let bad = why != SIFT_CONN_OK;
    for (j, s) in st.iter().enumerate() {
        put_row(rsi, [j, s.lineage as usize, s.xmin as usize, why_d], [bad, bad, bad, false])?;
    }
    Ok(())
}
pub fn sift_rs_test_changed_emit(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    why: c_int,
    keys: &[i64],
) -> Result<(), SiftError> {
    let why_d = text_datum_bytes(sift_conn_why_name(why).to_bytes())?;
    if why != SIFT_CONN_OK || keys.is_empty() {
        return put_row(rsi, [why_d, 0], [false, true]);
    }
    for &k in keys {
        put_row(rsi, [why_d, k as usize], [false, false])?;
    }
    Ok(())
}
pub fn sift_rs_test_scope_price_sql(
    fcinfo: &mut sift_abi::HostCallInfo,
    is_refresh: bool,
    out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        if !is_refresh {
            let c = ScopeCounts {
                nkeys: fcinfo.args().value::<i32>(0) as u32,
                once: fcinfo.args().value::<bool>(1),
                units: fcinfo.args().value::<i64>(2) as u64,
                entries: fcinfo.args().value::<i64>(3) as u64,
                preagg: fcinfo.args().value::<f64>(4),
                entry_instr: fcinfo.args().value::<f64>(5),
                drops: fcinfo.args().value::<i32>(6) as u32,
                key_pairs: fcinfo.args().value::<i64>(7) as u64,
                changed: fcinfo.args().value::<i64>(8) as u64,
                patch_units: fcinfo.args().value::<i64>(9) as u64,
                patch_scan_rows: fcinfo.args().value::<i64>(10) as u64,
                delta_rows: fcinfo.args().value::<i64>(11) as u64,
                pairs: fcinfo.args().value::<i64>(12) as u64,
                path_rows: fcinfo.args().value::<i64>(13) as u64,
                path_units: fcinfo.args().value::<i64>(14) as u64,
                scan_pairs: fcinfo.args().value::<i64>(15) as u64,
                topn: fcinfo.args().value::<bool>(16),
                walk_units: fcinfo.args().value::<i64>(17) as u64,
                group_frac: fcinfo.args().value::<f64>(18),
                group_units: fcinfo.args().value::<f64>(19),
                skip: fcinfo.args().value::<f64>(20),
            };
            let vals = [sift_cpg_f8_datum(scope_units_price(&c)), sift_cpg_f8_datum(scope_entity_price(&c))];
            let nulls = [false, false];
            sift_pg_base::host_result!(sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), out))?;
        } else {
            let c = ScopeCounts {
                changed: fcinfo.args().value::<i64>(3) as u64,
                patch_units: fcinfo.args().value::<i64>(4) as u64,
                patch_scan_rows: fcinfo.args().value::<i64>(5) as u64,
                delta_rows: fcinfo.args().value::<i64>(6) as u64,
                ..Default::default()
            };
            let rows = fcinfo.args().value::<i64>(0) as u64;
            let entries = fcinfo.args().value::<i64>(1) as u64;
            let cols = fcinfo.args().value::<i32>(2);
            let refresh = scope_refresh_price(rows, entries, (entries as f64) * f64::from(cols));
            let read = scope_changed_price(&c);
            let reads = (MAINT_HALF * refresh / read.max(1.0)).ceil() as i64;
            let vals = [sift_cpg_f8_datum(refresh), sift_cpg_f8_datum(read), reads as usize];
            let nulls = [false, false, read == 0.0];
            sift_pg_base::host_result!(sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), out))?;
        }
        Ok(())
    }
}
unsafe fn pred_text_datum(rel: u32, pred: *mut c_void) -> Result<Option<usize>, SiftError> {
    if pred.is_null() {
        return Ok(None);
    }
    // SAFETY: `pred` is a live PG `List*` of qualifiers on relation `rel`.
    let d = sift_pg_base::pg::guard(|| unsafe {
        let name = sift_pg_sys::pg::get_rel_name(rel);
        let ctx = sift_pg_sys::pg::deparse_context_for(name, rel);
        let expr = sift_pg_sys::pg::make_ands_explicit(pred.cast());
        let txt = sift_pg_sys::pg::deparse_expression(expr.cast(), ctx, false, false);
        let bytes = sift_pg_base::cstr::cstr_bytes(txt);
        sift_pg_base::pg::server::cstring_to_text_with_len(txt, bytes.len() as core::ffi::c_int).addr()
    })?;
    Ok(Some(d))
}
pub fn sift_rs_test_scope_legs_emit(
    rsi: &mut sift_pg_base::sys::pg::ReturnSetInfo,
    legs: &[SiftScopeLegC],
) -> Result<(), SiftError> {
    // SAFETY: the callback reads the predicate of a live leg and writes the two places it is given.
    unsafe {
        let att_datum = |rel: u32, att: i16| -> Result<usize, SiftError> {
            text_datum_bytes(sift_cpg_get_attname(rel, att)?.as_bytes())
        };
        for (i, l) in legs.iter().enumerate() {
            let joined = l.via_rel != 0;
            let mut vals = [0usize; 11];
            let mut nulls = [false; 11];
            vals[0] = i;
            vals[1] = l.rel as usize;
            vals[2] = att_datum(l.rel, l.member)?;
            vals[3] = att_datum(l.rel, l.key)?;
            vals[4] = l.btree as usize;
            match pred_text_datum(l.rel, l.pred.cast())? {
                Some(d) => vals[5] = d,
                None => nulls[5] = true,
            }
            if joined {
                vals[6] = l.via_rel as usize;
                vals[7] = att_datum(l.via_rel, l.via_join)?;
                vals[8] = att_datum(l.via_rel, l.via_member)?;
                vals[9] = l.via_btree as usize;
                match pred_text_datum(l.via_rel, l.via_pred.cast())? {
                    Some(d) => vals[10] = d,
                    None => nulls[10] = true,
                }
            } else {
                for k in 6..11 {
                    nulls[k] = true;
                }
            }
            put_row(rsi, vals, nulls)?;
        }
        Ok(())
    }
}
pub fn sift_rs_test_i64_contains(members: &[i64], fk: i64) -> bool {
    members.binary_search(&fk).is_ok()
}
#[derive(Debug)]
pub struct SiftRsTestTakeOrGenTupleArgs<'a> {
    pub fcinfo: &'a sift_abi::HostCallInfo,
    pub mode: c_int,
    pub a_i64: i64,
    pub b_u64: u64,
    pub c_u32: u32,
    pub b_f64: f64,
    pub flag: bool,
    pub why: c_int,
    pub out: &'a mut usize,
}
pub fn sift_rs_test_take_or_gen_tuple(
    SiftRsTestTakeOrGenTupleArgs {
        fcinfo,
        mode,
        a_i64,
        b_u64,
        c_u32,
        b_f64,
        flag,
        why,
        out,
    }: SiftRsTestTakeOrGenTupleArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut vals = [0usize; 3];
        let mut nulls = [false; 3];
        match mode {
            0 => {
                vals[0] = a_i64 as usize;
                vals[1] = c_u32 as usize;
                vals[2] = text_datum_bytes(sift_conn_why_name(why).to_bytes())?;
                nulls[0] = why != SIFT_CONN_OK;
                nulls[1] = why != SIFT_CONN_OK;
            }
            1 => {
                vals[0] = a_i64 as usize;
                vals[1] = sift_cpg_f8_datum(b_f64);
            }
            2 => {
                vals[0] = a_i64 as usize;
                vals[1] = b_u64 as usize;
                vals[2] = c_u32 as usize;
                nulls[2] = !flag || c_u32 == 0;
            }
            _ => {}
        }
        sift_pg_base::host_result!(sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), out))
    }
}
