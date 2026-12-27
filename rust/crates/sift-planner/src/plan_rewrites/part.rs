//! Safe-Rust partition planning and signature-caching engine for `src/agg/plan/part.c`:
//! maps attribute numbers between leaf partitions and partitioned parents, discovers
//! eligible live leaves, runs multi-partition template compilation with a safe-Rust
//! signature cache (replacing PostgreSQL `HTAB` + `MemoryContext`), and checks
//! partition-key grouping completeness.

use std::collections::HashMap;

use super::{BR_CATALOG, BR_NODE_META, NT_VAR, PlanHost, PlanHostOps};

/// Module-local extension opcodes handled by `src/agg/plan/part.c`.
pub(crate) const PT_APPEND_REL: u32 = 700;
pub(crate) const PT_INDEX_AS_PARENT: u32 = 701;
pub(crate) const PT_ALLOC_ATTNOS: u32 = 702;
pub(crate) const PT_LIVE_PARTS: u32 = 703;
pub(crate) const PT_LEAF_SOURCES: u32 = 704;
pub(crate) const PT_CTX_OP: u32 = 705;
pub(crate) const PT_BIND_SIG: u32 = 706;
pub(crate) const PT_COMPILE_LAYOUT: u32 = 707;
pub(crate) const PT_SAME_DEF: u32 = 708;
pub(crate) const PT_FINALIZE_PART: u32 = 709;
pub(crate) const PT_REL_OK: u32 = 710;
pub(crate) const PT_FACT_PLAIN: u32 = 711;
pub(crate) const PT_GROUPS_END_INFO: u32 = 712;

/// Entry stored in [`PartSigCache`].
#[derive(Clone, Debug)]
struct SigEntry {
    sig: Vec<u8>,
    indexprs: u64,
    indpred: u64,
    alike: bool,
}

/// Safe-Rust FNV-1a 64-bit hash + collision bucket cache replacing PG `HTAB` in `part.c`.
#[derive(Default, Debug)]
pub struct PartSigCache {
    buckets: HashMap<u64, Vec<SigEntry>>,
}

