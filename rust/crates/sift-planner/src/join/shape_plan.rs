//! Pure-Rust join-shape construction, special-join algebra, reachability ordering,
//! dimension chaining, lookup cost modeling, and shape predicates (`src/agg/join/shape.c`).

use crate::join::order_plan::PG_JOIN_ANTI;
use crate::join::order_plan::PG_JOIN_FULL;
use crate::join::order_plan::PG_JOIN_LEFT;
use crate::join::order_plan::PG_JOIN_SEMI;
use crate::star_run_plan::star_preserves_dim;

pub const SHAPE_MAX_DIMS: usize = 16;

pub const SAGG_J_INNER_EQUI: u32 = 1;
pub const SAGG_J_LEFT_EQUI: u32 = 2;
pub const SAGG_J_SEMI_EQUI: u32 = 3;
pub const SAGG_J_ANTI_EQUI: u32 = 4;
pub const SAGG_J_RANGE_SMALL: u32 = 5;
pub const SAGG_J_RIGHT_EQUI: u32 = 6;
pub const SAGG_J_FULL_EQUI: u32 = 7;
pub(crate) const SAGG_J_RANGE_SEMI: u32 = 8;
pub(crate) const SAGG_J_RANGE_ANTI: u32 = 9;
pub(crate) const SAGG_J_RANGE_RIGHT: u32 = 10;
pub(crate) const SAGG_J_RIGHT_ANTI: u32 = 11;

/// Sorted set of PostgreSQL `Index` relids (handles arbitrary relids > 64).
#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct RelSet(sift_host::StackVec<u32, 16>);

fn sort_dedup(v: &mut sift_host::StackVec<u32, 16>) {
    v.as_mut_slice().sort_unstable();
    let mut w = 0usize;
    for r in 0..v.len() {
        if w == 0 || v[r] != v[w - 1] {
            v[w] = v[r];
            w += 1;
        }
    }
    v.truncate(w);
}

impl RelSet {
    pub fn from_slice(items: &[u32]) -> Self {
        let mut v = sift_host::StackVec::from_slice(items);
        sort_dedup(&mut v);
        Self(v)
    }

    pub fn singleton(r: u32) -> Self {
        let mut v = sift_host::StackVec::new();
        v.push(r);
        Self(v)
    }

