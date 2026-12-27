//! Safe-Rust ordered-group path generation engine for `src/agg/plan/order.c`.

use super::host::*;

/// Extension ops in `order.c`.
pub(crate) const ORD_EXT_OP: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum OrderPlanOp {
    BuildBegin = 1,
    BuildEnd = 2,
    BuildAdd = 3,
    OrderedCopy = 4,
    PkMeta = 5,
    PkSortop = 6,
    WindowOver = 7,
    CreateProj = 8,
    CreateSubq = 9,
    SubqInfo = 10,
    WinInfo = 11,
    PathSub = 12,
    RootOrders = 14,
    OutPaths = 15,
    AddPath = 16,
}

const INDEX_VAR: u64 = -3i32 as u32 as u64;
const PVC_ALL: u64 = 1;

/// Pure-Rust ordered-copy cost adjustment (subtracts disabled sort cost & output tuple cost).
#[inline]
pub fn ordered_copy_costs(
    input_total: f64,
    sort_startup: f64,
    sort_total: f64,
    sort_rows: f64,
    sort_disabled_cost: f64,
    cpu_operator_cost: f64,
    force_scale: f64,
) -> (f64, f64) {
    let startup = sort_startup - input_total - sort_disabled_cost;
    let total = sort_total - input_total - sort_disabled_cost - cpu_operator_cost * sort_rows;
    (
        input_total + startup * force_scale,
        input_total + startup.max(total) * force_scale,
    )
}

#[derive(Clone, Debug)]
struct Want {
    pk: u64,
    exprs: Vec<u64>,
    types: Vec<u64>,
}

fn ord_ext<H: PlanTailHost>(
    h: &H,
    a: u64,
    b: u64,
    c: u64,
    op: OrderPlanOp,
) -> Result<[u64; 4], H::Error> {
    h.ext(ORD_EXT_OP, a, b, c, op as i32, &[], &[])
}

fn strip_nulling<H: PlanTailHost>(h: &H, n: u64) -> Result<u64, H::Error> {
    if n == 0 {
        return Ok(0);
    }
    h.mutate_expr(n, &mut |x| match h.tag(x)? {
        PT_TAG_VAR => {
            let v = h.copy_obj(x)?;
            h.set_var_nulling(v, 0)?;
            Ok(Some(v))
        }
        PT_TAG_PHV => {
            let ph = mutate_kids(h, x, 0, |k| strip_nulling(h, k))?;
            h.set_phv_clear_nulling(ph)?;
            Ok(Some(ph))
        }
        _ => Ok(None),
    })
}

fn bare<H: PlanTailHost>(h: &H, e: u64) -> Result<u64, H::Error> {
    let (_, stripped) = h.strip_relabel(e, 1)?;
    strip_nulling(h, stripped)
}

fn key_pos<H: PlanTailHost>(h: &H, scan_tlist: u64, nkeys: usize, e: u64) -> Result<i32, H::Error> {
    for i in 0..nkeys {
        let te = h.list_nth(scan_tlist, i)?;
        let ke = bare(h, h.tle_info(te)?.expr)?;
        if h.equal(ke, e)? {
            return Ok(i as i32);
        }
    }
    Ok(-1)
}

struct KeyRef {
    scan_tlist: u64,
    nkeys: usize,
    pos: i32,
    ok: bool,
}

