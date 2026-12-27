//! Pure-Rust guard-tree flattening and strict-clause coverage for `src/agg/join/dim_guard.c`.

use super::host::AggJoinOp;
use super::host::{
    JoinHost, NTAG_VAR, PG_JOIN_ANTI, PG_JOIN_SEMI, PTAG_HASH, PTAG_MERGE, PTAG_NEST, RelSet,
    join_keeps_side, star_emptied_by_dim, star_period,
};
use crate::agg_join::dim_guard::DG_EXT_EVAL_GUARDS;
use crate::agg_join::dim_guard::DG_EXT_GUARD_TREE_META;
use crate::agg_join::dim_guard::DG_EXT_STRICT_COVER_CALL;
use crate::agg_join::dim_guard::GuardDimInfo;
use crate::agg_join::dim_guard::dim_provably_non_empty;
use crate::agg_join::dim_guard::guard_paths;
use crate::agg_join::dim_guard::load_join_dim_info;
use crate::agg_join::dim_guard::split_dim_op_args;

const GUARD_MAX_NODES: usize = 256;

#[derive(Clone, Copy, Default)]
struct GuardNode {
    flags: u32,
    outer_idx: i32,
    inner_idx: i32,
    guard_dim: i16,
}

struct GuardCtx {
    root: u64,
    dim_rels: RelSet,
    dims: Vec<GuardDimInfo>,
    cand_raises: Vec<bool>,
    nmain: usize,
    nodes: Vec<GuardNode>,
}

fn strict_clauses_cover_dim<H: JoinHost>(
    h: &H,
    root: u64,
    gd: &GuardDimInfo,
    clauses_list: u64,
    hash: bool,
) -> Result<bool, H::Error> {
    if star_period(gd.mode) || gd.nkeys == 0 || clauses_list == 0 {
        return Ok(false);
    }
    let clauses = h.list_ptrs(clauses_list)?;
    if clauses.len() > 32 {
        return Ok(false);
    }
    let mut masks = Vec::with_capacity(clauses.len());
    for ri in clauses {
        if h.ext(
            DG_EXT_STRICT_COVER_CALL,
            ri,
            0,
            i32::from(hash),
            &[],
            &[],
            &mut [],
        )?[0]
            == 0
        {
            return Ok(false);
        }
        let Some((da, _)) = split_dim_op_args(h, root, ri, &gd.rels)? else {
            return Ok(false);
        };
        let stripped = h.pg(AggJoinOp::StripRelabel as u32, da, 0, 0)?[0];
        let mut m = 0i32;
        for (k, &key) in gd.keys.iter().enumerate() {
            if ((gd.null_safe >> k) & 1) == 0 && key != 0 {
                let sk = h.pg(AggJoinOp::StripRelabel as u32, key, 0, 0)?[0];
                if h.pg_equal(stripped, sk)? {
                    m |= 1 << k;
                }
            }
        }
        masks.push(m);
    }
    let r = h.ext(
        DG_EXT_STRICT_COVER_CALL,
        gd.mode as u64,
        gd.nkeys as u64,
        2,
        &[gd.null_safe as u64],
        &masks,
        &mut [],
    )?;
    Ok(r[0] != 0)
}

pub(crate) fn shape_strict_clauses_cover<H: JoinHost>(
    h: &H,
    root: u64,
    jd_ptr: u64,
    clauses_list: u64,
    hash: bool,
) -> Result<bool, H::Error> {
    let mut gd = load_join_dim_info(h, jd_ptr)?;
    if star_period(gd.mode) {
        gd.nkeys = 0;
        gd.keys.clear();
    }
    strict_clauses_cover_dim(h, root, &gd, clauses_list, hash)
}

fn load_shape_guard_dim<H: JoinHost>(h: &H, sh: u64, d: usize) -> Result<GuardDimInfo, H::Error> {
    let jd = h.shape_dim(sh, d)?;
    let nkeys = if star_period(jd.mode) { 0 } else { jd.nkeys };
    let mut keys = Vec::with_capacity(nkeys);
    let mut ns = 0u32;
    for k in 0..nkeys {
        let dk = h.shape_dim_key(sh, d, k)?;
        keys.push(if dk.kexpr != 0 { dk.kexpr } else { dk.key_var });
        if dk.null_safe {
            ns |= 1u32 << k;
        }
    }
    Ok(GuardDimInfo {
        rels: h.bms_read(jd.rels_bms)?,
        rels_bms: jd.rels_bms,
        mode: jd.mode,
        has_on: jd.on_list != 0 || jd.lateral,
        nkeys,
        keys,
        null_safe: ns,
    })
}

