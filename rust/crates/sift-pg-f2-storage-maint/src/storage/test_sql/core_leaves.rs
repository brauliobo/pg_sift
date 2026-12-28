use crate::f2::storage::abi::base::{CPartDesc, SIFT_CELL_F8, SIFT_CELL_INT, pg_free};
use crate::f2::storage::abi::granule::{CExcReader, CStrCell};
use crate::f2::storage::abi::granule_gp::CArrayLayout;
use crate::f2::storage::abi::structs::CSiftF2Rel;
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_strs_range, sift_rs_granule_tags,
    sift_rs_granule_tids_head,
};
use crate::f2::storage::granule::vec::layout::sift_r3_granule_array_layout_valid;
use crate::f2::storage::l0::delvec::CDv;
use crate::f2::storage::l0::delvec::dv_exports::{
    sift_dv_granule, sift_r3_dv_mask64, sift_r3_dv_read_stream,
};
use crate::f2::storage::root::pg_prims::mf_read_range;
use crate::f2::storage::test_sql::common::{
    bound_datum, col_def_has_path, col_def_label, dir_rows_vec, encode_key, find_parts_rs,
    for_each_part_rs, fsm_check_rs, manifest_check, open_idx_share_nolock, open_part_granule_rs,
    part_open_rs, part_tail_read_rs, pending_dead_vec_rs, read_all_partitions, read_parts_vec,
};
use crate::f2::storage::test_sql::format_vis_zone::CF2tColSchema;
use crate::f2::storage::test_sql::host::{
    LOCK_ACCESS_SHARE, LOCK_NO, RelGuard, SqlRet, arg_opt_i64, check_st, d_bool, d_i32, d_i64,
    datum_itemptr, datum_payload_text, datum_record, datum_text, pg_xact_ctx, srf_begin, srf_put,
};
use crate::f2::storage::test_sql::requests;
use core::ffi::{CStr, c_char, c_int};
use core::mem::zeroed;
use core::{ptr, slice};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_host::SiftError;
const F2T_COLT_NUMERIC: u8 = 7;
use crate::f2::storage::abi::consts::F2T_DV_MASK_WORDS;
pub use crate::f2::storage::test_sql::core::CScopeRef;
unsafe extern "C" {
    static sift_stage_flushes: u64;
    static sift_pend_del_reads: u64;
}
pub fn sql_f2_partitions(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let (_, entries) = read_all_partitions(rel.raw())?;
    for e in &entries {
        let tv = part_tail_read_rs(rel.raw(), e, None)?;
        let (lo_d, lo_n) = bound_datum(&e.key_lo);
        let (hi_d, hi_n) = bound_datum(&e.key_hi);
        let v = [
            d_i64(e.part_id as i64),
            lo_d,
            hi_d,
            d_i32(e.nparts as i32),
            d_i64(e.total_rows as i64),
            d_i64(e.total_dead as i64),
            d_i32(e.l0_count as i32),
            d_bool(tv.l0_head != INVALID_BLOCK_NUMBER),
            d_bool(tv.pd_head != INVALID_BLOCK_NUMBER),
        ];
        let n = [false, lo_n, hi_n, false, false, false, false, false, false];
        srf_put(rsi.cast(), &v, &n)?;
    }
    Ok(SqlRet::Void)
}
pub fn sql_f2_parts(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let (_, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    for p in &parts {
        let (lo_d, lo_n) = bound_datum(&p.key_lo);
        let (hi_d, hi_n) = bound_datum(&p.key_hi);
        let v = [
            d_i64(p.part_gen as i64),
            d_i32(i32::from(p.level)),
            d_i32(i32::from(p.flags)),
            d_i64(p.nrows as i64),
            d_i64(p.ndead as i64),
            d_bool(p.dv_blk != INVALID_BLOCK_NUMBER),
            lo_d,
            hi_d,
            d_bool(p.min_xid != 0),
            d_i32(i32::from(p.ext_flags)),
        ];
        let nl = [
            false, false, false, false, false, false, lo_n, hi_n, false, false,
        ];
        srf_put(rsi.cast(), &v, &nl)?;
    }
    Ok(SqlRet::Void)
}
pub fn sql_f2_range(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = open_idx_share_nolock(fcinfo)?;
        let lo = arg_opt_i64(fcinfo, 1)?.map(encode_key);
        let hi = arg_opt_i64(fcinfo, 2)?.map(encode_key);
        let mr = {
            mf_read_range(
                rel.raw(),
                lo.as_ref().map_or(ptr::null(), |b| b.as_ptr()),
                hi.as_ref().map_or(ptr::null(), |b| b.as_ptr()),
            )
        }?;
        let first_id = if mr.n > 0 && !mr.entries.is_null() {
            (*mr.entries).part_id as i64
        } else {
            0
        };
        if !mr.entries.is_null() {
            {
                pg_free(mr.entries)
            };
        }
        let v = [d_i32(mr.n), d_i32(mr.pages), d_i64(first_id)];
        Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 3])?))
    }
}
pub fn sql_f2_check(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let parts = manifest_check(rel.raw())?;
    let st = fsm_check_rs(rel.raw())?;
    SqlRet::text(&format!(
        "parts={parts} quarantined={}/{} meta_free={}/{}",
        st.quarantine_extents, st.quarantine_blocks, st.meta_free, st.meta_total
    ))
}
pub fn sql_f2_check_keys(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let mut c = sift_pg_base::req!(requests::CheckKeys; relation: (rel.raw()).cast());
    c.call()?;
    let s = unsafe { CStr::from_ptr(c.result.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned();
    SqlRet::text(&s)
}
fn fmt_f64_17g(v: f64) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".to_owned()
        } else {
            "0".to_owned()
        };
    }
    format!("{v}")
}
struct LeavesOfGranuleArgs<'a0, 'a1, 'a2> {
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    rel: *mut HostRel,
    f: &'a0 CSiftF2Rel,
    schema: &'a1 CF2tColSchema,
    p: *const crate::f2::storage::abi::structs::CSiftPart,
    g: u32,
    dv: *const CDv,
    pend: &'a2 [u64],
    snap: *mut sift_abi::HostSnap,
}
fn leaves_of_granule(
    LeavesOfGranuleArgs {
        rsi,
        rel,
        f,
        schema,
        p,
        g,
        dv,
        pend,
        snap,
    }: LeavesOfGranuleArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    let (_rec, gd, v) = open_part_granule_rs(rel, p, g)?;
    let mut eb = SiftErrBuf::default();
    let nr = gd.nrows as usize;
    let mut tid = vec![0u64; nr];
    unsafe { sift_rs_granule_tids_head(&v, nr as c_int, tid.as_mut_ptr()) }?;
    let mut mask = [0u64; F2T_DV_MASK_WORDS];
    let mut any_dv = false;
    if !dv.is_null() {
        let dg = unsafe { sift_dv_granule(dv, g) };
        if !dg.is_null() {
            let mut nd = 0u16;
            check_st(
                unsafe { sift_r3_dv_mask64(dg, snap, mask.as_mut_ptr(), &mut nd, &mut eb) },
                &eb,
            )?;
            any_dv = nd > 0;
        }
    }
    let dead: Vec<bool> = (0..nr)
        .map(|r| {
            (any_dv && ((mask[r >> 6] >> (r & 63)) & 1) != 0) || pend.binary_search(&tid[r]).is_ok()
        })
        .collect();
    let cur_cx = pg_xact_ctx(0)?.cur_cx;
    let mut mc = sift_pg_base::req!(requests::MemoryContext; context: (cur_cx).cast(), name: (c"f2 test leaf value".as_ptr().cast_mut()).cast(), action: 1);
    mc.call()?;
    let row_cx = mc.context;
    let ncols = f.ncols as usize;
    let mut len_cols: Vec<Vec<i64>> = vec![Vec::new(); ncols];
    let mut lnull_cols: Vec<Vec<bool>> = vec![Vec::new(); ncols];
    let (kinds, parents, defs) = unsafe {
        (
            slice::from_raw_parts(f.kinds, ncols),
            slice::from_raw_parts(f.parent, ncols),
            slice::from_raw_parts(schema.cols, ncols),
        )
    };
    let run = (|| -> Result<(), SiftError> {
        for c in 0..ncols {
            let mut clen: c_int = 0;
            unsafe { sift_rs_granule_chunk_len(&v, c as c_int, &mut clen) }?;
            let cn = clen.max(0) as usize;
            let mut iv = vec![0i64; cn.max(1)];
            let mut fv = vec![0.0f64; cn.max(1)];
            let mut sv: Vec<CStrCell> = vec![unsafe { zeroed() }; cn.max(1)];
            let mut isnull = vec![false; cn.max(1)];
            let mut tags = vec![0u8; cn.max(1)];
            let mut ntags = 0;
            if kinds[c] == SIFT_CELL_INT as i32 {
                unsafe {
                    sift_rs_granule_ints(&v, c as c_int, iv.as_mut_ptr(), isnull.as_mut_ptr())
                }?;
            } else if kinds[c] == SIFT_CELL_F8 as i32 {
                unsafe {
                    sift_rs_granule_f8(&v, c as c_int, fv.as_mut_ptr(), isnull.as_mut_ptr())
                }?;
            } else {
                unsafe {
                    sift_rs_granule_strs_range(
                        &v,
                        c as c_int,
                        0,
                        cn as c_int,
                        true,
                        sv.as_mut_ptr(),
                    )
                }?;
                for k in 0..cn {
                    isnull[k] = sv[k].isnull;
                }
            }
            unsafe { sift_rs_granule_tags(&v, c as c_int, tags.as_mut_ptr(), &mut ntags) }?;
            let def = &defs[c];
            let label = col_def_label(def);
            let has_path = col_def_has_path(def);
            let is_num = def.r#type == F2T_COLT_NUMERIC;
            let mut er: CExcReader = unsafe { zeroed() };
            let col_res = (|| -> Result<(), SiftError> {
                let mut emit = |row: usize, elem: i32, k: usize| -> Result<(), SiftError> {
                    if dead[row] {
                        return Ok(());
                    }
                    let mut pay_ptr = ptr::null();
                    let mut plen = 0u32;
                    if tags[k] != 0 {
                        unsafe {
                            sift_rs_granule_exc_payload_in(
                                &v,
                                c as c_int,
                                k as c_int,
                                &mut er,
                                &mut plen,
                                &mut pay_ptr,
                            )
                        }?;
                    }
                    let mut sw = sift_pg_base::req!(requests::MemoryContext; context: (row_cx).cast(), action: 2);
                    sw.call()?;
                    let old_cx = sw.context;
                    let put_res = (|| -> Result<(), SiftError> {
                        let val_datum = if isnull[k] {
                            0
                        } else if kinds[c] == SIFT_CELL_INT as i32 {
                            datum_text(&format!("{}", iv[k]))?
                        } else if kinds[c] == SIFT_CELL_F8 as i32 {
                            datum_text(&fmt_f64_17g(fv[k]))?
                        } else {
                            let sb = unsafe {
                                slice::from_raw_parts(sv[k].p.cast::<u8>(), sv[k].len as usize)
                            };
                            datum_text(&String::from_utf8_lossy(sb))?
                        };
                        let pay_datum = if pay_ptr.is_null() {
                            0
                        } else {
                            let pb = unsafe {
                                slice::from_raw_parts(pay_ptr.cast::<u8>(), plen as usize)
                            };
                            datum_payload_text(has_path, is_num, pb)?
                        };
                        let vals = [
                            datum_itemptr(tid[row])?,
                            datum_text(&label)?,
                            d_i32(elem),
                            val_datum,
                            d_i32(i32::from(tags[k])),
                            pay_datum,
                        ];
                        let nulls = [
                            false,
                            false,
                            elem < 0,
                            isnull[k],
                            tags[k] == 0,
                            pay_ptr.is_null(),
                        ];
                        srf_put(rsi.cast(), &vals, &nulls)
                    })();
                    let mut sw2 = sift_pg_base::req!(requests::MemoryContext; context: (old_cx).cast(), action: 2);
                    let _ = sw2.call();
                    unsafe { pg_mcxt_reset(row_cx.cast()) };
                    put_res
                };
                if parents[c] < 0 {
                    for r in 0..nr {
                        emit(r, -1, r)?;
                    }
                    len_cols[c] = iv;
                    lnull_cols[c] = isnull;
                } else {
                    let g1 = parents[c] as usize;
                    let mut at = 0usize;
                    for r in 0..nr {
                        let cnt = if lnull_cols[g1][r] {
                            0
                        } else {
                            len_cols[g1][r] as i32
                        };
                        for j in 0..cnt {
                            emit(r, j, at)?;
                            at += 1;
                        }
                    }
                }
                Ok(())
            })();
            unsafe { sift_exc_reader_close(&mut er) };
            col_res?;
        }
        Ok(())
    })();
    unsafe { pg_mcxt_delete(row_cx.cast()) };
    run
}
pub fn sql_f2_leaves(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
        let rsi = srf_begin(fcinfo)?;
        let snap = pg_xact_ctx(8)?.snap;
        let mut fc = sift_pg_base::req!(requests::Storage; relation: (rel.raw()).cast(), kind: 1);
        fc.call()?;
        let f2rel = { &*fc.store.cast::<CSiftF2Rel>() };
        fc.kind = 0;
        fc.call()?;
        let schema = { &*fc.schema.cast::<CF2tColSchema>() };
        let (_, entries) = read_all_partitions(rel.raw())?;
        let mut eb = SiftErrBuf::default();
        for e in &entries {
            let parts = read_parts_vec(rel.raw(), e)?;
            let pend = pending_dead_vec_rs(rel.raw(), e, snap)?;
            for pd in &parts {
                let p = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, e.part_id as u32)?;
                let mut dv = ptr::null_mut();
                if pd.dv_blk != INVALID_BLOCK_NUMBER {
                    let rows = dir_rows_vec(rel.raw(), p)?;
                    let mut slen = 0u32;
                    check_st(
                        {
                            sift_pg_base::guard::run_ffi(&mut eb, || {
                                sift_r3_dv_read_stream(
                                    rel.raw(),
                                    (&raw const *pd).cast::<CPartDesc>(),
                                    rows.as_ptr(),
                                    &mut slen,
                                    &mut dv,
                                )
                            })
                        },
                        &eb,
                    )?;
                }
                let ng = { (*p).hdr.ngranules };
                for g in 0..ng {
                    leaves_of_granule(LeavesOfGranuleArgs {
                        rsi: rsi.cast(),
                        rel: rel.raw(),
                        f: f2rel,
                        schema,
                        p,
                        g,
                        dv,
                        pend: &pend,
                        snap,
                    })?;
                }
            }
        }
        Ok(SqlRet::Void)
    }
}
pub fn sql_f2_pending_dead(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    let snap = pg_xact_ctx(8)?.snap;
    let (_, entries) = read_all_partitions(rel.raw())?;
    for e in &entries {
        for t in pending_dead_vec_rs(rel.raw(), e, snap)? {
            let v = [d_i64(e.part_id as i64), d_i64(t as i64)];
            srf_put(rsi.cast(), &v, &[false; 2])?;
        }
    }
    Ok(SqlRet::Void)
}
pub fn sql_f2_array_layout(fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    unsafe {
        let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
        let mut fc = sift_pg_base::req!(requests::Storage; relation: (rel.raw()).cast(), kind: 1);
        fc.call()?;
        let f = { &*fc.store.cast::<CSiftF2Rel>() };
        let ncols = f.ncols as usize;
        let parents = { slice::from_raw_parts(f.parent, ncols) };
        let mut granules = 0u64;
        let mut lists = 0u64;
        let mut blocks = 0u64;
        for_each_part_rs(rel.raw(), |e, pd| {
            let p = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, e.part_id as u32)?;
            let ng = { (*p).hdr.ngranules };
            for g in 0..ng {
                let (_rec, _gd, v) = open_part_granule_rs(rel.raw(), p, g)?;
                for c in 0..ncols {
                    if parents[c] >= 0 && (c == 0 || parents[c - 1] != parents[c]) {
                        let col = i32::from(parents[c]);
                        let mut lay: CArrayLayout = { zeroed() };
                        let mut ok = false;
                        let mut clen: c_int = 0;
                        {
                            sift_r3_granule_array_layout_valid(
                                &v,
                                col,
                                &mut lay,
                                ptr::null_mut(),
                                &mut ok,
                            )?;
                            sift_rs_granule_chunk_len(&v, c as c_int, &mut clen)?;
                        }
                        let v_nrows = { u32::from((*v.hdr).nrows) };
                        if !ok || lay.n_parents != v_nrows || lay.n_elems != clen as u32 {
                            return Err(crate::f2::storage::common::corrupt_err(format!(
                                "Granule {g}: the lengths of column {col} do not give the elements of column {c}."
                            )));
                        }
                        let nb = (lay.n_parents + 63) / 64;
                        for b in 0..=nb {
                            let idx = (b * 64).min(lay.n_parents) as usize;
                            let (bo, oo) =
                                { (*lay.block_elem_off.add(b as usize), *lay.offsets.add(idx)) };
                            if bo != oo {
                                return Err(crate::f2::storage::common::corrupt_err(format!(
                                    "Granule {g}: block {b} of column {col} starts at element {bo}, not {oo}."
                                )));
                            }
                        }
                        for r in 0..lay.n_parents as usize {
                            let bad = {
                                (*lay.offsets.add(r + 1)).wrapping_sub(*lay.offsets.add(r))
                                    != *lay.lengths.add(r)
                            };
                            if bad {
                                return Err(crate::f2::storage::common::corrupt_err(format!(
                                    "Granule {g}: row {r} of column {col} has offsets that are not its length."
                                )));
                            }
                        }
                        blocks += u64::from(nb);
                        lists += 1;
                    }
                }
                granules += 1;
            }
            Ok(())
        })?;
        SqlRet::text(&format!(
            "granules={granules} lists={lists} blocks={blocks} ok"
        ))
    }
}
pub fn sql_stage_flushes(_fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    Ok(SqlRet::i64(unsafe { sift_stage_flushes as i64 }))
}
pub fn sql_pend_del_reads(_fcinfo: *mut sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    Ok(SqlRet::i64(unsafe { sift_pend_del_reads as i64 }))
}
