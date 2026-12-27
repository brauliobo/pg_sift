//! Rust implementation of Sift Join Filter (SIP) planner path generation
//! migrated from `src/host_pg/agg_exec_inset_sip.c`.

use super::native;
use crate::abi::consts::NO_LOCK;
use crate::ile::leaf;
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

use crate::ile::pg::MutAction;
use crate::ile::pg::TAG_OPEXPR;
use crate::ile::pg::TAG_PLACEHOLDER_VAR;
use crate::ile::pg::copy_object;
use crate::ile::pg::get_base_type;
use crate::ile::pg::list_append;
use crate::ile::pg::list_append_int;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::list_nth_oid;
use crate::ile::pg::node_tag;
use crate::ile::pg::nodes_equal;
use crate::ile::pg::pg_alloc_in;
use crate::ile::pg::pg_globals;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::tree_mutate;
use crate::ile::pg::u64_ptr;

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
            let inner = native::placeholder_ptr(cur as *mut _)?;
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
    let sw = native::source_raw(srcs as *mut _, src_idx as u64)?;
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
    let rw = native::rel_info_raw(rel as *mut _)?;
    let rel_relid = rw[0] as u32;
    let rel_pages = rw[1] as u32;
    let rel_spc = rw[2] as u32;
    let rel_par = (rw[3] & 2) != 0;
    let rel_tuples = f64::from_bits(rw[4]);
    let rel_rows = f64::from_bits(rw[5]);
    let br = u64_ptr::<c_void>(rw[6]);
    let rows = native::page_cost_f64(
        0,
        (rel_rows * j.kept).to_bits(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;

    let mut sys: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for i in 0..list_len(br)? {
        let cl = native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0];
        sys = (native::attributes_ptr(cl as *mut _, u64::from(rel_relid), sys as *mut _)?).cast();
    }
    let rtw = native::rel_paths_raw(rel as *mut _)?;
    let rt_exprs = u64_ptr::<c_void>(rtw[1]);
    let rt_ptr = u64_ptr::<c_void>(rtw[2]);
    sys = (native::attributes_ptr(rt_exprs as *mut _, u64::from(rel_relid), sys as *mut _)?).cast();
    let first = bitmap(sys).next(-1);
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    if first >= 0 && first < -fl_low {
        return Ok(false);
    }

    let heap = native::close_ptr(0, u64::from(heapoid), NO_LOCK as u64)?;
    let hnatts = (native::close_raw(4, ptr_u64(heap), 0)?[1] as i32).max(1) as usize;
    let mut atts = vec![0i16; hnatts];
    let mut cslots = vec![0i32; hnatts];
    let mut cin = unsafe { *src_in_ptr };
    let actual_br = native::clauses_ptr(br as *mut _)?;
    let mut read_l = list_append(ptr::null_mut(), rt_exprs)?;
    read_l = list_append(read_l, actual_br)?;
    let nc = sip_read_attrs_impl(heap.cast(), read_l, rel_relid, atts.as_mut_ptr())?;
    leaf::close_table(heap, NO_LOCK as u64)?;
    let mut cover = sip_covered_impl(
        &mut cin,
        rel_relid,
        heapoid,
        atts.as_ptr(),
        nc,
        cslots.as_mut_ptr(),
    )?;

    let fk_att = ((pg_op(10, ptr_u64(j.fact_key), 0, 0)? >> 16) & 0xffff) as i16;
    let src_elem_ptr = native::source_at_ptr(srcs as *mut _, src_idx as u64)?;
    let price = |mode: u64| -> Result<(f64, f64), SiftError> {
        let pw = native::source_cost_raw(
            mode,
            root as *mut _,
            rel as *mut _,
            src_elem_ptr as *mut _,
            i64::from(fk_att) as u64,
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
        let ix_pages = native::index_info_raw(ix as *mut _)?[2] as u32;
        let prune = if br.is_null() {
            1.0
        } else {
            native::page_cost_f64(1, ptr_u64(root), rel as *mut _, ix as *mut _, br as *mut _)?
        };
        let cs = native::page_cost_f64(
            2,
            u64::from(ix_pages),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )?;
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
            scan += native::page_cost_f64(
                3,
                1,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )? * rows;
        } else {
            let spc_r = native::page_cost_f64(
                5,
                u64::from(rel_spc),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
            let cs_rel = native::page_cost_f64(
                2,
                u64::from(rel_pages),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
            let mut nto = 0i32;
            let mut io = 0.0f64;
            if !cover && !rt_ptr.is_null() && heapoid != 0 {
                let vars = native::vars_ptr(rt_exprs as *mut _)?;
                for i in 0..list_len(vars)? {
                    let v = list_nth(vars, i)?;
                    let vv = pg_op(10, ptr_u64(v), 0, 0)?;
                    let vno = (vv & 0xffff) as u32;
                    let vatt = ((vv >> 16) & 0xffff) as i16;
                    if vno == rel_relid && vatt > 0 {
                        let vt = pg_op(10, ptr_u64(v), 0, 1)? as u32;
                        let w = leaf::average_width(heapoid, i64::from(vatt) as u64)? as i64 as i32;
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
            let fetch_c = native::page_cost_f64(
                3,
                0,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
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

    let dw = native::rel_info_raw(j.dim as *mut _)?;
    let dim_rti = dw[0] as u32;
    let dim_par = (dw[3] & 2) != 0;
    let dim_rows = f64::from_bits(dw[5]);
    let dim_br = u64_ptr::<c_void>(dw[6]);
    let dim_rte = native::rte_ptr(root as *mut _, u64::from(dim_rti))?;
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
        ints = list_append_int(ints.cast(), v)?.cast();
    }

    let mut pushed: *mut sift_abi::PgList = ptr::null_mut();
    let mut pr_buf = [0u64; 5202];
    for i in 0..list_len(br)? {
        let ri = list_nth(br, i)?;
        let riw = native::restriction_raw(ri as *mut _)?;
        if (riw[6] & 1) != 0 {
            continue;
        }
        let mut pin = unsafe { *src_in_ptr };
        let one = list_append(ptr::null_mut(), u64_ptr(riw[0]))?;
        if native::bind_bool(
            4,
            leaf::current_context()?,
            ptr_u64(one),
            u64::from(rel_relid),
            0,
            ptr_u64(&mut pin),
            (ptr_u64(pr_buf.as_mut_ptr())) as *mut _,
        )? {
            pushed = list_append(pushed, u64_ptr(riw[0]))?;
        }
    }
    let mut dcl: *mut sift_abi::PgList = ptr::null_mut();
    for i in 0..list_len(dim_br)? {
        let cl = u64_ptr::<c_void>(
            native::restriction_raw((ptr_u64(list_nth(dim_br, i)?)) as *mut _)?[0],
        );
        dcl = list_append(dcl, sip_scan_expr(cl)?)?;
    }
    let dim_cost = native::page_cost_f64(
        4,
        ptr_u64(j.dim),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
    )?;
    let total = scan + dim_cost + g.cpu_operator_cost * rel_rows;
    let mut priv_l = list_append(ptr::null_mut(), ints)?;
    priv_l = list_append(priv_l, pushed.cast())?;
    priv_l = list_append(priv_l, dcl.cast())?;
    native::path(
        0,
        rel as *mut _,
        (open + dim_cost).to_bits(),
        total.to_bits(),
        rows.to_bits(),
        priv_l as *mut _,
        0,
    )?;
    let rootw = native::planner_raw(root as *mut _)?;
    if rel_par
        && dim_par
        && rootw[3] != 0
        && g.max_parallel_workers_per_gather > 0
        && rel_par_ok_impl(reloid, is_table)?
    {
        let nw = leaf::parallel_workers(rel, u64::from(rel_pages))? as i64 as c_int;
        if nw > 0 {
            let div = sift_rs_sip_par_div(nw, g.parallel_leader_participation);
            let par_tot = open + dim_cost + (total - dim_cost - open) / div;
            native::path(
                1,
                rel as *mut _,
                (open + dim_cost).to_bits(),
                par_tot.to_bits(),
                (rows / div).to_bits(),
                priv_l as *mut _,
                nw as u64,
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let lv = native::plain_var_ptr(l as *mut _)?;
        let rv = native::plain_var_ptr(r as *mut _)?;
        if lv.is_null() || rv.is_null() {
            return Ok(false);
        }
        let rw = native::rel_info_raw(rel as *mut _)?;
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
        let rootw = native::planner_raw(root as *mut _)?;
        if r_no as usize >= rootw[5] as usize {
            return Ok(false);
        }
        let dim = *u64_ptr::<*mut c_void>(rootw[4]).add(r_no as usize);
        if dim.is_null() {
            return Ok(false);
        }
        let dw = native::rel_info_raw(dim as *mut _)?;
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
            let sjw = native::join_raw(sj as *mut _)?;
            let ai = native::bitmap_bool(sjw[2], 1, u64::from(rel_relid))?;
            let bi = native::bitmap_bool(sjw[2], 1, u64::from(dim_relid))?;
            if sjw[0] == JOIN_SEMI && bi && native::bitmap_bool(sjw[1], 1, u64::from(rel_relid))? {
                semi = true;
            } else if ai
                || bi
                || (sjw[0] == JOIN_FULL
                    && (native::bitmap_bool(sjw[1], 1, u64::from(rel_relid))?
                        || native::bitmap_bool(sjw[1], 1, u64::from(dim_relid))?))
            {
                return Ok(false);
            }
        }
        if !pushed && !semi {
            return Ok(false);
        }
        let rte = native::rte_ptr(root as *mut _, u64::from(dim_relid))?;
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
            || native::eligible_bool(2, ptr_u64(root), ptr_u64(rte))?
            || dim_rows > SIFT_AGG_SIP_DIM_ROWS
        {
            return Ok(false);
        }
        for i in 0..list_len(dim_br)? {
            let ri = list_nth(dim_br, i)?;
            let riw = native::restriction_raw(ri as *mut _)?;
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
        let keys = native::distinct_f64(root as *mut _, rv as *mut _, false, true)?.max(1.0);
        let l_coll = pg_op(10, ptr_u64(lv), 0, 2)? as u32;
        let r_coll = pg_op(10, ptr_u64(rv), 0, 2)? as u32;
        let same_t = l_type == r_type && l_coll == r_coll;
        let dk_att = ((rvv >> 16) & 0xffff) as i16;
        let fk_att = ((lvv >> 16) & 0xffff) as i16;
        let fl_low = native::constants_raw()?[0] as i64 as i32;
        let mut on_key: *mut sift_abi::PgList = ptr::null_mut();
        let mut others: *mut sift_abi::PgList = ptr::null_mut();
        for i in 0..list_len(dim_br)? {
            let ri = list_nth(dim_br, i)?;
            let cl = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
            let a =
                native::attributes_ptr(cl as *mut _, u64::from(dim_relid), core::ptr::null_mut())?;
            if bitmap(a.cast()).membership() == BMS_SINGLETON
                && native::bitmap_bool(ptr_u64(a), 1, (i32::from(dk_att) - fl_low) as i64 as u64)?
            {
                let item = if same_t { sip_to_fact(cl, &j)? } else { ri };
                on_key = list_append(on_key, item)?;
            } else {
                others = list_append(others, ri)?;
            }
        }
        let kept = native::selectivity_f64(
            root as *mut _,
            on_key as *mut _,
            if same_t { u64::from(rel_relid) } else { 0 },
        )?;
        let osel = native::selectivity_f64(root as *mut _, others as *mut _, u64::from(dim_relid))?;
        let mut share = 0.0f64;
        let _ = sift_rs_sip_kept_share(dim_tuples, keys, kept, osel, !others.is_null(), &mut share);
        let exc = native::excess_f64(
            root as *mut _,
            rel as *mut _,
            i64::from(fk_att) as u64,
            (keys * share).to_bits(),
            share.to_bits(),
        )?;
        j.kept = kept * (share + exc).min(1.0);
        if j.kept > SIFT_AGG_SIP_DIM_KEEP {
            return Ok(false);
        }
        let sw = native::sources_raw(root as *mut _, rel as *mut _)?;
        let srcs = u64_ptr::<c_void>(sw[0]);
        let nsrc = sw[1] as i32;
        for i in 0..nsrc {
            let meta = native::source_raw(srcs as *mut _, i as u64)?;
            if (meta[2] & 2) != 0 && sip_path(root, rel, srcs, i, &j)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn sip_std_merge(ri: *const c_void) -> Result<bool, SiftError> {
    let riw = native::restriction_raw(ri as *mut _)?;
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
        if list_nth_oid(mops.cast(), i)? >= FIRST_NORMAL_OID {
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
        let rootw = native::planner_raw(root as *mut _)?;
        if bitmap(u64_ptr(rootw[0])).membership() != BMS_MULTIPLE {
            return Ok(());
        }
        let g = pg_globals()?;
        let rw = native::rel_info_raw(rel as *mut _)?;
        let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
        if !sift_enable_agg.load(Ordering::Relaxed)
            || g.planning_without_sift_agg
            || (rfl & 0xff) as u32 != RTE_RELATION
            || (rw[3] & 1) == 0
            || !native::eligible_bool(0, ptr_u64(root), ptr_u64(rel))?
            || native::eligible_bool(1, rw[6], 0)?
        {
            return Ok(());
        }
        let rel_relid = rw[0] as u32;
        let ji = u64_ptr::<c_void>(rw[7]);
        let jil = u64_ptr::<c_void>(rootw[1]);
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let riw = native::restriction_raw(ri as *mut _)?;
            let mut lp = false;
            if riw[4] != 0
                && bitmap(u64_ptr(riw[4])).membership() != 0
                && pg_op(8, riw[0], 0, 2)? != 0
            {
                for j in 0..list_len(jil)? {
                    let sjw = native::join_raw((ptr_u64(list_nth(jil, j)?)) as *mut _)?;
                    if sjw[0] == JOIN_LEFT
                        && native::bitmap_bool(sjw[1], 1, u64::from(rel_relid))?
                        && native::bitmap_bool(riw[1], 2, sjw[2])?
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
            let ecw = native::equivalence_raw(ec as *mut _)?;
            if ecw[0] != 0
                || !native::bitmap_bool(ecw[1], 1, u64::from(rel_relid))?
                || bitmap(u64_ptr(ecw[1])).count() < 2
            {
                continue;
            }
            if (ecw[5] & 4) == 0 || native::eligible_bool(1, ecw[2], 0)? {
                return Ok(());
            }
            let mems = u64_ptr::<c_void>(ecw[3]);
            for m in 0..list_len(mems)? {
                let emw = native::member_raw((ptr_u64(list_nth(mems, m)?)) as *mut _)?;
                if emw[0] == 0 && pg_op(8, emw[1], 0, 3)? != 0 {
                    return Ok(());
                }
            }
        }
        for i in 0..list_len(ji)? {
            let ri = list_nth(ji, i)?;
            let riw = native::restriction_raw(ri as *mut _)?;
            if sip_std_merge(ri)?
                && bitmap(u64_ptr(riw[2])).membership() == BMS_SINGLETON
                && bitmap(u64_ptr(riw[3])).membership() == BMS_SINGLETON
            {
                let fl = native::bitmap_bool(riw[2], 1, u64::from(rel_relid))?;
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
            let ecw = native::equivalence_raw(ec as *mut _)?;
            if ecw[0] != 0
                || (ecw[5] & 1) != 0
                || (ecw[5] & 2) != 0
                || !native::bitmap_bool(ecw[1], 1, u64::from(rel_relid))?
                || (ecw[5] & 4) == 0
            {
                continue;
            }
            let mems = u64_ptr::<c_void>(ecw[3]);
            let nm = list_len(mems)?;
            let coll = ecw[4] as u32;
            for fi in 0..nm {
                let fw = native::member_raw((ptr_u64(list_nth(mems, fi)?)) as *mut _)?;
                if fw[0] != 0 {
                    continue;
                }
                for di in 0..nm {
                    let dw = native::member_raw((ptr_u64(list_nth(mems, di)?)) as *mut _)?;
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
    tlist: *mut sift_abi::PgList,
    clauses: *mut sift_abi::PgList,
    methods: *const c_void,
    priv_a: c_int,
    priv_b: c_int,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        native::custom_scan_ptr(
            rel as *mut _,
            best as *mut _,
            tlist as *mut _,
            clauses as *mut _,
            methods as *mut _,
            priv_a as i64 as u64,
            priv_b as i64 as u64,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sip_plan_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    clauses: *mut sift_abi::PgList,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let methods = native::private_ptr(root as *mut _, best as *mut _)?;
        native::custom_scan_ptr(
            rel as *mut _,
            best as *mut _,
            tlist as *mut _,
            clauses as *mut _,
            methods as *mut _,
            SIFT_SIP_PRIV_FACT_QUALS as u64,
            SIFT_SIP_PRIV_DIM_QUALS as u64,
        )
    })
}

pub fn sip_read_attrs_impl(
    heap: *mut sift_abi::HostRel,
    exprs: *const sift_abi::PgList,
    relid: u32,
    atts: *mut i16,
) -> Result<c_int, SiftError> {
    let fl_low = native::constants_raw()?[0] as i64 as i32;
    let attrs = native::attributes_ptr(exprs as *mut _, u64::from(relid), core::ptr::null_mut())?;
    let rw = native::close_raw(4, ptr_u64(heap), 0)?;
    let natts = rw[1] as i32;
    let desc = rw[2];
    let whole_row = native::bitmap_bool(ptr_u64(attrs), 1, (-fl_low) as i64 as u64)?;
    let mut n = 0i32;
    for a in 1..=natts {
        let aw = native::close_raw(5, desc, a as u64)?;
        if aw[1] == 0
            && (whole_row || native::bitmap_bool(ptr_u64(attrs), 1, (a - fl_low) as i64 as u64)?)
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
    exprs: *const sift_abi::PgList,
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
        let rw = native::close_raw(4, ptr_u64(rel), 0)?;
        let max_a = (rw[1] as i32).max(1) as usize;
        let a_ptr =
            pg_alloc_in(ptr::null_mut(), max_a * core::mem::size_of::<i16>(), false)?.cast::<i16>();
        let csw = native::custom_state_raw(ptr_u64(cs), 2, core::ptr::null_mut())?;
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
    Ok(native::bind(
        sub,
        ptr_u64(inp),
        ptr_u64(v),
        0,
        0,
        0,
        core::ptr::null_mut(),
    )? as i64 as c_int)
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut with = *inp;
        let na = n.max(0) as usize;
        for (i, &att) in sift_pg_base::guard::opt_slice(atts, na).iter().enumerate() {
            let aw = native::atttype_raw(u64::from(heapoid), i64::from(att) as u64)?;
            let mv = native::var_ptr(
                u64::from(relid),
                i64::from(att) as u64,
                aw[0],
                aw[1],
                aw[2],
                0,
            )?;
            let s = sip_add_key_col_impl(&mut with, mv)?;
            *slots.add(i) = s;
            if s < 0 {
                return Ok(false);
            }
        }
        *inp = with;
        Ok(true)
    }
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