    pub fn as_slice(&self) -> &[u32] {
        self.0.as_slice()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn singleton_member(&self) -> Option<u32> {
        (self.0.len() == 1).then(|| self.0[0])
    }

    pub fn contains(&self, r: u32) -> bool {
        self.0.as_slice().binary_search(&r).is_ok()
    }

    pub fn insert(&mut self, r: u32) {
        if let Err(pos) = self.0.as_slice().binary_search(&r) {
            let n = self.0.len();
            self.0.push(r);
            self.0.as_mut_slice()[pos..=n].rotate_right(1);
        }
    }

    pub fn remove(&mut self, r: u32) {
        if let Ok(pos) = self.0.as_slice().binary_search(&r) {
            let n = self.0.len();
            self.0.as_mut_slice()[pos..n].rotate_left(1);
            self.0.truncate(n - 1);
        }
    }

    pub(crate) fn is_subset(&self, other: &Self) -> bool {
        let mut j = 0usize;
        for &x in &self.0 {
            while j < other.0.len() && other.0[j] < x {
                j += 1;
            }
            if j >= other.0.len() || other.0[j] != x {
                return false;
            }
            j += 1;
        }
        true
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.0.len() && j < other.0.len() {
            match self.0[i].cmp(&other.0[j]) {
                core::cmp::Ordering::Equal => return true,
                core::cmp::Ordering::Less => i += 1,
                core::cmp::Ordering::Greater => j += 1,
            }
        }
        false
    }

    pub fn union(&self, other: &Self) -> Self {
        let mut out = self.0.clone();
        out.extend_from_slice(&other.0);
        sort_dedup(&mut out);
        Self(out)
    }

    pub(crate) fn union_assign(&mut self, other: &Self) {
        *self = self.union(other);
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = sift_host::StackVec::new();
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.0.len() && j < other.0.len() {
            match self.0[i].cmp(&other.0[j]) {
                core::cmp::Ordering::Equal => {
                    out.push(self.0[i]);
                    i += 1;
                    j += 1;
                }
                core::cmp::Ordering::Less => i += 1,
                core::cmp::Ordering::Greater => j += 1,
            }
        }
        Self(out)
    }

    pub fn difference(&self, other: &Self) -> Self {
        let mut out = sift_host::StackVec::with_capacity(self.0.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.0.len() {
            while j < other.0.len() && other.0[j] < self.0[i] {
                j += 1;
            }
            if j >= other.0.len() || other.0[j] != self.0[i] {
                out.push(self.0[i]);
            }
            i += 1;
        }
        Self(out)
    }

    pub(crate) fn difference_assign(&mut self, other: &Self) {
        *self = self.difference(other);
    }
}

/// Snapshot of one `SpecialJoinInfo` node.
#[derive(Clone, Debug)]
pub struct SpecialJoinDesc {
    pub jointype: i32,
    pub ojrelid: u32,
    pub min_lefthand: RelSet,
    pub min_righthand: RelSet,
    pub syn_lefthand: RelSet,
    pub syn_righthand: RelSet,
    pub commute_above_l: RelSet,
    pub commute_above_r: RelSet,
    pub commute_below_r: RelSet,
}

/// Snapshot of one base `RelOptInfo` referenced by `make_dims`.
#[derive(Clone, Debug)]
pub struct BaseRelDesc {
    pub relid: u32,
    pub is_func: bool,
    pub lateral_relids: RelSet,
    pub joined_to: RelSet,
}

/// Input to [`make_dims_plan`].
#[derive(Clone, Debug)]
pub struct MakeDimsInput {
    pub fact_relid: u32,
    pub elem_relid: u32,
    pub split_semi: bool,
    pub base: RelSet,
    pub outer_join_rels: RelSet,
    pub sjs: Vec<SpecialJoinDesc>,
    pub rels: Vec<BaseRelDesc>,
}

/// One resolved dimension from [`make_dims_plan`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuiltDim {
    pub rels: RelSet,
    pub mode: u32,
    pub closing: bool,
    pub ojrelid: u32,
    pub under: RelSet,
}

/// One `left_function_rel(root, pre_rels, sj)` call needed by C to materialize a
/// folded LEFT JOIN LATERAL dimension function.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LeftFuncJoinStep {
    pub sj_idx: u32,
    pub pre_rels: RelSet,
}

/// Output of [`make_dims_plan`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MakeDimsOutput {
    pub dims: Vec<BuiltDim>,
    pub elem_left: bool,
    pub elem_nest: RelSet,
    pub left_func_steps: Vec<LeftFuncJoinStep>,
}

fn find_rel(rels: &[BaseRelDesc], r: u32) -> Option<&BaseRelDesc> {
    rels.iter().find(|x| x.relid == r)
}

fn single_in(r: &RelSet, rest: &RelSet) -> bool {
    r.len() == 1 && r.is_subset(rest)
}

fn kept_in(l: &RelSet, rest: &RelSet) -> bool {
    single_in(l, rest) || l == rest
}

fn lateral_within(rels: &[BaseRelDesc], target: &RelSet, within: &RelSet) -> bool {
    for &r in target.as_slice() {
        if let Some(info) = find_rel(rels, r)
            && !info.lateral_relids.is_subset(within)
        {
            return false;
        }
    }
    true
}

fn inner_join_in(inp: &MakeDimsInput, sj_idx: usize, rest: &RelSet) -> bool {
    let sj = &inp.sjs[sj_idx];
    if sj.min_righthand.len() < 2
        || !sj.min_righthand.is_subset(rest)
        || sj.min_righthand != sj.syn_righthand
        || !lateral_within(&inp.rels, &sj.min_righthand, &sj.min_righthand)
    {
        return false;
    }
    for (oi, o) in inp.sjs.iter().enumerate() {
        if oi != sj_idx
            && o.min_lefthand
                .union(&o.min_righthand)
                .overlaps(&sj.syn_righthand)
        {
            return false;
        }
    }
    true
}

