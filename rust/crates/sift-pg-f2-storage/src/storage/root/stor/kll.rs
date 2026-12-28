use crate::abi::SIFT_BUDGET_WORK_MEM;
use crate::abi::consts::SIFT_F2_KLL_DIRTY_PPM;
use crate::c::sift_host_free;
use crate::f2::consts::{RELKIND_INDEX, SIFT_AM_PREAGG, SIFT_FORMAT2_MAJOR};
use crate::f2::manifest::mf::rt_parts::read_parts_vec;
use crate::f2::manifest::mf::rt_read::{
    StructReadGuard, open_walk_from_read, sift_manifest_walk_close, walk_entries_inner,
};
use crate::f2::manifest::mf::rt_tail::part_tail_read_captured_inner;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::build::du::{UniqueIndex, res_to_status, reset_mcxt, unit_to_status};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::l0::del::pend::stamp::sift_pend_del_read;
use crate::f2::storage::l0::ops::slab::sift_l0_slab_read;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named;
use crate::f2::storage::l0::uniq::sift_r3_uniq_xid_is_current;
use crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc;
use crate::f2::storage::part::vis::sift_vis_part_inserts_settled;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::f2::storage::root::stor::{
    ColumnProjection, StorageAccess, StorageMetadata, StoreLayout, sql_err, stor_mcxt_create,
    stor_mcxt_delete, stor_rel_att, stor_rel_info,
};
use crate::host::{
    CR3KllTarget, CSiftF2KllSec, CXidCache, sift_f2_kll_load, sift_f2_kll_merge_col,
    sift_f2_kll_type_ok, sift_mem_end, sift_mem_used, sift_rs_approx_quantile,
    sift_rs_col_sketch_validate, sift_rs_r3_mem_init, sift_xid_cache_init,
};
use crate::kll::SiftKll;
use crate::kll::SiftKllSpecCol as CSiftKllSpecCol;
use crate::kll::sift_kll_dirty_ok;
use crate::kll_wire::{sift_kll_spec_col_is, sift_kll_spec_parse};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_OID, NUMERICOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
/* ---- SQL entrypoint replacing `approx_quantile` ---- */
pub unsafe extern "C" fn sift_rs_approx_quantile_sql(
    fcinfo: *mut sift_abi::HostCallInfo,
    scalar: bool,
) -> usize {
    let fn_name = if scalar {
        "sift.approx_percentile"
    } else {
        "sift.approx_quantiles"
    };
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |ret, eb| {
            let res = (|| -> Result<usize, SiftError> {
                let mut fr = StorageAccess {
                    kind: 10,
                    ..Default::default()
                };
                fr.count = i32::from(scalar);
                fr.relation = fcinfo.cast();
                fr.access_result()?;
                let nmask = fr.result_code;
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
                let relid = fr.oid;
                let col_cstr = fr.context.cast::<c_char>();
                let where_cstr = fr.result.cast::<c_char>();
                let ps_datum = fr.value as usize;
                let ps_vec: Vec<f64> = if scalar {
                    vec![fr.rows_estimate]
                } else {
                    let mut ar = StorageAccess {
                        value: fr.value,
                        ..StorageAccess::new(10, 1, fcinfo.cast())
                    };
                    ar.access_result()?;
                    if ar.result_code != 0 {
                        return Err(sql_err(
                            b"22004",
                            format!("{fn_name}: ps must be a one-dimensional array without NULL"),
                            "",
                            "",
                        ));
                    }
                    let n = ar.count.max(0) as usize;
                    let elems = ar.context.cast::<u64>();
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
                sift_rs_approx_quantile(sift_pg_col::f2::kll_sql::SiftRsApproxQuantileArgs {
                    relid,
                    col: col_cstr,
                    ps: ps_vec.as_ptr(),
                    np,
                    where_sql: where_cstr,
                    scalar,
                    ps_datum,
                    out_vals: out_vals.as_mut_ptr(),
                    exact_out: &mut exact,
                    mode_out: &mut mode,
                })?;
                if mode == 0 {
                    let mut nr = StorageAccess::new(10, 3, fcinfo.cast());
                    nr.access_result()?;
                    return Ok(0);
                }
                if mode == 2 {
                    return Ok(exact);
                }
                if scalar {
                    return Ok(out_vals[0].to_bits() as usize);
                }
                let mut cr = StorageAccess {
                    result_code: np as i32,
                    context: (out_vals.as_ptr().cast_mut()).cast(),
                    ..StorageAccess::new(10, 2, fcinfo.cast())
                };
                cr.access_result()?;
                Ok(cr.value as usize)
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
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut n: u32 = 0;
            let perr = { sift_kll_spec_parse(sketches, cols, 2 * 64, &mut n) };
            if !perr.is_null() {
                let s = CStr::from_ptr(sketches).to_string_lossy();
                let msg = CStr::from_ptr(perr).to_string_lossy();
                return Err(SiftError::invalid(format!(
                    "invalid sketches option \"{s}\": {msg}"
                )));
            }
            let mut flags = [false; 128];
            let mut ks = [0u16; 128];
            for (i, c) in { sift_pg_base::guard::opt_slice(cols, n as usize) }
                .iter()
                .enumerate()
            {
                flags[i] = c.kll;
                ks[i] = c.k;
            }
            { sift_rs_col_sketch_validate(n, flags.as_ptr(), ks.as_ptr()) }?;
            {
                *n_out = n
            };
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_kll_resolve_index_col(
    index: *mut HostRel,
    r_ptr: *const c_void,
    c: *const CSiftKllSpecCol,
    typid_out: *mut u32,
    leaf_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *typid_out = INVALID_OID;
            *leaf_out = -1;
        }
        let res = (|| -> Result<(), SiftError> {
            let natts = { stor_rel_att(index, -1).mode };
            let mut att: i32 = -1;
            for i in 0..natts {
                let ai = { stor_rel_att(index, i) };
                if ai.detail != 0 {
                    continue;
                }
                if r_ptr.is_null() && ai.width == 0 {
                    continue;
                }
                if sift_kll_spec_col_is(c, ai.name.cast()) {
                    att = i;
                    break;
                }
            }
            let col_name = {
                let cs = &*c;
                String::from_utf8_lossy(core::slice::from_raw_parts(
                    cs.name.cast::<u8>(),
                    cs.len as usize,
                ))
                .into_owned()
            };
            if att < 0 {
                let rname = { CStr::from_ptr(stor_rel_info(index, ptr::null_mut()).name.cast()) }
                    .to_string_lossy();
                return Err(sql_err(
                    b"42703",
                    format!(
                        "sketches names column \"{col_name}\", which \"{rname}\" does not have"
                    ),
                    "",
                    "",
                ));
            }
            let ai = { stor_rel_att(index, att) };
            let typid = ai.oid;
            if !sift_f2_kll_type_ok(typid) {
                return Err(sql_err(
                    b"42804",
                    format!("column \"{col_name}\" has a type of no quantile sketch"),
                    "",
                    "kll sketches int2, int4, int8, float4, float8, numeric, date, timestamp and timestamptz columns.",
                ));
            }
            if typid == NUMERICOID {
                let mut nr = ColumnProjection::new(0, 0, ai.descriptor.cast());
                {
                    nr.project_result()?
                };
                if nr.mode == 0 {
                    return Err(sql_err(
                        b"42804",
                        format!(
                            "column \"{col_name}\" has a numeric type that has no quantile sketch"
                        ),
                        "",
                        "kll sketches numeric(p, s) columns of at most 18 digits; sift.approx_percentile answers the others exactly.",
                    ));
                }
            }
            {
                *typid_out = typid
            };
            if !r_ptr.is_null() {
                let mut lr = ColumnProjection {
                    kind: 5,
                    mode: 7,
                    ..Default::default()
                };
                lr.count = att + 1;
                lr.relation = index.cast();
                lr.index = r_ptr.cast_mut().cast();
                {
                    lr.project_result()?
                };
                {
                    *leaf_out = lr.result_code
                };
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_kll_damage_data(
    rel: *mut HostRel,
    part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rname = unsafe { CStr::from_ptr(stor_rel_info(rel, ptr::null_mut()).name.cast()) }
        .to_string_lossy();
    let e = SiftError::corrupt_index(format!(
        "index \"{rname}\": the quantile sketches of part {part_gen} are damaged"
    ))
    .with_detail("REINDEX the index.");
    unsafe { unit_to_status(Err(e), err) }
}
/* ---- `kll_sql.rs` hooks ---- */
unsafe fn kll_index_column(idx: *mut HostRel, heap_att: i16) -> Result<c_int, SiftError> {
    unsafe {
        let ri = { stor_rel_info(idx, ptr::null_mut()) };
        let indnatts = ri.count as usize;
        let indkey = ri.descriptor.cast::<i16>();
        for i in 0..indnatts {
            if { *indkey.add(i) } == heap_att {
                let mut lr = ColumnProjection {
                    kind: 5,
                    mode: 6,
                    ..Default::default()
                };
                lr.count = (i as i32) + 1;
                lr.relation = idx.cast();
                {
                    lr.project_result()?
                };
                return Ok(lr.result_code);
            }
        }
        Ok(-1)
    }
}
unsafe fn kll_rel_close_op(rel: *mut HostRel, sub: i32) {
    let mut cr = ColumnProjection::new(2, sub, rel.cast());
    let _ = unsafe { cr.project_result() };
}
fn kll_f2_index_with_col(indexoid: u32, t: &mut CR3KllTarget) -> Result<bool, SiftError> {
    unsafe {
        let mut or = ColumnProjection {
            kind: 2,
            mode: 5,
            ..Default::default()
        };
        or.oid = indexoid;
        {
            or.project_result()?
        };
        let idx = or.index;
        let mut ci = StorageMetadata::new(5, 5, idx);
        {
            ci.inspect()
        };
        let mut ok = false;
        let step = (|| -> Result<(), SiftError> {
            if ci.mode != 0 {
                let mut wi = StorageMetadata::new(9, 0, idx.cast());
                {
                    wi.inspect()
                };
                let leaf = { kll_index_column(idx.cast(), t.heap_att)? };
                t.leaf = leaf;
                ok = wi.mode != 0 && wi.result_code == SIFT_FORMAT2_MAJOR && leaf >= 0;
                if ok {
                    t.index = indexoid;
                }
            }
            Ok(())
        })();
        {
            kll_rel_close_op(idx.cast(), 6)
        };
        step?;
        Ok(ok)
    }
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
    unsafe {
        let cs = CStr::from_ptr(col).to_string_lossy();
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
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut r = ColumnProjection {
                oid: relid,
                ..ColumnProjection::new(1, 0, col.cast_mut().cast())
            };
            {
                r.project_result()?
            };
            let t = { &mut *t_ptr };
            t.heap = r.oid;
            t.typid = r.block;
            let kind = r.mode;
            t.heap_att = r.result_code as i16;
            if sift_f2_kll_type_ok(t.typid) {
                let mut or = ColumnProjection {
                    kind: 2,
                    oid: relid,
                    ..Default::default()
                };
                {
                    or.project_result()?
                };
                let rel = or.index;
                let inner = (|| -> Result<(), SiftError> {
                    if kind == RELKIND_INDEX {
                        let mut wi = StorageMetadata::new(9, 0, rel.cast());
                        {
                            wi.inspect()
                        };
                        if wi.count == SIFT_AM_PREAGG {
                            t.index = relid;
                        } else {
                            let _ = { kll_f2_index_with_col(relid, t)? };
                        }
                    } else {
                        let mut lr = ColumnProjection::new(2, 7, rel.cast());
                        {
                            lr.project_result()?
                        };
                        let oids = lr.index.cast::<u32>();
                        let n = lr.result_code as usize;
                        for i in 0..n {
                            if kll_f2_index_with_col(*oids.add(i), t)? {
                                break;
                            }
                        }
                        if !oids.is_null() {
                            {
                                sift_host_free(oids)
                            };
                        }
                    }
                    Ok(())
                })();
                {
                    kll_rel_close_op(rel.cast(), 2)
                };
                inner?;
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_kll_sql_can_sketch(
    heap: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *out = false
        };
        let mut r = ColumnProjection {
            kind: 2,
            mode: 8,
            oid: heap,
            ..Default::default()
        };
        let st = { r.project(err) };
        if st == SiftStatus::Ok {
            {
                *out = r.result_code != 0
            };
        }
        st
    }
}
unsafe fn kll_parts_sketch(
    idx: *mut HostRel,
    heap: *mut HostRel,
    leaf: c_int,
    out: *mut SiftKll,
) -> Result<bool, SiftError> {
    if unsafe { sift_stage_has_pending(idx) } {
        return Ok(false);
    }
    let mut sr = UniqueIndex::default();
    sr.kind = 3;
    unsafe { sr.probe_result()? };
    let snap = sr.heap;
    let mut hr = ColumnProjection {
        index: heap.cast(),
        predicate: snap.cast(),
        ..ColumnProjection::new(5, 4, idx.cast())
    };
    unsafe { hr.project_result()? };
    let heard_xmin = if hr.result_code != 0 {
        unsafe { crate::f2::storage::part::vis::sift_vis_snap_xmin(snap.cast()) }
    } else {
        0u64
    };
    let old = unsafe { sift_r3_mcxt_current() };
    let mut mem = sift_pg_base::guard::host_out(
        unsafe { core::mem::zeroed::<CMemTracker>() },
        |output, eb| unsafe {
            sift_rs_r3_mem_init(
                output,
                c"kll sketch".as_ptr(),
                old,
                false,
                SIFT_BUDGET_WORK_MEM,
                1,
                1,
                eb,
            )
        },
    )?;
    let read_cx = unsafe { stor_mcxt_create(old, c"sift kll read".as_ptr(), 0)? };
    unsafe { sift_r3_mcxt_switch(read_cx) };
    let run = (|| -> Result<bool, SiftError> {
        let partition_cx = unsafe { stor_mcxt_create(read_cx, c"sift kll partition".as_ptr(), 0)? };
        let part_cx = unsafe { stor_mcxt_create(read_cx, c"sift kll part".as_ptr(), 0)? };
        let mut vis = [0u8; 152];
        let mut vr = ColumnProjection {
            index: read_cx.cast(),
            ..ColumnProjection::new(5, 0, (vis.as_mut_ptr()).cast())
        };
        unsafe { vr.project_result()? };
        struct VisFree(*mut u8);
        impl Drop for VisFree {
            fn drop(&mut self) {
                let mut fr = StoreLayout {
                    kind: 8,
                    mode: 9,
                    store: self.0.cast(),
                    ..Default::default()
                };
                unsafe { fr.inspect() };
            }
        }
        let _vf = VisFree(vis.as_mut_ptr());
        let mut xc = unsafe { core::mem::zeroed::<CXidCache>() };
        unsafe { sift_xid_cache_init(&mut xc, snap.cast()) };
        let read = StructReadGuard::begin(idx)?;
        let mut walk = open_walk_from_read(idx, read.as_ref())?;
        let ver = walk.version;
        let mut gr = ColumnProjection {
            kind: 5,
            mode: 5,
            ..Default::default()
        };
        unsafe { gr.project_result()? };
        let mut fnr = ColumnProjection {
            index: (vis.as_mut_ptr()).cast(),
            predicate: snap.cast(),
            value: ver,
            ..ColumnProjection::new(5, 1, idx.cast())
        };
        unsafe { fnr.project_result()? };
        let mut rows_total = 0u64;
        let mut dirty_total = 0u64;
        let mut partitions = Vec::new();
        let result = walk_entries_inner(&walk, |e| {
            let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(false);
            part_tail_read_captured_inner(idx, e, ver, &mut tv)?;
            let mut chain = 0u64;
            unsafe { sift_r3_mcxt_switch(partition_cx) };
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let f = unsafe { sift_f2_rel(idx) };
                let spec_ptr = unsafe { f.cast::<u8>().add(136) };
                let rb = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                    sift_r3_rowbuf_new_named(
                        spec_ptr.cast(),
                        c"sift f2 rowbuf".as_ptr(),
                        output,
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
                        snap.cast(),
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
                sift_mem_used(&raw mut mem);
                sift_r3_mcxt_switch(read_cx);
                reset_mcxt(partition_cx);
            }
            partitions.push((*e, tv));
            Ok(false)
        });
        unsafe { sift_manifest_walk_close(&mut walk) };
        result?;
        if !sift_kll_dirty_ok(rows_total, dirty_total, SIFT_F2_KLL_DIRTY_PPM) {
            return Ok(false);
        }
        let mut too_dirty = false;
        for (e, tv) in &partitions {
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
                let mut pr = ColumnProjection {
                    kind: 5,
                    mode: 1,
                    relation: idx.cast(),
                    index: (unsafe { vis.as_mut_ptr().add(48) }).cast(),
                    predicate: (e as *const _ as *mut u8).cast(),
                    context: (d as *const _ as *mut u8).cast(),
                    ..Default::default()
                };
                unsafe { pr.buffer_result()? };
                unsafe { *vis.as_mut_ptr().add(48 + 97) = u8::from(tv.has_col_delta) };
                let mut seen = false;
                if !tv.has_col_delta {
                    let mut vr2 = ColumnProjection {
                        index: (vis.as_mut_ptr()).cast(),
                        predicate: (d as *const _ as *mut u8).cast(),
                        value: d.tid_min,
                        size: d.tid_max,
                        ..ColumnProjection::new(5, 2, heap.cast())
                    };
                    unsafe { vr2.project_result()? };
                    seen = vr2.result_code != 0;
                }
                if !seen && heard_xmin != 0 {
                    if unsafe {
                        sift_vis_part_inserts_settled(core::ptr::from_ref(d).cast(), heard_xmin)
                    } {
                        seen = true;
                    } else if d.min_xid == d.max_xid {
                        let xid = d.max_xid as u32;
                        if !unsafe { sift_r3_uniq_xid_is_current(xid) } {
                            let mut ir = ColumnProjection {
                                oid: xid,
                                ..ColumnProjection::new(5, 8, snap.cast())
                            };
                            unsafe { ir.project_result()? };
                            seen = ir.result_code != 0;
                        }
                    }
                }
                let mut merged_ok = false;
                if d.col_delta_blk == INVALID_BLOCK_NUMBER && seen {
                    let part_p =
                        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
                            sift_r3_part_open_desc(
                                idx,
                                d as *const _ as *const CPartDesc,
                                e.part_id as u32,
                                output,
                                eb,
                            )
                        })?;
                    let mut mr = ColumnProjection {
                        index: (e as *const _ as *mut u8).cast(),
                        predicate: (tv as *const _ as *mut u8).cast(),
                        context: part_p.cast(),
                        values: (&raw mut xc).cast(),
                        value: ver,
                        ..ColumnProjection::new(5, 3, idx.cast())
                    };
                    unsafe { mr.project_result()? };
                    let map = mr.columns.cast::<u8>();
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
                        && unsafe { sift_f2_kll_load(idx, part_p.cast(), &mut sec) }
                        && unsafe { sift_f2_kll_merge_col(&sec, leaf as u16, out) }
                    {
                        merged_ok = true;
                    }
                }
                if !merged_ok {
                    dirty_total += d.nrows;
                }
                too_dirty = !sift_kll_dirty_ok(rows_total, dirty_total, SIFT_F2_KLL_DIRTY_PPM);
                unsafe {
                    sift_mem_used(&raw mut mem);
                    reset_mcxt(part_cx);
                }
            }
            unsafe {
                sift_mem_used(&raw mut mem);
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
    unsafe {
        {
            *ok_out = false
        };
        let res = (|| -> Result<bool, SiftError> {
            let t = { &*t_ptr };
            let mut hr = ColumnProjection {
                kind: 2,
                mode: 3,
                oid: t.heap,
                ..Default::default()
            };
            {
                hr.project_result()?
            };
            let heap = hr.index;
            let mut ir = ColumnProjection {
                kind: 2,
                mode: 1,
                oid: t.index,
                ..Default::default()
            };
            let idx_res = { ir.project_result() };
            let idx = if idx_res.is_ok() {
                ir.index
            } else {
                ptr::null_mut()
            };
            let mut ok = false;
            let body = (|| -> Result<(), SiftError> {
                idx_res?;
                if !idx.is_null() {
                    let ri = { stor_rel_info(idx.cast(), ptr::null_mut()) };
                    let ours = ri.result_code == RELKIND_INDEX && ri.flags == t.heap;
                    let mut wi = StorageMetadata::new(9, 0, idx.cast());
                    {
                        wi.inspect()
                    };
                    if ours && wi.count == SIFT_AM_PREAGG {
                        let mut cr = ColumnProjection::new(2, 2, idx.cast());
                        {
                            cr.project_result()?
                        };
                        let mut pr = ColumnProjection {
                            kind: 4,
                            ..Default::default()
                        };
                        pr.result_code = i32::from(t.heap_att);
                        pr.oid = t.index;
                        pr.relation = heap;
                        pr.index = sk.cast();
                        {
                            pr.project_result()?
                        };
                        ok = pr.mode != 0;
                        return Ok(());
                    }
                    let mut ci = StorageMetadata::new(5, 5, idx.cast());
                    {
                        ci.inspect()
                    };
                    if ours && ci.mode != 0 && wi.result_code == SIFT_FORMAT2_MAJOR && wi.mode != 0
                    {
                        let leaf = { kll_index_column(idx.cast(), t.heap_att)? };
                        if leaf >= 0 {
                            ok = kll_parts_sketch(idx.cast(), heap.cast(), leaf, sk)?;
                        }
                    }
                    {
                        kll_rel_close_op(idx.cast(), 2)
                    };
                }
                Ok(())
            })();
            {
                kll_rel_close_op(heap.cast(), 4)
            };
            body?;
            Ok(ok)
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some(ok) = v {
            {
                *ok_out = ok
            };
        }
        st
    }
}
pub unsafe fn sift_r3_kll_sql_quote_ident(
    ident: *const c_char,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *out = ptr::null()
        };
        let mut r = ColumnProjection::new(2, 9, ident.cast_mut().cast());
        let st = { r.project(err) };
        if st == SiftStatus::Ok {
            {
                *out = r.index.cast()
            };
        }
        st
    }
}
pub unsafe fn sift_r3_kll_sql_heap_qualname(
    heap: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *out = ptr::null_mut()
        };
        let mut r = ColumnProjection {
            kind: 2,
            mode: 10,
            oid: heap,
            ..Default::default()
        };
        let st = { r.project(err) };
        if st == SiftStatus::Ok {
            {
                *out = r.index.cast()
            };
        }
        st
    }
}
pub unsafe fn sift_r3_kll_sql_exec_exact(
    sql: *const c_char,
    scalar: bool,
    ps_datum: usize,
    out_datum: *mut usize,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            *found_out = false
        };
        let mut r = ColumnProjection {
            value: ps_datum as u64,
            ..ColumnProjection::new(3, i32::from(scalar), sql.cast_mut().cast())
        };
        let st = { r.project(err) };
        if st == SiftStatus::Ok {
            {
                *found_out = r.result_code != 0;
                if *found_out {
                    *out_datum = r.size as usize;
                }
            }
        }
        st
    }
}