fn key_ref<H: PlanTailHost>(h: &H, n: u64, k: &mut KeyRef) -> Result<u64, H::Error> {
    if n == 0 || !k.ok {
        return Ok(n);
    }
    let tag = h.tag(n)?;
    if tag != PT_TAG_RELABEL {
        let pos = key_pos(h, k.scan_tlist, k.nkeys, n)?;
        if pos >= 0 {
            let te = h.list_nth(k.scan_tlist, pos as usize)?;
            let ke = h.tle_info(te)?.expr;
            let (t, m, c) = h.expr_type_info(ke)?;
            k.ok = k.pos < 0 || k.pos == pos;
            k.pos = pos;
            return Ok(h.build_var(
                INDEX_VAR | (((pos + 1) as u64) << 32),
                t | (u64::from(m as u32) << 32),
                c,
            )?);
        }
    }
    let allowed = match tag {
        PT_TAG_LIST | PT_TAG_CONST | PT_TAG_RELABEL | PT_TAG_COALESCE | PT_TAG_NULLTEST => true,
        PT_TAG_OP => {
            let oi = h.op_info(n)?;
            let fnoid = if oi.opfuncid != PT_OID_INVALID {
                oi.opfuncid
            } else {
                h.expr_op_meta(oi.opno)?[2]
            };
            fnoid != PT_OID_INVALID && h.expr_func_props(fnoid)?[1] != 0
        }
        _ => false,
    };
    k.ok = allowed;
    if !k.ok {
        return Ok(n);
    }
    let kids = h.walk_children(n, 1, 0)?;
    let mut out = Vec::with_capacity(kids.len());
    for ch in kids {
        out.push(key_ref(h, ch, k)?);
    }
    h.mutate_children(n, &out)
}

fn wants_of<H: PlanTailHost>(h: &H, pathkeys: u64) -> Result<Vec<Want>, H::Error> {
    let mut wants = Vec::new();
    for pk in h.list_collect(pathkeys)? {
        let meta = h.ext(ORD_EXT_OP, pk, 0, 0, OrderPlanOp::PkMeta as i32, &[], &[])?;
        let members = meta[2];
        let mut exprs = Vec::new();
        let mut types = Vec::new();
        let n = h.list_len(members)?;
        for i in 0..n {
            let em = h.ext(
                ORD_EXT_OP,
                members,
                i as u64,
                0,
                OrderPlanOp::PkMeta as i32,
                &[1],
                &[],
            )?;
            if em[2] == 0 {
                exprs.push(bare(h, em[0])?);
                types.push(em[1]);
            }
        }
        wants.push(Want { pk, exprs, types });
    }
    Ok(wants)
}

fn add_item<H: PlanTailHost>(
    h: &H,
    scan_tlist: u64,
    nkeys: usize,
    e_in: u64,
    pk: u64,
    ty: u64,
) -> Result<bool, H::Error> {
    let e = bare(h, e_in)?;
    if h.tag(e)? == PT_TAG_CONST {
        return Ok(true);
    }
    let mut kr = KeyRef {
        scan_tlist,
        nkeys,
        pos: -1,
        ok: true,
    };
    let by = key_ref(h, e, &mut kr)?;
    let sortop = h.ext(
        ORD_EXT_OP,
        pk,
        ty,
        0,
        OrderPlanOp::PkSortop as i32,
        &[],
        &[],
    )?[0];
    if !kr.ok || kr.pos < 0 || sortop == PT_OID_INVALID {
        return Ok(false);
    }
    let expr_arg = if h.tag(by)? == PT_TAG_VAR { 0 } else { by };
    Ok(h.ext(
        ORD_EXT_OP,
        pk,
        sortop,
        expr_arg,
        OrderPlanOp::BuildAdd as i32,
        &[],
        &[kr.pos],
    )?[0]
        != 0)
}

