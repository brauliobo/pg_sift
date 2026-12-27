//! Rust implementation of Sift Join Filter (SIP) planner path generation
//! migrated from `src/host_pg/agg_exec_inset_sip.c`.

use crate::abi::consts::NO_LOCK;
use crate::plan::host::client::bitmap;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_cost::model::SIFT_TABLE_VET_OPS;

use sift_abi::agg::{SVEC_DATUM, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::{FIRST_NORMAL_OID, JSONBOID, TEXTOID, UUIDOID, VARCHAROID};
use sift_host::SiftError;

use crate::hooks::pg_op;
use crate::hooks::{sift_rs_sip_kept_share, sift_rs_sip_par_div, sift_rs_sip_same_domain};
use crate::ile_pg_entry;
use sift_pg_agg_abi::core_misc::sift_enable_agg;
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;

use super::pg_leaf::{
    MutAction, TAG_OPEXPR, TAG_PLACEHOLDER_VAR, copy_object, get_base_type, ile_op, ile_op_bool,
    ile_op_f64, ile_op_ptr, ile_op_raw, list_append, list_append_int, list_len, list_nth,
    list_nth_oid, node_tag, nodes_equal, pg_alloc_in, pg_globals, ptr_u64, tree_mutate, u64_ptr,
};

use super::util::rel_par_ok_impl;
use crate::abi::consts::{
    BMS_SINGLETON, JOIN_LEFT, JOIN_SEMI, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION,
    SIFT_SIP_PRIV_DIM_QUALS, SIFT_SIP_PRIV_FACT_QUALS,
};

const SIFT_AGG_SIP_DIM_ROWS: f64 = (1u32 << 20) as f64;
const SIFT_AGG_SIP_DIM_KEEP: f64 = 0.5;
const SIFT_HEAP_VISIT_OPS: f64 = 7.0;
const SIFT_INDEX_DESCENT_OPS: f64 = 27.0;
use crate::abi::consts::BMS_MULTIPLE;
use crate::abi::consts::JOIN_FULL;

/* ---- SIP planner path generation ---- */

struct SipJoin {
    fact_key: *mut c_void,
    dim_key: *mut c_void,
    dim: *mut c_void,
    kept: f64,
}

fn sip_scan_expr(n: *mut c_void) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(n, false, 0, |cur| {
        if node_tag(cur)? == TAG_PLACEHOLDER_VAR {
            let inner = ile_op_ptr(31, &[ptr_u64(cur)])?;
            return Ok(MutAction::Replace(sip_scan_expr(inner)?));
        }
        Ok(MutAction::Recurse)
    })
}

fn sip_to_fact(n: *mut c_void, j: &SipJoin) -> Result<*mut c_void, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(n, false, 0, |cur| {
        if nodes_equal(cur, j.dim_key)? {
            return Ok(MutAction::Replace(copy_object(j.fact_key)?));
        }
        Ok(MutAction::Recurse)
    })
}

