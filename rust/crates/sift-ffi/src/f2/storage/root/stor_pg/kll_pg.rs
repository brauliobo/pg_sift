//! Pure-Rust KLL quantile sketch & SQL orchestration, replacing
//! `src/host_pg/f2_storage_pg_kll.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead;
use crate::f2_fsm_manifest_ffi::mf_rt_aux::read_parts_vec;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    collect_range_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_inner;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, sql_err, st_fast, st_op, st_op_res, stor_mcxt_create, stor_mcxt_delete,
    stor_rel_att, stor_rel_info,
};
use crate::flip4_table_f2::col_am_opts::sift_rs_col_sketch_validate;
use crate::guard::host_try;
use crate::kll::{SiftKll, SiftKllSpecCol as CSiftKllSpecCol, sift_kll_dirty_ok};
use crate::kll_wire::{sift_kll_spec_col_is, sift_kll_spec_parse};
use crate::r3_col_ffi::kll_f2::{
    CSiftF2KllSec, sift_f2_kll_load, sift_f2_kll_merge_col, sift_f2_kll_type_ok,
};
use crate::r3_col_ffi::kll_sql::{CR3KllTarget, sift_rs_approx_quantile};
use crate::r3_core_ffi::memtrack::{CMemTracker, sift_mem_end, sift_rs_r3_mem_init};
use crate::r3_core_ffi::xid_cache::{CXidCache, sift_xid_cache_init};
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pend_del_read;
use crate::r3_f2_gp_ffi::du_pg::{res_to_status, reset_mcxt, unit_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open_desc;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_read;
use crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending;
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CRowBuf, sift_r3_rowbuf_new_named};
use crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_xid_is_current;
use crate::r3_f2_pc_ffi::pg_rs_call_out;

const RELKIND_INDEX: i32 = b'i' as i32;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_AM_PREAGG;
const SIFT_FORMAT2_MAJOR: i32 = 2;
use crate::abi::SIFT_BUDGET_WORK_MEM;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;

/* ---- SQL entrypoint replacing `r3_approx_quantile` ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_approx_quantile_sql(fcinfo: *mut c_void, scalar: bool) -> usize {
    let fn_name = if scalar {
        "sift.approx_percentile"
    } else {
        "sift.approx_quantiles"
    };
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |ret, eb| {
            let res = (|| -> Result<usize, SiftError> {
                let mut fr = SiftF2StorReq::default();
                fr.i32s[0] = 10;
                fr.i32s[1] = 0;
                fr.i32s[3] = i32::from(scalar);
                fr.p[0] = fcinfo;
                st_op_res(1, &mut fr)?;
                let nmask = fr.i32s[2];
                for (bit, arg_name) in
                    [(0, "rel"), (1, "col"), (2, if scalar { "p" } else { "ps" })]
                {
                    if (nmask & (1 << bit)) != 0 {
                        return Err(sql_err(
                            b"22004",
                            format!("{fn_name}: {arg_name} cannot be NULL"),
                            "",
                            "",
                        ));
                    }
                }
                let relid = fr.u32s[0];
                let col_cstr = fr.p[1].cast::<c_char>();
                let where_cstr = fr.p[2].cast::<c_char>();
                let ps_datum = fr.u64s[0] as usize;
                let ps_vec: Vec<f64> = if scalar {
                    vec![fr.f64s[0]]
                } else {
                    let mut ar = SiftF2StorReq::default();
                    ar.i32s[0] = 10;
                    ar.i32s[1] = 1;
                    ar.p[0] = fcinfo;
                    ar.u64s[0] = fr.u64s[0];
                    st_op_res(1, &mut ar)?;
                    if ar.i32s[2] != 0 {
                        return Err(sql_err(
                            b"22004",
                            format!("{fn_name}: ps must be a one-dimensional array without NULL"),
                            "",
                            "",
                        ));
                    }
                    let n = ar.i32s[3].max(0) as usize;
                    let elems = ar.p[1].cast::<u64>();
                    let mut v = Vec::with_capacity(n);
                    for i in 0..n {
                        v.push(f64::from_bits(*elems.add(i)));
                    }
                    v
                };
                let np = ps_vec.len() as u32;
                let mut out_vals = vec![0.0f64; ps_vec.len().max(1)];
                let mut exact: usize = 0;
                let mut mode: c_int = 0;
                host_try(|e| {
                    sift_rs_approx_quantile(
                        relid,
                        col_cstr,
                        ps_vec.as_ptr(),
                        np,
                        where_cstr,
                        scalar,
                        ps_datum,
                        out_vals.as_mut_ptr(),
                        &mut exact,
                        &mut mode,
                        e,
                    )
                })?;
                if mode == 0 {
                    let mut nr = SiftF2StorReq::default();
                    nr.i32s[0] = 10;
                    nr.i32s[1] = 3;
                    nr.p[0] = fcinfo;
                    st_op_res(1, &mut nr)?;
                    return Ok(0);
                }
                if mode == 2 {
                    return Ok(exact);
                }
                if scalar {
                    return Ok(out_vals[0].to_bits() as usize);
                }
                let mut cr = SiftF2StorReq::default();
                cr.i32s[0] = 10;
                cr.i32s[1] = 2;
                cr.i32s[2] = np as i32;
                cr.p[0] = fcinfo;
                cr.p[1] = out_vals.as_ptr().cast_mut().cast();
                st_op_res(1, &mut cr)?;
                Ok(cr.u64s[0] as usize)
            })();
            let (v, st) = res_to_status(res, eb);
            if let Some(d) = v {
                *ret = d;
            }
            st
        })
    }
}

/* ---- `kll_f2.rs` hooks ---- */

