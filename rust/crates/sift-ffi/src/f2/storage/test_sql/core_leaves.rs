//! SQL test harnesses for `core` (metapage init/resize/read, scan/prune/plan-cache counters,
//! scope directory, section tests, add/drop/split/merge parts, partitions/parts/range SRFs,
//! check/check_keys, leaves dump, pending_dead, and array layout check).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CPartDesc, SIFT_CELL_F8, SIFT_CELL_INT, pg_free};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Rel;
use crate::f2d_storage_ffi::granule_abi::{CExcReader, CStrCell};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in,
    sift_rs_granule_f8, sift_rs_granule_ints, sift_rs_granule_strs_range, sift_rs_granule_tags,
    sift_rs_granule_tids_head,
};
use crate::f2d_storage_ffi::pg_prims::mf_read_range;
use crate::f2d_storage_ffi::test_sql::common::{
    bound_datum, col_def_has_path, col_def_label, dir_rows_vec, encode_key, find_parts_rs,
    for_each_part_rs, fsm_check_rs, manifest_check, open_idx_share_nolock, open_part_granule_rs,
    part_open_rs, part_tail_read_rs, pending_dead_vec_rs, read_all_partitions, read_parts_vec,
};
use crate::f2d_storage_ffi::test_sql::format_vis_zone::CF2tColSchema;
use crate::f2d_storage_ffi::test_sql::host::{
    F2tCall, LOCK_ACCESS_SHARE, LOCK_NO, RelGuard, SqlRet, arg_opt_i64, check_st, d_bool, d_i32,
    d_i64, datum_itemptr, datum_payload_text, datum_record, datum_text, host_call, pg_xact_ctx,
    srf_begin, srf_put,
};
use crate::r3_f2_gp_ffi::delvec_ffi::CDv;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::{
    sift_dv_granule, sift_r3_dv_mask64, sift_r3_dv_read_stream,
};
use crate::r3_f2_gp_ffi::granule_abi::CArrayLayout;
use crate::r3_f2_gp_ffi::granule_vec_ffi::layout::sift_r3_granule_array_layout_valid;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};

const F2T_COLT_NUMERIC: u8 = 7;
use crate::f2::storage::abi::consts::F2T_DV_MASK_WORDS;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeRef {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

unsafe extern "C" {
    static sift_stage_flushes: u64;
    static sift_pend_del_reads: u64;
}

pub fn sql_f2_partitions(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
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
        srf_put(rsi, &v, &n)?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_parts(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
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
        srf_put(rsi, &v, &nl)?;
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_range(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let lo = arg_opt_i64(fcinfo, 1)?.map(encode_key);
    let hi = arg_opt_i64(fcinfo, 2)?.map(encode_key);
    // SAFETY: `rel` is open.
    let mr = unsafe {
        mf_read_range(
            rel.raw(),
            lo.as_ref().map_or(ptr::null(), |b| b.as_ptr()),
            hi.as_ref().map_or(ptr::null(), |b| b.as_ptr()),
        )
    }?;
    let first_id = if mr.n > 0 && !mr.entries.is_null() {
        // SAFETY: `mr.n > 0`.
        unsafe { (*mr.entries).part_id as i64 }
    } else {
        0
    };
    if !mr.entries.is_null() {
        // SAFETY: free manifest read entries.
        unsafe { pg_free(mr.entries.cast()) };
    }
    let v = [d_i32(mr.n), d_i32(mr.pages), d_i64(first_id)];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 3])?))
}

pub fn sql_f2_check(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let parts = manifest_check(rel.raw())?;
    let st = fsm_check_rs(rel.raw())?;
    SqlRet::text(&format!(
        "parts={parts} quarantined={}/{} meta_free={}/{}",
        st.quarantine_extents, st.quarantine_blocks, st.meta_free, st.meta_total
    ))
}