fn dim_function(rels: &[BaseRelDesc], rest: &RelSet, r: u32) -> bool {
    find_rel(rels, r).is_some_and(|info| {
        info.is_func && !info.lateral_relids.is_empty() && info.lateral_relids.is_subset(rest)
    })
}

fn dim_function_left_join(inp: &MakeDimsInput, sj: &SpecialJoinDesc, rest: &RelSet) -> bool {
    sj.jointype == PG_JOIN_LEFT
        && single_in(&sj.min_righthand, rest)
        && sj
            .min_righthand
            .singleton_member()
            .is_some_and(|r| dim_function(&inp.rels, rest, r))
}

fn commuted_rhs(inp: &MakeDimsInput, sj: &SpecialJoinDesc, rest: &RelSet) -> RelSet {
    let mut rhs = sj.syn_righthand.clone();
    if sj.commute_above_l.is_empty() && sj.commute_above_r.is_empty() {
        return rhs;
    }
    for (oi, o) in inp.sjs.iter().enumerate() {
        if (sj.commute_above_l.contains(o.ojrelid) || sj.commute_above_r.contains(o.ojrelid))
            && o.jointype == PG_JOIN_LEFT
            && o.commute_below_r.is_empty()
            && !dim_function_left_join(inp, o, rest)
            && (single_in(&o.min_righthand, rest) || inner_join_in(inp, oi, rest))
            && o.min_lefthand.is_subset(&rhs)
        {
            rhs.union_assign(&o.min_righthand);
        }
    }
    rhs
}

fn add_dim(dims: &mut Vec<BuiltDim>, rels: RelSet, mode: u32) -> bool {
    if dims.len() >= SHAPE_MAX_DIMS || dims.iter().any(|d| d.rels.overlaps(&rels)) {
        return false;
    }
    dims.push(BuiltDim {
        rels,
        mode,
        closing: false,
        ojrelid: 0,
        under: RelSet::default(),
    });
    true
}

fn preserved_dim(
    dims: &mut Vec<BuiltDim>,
    elem_relid: u32,
    rels: RelSet,
    mode: u32,
    sj: &SpecialJoinDesc,
    under: RelSet,
    closing: bool,
) -> bool {
    if elem_relid != 0
        && !sj
            .syn_lefthand
            .union(&sj.syn_righthand)
            .contains(elem_relid)
    {
        return false;
    }
    if !add_dim(dims, rels, mode) {
        return false;
    }
    if let Some(last) = dims.last_mut() {
        last.closing = closing;
        last.ojrelid = sj.ojrelid;
        last.under = under;
    }
    true
}

struct SpecialPreservedOrFactArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    dims: &'a0 mut Vec<BuiltDim>,
    elem_relid: u32,
    sj: &'a1 SpecialJoinDesc,
    fact: &'a2 RelSet,
    rest: &'a3 RelSet,
    mode: u32,
    closing_rel: &'a4 RelSet,
    closing_under: &'a5 RelSet,
    closing_match: bool,
}
fn special_preserved_or_fact(
    SpecialPreservedOrFactArgs {
        dims,
        elem_relid,
        sj,
        fact,
        rest,
        mode,
        closing_rel,
        closing_under,
        closing_match,
    }: SpecialPreservedOrFactArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    if closing_match {
        return preserved_dim(
            dims,
            elem_relid,
            closing_rel.clone(),
            mode,
            sj,
            closing_under.clone(),
            true,
        );
    }
    sj.min_righthand == *fact
        && kept_in(&sj.min_lefthand, rest)
        && preserved_dim(
            dims,
            elem_relid,
            sj.min_lefthand.clone(),
            mode,
            sj,
            sj.syn_righthand.clone(),
            false,
        )
}