fn sip_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    srcs: *mut c_void,
    src_idx: i32,
    j: &SipJoin,
) -> Result<bool, SiftError> {
    let sw = ile_op_raw(216, &[ptr_u64(srcs), src_idx as u64])?;
    let reloid = sw[0] as u32;
    let heapoid = sw[1] as u32;
    let is_table = (sw[2] & 1) != 0;
    let ix = u64_ptr::<c_void>(sw[3]);
    let src_in_ptr = u64_ptr::<SiftAggInputC>(sw[4]);
    let lead_att = sw[5] as i64 as i16;
    // SAFETY: `src_in_ptr` points to valid `SiftAggRelSource.input`.
    let mut inp = unsafe { *src_in_ptr };
    let slot = sip_add_key_col_impl(&mut inp, j.fact_key)?;
    if slot < 0 {
        return Ok(false);
    }
    let col = inp.col[slot as usize];
    let ct = col.r#type as u32;
    if !(ct == SVEC_I32
        || ct == SVEC_I64
        || ct == SVEC_STRVIEW
        || (ct == SVEC_DATUM && col.typid == UUIDOID))
    {
        return Ok(false);
    }
    let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
    let rel_relid = rw[0] as u32;
    let rel_pages = rw[1] as u32;
    let rel_spc = rw[2] as u32;
    let rel_par = (rw[3] & 2) != 0;
    let rel_tuples = f64::from_bits(rw[4]);
    let rel_rows = f64::from_bits(rw[5]);
    let br = u64_ptr::<c_void>(rw[6]);
    let rows = ile_op_f64(213, &[0, (rel_rows * j.kept).to_bits()])?;

    let mut sys: *mut c_void = ptr::null_mut();
    for i in 0..list_len(br)? {
        let cl = ile_op_raw(19, &[ptr_u64(list_nth(br, i)?)])?[0];
        sys = ile_op_ptr(24, &[cl, u64::from(rel_relid), ptr_u64(sys)])?;
    }
    let rtw = ile_op_raw(205, &[ptr_u64(rel)])?;
    let rt_exprs = u64_ptr::<c_void>(rtw[1]);
    let rt_ptr = u64_ptr::<c_void>(rtw[2]);
    sys = ile_op_ptr(24, &[ptr_u64(rt_exprs), u64::from(rel_relid), ptr_u64(sys)])?;
    let first = bitmap(sys).next(-1);
    let fl_low = ile_op_raw(28, &[])?[0] as i64 as i32;
    if first >= 0 && first < -fl_low {
        return Ok(false);
    }

    let heap = ile_op_ptr(411, &[0, u64::from(heapoid), (NO_LOCK as u64)])?;
    let hnatts = (ile_op_raw(411, &[4, ptr_u64(heap)])?[1] as i32).max(1) as usize;
    let mut atts = vec![0i16; hnatts];
    let mut cslots = vec![0i32; hnatts];
    let mut cin = unsafe { *src_in_ptr };
    let actual_br = ile_op_ptr(27, &[ptr_u64(br)])?;
    let mut read_l = list_append(ptr::null_mut(), rt_exprs)?;
    read_l = list_append(read_l, actual_br)?;
    let nc = sip_read_attrs_impl(heap.cast(), read_l, rel_relid, atts.as_mut_ptr())?;
    ile_op(411, &[1, ptr_u64(heap), (NO_LOCK as u64)])?;
    let mut cover = sip_covered_impl(
        &mut cin,
        rel_relid,
        heapoid,
        atts.as_ptr(),
        nc,
        cslots.as_mut_ptr(),
    )?;

    let fk_att = ((pg_op(10, ptr_u64(j.fact_key), 0, 0)? >> 16) & 0xffff) as i16;
    let src_elem_ptr = ile_op_ptr(32, &[ptr_u64(srcs), src_idx as u64])?;
    let price = |mode: u64| -> Result<(f64, f64), SiftError> {
        let pw = ile_op_raw(
            214,
            &[
                mode,
                ptr_u64(root),
                ptr_u64(rel),
                ptr_u64(src_elem_ptr),
                i64::from(fk_att) as u64,
            ],
        )?;
        Ok((f64::from_bits(pw[0]), f64::from_bits(pw[1])))
    };
    let (cover_open, mut cover_scan) = if cover { price(0)? } else { (0.0, 0.0) };
    let (mut open, mut scan) = if !cover || is_table {
        price(1)?
    } else {
        (0.0, 0.0)
    };
    let g = pg_globals()?;
    if !is_table && lead_att != fk_att {
        let ix_pages = ile_op_raw(203, &[ptr_u64(ix)])?[2] as u32;
        let prune = if br.is_null() {
            1.0
        } else {
            ile_op_f64(
                213,
                &[1, ptr_u64(root), ptr_u64(rel), ptr_u64(ix), ptr_u64(br)],
            )?
        };
        let cs = ile_op_f64(213, &[2, u64::from(ix_pages)])?;
        let floor = (if cover { cover_open } else { open }).max(
            prune
                * (cs * f64::from(ix_pages).max(1.0) * g.seq_page_cost
                    + SIFT_TABLE_VET_OPS * g.cpu_operator_cost * rel_tuples.max(1.0)),
        );
        if cover {
            cover_scan = cover_scan.max(floor);
        } else {
            scan = scan.max(floor);
        }
    }
    if !cover || is_table {
        if is_table {
            scan += ile_op_f64(213, &[3, 1])? * rows;
        } else {
            let spc_r = ile_op_f64(213, &[5, u64::from(rel_spc)])?;
            let cs_rel = ile_op_f64(213, &[2, u64::from(rel_pages)])?;
            let mut nto = 0i32;
            let mut io = 0.0f64;
            if !cover && !rt_ptr.is_null() && heapoid != 0 {
                let vars = ile_op_ptr(25, &[ptr_u64(rt_exprs)])?;
                for i in 0..list_len(vars)? {
                    let v = list_nth(vars, i)?;
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                    let vno = (vv & 0xffff) as u32;
                    let vatt = ((vv >> 16) & 0xffff) as i16;
                    if vno == rel_relid && vatt > 0 {
                        let vt = pg_op(10, ptr_u64(v), 0, 1)? as u32;
                        let w = ile_op(106, &[u64::from(heapoid), i64::from(vatt) as u64])? as i64
                            as i32;
                        let typlen = pg_op(25, u64::from(vt), 0, 5)? as i64 as i32;
                        if vt == JSONBOID || (typlen == -1 && w > 128) {
                            nto += 1;
                            if w > 200 {
                                io += cs_rel * spc_r * 0.25;
                            }
                        }
                    }
                }
            }
            let fetch_c = ile_op_f64(213, &[3, 0])?;
            scan += rows * (fetch_c + SIFT_HEAP_VISIT_OPS * g.cpu_operator_cost)
                + cs_rel * rows.min(f64::from(rel_pages).max(1.0)) * spc_r
                + if nto != 0 {
                    rows * (f64::from(nto) * SIFT_INDEX_DESCENT_OPS * g.cpu_operator_cost + io)
                } else {
                    0.0
                };
        }
    }
    if cover && (!is_table || cover_scan < scan) {
        open = cover_open;
        scan = cover_scan;
    } else {
        cover = false;
    }

    let dw = ile_op_raw(204, &[ptr_u64(j.dim)])?;
    let dim_rti = dw[0] as u32;
    let dim_par = (dw[3] & 2) != 0;
    let dim_rows = f64::from_bits(dw[5]);
    let dim_br = u64_ptr::<c_void>(dw[6]);
    let dim_rte = ile_op_ptr(207, &[ptr_u64(root), u64::from(dim_rti)])?;
    let dim_relid = pg_op(22, ptr_u64(dim_rte), 0, 2)? as u32;
    let dk_att = ((pg_op(10, ptr_u64(j.dim_key), 0, 0)? >> 16) & 0xffff) as i16;
    let mut ints: *mut c_void = ptr::null_mut();
    for v in [
        reloid as i32,
        rel_relid as i32,
        dim_relid as i32,
        dim_rti as i32,
        i32::from(fk_att),
        i32::from(dk_att),
        dim_rows.min(f64::from(i32::MAX)) as i32,
        i32::from(is_table),
        i32::from(cover),
    ] {
        ints = list_append_int(ints, v)?;
    }

    let mut pushed: *mut c_void = ptr::null_mut();
    let mut pr_buf = [0u64; 5202];
    for i in 0..list_len(br)? {
        let ri = list_nth(br, i)?;
        let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
        if (riw[6] & 1) != 0 {
            continue;
        }
        let mut pin = unsafe { *src_in_ptr };
        let one = list_append(ptr::null_mut(), u64_ptr(riw[0]))?;
        if ile_op_bool(
            410,
            &[
                4,
                ile_op(33, &[])?,
                ptr_u64(one),
                u64::from(rel_relid),
                0,
                ptr_u64(&mut pin),
                ptr_u64(pr_buf.as_mut_ptr()),
            ],
        )? {
            pushed = list_append(pushed, u64_ptr(riw[0]))?;
        }
    }
    let mut dcl: *mut c_void = ptr::null_mut();
    for i in 0..list_len(dim_br)? {
        let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(list_nth(dim_br, i)?)])?[0]);
        dcl = list_append(dcl, sip_scan_expr(cl)?)?;
    }
    let dim_cost = ile_op_f64(213, &[4, ptr_u64(j.dim)])?;
    let total = scan + dim_cost + g.cpu_operator_cost * rel_rows;
    let mut priv_l = list_append(ptr::null_mut(), ints)?;
    priv_l = list_append(priv_l, pushed)?;
    priv_l = list_append(priv_l, dcl)?;
    ile_op(
        217,
        &[
            0,
            ptr_u64(rel),
            (open + dim_cost).to_bits(),
            total.to_bits(),
            rows.to_bits(),
            ptr_u64(priv_l),
        ],
    )?;
    let rootw = ile_op_raw(206, &[ptr_u64(root)])?;
    if rel_par
        && dim_par
        && rootw[3] != 0
        && g.max_parallel_workers_per_gather > 0
        && rel_par_ok_impl(reloid, is_table)?
    {
        let nw = ile_op(218, &[ptr_u64(rel), u64::from(rel_pages)])? as i64 as c_int;
        if nw > 0 {
            let div = sift_rs_sip_par_div(nw, g.parallel_leader_participation);
            let par_tot = open + dim_cost + (total - dim_cost - open) / div;
            ile_op(
                217,
                &[
                    1,
                    ptr_u64(rel),
                    (open + dim_cost).to_bits(),
                    par_tot.to_bits(),
                    (rows / div).to_bits(),
                    ptr_u64(priv_l),
                    nw as u64,
                ],
            )?;
        }
    }
    Ok(true)
}