fn quiet_guard_dim<H: JoinHost>(
    h: &H,
    cx: &GuardCtx,
    p: u64,
    need_any_row: bool,
) -> Result<Option<(usize, bool)>, H::Error> {
    if p == 0 {
        return Ok(None);
    }
    let mut cur = p;
    loop {
        let inp = h.path_whole_input(cur)?;
        if inp == 0 {
            break;
        }
        if h.path_info(cur)?.has_param_info {
            return Ok(None);
        }
        cur = inp;
    }
    let cpi = h.path_info(cur)?;
    if cpi.has_param_info || !cpi.is_scan {
        return Ok(None);
    }
    let prels = h.path_rels(p)?;
    if prels == cx.dim_rels {
        return Ok(None);
    }
    let picked = cx
        .dims
        .iter()
        .enumerate()
        .take(cx.nmain)
        .find(|&(j, gd)| {
            !gd.has_on && !cx.cand_raises[j] && star_emptied_by_dim(gd.mode) && gd.rels == prels
        })
        .map(|(j, _)| j);
    let Some(g) = picked else {
        return Ok(None);
    };
    let gd = &cx.dims[g];
    let mut keys_var = need_any_row || !star_period(gd.mode);
    if !need_any_row {
        for (k, &key) in gd.keys.iter().enumerate() {
            if !keys_var {
                break;
            }
            if ((gd.null_safe >> k) & 1) == 0 {
                let s = h.pg(AggJoinOp::StripRelabel as u32, key, 0, 0)?[0];
                keys_var = s != 0 && h.node_tag(s)? == NTAG_VAR;
            }
        }
    }
    let ne = keys_var && dim_provably_non_empty(h, cx.root, gd.rels_bms, need_any_row)?;
    Ok(Some((g, ne)))
}

fn flatten_guard_path<H: JoinHost>(h: &H, cx: &mut GuardCtx, mut p: u64) -> Result<i32, H::Error> {
    if p == 0 || cx.nodes.len() >= GUARD_MAX_NODES {
        return Ok(-1);
    }
    let mut b0 = false;
    let mut b1 = true;
    loop {
        let inp = h.path_whole_input(p)?;
        if inp == 0 {
            break;
        }
        if h.path_info(p)?.has_param_info {
            return Ok(-1);
        }
        let wb = h.ext(
            DG_EXT_GUARD_TREE_META,
            cx.root,
            p,
            4,
            &[u64::from(b0), u64::from(b1)],
            &[],
            &mut [],
        )?;
        b0 = wb[0] != 0;
        b1 = wb[1] != 0;
        p = inp;
    }
    let pi = h.path_info(p)?;
    if pi.has_param_info {
        return Ok(-1);
    }
    let idx = cx.nodes.len() as i32;
    cx.nodes.push(GuardNode::default());
    let mut n = GuardNode {
        flags: (u32::from(b0) << 3) | (u32::from(b1) << 4),
        outer_idx: -1,
        inner_idx: -1,
        guard_dim: -1,
    };
    if pi.is_scan {
        let tgt = h.path_rels(p)? == cx.dim_rels;
        let sb = tgt && h.ext(DG_EXT_GUARD_TREE_META, cx.root, p, 5, &[], &[], &mut [])?[0] != 0;
        n.flags |= 1 | (u32::from(tgt) << 5) | (u32::from(sb) << 6);
    } else if matches!(pi.tag, PTAG_NEST | PTAG_HASH | PTAG_MERGE) {
        let is_nest = pi.tag == PTAG_NEST;
        let is_hash = pi.tag == PTAG_HASH;
        let ch = h.pg(AggJoinOp::PathChildren as u32, p, 0, 0)?;
        let outer = ch[0];
        let inner = ch[1];
        let ji = h.pg(AggJoinOp::PathJoinInfo as u32, p, 0, 0)?;
        let jt = (ji[0] & 0xffff_ffff) as i32;
        let inner_unique = (ji[0] >> 32) != 0;
        let jri = ji[1];
        let ko = join_keeps_side(jt, true);
        let ki = join_keeps_side(jt, false);

        let kind_code = if is_hash {
            1
        } else if !is_nest {
            2
        } else {
            0
        };
        let jm = h.ext(DG_EXT_GUARD_TREE_META, p, 0, kind_code, &[], &[], &mut [])?;
        let clauses = jm[0];
        let hof = is_hash && jm[1] != 0;
        let mso = !is_nest && !is_hash && jm[1] != 0;
        let no_innersort = !is_nest && !is_hash && jm[2] != 0;
        let need_any = is_nest || hof;

        n.outer_idx = flatten_guard_path(h, cx, outer)?;
        n.inner_idx = flatten_guard_path(h, cx, inner)?;
        n.flags |= (if is_nest {
            2
        } else if is_hash {
            3
        } else {
            4
        }) | (u32::from(ko) << 7)
            | (u32::from(ki) << 8);
        if need_any
            && h.ext(
                DG_EXT_GUARD_TREE_META,
                cx.root,
                inner,
                3,
                &[jri],
                &[],
                &mut [],
            )?[0]
                != 0
        {
            n.flags |= 1 << 10;
        }
        if (is_nest || (is_hash && !hof))
            && h.pg(AggJoinOp::RinfosRaise as u32, cx.root, jri, 0)?[0] != 0
        {
            n.flags |= 1 << 11;
        }
        if is_nest {
            if jt == PG_JOIN_SEMI || jt == PG_JOIN_ANTI || inner_unique {
                n.flags |= 1 << 9;
            }
        } else if is_hash {
            n.flags |= u32::from(hof) << 12;
        } else {
            n.flags |= (u32::from(mso) << 13)
                | (u32::from(clauses != 0) << 14)
                | (u32::from(no_innersort) << 15);
        }
        let check_guard = if is_nest {
            !ki
        } else if is_hash {
            hof || !ko
        } else {
            !ki && clauses != 0
        };
        if check_guard
            && let Some((g, ne)) =
                quiet_guard_dim(h, cx, if is_hash && !hof { inner } else { outer }, need_any)?
        {
            n.guard_dim = g as i16;
            let sc =
                !need_any && strict_clauses_cover_dim(h, cx.root, &cx.dims[g], clauses, is_hash)?;
            n.flags |= (u32::from(ne) << 16) | (u32::from(sc) << 17);
        }
    }
    cx.nodes[idx as usize] = n;
    Ok(idx)
}