pub unsafe fn sift_r3_kll_parse_sketch_cols(
    sketches: *const c_char,
    cols: *mut CSiftKllSpecCol,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut n: u32 = 0;
        let perr = unsafe { sift_kll_spec_parse(sketches, cols, 2 * 64, &mut n) };
        if !perr.is_null() {
            let s = unsafe { CStr::from_ptr(sketches) }.to_string_lossy();
            let msg = unsafe { CStr::from_ptr(perr) }.to_string_lossy();
            return Err(SiftError::InvalidParam {
                msg: format!("invalid sketches option \"{s}\": {msg}"),
            });
        }
        let mut flags = [false; 128];
        let mut ks = [0u16; 128];
        for i in 0..n as usize {
            let c = unsafe { &*cols.add(i) };
            flags[i] = c.kll;
            ks[i] = c.k;
        }
        host_try(|eb| unsafe { sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr(), eb) })?;
        unsafe { *n_out = n };
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_kll_resolve_index_col(
    index: *mut c_void,
    r_ptr: *const c_void,
    c: *const CSiftKllSpecCol,
    typid_out: *mut u32,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *typid_out = INVALID_OID;
        *leaf_out = -1;
    }
    let res = (|| -> Result<(), SiftError> {
        let natts = unsafe { stor_rel_att(index, -1).i32s[1] };
        let mut att: i32 = -1;
        for i in 0..natts {
            let ai = unsafe { stor_rel_att(index, i) };
            if ai.i32s[4] != 0 {
                continue;
            }
            if r_ptr.is_null() && ai.i32s[6] == 0 {
                continue;
            }
            if unsafe { sift_kll_spec_col_is(c, ai.p[1].cast()) } {
                att = i;
                break;
            }
        }
        let col_name = unsafe {
            let cs = &*c;
            String::from_utf8_lossy(core::slice::from_raw_parts(
                cs.name.cast::<u8>(),
                cs.len as usize,
            ))
            .into_owned()
        };
        if att < 0 {
            let rname =
                unsafe { CStr::from_ptr(stor_rel_info(index, ptr::null_mut()).p[1].cast()) }
                    .to_string_lossy();
            return Err(sql_err(
                b"42703",
                format!("sketches names column \"{col_name}\", which \"{rname}\" does not have"),
                "",
                "",
            ));
        }
        let ai = unsafe { stor_rel_att(index, att) };
        let typid = ai.u32s[0];
        if !sift_f2_kll_type_ok(typid) {
            return Err(sql_err(
                b"42804",
                format!("column \"{col_name}\" has a type of no quantile sketch"),
                "",
                "kll sketches int2, int4, int8, float4, float8, numeric, date, timestamp and timestamptz columns.",
            ));
        }
        if typid == NUMERICOID {
            let mut nr = SiftF2StorReq::default();
            nr.i32s[0] = 0;
            nr.p[0] = ai.p[2];
            unsafe { st_op_res(7, &mut nr)? };
            if nr.i32s[1] == 0 {
                return Err(sql_err(
                    b"42804",
                    format!("column \"{col_name}\" has a numeric type that has no quantile sketch"),
                    "",
                    "kll sketches numeric(p, s) columns of at most 18 digits; sift.approx_percentile answers the others exactly.",
                ));
            }
        }
        unsafe { *typid_out = typid };
        if !r_ptr.is_null() {
            let mut lr = SiftF2StorReq::default();
            lr.i32s[0] = 5;
            lr.i32s[1] = 7;
            lr.i32s[3] = att + 1;
            lr.p[0] = index;
            lr.p[1] = r_ptr.cast_mut();
            unsafe { st_op_res(7, &mut lr)? };
            unsafe { *leaf_out = lr.i32s[2] };
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_kll_damage_data(
    rel: *mut c_void,
    part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = unsafe { CStr::from_ptr(stor_rel_info(rel, ptr::null_mut()).p[1].cast()) }
        .to_string_lossy();
    let e = SiftError::CorruptIndex {
        msg: format!("index \"{rname}\": the quantile sketches of part {part_gen} are damaged"),
        detail: "REINDEX the index.".to_owned(),
    };
    unsafe { unit_to_status(Err(e), err) }
}

/* ---- `kll_sql.rs` hooks ---- */

unsafe fn kll_index_column(idx: *mut c_void, heap_att: i16) -> Result<c_int, SiftError> {
    let ri = unsafe { stor_rel_info(idx, ptr::null_mut()) };
    let indnatts = ri.i32s[3] as usize;
    let indkey = ri.p[2].cast::<i16>();
    for i in 0..indnatts {
        if unsafe { *indkey.add(i) } == heap_att {
            let mut lr = SiftF2StorReq::default();
            lr.i32s[0] = 5;
            lr.i32s[1] = 6;
            lr.i32s[3] = (i as i32) + 1;
            lr.p[0] = idx;
            unsafe { st_op_res(7, &mut lr)? };
            return Ok(lr.i32s[2]);
        }
    }
    Ok(-1)
}

unsafe fn kll_rel_close_op(rel: *mut c_void, sub: i32) {
    let mut cr = SiftF2StorReq::default();
    cr.i32s[0] = 2;
    cr.i32s[1] = sub;
    cr.p[0] = rel;
    let _ = unsafe { st_op_res(7, &mut cr) };
}

unsafe fn kll_f2_index_with_col(indexoid: u32, t: &mut CR3KllTarget) -> Result<bool, SiftError> {
    let mut or = crate::f2d_storage_ffi::stor_pg::st_req(2, 5, ptr::null_mut(), ptr::null_mut());
    or.u32s[0] = indexoid;
    unsafe { st_op_res(7, &mut or)? };
    let idx = or.p[1];
    let mut ci = crate::f2d_storage_ffi::stor_pg::st_req(5, 5, idx, ptr::null_mut());
    unsafe { st_fast(1, &mut ci) };
    let mut ok = false;
    let step = (|| -> Result<(), SiftError> {
        if ci.i32s[1] != 0 {
            let mut wi = SiftF2StorReq::default();
            wi.i32s[0] = 9;
            wi.p[0] = idx;
            unsafe { st_fast(1, &mut wi) };
            let leaf = unsafe { kll_index_column(idx, t.heap_att)? };
            t.leaf = leaf;
            ok = wi.i32s[1] != 0 && wi.i32s[2] == SIFT_FORMAT2_MAJOR && leaf >= 0;
            if ok {
                t.index = indexoid;
            }
        }
        Ok(())
    })();
    unsafe { kll_rel_close_op(idx, 6) };
    step?;
    Ok(ok)
}

pub unsafe fn sift_r3_kll_sql_out_of_range(p: f64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        unit_to_status(
            Err(sql_err(
                b"22003",
                format!("the fraction must be between 0 and 1: {p}"),
                "",
                "",
            )),
            err,
        )
    }
}

pub unsafe fn sift_r3_kll_sql_type_mismatch(
    col: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cs = unsafe { CStr::from_ptr(col) }.to_string_lossy();
    unsafe {
        unit_to_status(
            Err(sql_err(
                b"42804",
                format!("column \"{cs}\" has a type of no quantile sketch"),
                "",
                "Quantiles are of int2, int4, int8, float4, float8, numeric, date, timestamp and timestamptz columns.",
            )),
            err,
        )
    }
}

pub unsafe fn sift_r3_kll_sql_resolve_target(
    relid: u32,
    col: *const c_char,
    t_ptr: *mut CR3KllTarget,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let mut r = SiftF2StorReq::default();
        r.i32s[0] = 1;
        r.u32s[0] = relid;
        r.p[0] = col.cast_mut().cast();
        unsafe { st_op_res(7, &mut r)? };
        let t = unsafe { &mut *t_ptr };
        t.heap = r.u32s[0];
        t.typid = r.u32s[1];
        let kind = r.i32s[1];
        t.heap_att = r.i32s[2] as i16;
        if sift_f2_kll_type_ok(t.typid) {
            let mut or = SiftF2StorReq::default();
            or.i32s[0] = 2;
            or.i32s[1] = 0;
            or.u32s[0] = relid;
            unsafe { st_op_res(7, &mut or)? };
            let rel = or.p[1];
            let inner = (|| -> Result<(), SiftError> {
                if kind == RELKIND_INDEX {
                    let mut wi = SiftF2StorReq::default();
                    wi.i32s[0] = 9;
                    wi.p[0] = rel;
                    unsafe { st_fast(1, &mut wi) };
                    if wi.i32s[3] == SIFT_AM_PREAGG {
                        t.index = relid;
                    } else {
                        let _ = unsafe { kll_f2_index_with_col(relid, t)? };
                    }
                } else {
                    let mut lr = SiftF2StorReq::default();
                    lr.i32s[0] = 2;
                    lr.i32s[1] = 7;
                    lr.p[0] = rel;
                    unsafe { st_op_res(7, &mut lr)? };
                    let oids = lr.p[1].cast::<u32>();
                    let n = lr.i32s[2] as usize;
                    for i in 0..n {
                        if unsafe { kll_f2_index_with_col(*oids.add(i), t)? } {
                            break;
                        }
                    }
                    if !oids.is_null() {
                        unsafe { sift_host_free(oids.cast()) };
                    }
                }
                Ok(())
            })();
            unsafe { kll_rel_close_op(rel, 2) };
            inner?;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_kll_sql_can_sketch(
    heap: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = false };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 8;
    r.u32s[0] = heap;
    let st = unsafe { st_op(7, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[2] != 0 };
    }
    st
}

unsafe fn kll_parts_sketch(
    idx: *mut c_void,
    heap: *mut c_void,
    leaf: c_int,
    out: *mut SiftKll,
) -> Result<bool, SiftError> {
    if unsafe { sift_stage_has_pending(idx) } {
        return Ok(false);
    }
    let mut sr = crate::r3_f2_gp_ffi::du_pg::SiftF2DuReq::default();
    sr.i32s[0] = 3;
    unsafe { crate::r3_f2_gp_ffi::du_pg::du_op_res(10, &mut sr)? };
    let snap = sr.p[1];
    let mut hr = SiftF2StorReq::default();
    hr.i32s[0] = 5;
    hr.i32s[1] = 4;
    hr.p[0] = idx;
    hr.p[1] = heap;
    hr.p[2] = snap;
    unsafe { st_op_res(7, &mut hr)? };
    let heard_xmin = if hr.i32s[2] != 0 {
        unsafe { crate::f2d_storage_ffi::part_vis_ffi::sift_vis_snap_xmin(snap) }
    } else {
        0u64
    };
    let old = unsafe { sift_r3_mcxt_current() };
    let mut mem = unsafe { core::mem::zeroed::<CMemTracker>() };
    host_try(|eb| unsafe {
        sift_rs_r3_mem_init(
            &mut mem,
            c"kll sketch".as_ptr(),
            old,
            false,
            SIFT_BUDGET_WORK_MEM,
            1,
            1,
            eb,
        )
    })?;
    let read_cx = unsafe { stor_mcxt_create(old, c"sift kll read".as_ptr(), 0)? };
    unsafe { sift_r3_mcxt_switch(read_cx) };
    let run = (|| -> Result<bool, SiftError> {
        let partition_cx = unsafe { stor_mcxt_create(read_cx, c"sift kll partition".as_ptr(), 0)? };
        let part_cx = unsafe { stor_mcxt_create(read_cx, c"sift kll part".as_ptr(), 0)? };
        let mut vis = [0u8; 152];
        let mut vr = SiftF2StorReq::default();
        vr.i32s[0] = 5;
        vr.i32s[1] = 0;
        vr.p[0] = vis.as_mut_ptr().cast();
        vr.p[1] = read_cx;
        unsafe { st_op_res(7, &mut vr)? };
        struct VisFree(*mut u8);
        impl Drop for VisFree {
            fn drop(&mut self) {
                let mut fr = SiftF2StorReq::default();
                fr.i32s[0] = 8;
                fr.i32s[1] = 9;
                fr.p[0] = self.0.cast();
                unsafe { st_fast(2, &mut fr) };
            }
        }
        let _vf = VisFree(vis.as_mut_ptr());
        let mut xc = unsafe { core::mem::zeroed::<CXidCache>() };
        unsafe { sift_xid_cache_init(&mut xc, snap) };
        let mut read = unsafe { core::mem::zeroed::<CSiftStructRead>() };
        struct_read_push_inner(idx, &mut read, false)?;
        struct EndR(*mut CSiftStructRead);
        impl Drop for EndR {
            fn drop(&mut self) {
                let _ = struct_read_end_inner(unsafe { &mut *self.0 });
            }
        }
        let _er = EndR(&mut read);
        let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
        host_try(|eb| unsafe {
            crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try(idx, &mut meta, eb)
        })?;
        let ver = meta.manifest_version;
        let (entries, _) = collect_range_inner(
            idx,
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            None,
            None,
            false,
        )?;
        let mut gr = SiftF2StorReq::default();
        gr.i32s[0] = 5;
        gr.i32s[1] = 5;
        unsafe { st_op_res(7, &mut gr)? };
        let mut fnr = SiftF2StorReq::default();
        fnr.i32s[0] = 5;
        fnr.i32s[1] = 1;
        fnr.p[0] = idx;
        fnr.p[1] = vis.as_mut_ptr().cast();
        fnr.p[2] = snap;
        fnr.u64s[0] = ver;
        unsafe { st_op_res(7, &mut fnr)? };

        let mut rows_total = 0u64;
        let mut dirty_total = 0u64;
        let mut tails: Vec<crate::f2_fsm_manifest_ffi::CSiftPartTailView> =
            Vec::with_capacity(entries.len());
        for e in &entries {
            let mut tv =
                unsafe { core::mem::zeroed::<crate::f2_fsm_manifest_ffi::CSiftPartTailView>() };
            part_tail_read_inner(idx, e, &mut tv)?;
            let mut chain = 0u64;
            unsafe { sift_r3_mcxt_switch(partition_cx) };
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let f = unsafe { sift_f2_rel(idx) };
                let spec_ptr = unsafe { f.cast::<u8>().add(136) };
                let mut rb: *mut CRowBuf = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_r3_rowbuf_new_named(
                        spec_ptr.cast(),
                        c"sift f2 rowbuf".as_ptr(),
                        &mut rb,
                        eb,
                    )
                })?;
                unsafe {
                    sift_l0_slab_read(
                        idx,
                        e.part_id,
                        tv.l0_head,
                        rb.cast(),
                        spec_ptr.cast(),
                        snap,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    chain += (*rb).n as u64;
                }
            }
            if tv.pd_head != INVALID_BLOCK_NUMBER {
                let mut ndel: c_int = 0;
                let _ = unsafe {
                    sift_pend_del_read(
                        idx,
                        e.part_id,
                        tv.pd_head,
                        &mut ndel,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                chain += ndel.max(0) as u64;
            }
            rows_total += e.total_rows + chain;
            dirty_total += e.total_dead + chain;
            unsafe {
                sift_r3_mcxt_switch(read_cx);
                reset_mcxt(partition_cx);
            }
            tails.push(tv);
        }
        if !sift_kll_dirty_ok(rows_total, dirty_total, SIFT_F2_KLL_DIRTY_PPM) {
            return Ok(false);
        }
        let mut too_dirty = false;
        for (e, tv) in entries.iter().zip(tails.iter()) {
            if too_dirty {
                break;
            }
            unsafe { sift_r3_mcxt_switch(partition_cx) };
            let Some(parts) = read_parts_vec(idx, e, None, None, None, None)? else {
                unsafe {
                    sift_r3_mcxt_switch(read_cx);
                    reset_mcxt(partition_cx);
                }
                continue;
            };
            unsafe { sift_r3_mcxt_switch(part_cx) };
            for p in &parts {
                if too_dirty {
                    break;
                }
                let d = unsafe { &*(p as *const _ as *const CSiftPartDesc) };
                let mut pr = SiftF2StorReq::default();
                pr.i32s[0] = 5;
                pr.i32s[1] = 1;
                pr.p[0] = idx;
                pr.p[1] = unsafe { vis.as_mut_ptr().add(48).cast() };
                pr.p[2] = e as *const _ as *mut c_void;
                pr.p[3] = d as *const _ as *mut c_void;
                unsafe { st_op_res(6, &mut pr)? };
                unsafe { *vis.as_mut_ptr().add(48 + 97) = u8::from(tv.has_col_delta) };
                let mut seen = false;
                if !tv.has_col_delta {
                    let mut vr2 = SiftF2StorReq::default();
                    vr2.i32s[0] = 5;
                    vr2.i32s[1] = 2;
                    vr2.p[0] = heap;
                    vr2.p[1] = vis.as_mut_ptr().cast();
                    vr2.p[2] = d as *const _ as *mut c_void;
                    vr2.u64s[0] = d.tid_min;
                    vr2.u64s[1] = d.tid_max;
                    unsafe { st_op_res(7, &mut vr2)? };
                    seen = vr2.i32s[2] != 0;
                }
                if !seen && heard_xmin != 0 {
                    let settled = d.max_xid != 0 && d.max_xid < heard_xmin;
                    if settled {
                        seen = true;
                    } else if d.min_xid == d.max_xid {
                        let xid = d.max_xid as u32;
                        if !unsafe { sift_r3_uniq_xid_is_current(xid) } {
                            let mut ir = SiftF2StorReq::default();
                            ir.i32s[0] = 5;
                            ir.i32s[1] = 8;
                            ir.u32s[0] = xid;
                            ir.p[0] = snap;
                            unsafe { st_op_res(7, &mut ir)? };
                            seen = ir.i32s[2] != 0;
                        }
                    }
                }
                let mut merged_ok = false;
                if d.col_delta_blk == INVALID_BLOCK_NUMBER && seen {
                    let mut part_p: *mut c_void = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_r3_part_open_desc(
                            idx,
                            d as *const _ as *const CPartDesc,
                            e.part_id as u32,
                            &mut part_p,
                            eb,
                        )
                    })?;
                    let mut mr = SiftF2StorReq::default();
                    mr.i32s[0] = 5;
                    mr.i32s[1] = 3;
                    mr.p[0] = idx;
                    mr.p[1] = e as *const _ as *mut c_void;
                    mr.p[2] = tv as *const _ as *mut c_void;
                    mr.p[3] = part_p;
                    mr.p[4] = (&raw mut xc).cast();
                    mr.u64s[0] = ver;
                    unsafe { st_op_res(7, &mut mr)? };
                    let map = mr.p[5].cast::<u8>();
                    let mut patched = false;
                    if !map.is_null() {
                        let npatches = unsafe { *map.add(64).cast::<u32>() } as usize;
                        let pool = unsafe { *map.add(56).cast::<*const u8>() };
                        for pi in 0..npatches {
                            let attnum = unsafe { *pool.add(pi * 16 + 2).cast::<i16>() };
                            if i32::from(attnum) == leaf + 1 {
                                patched = true;
                                break;
                            }
                        }
                    }
                    let mut sec = unsafe { core::mem::zeroed::<CSiftF2KllSec>() };
                    if !patched
                        && unsafe { sift_f2_kll_load(idx, part_p, &mut sec) }
                        && unsafe { sift_f2_kll_merge_col(&sec, leaf as u16, out) }
                    {
                        merged_ok = true;
                    }
                }
                if !merged_ok {
                    dirty_total += d.nrows;
                }
                too_dirty = !sift_kll_dirty_ok(rows_total, dirty_total, SIFT_F2_KLL_DIRTY_PPM);
                unsafe { reset_mcxt(part_cx) };
            }
            unsafe {
                sift_r3_mcxt_switch(read_cx);
                reset_mcxt(partition_cx);
            }
        }
        Ok(!too_dirty)
    })();
    unsafe {
        sift_r3_mcxt_switch(old);
        sift_mem_end(&mut mem);
        stor_mcxt_delete(read_cx);
    }
    run
}

pub unsafe fn sift_r3_kll_sql_index_sketch(
    t_ptr: *const CR3KllTarget,
    sk: *mut SiftKll,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let res = (|| -> Result<bool, SiftError> {
        let t = unsafe { &*t_ptr };
        let mut hr = SiftF2StorReq::default();
        hr.i32s[0] = 2;
        hr.i32s[1] = 3;
        hr.u32s[0] = t.heap;
        unsafe { st_op_res(7, &mut hr)? };
        let heap = hr.p[1];
        let mut ir = SiftF2StorReq::default();
        ir.i32s[0] = 2;
        ir.i32s[1] = 1;
        ir.u32s[0] = t.index;
        let idx_res = unsafe { st_op_res(7, &mut ir) };
        let idx = if idx_res.is_ok() {
            ir.p[1]
        } else {
            ptr::null_mut()
        };
        let mut ok = false;
        let body = (|| -> Result<(), SiftError> {
            idx_res?;
            if !idx.is_null() {
                let ri = unsafe { stor_rel_info(idx, ptr::null_mut()) };
                let ours = ri.i32s[2] == RELKIND_INDEX && ri.u32s[4] == t.heap;
                let mut wi = SiftF2StorReq::default();
                wi.i32s[0] = 9;
                wi.p[0] = idx;
                unsafe { st_fast(1, &mut wi) };
                if ours && wi.i32s[3] == SIFT_AM_PREAGG {
                    let mut cr = SiftF2StorReq::default();
                    cr.i32s[0] = 2;
                    cr.i32s[1] = 2;
                    cr.p[0] = idx;
                    unsafe { st_op_res(7, &mut cr)? };
                    let mut pr = SiftF2StorReq::default();
                    pr.i32s[0] = 4;
                    pr.i32s[2] = i32::from(t.heap_att);
                    pr.u32s[0] = t.index;
                    pr.p[0] = heap;
                    pr.p[1] = sk.cast();
                    unsafe { st_op_res(7, &mut pr)? };
                    ok = pr.i32s[1] != 0;
                    return Ok(());
                }
                let mut ci = SiftF2StorReq::default();
                ci.i32s[0] = 5;
                ci.i32s[1] = 5;
                ci.p[0] = idx;
                unsafe { st_fast(1, &mut ci) };
                if ours && ci.i32s[1] != 0 && wi.i32s[2] == SIFT_FORMAT2_MAJOR && wi.i32s[1] != 0 {
                    let leaf = unsafe { kll_index_column(idx, t.heap_att)? };
                    if leaf >= 0 {
                        ok = unsafe { kll_parts_sketch(idx, heap, leaf, sk)? };
                    }
                }
                unsafe { kll_rel_close_op(idx, 2) };
            }
            Ok(())
        })();
        unsafe { kll_rel_close_op(heap, 4) };
        body?;
        Ok(ok)
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(ok) = v {
        unsafe { *ok_out = ok };
    }
    st
}

pub unsafe fn sift_r3_kll_sql_quote_ident(
    ident: *const c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null() };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 9;
    r.p[0] = ident.cast_mut().cast();
    let st = unsafe { st_op(7, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_kll_sql_heap_qualname(
    heap: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 10;
    r.u32s[0] = heap;
    let st = unsafe { st_op(7, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[1].cast() };
    }
    st
}

pub unsafe fn sift_r3_kll_sql_exec_exact(
    sql: *const c_char,
    scalar: bool,
    ps_datum: usize,
    out_datum: *mut usize,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *found_out = false };
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = i32::from(scalar);
    r.p[0] = sql.cast_mut().cast();
    r.u64s[0] = ps_datum as u64;
    let st = unsafe { st_op(7, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *found_out = r.i32s[2] != 0;
            if *found_out {
                *out_datum = r.u64s[1] as usize;
            }
        }
    }
    st
}