fn want_items<H: PlanTailHost>(
    h: &H,
    scan_tlist: u64,
    nkeys: usize,
    wants: &[Want],
) -> Result<bool, H::Error> {
    for w in wants {
        let mut found = false;
        for (&e, &t) in w.exprs.iter().zip(w.types.iter()) {
            if add_item(h, scan_tlist, nkeys, e, w.pk, t)? {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sub_var<H: PlanTailHost>(
    h: &H,
    relid: u32,
    sub_tlist: u64,
    n: u64,
    ok: &mut bool,
) -> Result<u64, H::Error> {
    if n == 0 || !*ok {
        return Ok(n);
    }
    match h.tag(n)? {
        PT_TAG_VAR => {
            let v = h.var_info(n)?;
            let te = if v.varno == relid && v.varlevelsup == 0 && v.varattno > 0 {
                h.expr_tle_by_resno(sub_tlist, v.varattno as u64)?
            } else {
                0
            };
            if te == 0 {
                *ok = false;
                return Ok(n);
            }
            let ti = h.tle_info(te)?;
            if ti.resjunk {
                *ok = false;
                return Ok(n);
            }
            bare(h, ti.expr)
        }
        PT_TAG_PHV => {
            *ok = false;
            Ok(n)
        }
        _ => {
            let kids = h.walk_children(n, 1, 0)?;
            let mut out = Vec::with_capacity(kids.len());
            for k in kids {
                out.push(sub_var(h, relid, sub_tlist, k, ok)?);
            }
            h.mutate_children(n, &out)
        }
    }
}

fn sub_wants<H: PlanTailHost>(
    h: &H,
    rel: u64,
    wants: &[Want],
) -> Result<Option<Vec<Want>>, H::Error> {
    let si = h.ext(
        ORD_EXT_OP,
        rel,
        0,
        0,
        OrderPlanOp::SubqInfo as i32,
        &[],
        &[],
    )?;
    let relid = si[0] as u32;
    let sub_tlist = si[2];
    let mut out = Vec::with_capacity(wants.len());
    for w in wants {
        let mut exprs = Vec::new();
        let mut types = Vec::new();
        for (&e, &t) in w.exprs.iter().zip(w.types.iter()) {
            let mut ok = true;
            let x = sub_var(h, relid, sub_tlist, e, &mut ok)?;
            if ok {
                exprs.push(x);
                types.push(t);
            }
        }
        if exprs.is_empty() {
            return Ok(None);
        }
        out.push(Want {
            pk: w.pk,
            exprs,
            types,
        });
    }
    Ok(Some(out))
}

fn of_partition<H: PlanTailHost>(
    h: &H,
    e: u64,
    coll: u64,
    part: &[u64],
    colls: &[u64],
) -> Result<bool, H::Error> {
    let det_c = h.expr_coll_det(coll)? != 0;
    if !det_c {
        let be = bare(h, e)?;
        let mut in_part = false;
        for &p in part {
            if h.equal(p, be)? {
                in_part = true;
                break;
            }
        }
        if !in_part {
            return Ok(false);
        }
    }
    let vars = h.expr_pull_var_clause(e, PVC_ALL)?[0];
    for x in h.list_collect(vars)? {
        let bx = bare(h, x)?;
        let mut found = false;
        for (&p, &pc) in part.iter().zip(colls.iter()) {
            if h.equal(p, bx)? && (coll == pc || (det_c && h.expr_coll_det(pc)? != 0)) {
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

fn want_matches<H: PlanTailHost>(h: &H, a: &Want, b: &Want) -> Result<bool, H::Error> {
    let ma = h.ext(ORD_EXT_OP, a.pk, 0, 0, OrderPlanOp::PkMeta as i32, &[], &[])?;
    let mb = h.ext(ORD_EXT_OP, b.pk, 0, 0, OrderPlanOp::PkMeta as i32, &[], &[])?;
    if ma[0] != mb[0] || ma[1] != mb[1] {
        return Ok(false);
    }
    for (&ea, &ta) in a.exprs.iter().zip(a.types.iter()) {
        let op_a = h.ext(
            ORD_EXT_OP,
            a.pk,
            ta,
            0,
            OrderPlanOp::PkSortop as i32,
            &[],
            &[],
        )?[0];
        if op_a == PT_OID_INVALID {
            continue;
        }
        for (&eb, &tb) in b.exprs.iter().zip(b.types.iter()) {
            if ta == tb
                && op_a
                    == h.ext(
                        ORD_EXT_OP,
                        b.pk,
                        tb,
                        0,
                        OrderPlanOp::PkSortop as i32,
                        &[],
                        &[],
                    )?[0]
                && h.equal(ea, eb)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn window_wants<H: PlanTailHost>(
    h: &H,
    subroot: u64,
    wp: u64,
    wants: &[Want],
) -> Result<Option<(Vec<Want>, u64)>, H::Error> {
    let wi = h.ext(
        ORD_EXT_OP,
        subroot,
        wp,
        0,
        OrderPlanOp::WinInfo as i32,
        &[],
        &[],
    )?;
    let (win_pks, part_clause, proc_tlist, input) = (wi[0], wi[1], wi[2], wi[3]);
    let win_wants = wants_of(h, win_pks)?;
    let n = wants.len().min(win_wants.len());
    let mut compat = true;
    for i in 0..n {
        if !want_matches(h, &wants[i], &win_wants[i])? {
            compat = false;
            break;
        }
    }
    if compat {
        let out = if wants.len() >= win_wants.len() {
            wants.to_vec()
        } else {
            win_wants
        };
        return Ok(Some((out, input)));
    }
    let mut part = Vec::new();
    let mut colls = Vec::new();
    for sgc in h.list_collect(part_clause)? {
        let key = h.expr_sgc_expr(sgc, proc_tlist)?;
        part.push(bare(h, key)?);
        colls.push(h.expr_type_info(key)?.2);
    }
    let mut out = Vec::with_capacity(wants.len() + win_wants.len());
    for w in wants {
        let coll = h.ext(ORD_EXT_OP, w.pk, 0, 0, OrderPlanOp::PkMeta as i32, &[], &[])?[1];
        let mut exprs = Vec::new();
        let mut types = Vec::new();
        for (&e, &t) in w.exprs.iter().zip(w.types.iter()) {
            if of_partition(h, e, coll, &part, &colls)? {
                exprs.push(e);
                types.push(t);
            }
        }
        if exprs.is_empty() {
            return Ok(None);
        }
        out.push(Want {
            pk: w.pk,
            exprs,
            types,
        });
    }
    out.extend(win_wants);
    Ok(Some((out, input)))
}

fn reorder_chain<H: PlanTailHost>(
    h: &H,
    subroot: u64,
    path: u64,
    wants: &[Want],
) -> Result<u64, H::Error> {
    match h.tag(path)? {
        PT_TAG_PROJ_PATH => {
            let sub = h.ext(
                ORD_EXT_OP,
                path,
                0,
                0,
                OrderPlanOp::PathSub as i32,
                &[],
                &[],
            )?[0];
            let below = reorder_chain(h, subroot, sub, wants)?;
            if below == 0 {
                return Ok(0);
            }
            Ok(h.ext(
                ORD_EXT_OP,
                subroot,
                path,
                below,
                OrderPlanOp::CreateProj as i32,
                &[],
                &[],
            )?[0])
        }
        PT_TAG_WINAGG_PATH => {
            let Some((bw, input)) = window_wants(h, subroot, path, wants)? else {
                return Ok(0);
            };
            let below = reorder_chain(h, subroot, input, &bw)?;
            if below == 0 {
                return Ok(0);
            }
            Ok(ord_ext(h, path, below, 0, OrderPlanOp::WindowOver)?[0])
        }
        PT_TAG_SUBQ_PATH => {
            let ps = ord_ext(h, path, 0, 0, OrderPlanOp::PathSub)?;
            let (sub, rel) = (ps[0], ps[1]);
            let Some(bw) = sub_wants(h, rel, wants)? else {
                return Ok(0);
            };
            let sub_subroot = ord_ext(h, rel, 0, 0, OrderPlanOp::SubqInfo)?[1];
            let below = reorder_chain(h, sub_subroot, sub, &bw)?;
            if below == 0 {
                return Ok(0);
            }
            Ok(ord_ext(h, subroot, path, below, OrderPlanOp::CreateSubq)?[0])
        }
        _ => {
            let bg = ord_ext(h, path, 0, 0, OrderPlanOp::BuildBegin)?;
            if bg[0] == 0 {
                return Ok(0);
            }
            let ok = want_items(h, bg[1], bg[2] as usize, wants)?;
            let res = if ok {
                h.ext(
                    ORD_EXT_OP,
                    subroot,
                    path,
                    0,
                    OrderPlanOp::OrderedCopy as i32,
                    &[],
                    &[],
                )?[0]
            } else {
                0
            };
            let _ = h.ext(ORD_EXT_OP, 0, 0, 0, OrderPlanOp::BuildEnd as i32, &[], &[])?;
            Ok(res)
        }
    }
}

fn order_alternatives<H: PlanTailHost>(
    h: &H,
    root: u64,
    cp: u64,
    wanted: &[u64],
    out_paths: &mut Vec<u64>,
) -> Result<(), H::Error> {
    let rows_bits = h.ext(ORD_EXT_OP, cp, 0, 0, OrderPlanOp::PathSub as i32, &[1], &[])?[0];
    if f64::from_bits(rows_bits) < 2.0 {
        return Ok(());
    }
    for &pks in wanted {
        let bg = h.ext(
            ORD_EXT_OP,
            cp,
            0,
            0,
            OrderPlanOp::BuildBegin as i32,
            &[],
            &[],
        )?;
        if bg[0] == 0 {
            break;
        }
        let wants = wants_of(h, pks)?;
        if want_items(h, bg[1], bg[2] as usize, &wants)? {
            let np = h.ext(
                ORD_EXT_OP,
                root,
                cp,
                pks,
                OrderPlanOp::OrderedCopy as i32,
                &[],
                &[],
            )?[0];
            if np != 0 {
                out_paths.push(np);
            }
        }
        let _ = h.ext(ORD_EXT_OP, 0, 0, 0, OrderPlanOp::BuildEnd as i32, &[], &[])?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_order_paths`.
pub(crate) fn run_order_paths<H: PlanTailHost>(
    h: &H,
    root: u64,
    out_rel: u64,
) -> Result<(), H::Error> {
    let op = h.ext(
        ORD_EXT_OP,
        out_rel,
        0,
        0,
        OrderPlanOp::OutPaths as i32,
        &[],
        &[],
    )?;
    let pathlist = op[0];
    let force = op[1] != 0;
    let paths = h.list_collect(pathlist)?;
    let mut has_custom = false;
    let mut cheapest = f64::MAX;
    for &p in &paths {
        if h.tag(p)? == PT_TAG_CUSTOM_PATH {
            has_custom = true;
            let tc = f64::from_bits(
                h.ext(ORD_EXT_OP, p, 0, 0, OrderPlanOp::PathSub as i32, &[1], &[])?[1],
            );
            if tc < cheapest {
                cheapest = tc;
            }
        }
    }
    if !has_custom {
        return Ok(());
    }
    let wanted = h.list_collect(
        h.ext(
            ORD_EXT_OP,
            root,
            0,
            0,
            OrderPlanOp::RootOrders as i32,
            &[],
            &[],
        )?[0],
    )?;
    let mut added = Vec::new();
    for &p in &paths {
        if h.tag(p)? == PT_TAG_CUSTOM_PATH {
            let tc = f64::from_bits(
                h.ext(ORD_EXT_OP, p, 0, 0, OrderPlanOp::PathSub as i32, &[1], &[])?[1],
            );
            if force && tc > cheapest * 1.01 {
                continue;
            }
            order_alternatives(h, root, p, &wanted, &mut added)?;
        }
    }
    for np in added {
        let _ = h.ext(
            ORD_EXT_OP,
            out_rel,
            np,
            0,
            OrderPlanOp::AddPath as i32,
            &[],
            &[],
        )?;
    }
    Ok(())
}

/// Entrypoint for `sift_agg_order_push_paths`.
pub(crate) fn run_order_push_paths<H: PlanTailHost>(
    h: &H,
    root: u64,
    out_rel: u64,
    cp: u64,
) -> Result<(), H::Error> {
    let wanted = h.list_collect(
        h.ext(
            ORD_EXT_OP,
            root,
            1,
            0,
            OrderPlanOp::RootOrders as i32,
            &[],
            &[],
        )?[0],
    )?;
    let mut added = Vec::new();
    order_alternatives(h, root, cp, &wanted, &mut added)?;
    for np in added {
        let _ = h.ext(
            ORD_EXT_OP,
            out_rel,
            np,
            0,
            OrderPlanOp::AddPath as i32,
            &[],
            &[],
        )?;
    }
    Ok(())
}

/// Entrypoint for `order_pathlist` body.
pub(crate) fn run_order_pathlist<H: PlanTailHost>(
    h: &H,
    _root: u64,
    rel: u64,
    q_pathkeys: u64,
    subroot: u64,
    cheapest: u64,
) -> Result<u64, H::Error> {
    let wants = wants_of(h, q_pathkeys)?;
    let Some(sw) = sub_wants(h, rel, &wants)? else {
        return Ok(0);
    };
    reorder_chain(h, subroot, cheapest, &sw)
}