fn special_dim(
    inp: &MakeDimsInput,
    dims: &mut Vec<BuiltDim>,
    sj_idx: usize,
    rest: &RelSet,
    funcs: &RelSet,
    func_ojs: &RelSet,
) -> bool {
    let sj = &inp.sjs[sj_idx];
    let fact = RelSet::singleton(inp.fact_relid);
    let l = &sj.min_lefthand;
    let r = &sj.min_righthand;
    let r_clean = r.difference(funcs).difference(func_ojs);
    let rest_clean = rest.difference(funcs);
    let before = rest.union(&fact);

    match sj.jointype {
        PG_JOIN_LEFT => {
            if single_in(&r_clean, &rest_clean) || inner_join_in(inp, sj_idx, rest) {
                if !add_dim(dims, r_clean, SAGG_J_LEFT_EQUI) {
                    return false;
                }
                if let Some(last) = dims.last_mut() {
                    last.ojrelid = sj.ojrelid;
                }
                return true;
            }
            let closing_ok = single_in(l, rest)
                && commuted_rhs(inp, sj, rest).intersect(&before) == before.difference(l);
            special_preserved_or_fact(SpecialPreservedOrFactArgs {
                dims,
                elem_relid: inp.elem_relid,
                sj,
                fact: &fact,
                rest,
                mode: SAGG_J_RIGHT_EQUI,
                closing_rel: l,
                closing_under: &sj.syn_righthand,
                closing_match: closing_ok,
            })
        }
        PG_JOIN_FULL => {
            let closing_ok =
                single_in(r, rest) && sj.syn_lefthand.intersect(&before) == before.difference(r);
            special_preserved_or_fact(SpecialPreservedOrFactArgs {
                dims,
                elem_relid: inp.elem_relid,
                sj,
                fact: &fact,
                rest,
                mode: SAGG_J_FULL_EQUI,
                closing_rel: r,
                closing_under: &sj.syn_lefthand,
                closing_match: closing_ok,
            })
        }
        PG_JOIN_ANTI => {
            let r_base = r.difference(&inp.outer_join_rels);
            if r_base == fact && single_in(l, rest) {
                return preserved_dim(
                    dims,
                    inp.elem_relid,
                    l.clone(),
                    SAGG_J_RIGHT_ANTI,
                    sj,
                    sj.syn_righthand.clone(),
                    false,
                );
            }
            r_base.is_subset(rest) && add_dim(dims, r.clone(), SAGG_J_ANTI_EQUI)
        }
        PG_JOIN_SEMI => {
            r.difference(&inp.outer_join_rels).is_subset(rest)
                && add_dim(dims, r.clone(), SAGG_J_SEMI_EQUI)
        }
        _ => false,
    }
}

fn under_semi(sjs: &[SpecialJoinDesc], sj_idx: usize) -> bool {
    let sj = &sjs[sj_idx];
    let rels = sj.min_lefthand.union(&sj.min_righthand);
    sjs.iter().enumerate().any(|(oi, o)| {
        oi != sj_idx
            && (o.jointype == PG_JOIN_SEMI || o.jointype == PG_JOIN_ANTI)
            && rels.is_subset(&o.min_righthand)
    })
}

fn elem_left_join(inp: &MakeDimsInput, sj_idx: usize, elem_nest: &mut RelSet) -> bool {
    let sj = &inp.sjs[sj_idx];
    if inp.elem_relid == 0
        || sj.jointype != PG_JOIN_LEFT
        || !sj.min_righthand.contains(inp.elem_relid)
    {
        return false;
    }
    let mut rest = sj.min_righthand.clone();
    rest.remove(inp.elem_relid);
    for (oi, o) in inp.sjs.iter().enumerate() {
        if oi != sj_idx
            && o.jointype == PG_JOIN_LEFT
            && o.syn_righthand.is_subset(&sj.min_righthand)
            && o.min_lefthand.is_subset(&sj.min_righthand)
        {
            rest.remove(o.ojrelid);
            rest.difference_assign(&o.syn_righthand);
        }
    }
    if !rest.is_empty() {
        return false;
    }
    let mut nest = sj.min_righthand.difference(&inp.outer_join_rels);
    nest.remove(inp.elem_relid);
    *elem_nest = nest;
    true
}