impl PartSigCache {
    /// Creates an empty partition signature cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes a deterministic 64-bit FNV-1a digest of `bytes`.
    pub fn hash_bytes(bytes: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// Looks up `(sig, indexprs, indpred)` using `eq_nodes` for AST list equality.
    pub fn lookup<E>(
        &self,
        sig: &[u8],
        indexprs: u64,
        indpred: u64,
        mut eq_nodes: impl FnMut(u64, u64) -> Result<bool, E>,
    ) -> Result<Option<bool>, E> {
        if sig.is_empty() {
            return Ok(None);
        }
        let h = Self::hash_bytes(sig);
        if let Some(entries) = self.buckets.get(&h) {
            for e in entries {
                if e.sig == sig && eq_nodes(e.indexprs, indexprs)? && eq_nodes(e.indpred, indpred)?
                {
                    return Ok(Some(e.alike));
                }
            }
        }
        Ok(None)
    }

    /// Inserts a compiled signature outcome.
    pub fn insert(&mut self, sig: Vec<u8>, indexprs: u64, indpred: u64, alike: bool) {
        if sig.is_empty() {
            return;
        }
        let h = Self::hash_bytes(&sig);
        self.buckets.entry(h).or_default().push(SigEntry {
            sig,
            indexprs,
            indpred,
            alike,
        });
    }
}

/// Miss-first leaf visit permutation matching `leaf_at()` in `part.c`.
pub fn leaf_visit_index(miss: usize, step: usize) -> usize {
    if step == 0 {
        miss
    } else if step <= miss {
        step - 1
    } else {
        step
    }
}

/// Maps a leaf attribute number up to its top partitioned parent (`sift_agg_top_attno_of`).
pub(crate) fn run_top_attno_of<H: PlanHost>(
    host: &H,
    root: u64,
    leaf: u64,
    top: u32,
    attno: i16,
) -> Result<i16, H::Error> {
    let ar = host.ext0(PT_APPEND_REL, root, leaf, 0)?;
    let (tvars, parent_relid, parent_rel) = (ar[0], ar[1] as u32, ar[2]);
    let n = host.len_of(tvars)?;
    let mut mapped = 0i16;
    for i in 0..n {
        let v = host.nth_ptr(tvars, i)?;
        if v != 0 && host.node_tag(v)? == NT_VAR && host.var_head(v)?.attno == attno {
            mapped = (i + 1) as i16;
            break;
        }
    }
    if mapped == 0 || parent_relid == top {
        Ok(mapped)
    } else {
        run_top_attno_of(host, root, parent_rel, top, mapped)
    }
}

/// Maps a top partitioned table attribute down to a leaf (`sift_agg_leaf_attno_of`).
pub(crate) fn run_leaf_attno_of<H: PlanHost>(
    host: &H,
    root: u64,
    leaf: u64,
    top: u32,
    mut attno: i16,
) -> Result<i16, H::Error> {
    let ar = host.ext0(PT_APPEND_REL, root, leaf, 0)?;
    let (tvars, parent_relid, parent_rel) = (ar[0], ar[1] as u32, ar[2]);
    if parent_relid != top {
        attno = run_leaf_attno_of(host, root, parent_rel, top, attno)?;
    }
    if attno == 0 {
        return Ok(0);
    }
    let v = host.nth_ptr(tvars, (attno - 1) as usize)?;
    if v == 0 {
        Ok(0)
    } else {
        Ok(host.var_head(v)?.attno)
    }
}

/// Rewrites a leaf index's keys/expressions/predicates to parent attributes (`sift_agg_index_as_parent`).
pub(crate) fn run_index_as_parent<H: PlanHost>(
    host: &H,
    root: u64,
    leaf: u64,
    top: u32,
    ix: u64,
) -> Result<u64, H::Error> {
    let info = host.ext(
        PT_INDEX_AS_PARENT,
        root,
        leaf,
        1,
        &[u64::from(top), ix],
        &[],
        &mut [],
    )?;
    if info[0] == 0 {
        return Ok(0);
    }
    let as_parent = info[1];
    let ncols = info[2] as usize;
    let mut keys = Vec::with_capacity(ncols);
    for i in 0..ncols {
        let orig = host.ext0(PT_INDEX_AS_PARENT, ix, i as u64, 2)?[0] as i16;
        let mapped = run_top_attno_of(host, root, leaf, top, orig)?;
        if mapped == 0 && orig != 0 {
            return Ok(0);
        }
        keys.push(i32::from(mapped));
    }
    let _ = host.ext(PT_INDEX_AS_PARENT, as_parent, 0, 3, &[], &keys, &mut [])?;
    Ok(as_parent)
}

/// Builds the parent-to-leaf attribute map for a `sift_table` partition (`sift_agg_table_attnos`).
pub(crate) fn run_table_attnos<H: PlanHost>(
    host: &H,
    root: u64,
    leaf: u64,
    top: u64,
) -> Result<u64, H::Error> {
    let info = host.ext0(PT_ALLOC_ATTNOS, top, 0, 0)?;
    let (top_relid, max_attr) = (info[0] as u32, info[1] as i16);
    let mut atts = Vec::with_capacity(max_attr.max(0) as usize);
    let mut same = true;
    for a in 1..=max_attr {
        let la = run_leaf_attno_of(host, root, leaf, top_relid, a)?;
        same &= la == a;
        atts.push(i32::from(la));
    }
    if same {
        return Ok(0);
    }
    Ok(host.ext(PT_ALLOC_ATTNOS, 0, 0, 1, &[], &atts, &mut [])?[0])
}

fn add_leaves<H: PlanHost>(
    host: &H,
    root: u64,
    parent: u64,
    out: &mut Vec<u64>,
) -> Result<bool, H::Error> {
    let info = host.ext0(PT_LIVE_PARTS, root, parent, 0)?;
    if info[0] == 0 {
        return Ok(false);
    }
    let live = info[1];
    let mut idx = -1i32;
    loop {
        let nxt = host.next_member(live, idx)?;
        if nxt < 0 {
            break;
        }
        idx = nxt;
        let lr = host.ext0(PT_LIVE_PARTS, root, parent, idx + 1)?;
        match lr[0] {
            0 => continue, // dummy/null
            1 => {
                // sub-partitioned
                if !add_leaves(host, root, lr[1], out)? {
                    return Ok(false);
                }
            }
            2 => out.push(lr[1]), // plain leaf
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Collects all eligible live leaf partitions (`sift_agg_live_leaves`).
pub(crate) fn run_live_leaves<H: PlanHost>(
    host: &H,
    root: u64,
    parent: u64,
) -> Result<u64, H::Error> {
    let mut leaves = Vec::new();
    if !add_leaves(host, root, parent, &mut leaves)? {
        return Ok(0);
    }
    let mut list = 0u64;
    for l in leaves {
        list = host.push_ptr(list, l)?;
    }
    Ok(list)
}

type SigReadResult = Option<(Vec<u8>, u64, u64)>;

fn read_sig_bytes<H: PlanHost>(
    host: &H,
    src_ptr: u64,
    plan_ptr: u64,
    pg_derive: bool,
) -> Result<SigReadResult, H::Error> {
    let mut buf = vec![0u8; 4096];
    let r = host.ext(
        PT_BIND_SIG,
        src_ptr,
        plan_ptr,
        i32::from(pg_derive),
        &[],
        &[],
        &mut buf,
    )?;
    if r[0] == 0 {
        return Ok(None);
    }
    let sig_len = r[1] as usize;
    let (indexprs, indpred) = (r[2], r[3]);
    if sig_len == 0 {
        return Ok(Some((Vec::new(), indexprs, indpred)));
    }
    if sig_len <= buf.len() {
        buf.truncate(sig_len);
        return Ok(Some((buf, indexprs, indpred)));
    }
    let mut big = vec![0u8; sig_len];
    let _ = host.ext(PT_BIND_SIG, 0, 0, 2, &[], &[], &mut big)?;
    Ok(Some((big, indexprs, indpred)))
}

fn compiles_alike<H: PlanHost>(
    host: &H,
    cache: &mut PartSigCache,
    src_ptr: u64,
    layout: u64,
    pg_derive: bool,
    scratch_cx: u64,
) -> Result<bool, H::Error> {
    let old_cx = host.ext0(PT_CTX_OP, scratch_cx, 0, 1)?[0];
    let mut ok = false;
    if let Some((sig, indexprs, indpred)) = read_sig_bytes(host, src_ptr, 0, pg_derive)? {
        if let Some(cached) =
            cache.lookup(&sig, indexprs, indpred, |a, b| host.nodes_equal(a, b))?
        {
            ok = cached;
        } else {
            let cr = host.ext0(PT_COMPILE_LAYOUT, src_ptr, 0, 0)?;
            ok = cr[0] != 0 && host.nodes_equal(cr[1], layout)?;
            let copied = host.ext0(PT_BIND_SIG, indexprs, indpred, 3)?;
            cache.insert(sig, copied[0], copied[1], ok);
        }
    }
    let _ = host.ext0(PT_CTX_OP, old_cx, 0, 1)?;
    let _ = host.ext0(PT_CTX_OP, scratch_cx, 0, 2)?;
    Ok(ok)
}

fn source_alike<H: PlanHost>(
    host: &H,
    cache: &mut PartSigCache,
    leaf_srcs: &[u64],
    layout: u64,
    template: u64,
    pg_derive: bool,
    scratch_cx: u64,
) -> Result<Option<u64>, H::Error> {
    for pass in 0..2 {
        for &s in leaf_srcs {
            let same = host.ext0(PT_SAME_DEF, template, s, 0)?[0] != 0;
            if same == (pass == 0) && compiles_alike(host, cache, s, layout, pg_derive, scratch_cx)?
            {
                return Ok(Some(s));
            }
        }
    }
    Ok(None)
}

/// Multi-partition template compilation (`sift_agg_compile_partitions`).
pub(crate) fn run_compile_partitions<H: PlanHost>(
    host: &H,
    root: u64,
    parent: u64,
    leaves_list: u64,
    first_plan: u64,
) -> Result<bool, H::Error> {
    let nleaves = host.len_of(leaves_list)?;
    if nleaves == 0 || nleaves > usize::from(u16::MAX) {
        return Ok(false);
    }
    let old_cx = host.ext0(PT_CTX_OP, 0, 0, 0)?[0];
    let ls_cx = host.ext0(PT_CTX_OP, old_cx, 0, 4)?[0];
    let _ = host.ext0(PT_CTX_OP, ls_cx, 0, 1)?;

    let mut leaf_srcs: Vec<Vec<u64>> = Vec::with_capacity(nleaves);
    let mut leaf_rels: Vec<u64> = Vec::with_capacity(nleaves);
    for i in 0..nleaves {
        let leaf = host.nth_ptr(leaves_list, i)?;
        leaf_rels.push(leaf);
        let lr = host.ext0(PT_LEAF_SOURCES, root, leaf, 0)?;
        let nsrc = lr[0] as usize;
        let arr = lr[1];
        let mut kept = Vec::with_capacity(nsrc);
        for j in 0..nsrc {
            let sr = host.ext0(PT_LEAF_SOURCES, arr, j as u64, 1)?;
            let (sptr, is_table, ix) = (sr[0], sr[1] != 0, sr[2]);
            if is_table {
                let patt = run_table_attnos(host, root, leaf, parent)?;
                let _ = host.ext0(PT_LEAF_SOURCES, sptr, patt, 2)?;
                kept.push(sptr);
            } else if sr[3] != 0 {
                let pix = run_index_as_parent(
                    host,
                    root,
                    leaf,
                    host.ext0(PT_ALLOC_ATTNOS, parent, 0, 0)?[0] as u32,
                    ix,
                )?;
                if pix != 0 {
                    let _ = host.ext0(PT_LEAF_SOURCES, sptr, pix, 3)?;
                    kept.push(sptr);
                }
            }
        }
        if kept.is_empty() {
            let _ = host.ext0(PT_CTX_OP, old_cx, 0, 1)?;
            let _ = host.ext0(PT_CTX_OP, ls_cx, 0, 3)?;
            return Ok(false);
        }
        leaf_srcs.push(kept);
    }
    let _ = host.ext0(PT_CTX_OP, old_cx, 0, 1)?;
    let attempt_cx = host.ext0(PT_CTX_OP, old_cx, 1, 4)?[0];
    let scratch_cx = host.ext0(PT_CTX_OP, old_cx, 2, 4)?[0];

    let mut miss = 0usize;
    let mut matched_template = 0u64;
    let mut matched_srcs = vec![0u64; nleaves];

    'search: for pg in [false, true] {
        for &tmpl in &leaf_srcs[0] {
            let _ = host.ext0(PT_CTX_OP, attempt_cx, 0, 1)?;
            let mut ok = false;
            if let Some((sig, indexprs, indpred)) = read_sig_bytes(host, tmpl, first_plan, pg)? {
                let cr = host.ext0(PT_COMPILE_LAYOUT, tmpl, first_plan, 1)?;
                if cr[0] != 0 {
                    let layout = cr[1];
                    let mut cache = PartSigCache::new();
                    let copied = host.ext0(PT_BIND_SIG, indexprs, indpred, 3)?;
                    cache.insert(sig, copied[0], copied[1], true);
                    ok = true;
                    for step in 0..nleaves {
                        let k = leaf_visit_index(miss, step);
                        let chosen = if k == 0 {
                            Some(tmpl)
                        } else {
                            source_alike(
                                host,
                                &mut cache,
                                &leaf_srcs[k],
                                layout,
                                tmpl,
                                pg,
                                scratch_cx,
                            )?
                        };
                        if let Some(s) = chosen {
                            matched_srcs[k] = s;
                        } else {
                            miss = k;
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok {
                let pinfo = host.ext0(PT_ALLOC_ATTNOS, parent, 0, 0)?;
                let (top_relid, max_attr) = (pinfo[0] as u32, pinfo[1] as i16);
                let mut part_attnos = Vec::with_capacity(nleaves * (max_attr.max(0) as usize));
                for &leaf in &leaf_rels {
                    for a in 1..=max_attr {
                        part_attnos.push(i32::from(run_leaf_attno_of(
                            host, root, leaf, top_relid, a,
                        )?));
                    }
                }
                let _ = host.ext(
                    PT_FINALIZE_PART,
                    first_plan,
                    tmpl,
                    i32::from(max_attr),
                    &matched_srcs,
                    &part_attnos,
                    &mut [],
                )?;
                let _ = host.ext0(PT_CTX_OP, old_cx, 0, 1)?;
                matched_template = tmpl;
                break 'search;
            }
            let _ = host.ext0(PT_CTX_OP, old_cx, 0, 1)?;
            let _ = host.ext0(PT_CTX_OP, attempt_cx, 0, 2)?;
        }
    }

    let _ = host.ext0(PT_CTX_OP, scratch_cx, 0, 3)?;
    if matched_template == 0 {
        let _ = host.ext0(PT_CTX_OP, attempt_cx, 0, 3)?;
        let _ = host.ext0(PT_CTX_OP, ls_cx, 0, 3)?;
        return Ok(false);
    }
    let _ = host.ext(
        PT_FINALIZE_PART,
        first_plan,
        ls_cx,
        -1,
        &[leaves_list],
        &[],
        &mut [],
    )?;
    Ok(true)
}

/// Checks whether a relation is an eligible partitioned parent (`sift_agg_partitioned_rel_ok`).
pub(crate) fn run_partitioned_rel_ok<H: PlanHost>(
    host: &H,
    root: u64,
    rel: u64,
) -> Result<bool, H::Error> {
    Ok(host.ext0(PT_REL_OK, root, rel, 0)?[0] != 0)
}

/// Runs plain or partitioned fact-path emission (`sift_agg_fact_paths`).
pub(crate) fn run_fact_paths<H: PlanHost>(
    host: &H,
    root: u64,
    fact: u64,
    out: u64,
) -> Result<(), H::Error> {
    if run_partitioned_rel_ok(host, root, fact)? {
        let leaves = run_live_leaves(host, root, fact)?;
        let first_plan = host.ext0(PT_FACT_PLAIN, root, fact, 1)?[0];
        if run_compile_partitions(host, root, fact, leaves, first_plan)? {
            let _ = host.ext0(PT_FACT_PLAIN, first_plan, leaves, 2)?;
        }
        return Ok(());
    }
    let _ = host.ext0(PT_FACT_PLAIN, root, fact, 0)?;
    let _ = out;
    Ok(())
}

/// Checks `groups_end_with_partition` in safe Rust.
pub(crate) fn run_groups_end_with_partition<H: PlanHost>(
    host: &H,
    root: u64,
    parent: u64,
    spec: u64,
) -> Result<bool, H::Error> {
    let info = host.ext0(PT_GROUPS_END_INFO, root, parent, 0)?;
    let spec_ok = host.ext0(PT_GROUPS_END_INFO, spec, 0, 1)?[0] != 0;
    if !spec_ok || info[0] == 0 {
        return Ok(false);
    }
    let (partnatts, proc_gc, proc_tlist) = (info[1] as usize, info[2], info[3]);
    let ngc = host.len_of(proc_gc)?;
    for i in 0..partnatts {
        let pk = host.ext0(PT_GROUPS_END_INFO, parent, i as u64, 2)?;
        if pk[0] == 0 {
            return Ok(false);
        }
        let (key_expr, opf, pcoll) = (pk[1], pk[2] as u32, pk[3] as u32);
        let mut matched = false;
        for j in 0..ngc {
            let sgc = host.nth_ptr(proc_gc, j)?;
            let gr = host.ext0(PT_GROUPS_END_INFO, sgc, proc_tlist, 3)?;
            let (g_expr, eqop) = (gr[0], gr[1] as u32);
            if host.nodes_equal(g_expr, key_expr)?
                && host.br0(BR_CATALOG, u64::from(eqop), 2, opf as i32)?[1] != 0
            {
                let gcoll = host.br0(BR_NODE_META, g_expr, 0, 0)?[2] as u32;
                if gcoll == pcoll || host.br0(BR_CATALOG, u64::from(gcoll), 4, 0)?[1] != 0 {
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