fn eval_dim_guards<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    dim_rels_bms: u64,
    dims: Vec<GuardDimInfo>,
    nmain: usize,
) -> Result<(bool, u32, u32), H::Error> {
    let dim_rels = h.bms_read(dim_rels_bms)?;
    let paths_list = guard_paths(h, root, out)?;
    let paths = h.list_ptrs(paths_list)?;
    if paths.is_empty() || !dim_rels.is_singleton() || paths.len() > 64 {
        return Ok((false, 0, 0));
    }
    let nd = dims.len();
    let eff_nmain = nmain.min(nd);
    let mut cand_raises = Vec::with_capacity(nd);
    for (j, gd) in dims.iter().enumerate() {
        cand_raises.push(
            j < eff_nmain && h.pg(AggJoinOp::DimQualsRaise as u32, root, gd.rels_bms, 0)?[0] != 0,
        );
    }
    let mut cx = GuardCtx {
        root,
        dim_rels,
        dims,
        cand_raises,
        nmain: eff_nmain,
        nodes: Vec::new(),
    };
    let mut roots = Vec::with_capacity(paths.len());
    for p in paths {
        roots.push(flatten_guard_path(h, &mut cx, p)?);
    }
    let need_blk = h.ext(DG_EXT_GUARD_TREE_META, root, 0, 6, &[], &[], &mut [])?[0] != 0;
    let mut node_u64 = Vec::with_capacity(cx.nodes.len() * 2);
    for n in &cx.nodes {
        node_u64.push((n.flags as u64) | ((n.outer_idx as u32 as u64) << 32));
        node_u64.push((n.inner_idx as u32 as u64) | ((n.guard_dim as u16 as u64) << 32));
    }
    let mut modes_io: Vec<u8> = cx.dims.iter().map(|d| d.mode as u8).collect();
    let r = h.ext(
        DG_EXT_EVAL_GUARDS,
        cx.nodes.len() as u64,
        nd as u64,
        i32::from(need_blk),
        &node_u64,
        &roots,
        &mut modes_io,
    )?;
    Ok((r[0] != 0, r[1] as u32, r[2] as u32))
}

pub(crate) fn shape_dim_guards<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    sh: u64,
    d: usize,
) -> Result<(bool, u32, u32), H::Error> {
    let hdr = h.shape_hdr(sh)?;
    let mut dims = Vec::with_capacity(hdr.nd);
    for i in 0..hdr.nd {
        dims.push(load_shape_guard_dim(h, sh, i)?);
    }
    let dim_rels_bms = dims[d].rels_bms;
    eval_dim_guards(h, root, out, dim_rels_bms, dims, hdr.eff_nmain())
}

pub(crate) fn raw_dim_guards<H: JoinHost>(
    h: &H,
    root: u64,
    out: u64,
    dim_rels_bms: u64,
    dims_ptr: u64,
    nd: usize,
    nmain: usize,
) -> Result<(bool, u32, u32), H::Error> {
    let mut dims = Vec::with_capacity(nd);
    for i in 0..nd {
        let gm = h.ext(
            DG_EXT_GUARD_TREE_META,
            dims_ptr,
            0,
            100 + i as i32,
            &[],
            &[],
            &mut [],
        )?;
        let rels_bms = gm[0];
        let nkeys = ((gm[1] >> 16) & 0xff) as usize;
        let mut keys = Vec::with_capacity(nkeys);
        for k in 0..nkeys {
            keys.push(
                h.ext(
                    DG_EXT_GUARD_TREE_META,
                    dims_ptr,
                    k as u64,
                    200 + i as i32,
                    &[],
                    &[],
                    &mut [],
                )?[0],
            );
        }
        dims.push(GuardDimInfo {
            rels: h.bms_read(rels_bms)?,
            rels_bms,
            mode: (gm[1] & 0xff) as u32,
            has_on: ((gm[1] >> 8) & 1) != 0,
            nkeys,
            keys,
            null_safe: (gm[1] >> 32) as u32,
        });
    }
    eval_dim_guards(h, root, out, dim_rels_bms, dims, nmain)
}