fn dim_filter(inp: &MakeDimsInput, sj: &SpecialJoinDesc, rest: &RelSet) -> bool {
    (sj.jointype == PG_JOIN_SEMI || sj.jointype == PG_JOIN_ANTI)
        && single_in(&sj.min_lefthand, rest)
        && sj.min_righthand.is_subset(rest)
        && lateral_within(
            &inp.rels,
            &sj.min_righthand,
            &sj.min_lefthand.union(&sj.min_righthand),
        )
}

fn joined_to(rels: &[BaseRelDesc], r: u32, reached: &RelSet) -> bool {
    find_rel(rels, r).is_some_and(|info| info.joined_to.overlaps(reached))
}

fn order_by_reach(inp: &MakeDimsInput, rs: &[u32]) -> Vec<u32> {
    let mut reached = RelSet::singleton(inp.fact_relid);
    if inp.elem_relid != 0 {
        reached.insert(inp.elem_relid);
    }
    let mut taken = vec![false; rs.len()];
    let mut out = Vec::with_capacity(rs.len());
    for _ in 0..rs.len() {
        let mut pick: Option<usize> = None;
        for (j, &rj) in rs.iter().enumerate() {
            if let Some(p) = pick
                && joined_to(&inp.rels, rs[p], &reached)
            {
                break;
            }
            if !taken[j] && (pick.is_none() || joined_to(&inp.rels, rj, &reached)) {
                pick = Some(j);
            }
        }
        if let Some(p) = pick {
            taken[p] = true;
            out.push(rs[p]);
            reached.insert(rs[p]);
        }
    }
    out
}