pub fn sql_f2_check_keys(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    host_call(117, &mut c)?;
    // SAFETY: `sift_f2_check_keys` returns a NUL-terminated palloc'd C string.
    let s = unsafe { CStr::from_ptr(c.p[1].cast::<c_char>()) }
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

#[allow(clippy::too_many_arguments)]
fn leaves_of_granule(
    rsi: *mut c_void,
    rel: *mut c_void,
    f: &CSiftF2Rel,
    schema: &CF2tColSchema,
    p: *const crate::f2d_storage_ffi::abi_structs::CSiftPart,
    g: u32,
    dv: *const CDv,
    pend: &[u64],
    snap: *mut c_void,
) -> Result<(), SiftError> {
    let (_rec, gd, v) = open_part_granule_rs(rel, p, g)?;
    let mut eb = SiftErrBuf::zeroed();
    let nr = gd.nrows as usize;
    let mut tid = vec![0u64; nr];
    // SAFETY: `sift_rs_granule_tids_head` returns `SiftStatus`.
    check_st(
        unsafe { sift_rs_granule_tids_head(&v, nr as c_int, tid.as_mut_ptr(), &mut eb) },
        &eb,
    )?;

    let mut mask = [0u64; F2T_DV_MASK_WORDS];
    let mut any_dv = false;
    if !dv.is_null() {
        // SAFETY: `sift_dv_granule` is non-throwing Rust.
        let dg = unsafe { sift_dv_granule(dv, g) };
        if !dg.is_null() {
            let mut nd = 0u16;
            // SAFETY: `sift_r3_dv_mask64` returns `SiftStatus`.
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
    let mut mc = F2tCall::default();
    mc.p[0] = cur_cx;
    mc.p[1] = c"f2 test leaf value".as_ptr().cast_mut().cast();
    mc.i[0] = 1;
    host_call(15, &mut mc)?;
    let row_cx = mc.p[0];

    let ncols = f.ncols as usize;
    let mut len_cols: Vec<Vec<i64>> = vec![Vec::new(); ncols];
    let mut lnull_cols: Vec<Vec<bool>> = vec![Vec::new(); ncols];
    // SAFETY: `f.kinds`, `f.parent`, `schema.cols` have `ncols` entries.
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
            // SAFETY: `sift_rs_granule_chunk_len` returns `SiftStatus`.
            check_st(
                unsafe { sift_rs_granule_chunk_len(&v, c as c_int, &mut clen, &mut eb) },
                &eb,
            )?;
            let cn = clen.max(0) as usize;
            let mut iv = vec![0i64; cn.max(1)];
            let mut fv = vec![0.0f64; cn.max(1)];
            // SAFETY: `CStrCell` is POD.
            let mut sv: Vec<CStrCell> = vec![unsafe { zeroed() }; cn.max(1)];
            let mut isnull = vec![false; cn.max(1)];
            let mut tags = vec![0u8; cn.max(1)];
            let mut ntags = 0;
            if kinds[c] == SIFT_CELL_INT as i32 {
                // SAFETY: `sift_rs_granule_ints` returns `SiftStatus`.
                check_st(
                    unsafe {
                        sift_rs_granule_ints(
                            &v,
                            c as c_int,
                            iv.as_mut_ptr(),
                            isnull.as_mut_ptr(),
                            &mut eb,
                        )
                    },
                    &eb,
                )?;
            } else if kinds[c] == SIFT_CELL_F8 as i32 {
                // SAFETY: `sift_rs_granule_f8` returns `SiftStatus`.
                check_st(
                    unsafe {
                        sift_rs_granule_f8(
                            &v,
                            c as c_int,
                            fv.as_mut_ptr(),
                            isnull.as_mut_ptr(),
                            &mut eb,
                        )
                    },
                    &eb,
                )?;
            } else {
                // SAFETY: `sift_rs_granule_strs_range` returns `SiftStatus`.
                check_st(
                    unsafe {
                        sift_rs_granule_strs_range(
                            &v,
                            c as c_int,
                            0,
                            cn as c_int,
                            true,
                            sv.as_mut_ptr(),
                            &mut eb,
                        )
                    },
                    &eb,
                )?;
                for k in 0..cn {
                    isnull[k] = sv[k].isnull;
                }
            }
            // SAFETY: `sift_rs_granule_tags` returns `SiftStatus`.
            check_st(
                unsafe {
                    sift_rs_granule_tags(&v, c as c_int, tags.as_mut_ptr(), &mut ntags, &mut eb)
                },
                &eb,
            )?;

            let def = &defs[c];
            let label = col_def_label(def);
            let has_path = col_def_has_path(def);
            let is_num = def.r#type == F2T_COLT_NUMERIC;
            // SAFETY: `CExcReader` is a C POD struct initialized to all zeroes (`open = false`).
            let mut er: CExcReader = unsafe { zeroed() };
            let col_res = (|| -> Result<(), SiftError> {
                let mut emit = |row: usize, elem: i32, k: usize| -> Result<(), SiftError> {
                    if dead[row] {
                        return Ok(());
                    }
                    let mut pay_ptr: *const c_char = ptr::null();
                    let mut plen = 0u32;
                    if tags[k] != 0 {
                        // SAFETY: `er` is opened in the outer context so `pg_mcxt_reset(row_cx)`
                        // never frees its buffer across rows; closed after the column loop.
                        check_st(
                            unsafe {
                                sift_rs_granule_exc_payload_in(
                                    &v,
                                    c as c_int,
                                    k as c_int,
                                    &mut er,
                                    &mut plen,
                                    &mut pay_ptr,
                                    &mut eb,
                                )
                            },
                            &eb,
                        )?;
                    }
                    let mut sw = F2tCall::default();
                    sw.p[0] = row_cx;
                    sw.i[0] = 2;
                    host_call(15, &mut sw)?;
                    let old_cx = sw.p[0];

                    let put_res = (|| -> Result<(), SiftError> {
                        let val_datum = if isnull[k] {
                            0
                        } else if kinds[c] == SIFT_CELL_INT as i32 {
                            datum_text(&format!("{}", iv[k]))?
                        } else if kinds[c] == SIFT_CELL_F8 as i32 {
                            datum_text(&fmt_f64_17g(fv[k]))?
                        } else {
                            // SAFETY: `sv[k].p` has `sv[k].len` valid bytes.
                            let sb = unsafe {
                                slice::from_raw_parts(sv[k].p.cast::<u8>(), sv[k].len as usize)
                            };
                            datum_text(&String::from_utf8_lossy(sb))?
                        };
                        let pay_datum = if pay_ptr.is_null() {
                            0
                        } else {
                            // SAFETY: `pay_ptr` has `plen` valid bytes.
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
                        srf_put(rsi, &vals, &nulls)
                    })();

                    let mut sw2 = F2tCall::default();
                    sw2.p[0] = old_cx;
                    sw2.i[0] = 2;
                    let _ = host_call(15, &mut sw2);
                    // SAFETY: `pg_mcxt_reset` uses `SIFT_HOST_TRY`.
                    unsafe { pg_mcxt_reset(row_cx) };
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
            // SAFETY: always close `CExcReader` if opened.
            unsafe { sift_exc_reader_close(&mut er) };
            col_res?;
        }
        Ok(())
    })();

    // SAFETY: `pg_mcxt_delete` uses `SIFT_HOST_TRY`.
    unsafe { pg_mcxt_delete(row_cx) };
    run
}

pub fn sql_f2_leaves(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
    let rsi = srf_begin(fcinfo)?;
    let snap = pg_xact_ctx(8)?.snap;

    let mut fc = F2tCall::default();
    fc.p[0] = rel.raw();
    fc.i[0] = 1;
    host_call(110, &mut fc)?;
    // SAFETY: `sift_f2_rel` returns a valid `CSiftF2Rel`.
    let f2rel = unsafe { &*fc.p[1].cast::<CSiftF2Rel>() };

    fc.i[0] = 0;
    host_call(110, &mut fc)?;
    // SAFETY: `op 110` returns valid `CF2tColSchema`.
    let schema = unsafe { &*fc.p[2].cast::<CF2tColSchema>() };

    let (_, entries) = read_all_partitions(rel.raw())?;
    let mut eb = SiftErrBuf::zeroed();
    for e in &entries {
        let parts = read_parts_vec(rel.raw(), e)?;
        let pend = pending_dead_vec_rs(rel.raw(), e, snap)?;
        for pd in &parts {
            let p = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, e.part_id as u32)?;
            let mut dv = ptr::null_mut();
            if pd.dv_blk != INVALID_BLOCK_NUMBER {
                let rows = dir_rows_vec(rel.raw(), p)?;
                let mut slen = 0u32;
                // SAFETY: `sift_r3_dv_read_stream` returns `SiftStatus`.
                check_st(
                    unsafe {
                        sift_r3_dv_read_stream(
                            rel.raw(),
                            (&raw const *pd).cast::<CPartDesc>(),
                            rows.as_ptr(),
                            &mut slen,
                            &mut dv,
                            &mut eb,
                        )
                    },
                    &eb,
                )?;
            }
            // SAFETY: `p` is valid.
            let ng = unsafe { (*p).hdr.ngranules };
            for g in 0..ng {
                leaves_of_granule(rsi, rel.raw(), f2rel, schema, p, g, dv, &pend, snap)?;
            }
        }
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_pending_dead(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_SHARE, LOCK_ACCESS_SHARE)?;
    let rsi = srf_begin(fcinfo)?;
    let snap = pg_xact_ctx(8)?.snap;
    let (_, entries) = read_all_partitions(rel.raw())?;
    for e in &entries {
        for t in pending_dead_vec_rs(rel.raw(), e, snap)? {
            let v = [d_i64(e.part_id as i64), d_i64(t as i64)];
            srf_put(rsi, &v, &[false; 2])?;
        }
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_array_layout(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_col_index(fcinfo, LOCK_ACCESS_SHARE, LOCK_NO)?;
    let mut fc = F2tCall::default();
    fc.p[0] = rel.raw();
    fc.i[0] = 1;
    host_call(110, &mut fc)?;
    // SAFETY: `sift_f2_rel` returns a valid `CSiftF2Rel`.
    let f = unsafe { &*fc.p[1].cast::<CSiftF2Rel>() };
    let ncols = f.ncols as usize;
    // SAFETY: `f.parent` has `ncols` entries.
    let parents = unsafe { slice::from_raw_parts(f.parent, ncols) };

    let mut granules = 0u64;
    let mut lists = 0u64;
    let mut blocks = 0u64;
    let mut eb = SiftErrBuf::zeroed();

    for_each_part_rs(rel.raw(), |e, pd| {
        let p = part_open_rs(rel.raw(), pd.header_blk, pd.part_gen, e.part_id as u32)?;
        // SAFETY: `p` is valid.
        let ng = unsafe { (*p).hdr.ngranules };
        for g in 0..ng {
            let (_rec, _gd, v) = open_part_granule_rs(rel.raw(), p, g)?;
            for c in 0..ncols {
                if parents[c] >= 0 && (c == 0 || parents[c - 1] != parents[c]) {
                    let col = i32::from(parents[c]);
                    // SAFETY: `CArrayLayout` is POD.
                    let mut lay: CArrayLayout = unsafe { zeroed() };
                    let mut ok = false;
                    let mut clen: c_int = 0;
                    // SAFETY: granule layout + chunk_len return `SiftStatus`.
                    unsafe {
                        check_st(
                            sift_r3_granule_array_layout_valid(
                                &v,
                                col,
                                &mut lay,
                                ptr::null_mut(),
                                &mut ok,
                                &mut eb,
                            ),
                            &eb,
                        )?;
                        check_st(
                            sift_rs_granule_chunk_len(&v, c as c_int, &mut clen, &mut eb),
                            &eb,
                        )?;
                    }
                    // SAFETY: `v.hdr` is valid.
                    let v_nrows = unsafe { u32::from((*v.hdr).nrows) };
                    if !ok || lay.n_parents != v_nrows || lay.n_elems != clen as u32 {
                        return Err(crate::f2d_storage_ffi::corrupt_err(format!(
                            "Granule {g}: the lengths of column {col} do not give the elements of column {c}."
                        )));
                    }
                    let nb = (lay.n_parents + 63) / 64;
                    for b in 0..=nb {
                        let idx = (b * 64).min(lay.n_parents) as usize;
                        // SAFETY: `block_elem_off` has `nb + 1` and `offsets` has `n_parents + 1` entries.
                        let (bo, oo) =
                            unsafe { (*lay.block_elem_off.add(b as usize), *lay.offsets.add(idx)) };
                        if bo != oo {
                            return Err(crate::f2d_storage_ffi::corrupt_err(format!(
                                "Granule {g}: block {b} of column {col} starts at element {bo}, not {oo}."
                            )));
                        }
                    }
                    for r in 0..lay.n_parents as usize {
                        // SAFETY: `offsets` and `lengths` are valid for `r < n_parents`.
                        let bad = unsafe {
                            (*lay.offsets.add(r + 1)).wrapping_sub(*lay.offsets.add(r))
                                != *lay.lengths.add(r)
                        };
                        if bad {
                            return Err(crate::f2d_storage_ffi::corrupt_err(format!(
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

pub fn sql_stage_flushes(_fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    // SAFETY: backend-local test counter.
    Ok(SqlRet::i64(unsafe { sift_stage_flushes as i64 }))
}

pub fn sql_pend_del_reads(_fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    // SAFETY: backend-local test counter.
    Ok(SqlRet::i64(unsafe { sift_pend_del_reads as i64 }))
}