fn sip_try_join(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    l: *const c_void,
    r: *const c_void,
    collid: u32,
    pushed: bool,
) -> Result<bool, SiftError> {
    let lv = ile_op_ptr(16, &[ptr_u64(l)])?;
    let rv = ile_op_ptr(16, &[ptr_u64(r)])?;
    if lv.is_null() || rv.is_null() {
        return Ok(false);
    }
    let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
    let rel_relid = rw[0] as u32;
    let lvv = pg_op(10, ptr_u64(lv), 0, 0)?;
    let rvv = pg_op(10, ptr_u64(rv), 0, 0)?;
    let l_no = (lvv & 0xffff) as u32;
    let r_no = (rvv & 0xffff) as u32;
    let l_up = ((lvv >> 32) & 0xffff) as u32;
    let r_up = ((rvv >> 32) & 0xffff) as u32;
    let l_nul_empty = (lvv >> 48) != 0;
    let r_nul_empty = (rvv >> 48) != 0;
    let l_type = pg_op(10, ptr_u64(lv), 0, 1)? as u32;
    let r_type = pg_op(10, ptr_u64(rv), 0, 1)? as u32;
    let bytes_eq = pg_op(25, u64::from(collid), 0, 8)? != 0;
    if l_no != rel_relid
        || r_no == rel_relid
        || l_up != 0
        || r_up != 0
        || !l_nul_empty
        || !r_nul_empty
        || !sift_rs_sip_same_domain(l_type, r_type, bytes_eq)
    {
        return Ok(false);
    }
    let rootw = ile_op_raw(206, &[ptr_u64(root)])?;
    if r_no as usize >= rootw[5] as usize {
        return Ok(false);
    }
    // SAFETY: `r_no < simple_rel_array_size`.
    let dim = unsafe { *u64_ptr::<*mut c_void>(rootw[4]).add(r_no as usize) };
    if dim.is_null() {
        return Ok(false);
    }
    let dw = ile_op_raw(204, &[ptr_u64(dim)])?;
    if (dw[3] & 1) == 0 {
        return Ok(false);
    }
    let dim_relid = dw[0] as u32;
    let dim_tuples = f64::from_bits(dw[4]);
    let dim_rows = f64::from_bits(dw[5]);
    let dim_br = u64_ptr::<c_void>(dw[6]);

    let mut semi = false;
    let jil = u64_ptr::<c_void>(rootw[1]);
    for i in 0..list_len(jil)? {
        let sj = list_nth(jil, i)?;
        let sjw = ile_op_raw(22, &[ptr_u64(sj)])?;
        let ai = ile_op_bool(23, &[sjw[2], 1, u64::from(rel_relid)])?;
        let bi = ile_op_bool(23, &[sjw[2], 1, u64::from(dim_relid)])?;
        if sjw[0] == JOIN_SEMI && bi && ile_op_bool(23, &[sjw[1], 1, u64::from(rel_relid)])? {
            semi = true;
        } else if ai
            || bi
            || (sjw[0] == JOIN_FULL
                && (ile_op_bool(23, &[sjw[1], 1, u64::from(rel_relid)])?
                    || ile_op_bool(23, &[sjw[1], 1, u64::from(dim_relid)])?))
        {
            return Ok(false);
        }
    }
    if !pushed && !semi {
        return Ok(false);
    }
    let rte = ile_op_ptr(207, &[ptr_u64(root), u64::from(dim_relid)])?;
    let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
    let rtekind = (rfl & 0xff) as u32;
    let relkind = ((rfl >> 8) & 0xff) as u32;
    let inh = ((rfl >> 16) & 1) != 0;
    let has_ts = ((rfl >> 18) & 1) != 0;
    let stored =
        rtekind == RTE_RELATION && (relkind == RELKIND_RELATION || relkind == RELKIND_MATVIEW);
    if !stored
        || inh
        || has_ts
        || ile_op_bool(221, &[2, ptr_u64(root), ptr_u64(rte)])?
        || dim_rows > SIFT_AGG_SIP_DIM_ROWS
    {
        return Ok(false);
    }
    for i in 0..list_len(dim_br)? {
        let ri = list_nth(dim_br, i)?;
        let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
        if (riw[6] & 1) != 0 || pg_op(8, riw[0], 0, 0)? != 0 || pg_op(8, riw[0], 0, 2)? != 0 {
            return Ok(false);
        }
    }
    let mut j = SipJoin {
        fact_key: lv,
        dim_key: rv,
        dim,
        kept: 0.0,
    };
    let keys = ile_op_f64(211, &[ptr_u64(root), ptr_u64(rv)])?.max(1.0);
    let l_coll = pg_op(10, ptr_u64(lv), 0, 2)? as u32;
    let r_coll = pg_op(10, ptr_u64(rv), 0, 2)? as u32;
    let same_t = l_type == r_type && l_coll == r_coll;
    let dk_att = ((rvv >> 16) & 0xffff) as i16;
    let fk_att = ((lvv >> 16) & 0xffff) as i16;
    let fl_low = ile_op_raw(28, &[])?[0] as i64 as i32;
    let mut on_key: *mut c_void = ptr::null_mut();
    let mut others: *mut c_void = ptr::null_mut();
    for i in 0..list_len(dim_br)? {
        let ri = list_nth(dim_br, i)?;
        let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(ri)])?[0]);
        let a = ile_op_ptr(24, &[ptr_u64(cl), u64::from(dim_relid), 0])?;
        if bitmap(a).membership() == BMS_SINGLETON
            && ile_op_bool(
                23,
                &[ptr_u64(a), 1, (i32::from(dk_att) - fl_low) as i64 as u64],
            )?
        {
            let item = if same_t { sip_to_fact(cl, &j)? } else { ri };
            on_key = list_append(on_key, item)?;
        } else {
            others = list_append(others, ri)?;
        }
    }
    let kept = ile_op_f64(
        208,
        &[
            ptr_u64(root),
            ptr_u64(on_key),
            if same_t { u64::from(rel_relid) } else { 0 },
        ],
    )?;
    let osel = ile_op_f64(208, &[ptr_u64(root), ptr_u64(others), u64::from(dim_relid)])?;
    let mut share = 0.0f64;
    // SAFETY: `share` is writable.
    let _ = unsafe {
        sift_rs_sip_kept_share(dim_tuples, keys, kept, osel, !others.is_null(), &mut share)
    };
    let exc = ile_op_f64(
        212,
        &[
            ptr_u64(root),
            ptr_u64(rel),
            i64::from(fk_att) as u64,
            (keys * share).to_bits(),
            share.to_bits(),
        ],
    )?;
    j.kept = kept * (share + exc).min(1.0);
    if j.kept > SIFT_AGG_SIP_DIM_KEEP {
        return Ok(false);
    }
    let sw = ile_op_raw(215, &[ptr_u64(root), ptr_u64(rel)])?;
    let srcs = u64_ptr::<c_void>(sw[0]);
    let nsrc = sw[1] as i32;
    for i in 0..nsrc {
        let meta = ile_op_raw(216, &[ptr_u64(srcs), i as u64])?;
        if (meta[2] & 2) != 0 && sip_path(root, rel, srcs, i, &j)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sip_std_merge(ri: *const c_void) -> Result<bool, SiftError> {
    let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
    let cl = u64_ptr::<c_void>(riw[0]);
    let mops = u64_ptr::<c_void>(riw[5]);
    if node_tag(cl)? != TAG_OPEXPR || mops.is_null() {
        return Ok(false);
    }
    let opno = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
    let args = u64_ptr::<c_void>(pg_op(12, ptr_u64(cl), 0, 1)?);
    if list_len(args)? != 2 || opno >= FIRST_NORMAL_OID {
        return Ok(false);
    }
    for i in 0..list_len(mops)? {
        if list_nth_oid(mops, i)? >= FIRST_NORMAL_OID {
            return Ok(false);
        }
    }
    Ok(true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_rel_paths(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    _rti: u32,
    rte: *mut c_void,
) {
    ile_pg_entry!((), {
        let rootw = ile_op_raw(206, &[ptr_u64(root)])?;
        if bitmap(u64_ptr(rootw[0])).membership() != BMS_MULTIPLE {
            return Ok(());
        }
        let g = pg_globals()?;
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
        if !sift_enable_agg.load(Ordering::Relaxed)
            || g.planning_without_sift_agg
            || (rfl & 0xff) as u32 != RTE_RELATION
            || (rw[3] & 1) == 0
            || !ile_op_bool(221, &[0, ptr_u64(root), ptr_u64(rel)])?
            || ile_op_bool(221, &[1, rw[6]])?
        {
            return Ok(());
        }
        let rel_relid = rw[0] as u32;
        let ji = u64_ptr::<c_void>(rw[7]);
        let jil = u64_ptr::<c_void>(rootw[1]);
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
            let mut lp = false;
            if riw[4] != 0
                && bitmap(u64_ptr(riw[4])).membership() != 0
                && pg_op(8, riw[0], 0, 2)? != 0
            {
                for j in 0..list_len(jil)? {
                    let sjw = ile_op_raw(22, &[ptr_u64(list_nth(jil, j)?)])?;
                    if sjw[0] == JOIN_LEFT
                        && ile_op_bool(23, &[sjw[1], 1, u64::from(rel_relid)])?
                        && ile_op_bool(23, &[riw[1], 2, sjw[2]])?
                    {
                        lp = true;
                        break;
                    }
                }
            }
            if (riw[6] & 2) != 0 && !lp && pg_op(8, riw[0], 0, 3)? != 0 {
                return Ok(());
            }
        }
        let ecs = u64_ptr::<c_void>(rootw[2]);
        for i in 0..list_len(ecs)? {
            let ec = list_nth(ecs, i)?;
            let ecw = ile_op_raw(20, &[ptr_u64(ec)])?;
            if ecw[0] != 0
                || !ile_op_bool(23, &[ecw[1], 1, u64::from(rel_relid)])?
                || bitmap(u64_ptr(ecw[1])).count() < 2
            {
                continue;
            }
            if (ecw[5] & 4) == 0 || ile_op_bool(221, &[1, ecw[2]])? {
                return Ok(());
            }
            let mems = u64_ptr::<c_void>(ecw[3]);
            for m in 0..list_len(mems)? {
                let emw = ile_op_raw(21, &[ptr_u64(list_nth(mems, m)?)])?;
                if emw[0] == 0 && pg_op(8, emw[1], 0, 3)? != 0 {
                    return Ok(());
                }
            }
        }
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let riw = ile_op_raw(19, &[ptr_u64(ri)])?;
            if sip_std_merge(ri)?
                && bitmap(u64_ptr(riw[2])).membership() == BMS_SINGLETON
                && bitmap(u64_ptr(riw[3])).membership() == BMS_SINGLETON
            {
                let fl = ile_op_bool(23, &[riw[2], 1, u64::from(rel_relid)])?;
                let args = u64_ptr::<c_void>(pg_op(12, riw[0], 0, 1)?);
                let icoll = pg_op(12, riw[0], 0, 2)? as u32;
                let a0 = list_nth(args, 0)?;
                let a1 = list_nth(args, 1)?;
                let (la, ra) = if fl { (a0, a1) } else { (a1, a0) };
                if sip_try_join(root, rel, la, ra, icoll, (riw[6] & 4) != 0)? {
                    return Ok(());
                }
            }
        }
        for i in 0..list_len(ecs)? {
            let ec = list_nth(ecs, i)?;
            let ecw = ile_op_raw(20, &[ptr_u64(ec)])?;
            if ecw[0] != 0
                || (ecw[5] & 1) != 0
                || (ecw[5] & 2) != 0
                || !ile_op_bool(23, &[ecw[1], 1, u64::from(rel_relid)])?
                || (ecw[5] & 4) == 0
            {
                continue;
            }
            let mems = u64_ptr::<c_void>(ecw[3]);
            let nm = list_len(mems)?;
            let coll = ecw[4] as u32;
            for fi in 0..nm {
                let fw = ile_op_raw(21, &[ptr_u64(list_nth(mems, fi)?)])?;
                if fw[0] != 0 {
                    continue;
                }
                for di in 0..nm {
                    let dw = ile_op_raw(21, &[ptr_u64(list_nth(mems, di)?)])?;
                    if dw[0] == 0
                        && sip_try_join(root, rel, u64_ptr(fw[1]), u64_ptr(dw[1]), coll, true)?
                    {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_plan_init(
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    methods: *const c_void,
    priv_a: c_int,
    priv_b: c_int,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        ile_op_ptr(
            219,
            &[
                ptr_u64(rel),
                ptr_u64(best),
                ptr_u64(tlist),
                ptr_u64(clauses),
                ptr_u64(methods),
                priv_a as i64 as u64,
                priv_b as i64 as u64,
            ],
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let methods = ile_op_ptr(220, &[ptr_u64(root), ptr_u64(best)])?;
        ile_op_ptr(
            219,
            &[
                ptr_u64(rel),
                ptr_u64(best),
                ptr_u64(tlist),
                ptr_u64(clauses),
                ptr_u64(methods),
                SIFT_SIP_PRIV_FACT_QUALS as u64,
                SIFT_SIP_PRIV_DIM_QUALS as u64,
            ],
        )
    })
}

pub fn sip_read_attrs_impl(
    heap: *mut sift_abi::HostRel,
    exprs: *const c_void,
    relid: u32,
    atts: *mut i16,
) -> Result<c_int, SiftError> {
    let fl_low = ile_op_raw(28, &[])?[0] as i64 as i32;
    let attrs = ile_op_ptr(24, &[ptr_u64(exprs), u64::from(relid), 0])?;
    let rw = ile_op_raw(411, &[4, ptr_u64(heap)])?;
    let natts = rw[1] as i32;
    let desc = rw[2];
    let whole_row = ile_op_bool(23, &[ptr_u64(attrs), 1, (-fl_low) as i64 as u64])?;
    let mut n = 0i32;
    for a in 1..=natts {
        let aw = ile_op_raw(411, &[5, desc, a as u64])?;
        if aw[1] == 0
            && (whole_row || ile_op_bool(23, &[ptr_u64(attrs), 1, (a - fl_low) as i64 as u64])?)
        {
            // SAFETY: `atts` has room for `natts` entries.
            unsafe { *atts.add(n as usize) = a as i16 };
            n += 1;
        }
    }
    Ok(n)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_read_attrs(
    heap: *mut sift_abi::HostRel,
    exprs: *const c_void,
    relid: u32,
    atts: *mut i16,
) -> c_int {
    ile_pg_entry!(0, { sip_read_attrs_impl(heap, exprs, relid, atts) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_begin_attrs(
    rel: *mut c_void,
    cs: *const c_void,
    attnos: *mut *mut i16,
    nattrs: *mut c_int,
    fvals: *mut *mut usize,
    fnull: *mut *mut bool,
) {
    ile_pg_entry!((), {
        let rw = ile_op_raw(411, &[4, ptr_u64(rel)])?;
        let max_a = (rw[1] as i32).max(1) as usize;
        let a_ptr =
            pg_alloc_in(ptr::null_mut(), max_a * core::mem::size_of::<i16>(), false)?.cast::<i16>();
        let csw = ile_op_raw(412, &[ptr_u64(cs), 2])?;
        let mut exprs = list_append(ptr::null_mut(), u64_ptr(csw[0]))?;
        exprs = list_append(exprs, u64_ptr(csw[1]))?;
        let na = sip_read_attrs_impl(rel.cast(), exprs, csw[2] as u32, a_ptr)?;
        let fv = pg_alloc_in(
            ptr::null_mut(),
            (na.max(1) as usize) * core::mem::size_of::<usize>(),
            false,
        )?
        .cast::<usize>();
        let fn_p = pg_alloc_in(
            ptr::null_mut(),
            (na.max(1) as usize) * core::mem::size_of::<bool>(),
            false,
        )?
        .cast::<bool>();
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *attnos = a_ptr;
            *nattrs = na;
            *fvals = fv;
            *fnull = fn_p;
        }
        Ok(())
    })
}

pub fn sip_add_key_col_impl(inp: *mut SiftAggInputC, v: *const c_void) -> Result<c_int, SiftError> {
    let vt = pg_op(10, ptr_u64(v), 0, 1)? as u32;
    let t = get_base_type(vt)?;
    let sub = if t == TEXTOID || t == VARCHAROID {
        1
    } else if t == UUIDOID {
        2
    } else {
        0
    };
    Ok(ile_op(410, &[sub, ptr_u64(inp), ptr_u64(v)])? as i64 as c_int)
}

pub unsafe fn sift_agg_sip_add_key_col(inp: *mut SiftAggInputC, v: *const c_void) -> c_int {
    ile_pg_entry!(-1, { sip_add_key_col_impl(inp, v) })
}

pub fn sip_covered_impl(
    inp: *mut SiftAggInputC,
    relid: u32,
    heapoid: u32,
    atts: *const i16,
    n: c_int,
    slots: *mut c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `inp` is valid.
    let mut with = unsafe { *inp };
    let na = n.max(0) as usize;
    for (i, &att) in unsafe { sift_pg_base::guard::opt_slice(atts, na) }
        .iter()
        .enumerate()
    {
        let aw = ile_op_raw(105, &[u64::from(heapoid), i64::from(att) as u64])?;
        let mv = ile_op_ptr(
            11,
            &[
                u64::from(relid),
                i64::from(att) as u64,
                aw[0],
                aw[1],
                aw[2],
                0,
            ],
        )?;
        let s = sip_add_key_col_impl(&mut with, mv)?;
        // SAFETY: `slots` has `na` writable entries.
        unsafe { *slots.add(i) = s };
        if s < 0 {
            return Ok(false);
        }
    }
    // SAFETY: `inp` is writable.
    unsafe { *inp = with };
    Ok(true)
}

pub unsafe fn sift_agg_sip_covered(
    inp: *mut SiftAggInputC,
    relid: u32,
    heapoid: u32,
    atts: *const i16,
    n: c_int,
    slots: *mut c_int,
) -> bool {
    ile_pg_entry!(false, {
        sip_covered_impl(inp, relid, heapoid, atts, n, slots)
    })
}