/// Complete pure-Rust implementation of `sift_agg_join_make_dims` (`shape.c`).
pub fn make_dims_plan(inp: &MakeDimsInput) -> Option<MakeDimsOutput> {
    let mut rest = inp.base.clone();
    rest.remove(inp.fact_relid);
    if inp.elem_relid != 0 {
        rest.remove(inp.elem_relid);
    }

    let mut funcs = RelSet::default();
    let mut ojs = RelSet::default();
    let mut func_ojs = RelSet::default();
    for (idx, sj) in inp.sjs.iter().enumerate() {
        if !sj.commute_below_r.is_empty() {
            return None;
        }
        if dim_function_left_join(inp, sj, &rest) {
            if !sj.commute_above_r.is_empty() {
                return None;
            }
            ojs.insert(idx as u32);
            func_ojs.insert(sj.ojrelid);
            if let Some(r) = sj.min_righthand.singleton_member() {
                funcs.insert(r);
            }
        }
    }

    let mut dims = Vec::new();
    let mut elem_left = false;
    let mut elem_nest = RelSet::default();
    let mut filters: Vec<usize> = Vec::new();
    let mut filtering = RelSet::default();

    for (idx, sj) in inp.sjs.iter().enumerate() {
        if ojs.contains(idx as u32) {
            continue;
        }
        if sj.jointype != PG_JOIN_LEFT && !sj.commute_above_r.is_subset(&func_ojs) {
            return None;
        }
        if elem_left_join(inp, idx, &mut elem_nest) {
            if elem_left {
                return None;
            }
            elem_left = true;
        } else if under_semi(&inp.sjs, idx) {
            continue;
        } else if !inp.split_semi && dim_filter(inp, sj, &rest) {
            filters.push(idx);
            filtering.union_assign(&sj.min_righthand);
        } else if !special_dim(inp, &mut dims, idx, &rest, &funcs, &func_ojs) {
            return None;
        }
    }

    for d in &dims {
        rest.difference_assign(&d.rels);
    }

    if !filters.is_empty() {
        let mut rem = Vec::new();
        let mut rem_f = RelSet::default();
        for fi in filters {
            let sj = &inp.sjs[fi];
            let mut attached = false;
            for d in &mut dims {
                if star_preserves_dim(d.mode)
                    && sj.min_lefthand.is_subset(&d.rels)
                    && sj.min_righthand.is_subset(&rest)
                    && !sj.min_lefthand.overlaps(&filtering)
                {
                    d.rels.union_assign(&sj.min_righthand);
                    rest.difference_assign(&sj.min_righthand);
                    attached = true;
                    break;
                }
            }
            if !attached {
                rem.push(fi);
                rem_f.union_assign(&sj.min_righthand);
            }
        }
        filters = rem;
        filtering = rem_f;
    }

    for &fi in &filters {
        let sj = &inp.sjs[fi];
        if !sj.min_lefthand.is_subset(&rest) || sj.min_lefthand.overlaps(&filtering) {
            return None;
        }
    }
    if !filtering.is_subset(&rest) {
        return None;
    }

    rest.difference_assign(&filtering);
    rest.difference_assign(&funcs);
    let mut new_funcs = Vec::new();
    for &r in rest.as_slice() {
        if dim_function(&inp.rels, &rest, r) {
            new_funcs.push(r);
        }
    }
    for r in new_funcs {
        funcs.insert(r);
    }
    rest.difference_assign(&funcs);

    let rs: Vec<u32> = rest.as_slice().to_vec();
    if dims.len() + rs.len() > SHAPE_MAX_DIMS {
        return None;
    }
    let ordered = order_by_reach(inp, &rs);
    let mut inner: Vec<BuiltDim> = Vec::with_capacity(ordered.len());
    for r in ordered {
        let mut rels = RelSet::singleton(r);
        for &fi in &filters {
            let sj = &inp.sjs[fi];
            if sj.min_lefthand.contains(r) {
                rels.union_assign(&sj.min_righthand);
            }
        }
        inner.push(BuiltDim {
            rels,
            mode: SAGG_J_INNER_EQUI,
            closing: false,
            ojrelid: 0,
            under: RelSet::default(),
        });
    }
    inner.extend(dims);
    let mut all_dims = inner;

    if let Some(p) = (0..all_dims.len().saturating_sub(1))
        .find(|&i| star_preserves_dim(all_dims[i].mode) && all_dims[i].closing)
    {
        let keep = all_dims.remove(p);
        all_dims.push(keep);
    }

    if all_dims.is_empty() && inp.elem_relid == 0 {
        return None;
    }

    let mut left_func_steps = Vec::new();
    for &r in funcs.as_slice() {
        let sj_idx = inp
            .sjs
            .iter()
            .enumerate()
            .find(|&(i, sj)| ojs.contains(i as u32) && sj.min_righthand.contains(r))
            .map(|(i, _)| i);
        let lat = find_rel(&inp.rels, r)
            .map(|x| &x.lateral_relids)
            .cloned()
            .unwrap_or_default();
        let d = all_dims.iter_mut().find(|d| lat.is_subset(&d.rels))?;
        if d.mode != SAGG_J_INNER_EQUI && d.mode != SAGG_J_LEFT_EQUI {
            return None;
        }
        if let Some(si) = sj_idx {
            let sj = &inp.sjs[si];
            if !sj.commute_below_r.is_empty()
                && (d.ojrelid == 0 || sj.commute_below_r != RelSet::singleton(d.ojrelid))
            {
                return None;
            }
            left_func_steps.push(LeftFuncJoinStep {
                sj_idx: si as u32,
                pre_rels: d.rels.clone(),
            });
            d.rels.insert(r);
            d.rels.insert(sj.ojrelid);
        } else {
            d.rels.insert(r);
        }
    }

    Some(MakeDimsOutput {
        dims: all_dims,
        elem_left,
        elem_nest,
        left_func_steps,
    })
}
