//! Safe-Rust implementation of general multi-dimension join shape analysis,
//! equivalence-class keying, join clause placement, lookup necessity, and
//! preserved-side validation (`src/agg/join/plan.c`).

use crate::dim_guard::{
    MODE_INNER_EQUI, MODE_LEFT_EQUI, MODE_RIGHT_EQUI, MODE_SEMI_EQUI, mode_filters, mode_is_period,
    mode_keeps_fact, mode_preserves_dim,
};
use crate::star::cost::STAR_MAX_DIMS;
use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::NUMERICOID;

/// Role constants matching `src/agg/ffi.h`.
pub const ROLE_FACT: i32 = -2;
pub const ROLE_ELEM: i32 = -1;
pub const ROLE_NONE: i32 = -3;

/// `JoinDimIr::flags` bits.
pub const JDF_HAS_ON: u32 = 1 << 0;
pub(crate) const JDF_LATERAL: u32 = 1 << 1;
pub const JDF_CLOSING: u32 = 1 << 2;
pub const JDF_IS_BASEREL: u32 = 1 << 3;
pub const JDF_REL_OK: u32 = 1 << 4;
pub(crate) const JDF_PUSH_SMALL_SIDE: u32 = 1 << 5;
pub const JDF_KEY_NEEDS_LOOKUP: u32 = 1 << 6;

/// `JoinShapeIr::flags` bits.
pub const JSF_SEMI: u32 = 1 << 0;
pub(crate) const JSF_HAS_SUB_QUAL: u32 = 1 << 1;
pub const JSF_HAS_RESID: u32 = 1 << 2;
pub(crate) const JSF_HAS_SPLITS: u32 = 1 << 3;
pub(crate) const JSF_HAS_TEST_DIMS: u32 = 1 << 4;
pub(crate) const JSF_HAS_PREAGG: u32 = 1 << 5;
pub(crate) const JSF_ROWS: u32 = 1 << 6;
pub const JSF_HAS_AGGS: u32 = 1 << 7;
pub const JSF_ELEM_NEST_OK: u32 = 1 << 8;
pub const JSF_OUTER_COVERED_OK: u32 = 1 << 9;

/// Fixed 256-bit relation bitmask mirroring PostgreSQL `Relids`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RelMask {
    pub w: [u64; 4],
}

impl RelMask {
    #[inline]
    pub const fn empty() -> Self {
        Self { w: [0; 4] }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        let [w0, w1, w2, w3] = self.w;
        (w0 | w1 | w2 | w3) == 0
    }

    #[inline]
    pub(crate) const fn is_member(&self, rti: u32) -> bool {
        if rti >= 256 {
            return false;
        }
        ((self.w[(rti >> 6) as usize] >> (rti & 63)) & 1) != 0
    }

    #[inline]
    pub const fn union(&self, other: &Self) -> Self {
        let [a0, a1, a2, a3] = self.w;
        let [b0, b1, b2, b3] = other.w;
        Self {
            w: [a0 | b0, a1 | b1, a2 | b2, a3 | b3],
        }
    }

    #[inline]
    pub const fn difference(&self, other: &Self) -> Self {
        let [a0, a1, a2, a3] = self.w;
        let [b0, b1, b2, b3] = other.w;
        Self {
            w: [a0 & !b0, a1 & !b1, a2 & !b2, a3 & !b3],
        }
    }

    #[inline]
    pub const fn overlaps(&self, other: &Self) -> bool {
        let [a0, a1, a2, a3] = self.w;
        let [b0, b1, b2, b3] = other.w;
        ((a0 & b0) | (a1 & b1) | (a2 & b2) | (a3 & b3)) != 0
    }

    #[inline]
    pub const fn is_subset(&self, sup: &Self) -> bool {
        let [a0, a1, a2, a3] = self.w;
        let [b0, b1, b2, b3] = sup.w;
        ((a0 & !b0) | (a1 & !b1) | (a2 & !b2) | (a3 & !b3)) == 0
    }

    #[inline]
    pub const fn count(&self) -> u32 {
        let [w0, w1, w2, w3] = self.w;
        w0.count_ones() + w1.count_ones() + w2.count_ones() + w3.count_ones()
    }

    #[inline]
    pub(crate) const fn is_singleton(&self) -> bool {
        self.count() == 1
    }

    #[inline]
    pub(crate) const fn is_multiple(&self) -> bool {
        self.count() >= 2
    }

    pub(crate) fn for_each(&self, mut f: impl FnMut(u32)) {
        for (wi, &word_init) in self.w.iter().enumerate() {
            let mut word = word_init;
            while word != 0 {
                let tz = word.trailing_zeros();
                f(((wi as u32) << 6) + tz);
                word &= word - 1;
            }
        }
    }
}

/// Dimension metadata in `JoinShapeIr`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JoinDimIr {
    pub rels: RelMask,
    pub under: RelMask,
    pub ojrelid: u32,
    pub mode: u8,
    pub nkeys: u8,
    pub flags: u32,
}

/// Compact join shape snapshot mirroring `SiftAggJoinShape`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JoinShapeIr {
    pub fact_relid: u32,
    pub elem_relid: u32,
    pub test_elem_relids: [u32; 16],
    pub n_test_elems: u32,
    pub nd: u32,
    pub nmain: u32,
    pub flags: u32,
    pub dims: [JoinDimIr; STAR_MAX_DIMS],
}

impl JoinShapeIr {
    #[inline]
    pub(crate) fn nd_usize(&self) -> usize {
        (self.nd as usize).min(STAR_MAX_DIMS)
    }

    #[inline]
    pub(crate) fn eff_nmain(&self) -> usize {
        let nd = self.nd_usize();
        if (self.flags & (JSF_SEMI | JSF_HAS_TEST_DIMS)) != 0 {
            (self.nmain as usize).min(nd)
        } else {
            nd
        }
    }

    /// Role of `relid`: `ROLE_FACT`, `ROLE_ELEM`, `0..nd`, or `ROLE_NONE`.
    pub fn role_of_rel(&self, relid: u32) -> i32 {
        if relid == self.fact_relid {
            return ROLE_FACT;
        }
        if self.elem_relid != 0 && relid == self.elem_relid {
            return ROLE_ELEM;
        }
        let nt = (self.n_test_elems as usize).min(self.test_elem_relids.len());
        for &tr in &self.test_elem_relids[..nt] {
            if tr != 0 && relid == tr {
                return ROLE_ELEM;
            }
        }
        for i in 0..self.nd_usize() {
            if self.dims[i].rels.is_member(relid) {
                return i as i32;
            }
        }
        ROLE_NONE
    }

    /// Latest role among all varnos in `vars` (`sift_agg_join_expr_role`).
    pub fn expr_role(&self, vars: &RelMask, has_bad_level: bool, has_agg_or_win: bool) -> i32 {
        if has_agg_or_win || has_bad_level || vars.is_empty() {
            return ROLE_NONE;
        }
        let mut role = ROLE_FACT;
        let mut bad = false;
        vars.for_each(|rti| {
            let r = self.role_of_rel(rti);
            if r == ROLE_NONE {
                bad = true;
            } else if r > role {
                role = r;
            }
        });
        if bad { ROLE_NONE } else { role }
    }

    /// Single role shared by every varno in `vars`, or `ROLE_NONE` (`single_role`).
    pub fn single_role(&self, vars: &RelMask, has_bad_level: bool) -> i32 {
        if has_bad_level || vars.is_empty() {
            return ROLE_NONE;
        }
        let mut role = ROLE_NONE;
        let mut bad = false;
        vars.for_each(|rti| {
            let r = self.role_of_rel(rti);
            if r == ROLE_NONE || (role != ROLE_NONE && r != role) {
                bad = true;
            } else {
                role = r;
            }
        });
        if bad { ROLE_NONE } else { role }
    }

    /// True when `rels` is a subset of one dimension's rels (`within_one_dim`).
    pub fn within_one_dim(&self, rels: &RelMask) -> bool {
        for i in 0..self.nd_usize() {
            if rels.is_subset(&self.dims[i].rels) {
                return true;
            }
        }
        false
    }

    /// True when every relation in `rels` is fact, elem, or an INNER dim (`computed_class_ok`).
    pub(crate) fn computed_class_ok(&self, rels: &RelMask) -> bool {
        let mut ok = true;
        rels.for_each(|rti| {
            let r = self.role_of_rel(rti);
            if r == ROLE_NONE || (r >= 0 && self.dims[r as usize].mode != MODE_INNER_EQUI) {
                ok = false;
            }
        });
        ok
    }

    /// Last dimension index whose rels overlap `rels`, or `-1` (`dim_of_rels`).
    pub(crate) fn dim_of_rels(&self, rels: &RelMask) -> i32 {
        let mut last = -1i32;
        for i in 0..self.nd_usize() {
            if self.dims[i].rels.overlaps(rels) {
                last = i as i32;
            }
        }
        last
    }

    /// True if any semi/anti dimension overlaps `rels` (`matches_once`).
    pub(crate) fn matches_once(&self, rels: &RelMask) -> bool {
        for i in 0..self.nd_usize() {
            if mode_filters(self.dims[i].mode) && self.dims[i].rels.overlaps(rels) {
                return true;
            }
        }
        false
    }

    /// Dimension index an ON clause belongs to, or `-1` (`on_dim`).
    pub(crate) fn on_dim(&self, req: &RelMask, clause: &RelMask, outer: &RelMask) -> i32 {
        let req_d = self.dim_of_rels(req);
        let mut last = if !outer.is_empty() {
            self.dim_of_rels(&req.difference(outer))
        } else {
            -1
        };
        if last < 0
            || (req_d >= 0
                && mode_preserves_dim(self.dims[req_d as usize].mode)
                && self.dims[req_d as usize].rels.overlaps(outer))
        {
            last = req_d;
        }
        if last < 0 || last < self.dim_of_rels(clause) {
            return -1;
        }
        let d = &self.dims[last as usize];
        if (!mode_preserves_dim(d.mode) && d.rels.overlaps(outer))
            || (!mode_keeps_fact(d.mode) && !mode_preserves_dim(d.mode) && !mode_filters(d.mode))
        {
            return -1;
        }
        last
    }

    /// Preserved RIGHT/FULL join a pushed-down filter belongs under (`preserved_over`).
    /// Returns `-1` for none, `-2` if a later dim is needed, else dim index.
    pub(crate) fn preserved_over(&self, req: &RelMask, clause: &RelMask) -> i32 {
        let need = self.dim_of_rels(clause);
        if clause.is_empty() {
            return -1;
        }
        for i in 0..self.nd_usize() {
            let d = &self.dims[i];
            if mode_preserves_dim(d.mode)
                && clause.is_subset(&d.under)
                && !clause.is_member(d.ojrelid)
                && !req.is_member(d.ojrelid)
            {
                return if need > i as i32 { -2 } else { i as i32 };
            }
        }
        -1
    }
}

/// Member descriptor extracted from an `EquivalenceClass`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EcMemberIr {
    pub var_in_base: RelMask,
    pub role: i32,
    pub dim_key_role: i32,
    pub single_role: i32,
    pub is_plain_var: bool,
    pub probe_pgexpr_ok: bool,
    pub matches_probe_later: bool,
}

/// Evaluates an `EquivalenceClass` (`equivalence_keys` + `class_keyed`).
///
/// Returns `(action, probe_idx, probe_role)`:
/// - `0`: reject
/// - `1`: skip (not multi-rel or within one dim)
/// - `2`: send `ec_sources` to `sh->resid` (computed/fallback class)
/// - `3`: add keys for every valid dim member (probe is `probe_idx`)
pub fn eval_equivalence_class(
    shape: &JoinShapeIr,
    std_ec_ops: bool,
    members: &[EcMemberIr],
    key_dims_out: &mut [i32],
    key_mems_out: &mut [i32],
) -> (u8, i32, i32, usize) {
    if members.len() < 2 {
        return (1, -1, ROLE_NONE, 0);
    }
    let mut rels = RelMask::empty();
    let mut probe_idx = -1i32;
    let mut probe_role = ROLE_NONE;
    let mut ncolumns = 0i32;
    for (i, m) in members.iter().enumerate() {
        rels = rels.union(&m.var_in_base);
        if m.role == ROLE_NONE {
            continue;
        }
        if m.role < 0 {
            ncolumns += 1;
        }
        if probe_idx < 0 || m.role < probe_role {
            probe_idx = i as i32;
            probe_role = m.role;
        }
    }
    if !rels.is_multiple() || shape.within_one_dim(&rels) {
        return (1, -1, ROLE_NONE, 0);
    }
    let probe_ok = probe_idx >= 0 && {
        let pm = members[probe_idx as usize];
        ncolumns <= 1 && (pm.is_plain_var || (probe_role < 0 && pm.probe_pgexpr_ok))
    };
    let keyed_ok = if probe_ok && std_ec_ops {
        let mut keyed = 1u32 << ((probe_role - ROLE_NONE) as u32);
        let mut rest = 0u32;
        let mut ok = true;
        for (i, m) in members.iter().enumerate() {
            if m.var_in_base.is_empty() || i as i32 == probe_idx || m.matches_probe_later {
                continue;
            }
            if m.dim_key_role >= 0 && m.dim_key_role != probe_role {
                keyed |= 1u32 << ((m.dim_key_role - ROLE_NONE) as u32);
            } else if m.single_role == ROLE_NONE {
                ok = false;
                break;
            } else {
                rest |= 1u32 << ((m.single_role - ROLE_NONE) as u32);
            }
        }
        ok && (rest & !keyed) == 0
    } else {
        false
    };
    if !probe_ok || !std_ec_ops || !keyed_ok {
        return if shape.computed_class_ok(&rels) {
            (2, probe_idx, probe_role, 0)
        } else {
            (0, -1, ROLE_NONE, 0)
        };
    }
    let mut nout = 0usize;
    for (i, m) in members.iter().enumerate() {
        let d = m.dim_key_role;
        if d < 0 || d == probe_role {
            continue;
        }
        let mode = shape.dims[d as usize].mode;
        if mode != MODE_INNER_EQUI && mode != MODE_SEMI_EQUI {
            return (0, probe_idx, probe_role, 0);
        }
        if nout < key_dims_out.len() && nout < key_mems_out.len() {
            key_dims_out[nout] = d;
            key_mems_out[nout] = i as i32;
            nout += 1;
        }
    }
    (3, probe_idx, probe_role, nout)
}

/// Checks clause level eligibility (`sift_agg_join_clause_level_ok`).
#[inline]
pub(crate) const fn join_clause_level_ok(is_pushed_down: bool, mode: u8) -> bool {
    mode == MODE_SEMI_EQUI || is_pushed_down == (mode == MODE_INNER_EQUI)
}

#[derive(Debug)]
pub struct JoinCanPlaceKeyArgs<'a0, 'a1, 'a2, 'a3> {
    pub shape: &'a0 JoinShapeIr,
    pub is_pushed_down: bool,
    pub req: &'a1 RelMask,
    pub clause: &'a2 RelMask,
    pub outer: &'a3 RelMask,
    pub probe_role: i32,
    pub probe_ok: bool,
    pub dim_d: i32,
}
/// Validates a single `(probe_role, dim_d)` candidate for `place_key`.
pub fn join_can_place_key(
    JoinCanPlaceKeyArgs {
        shape,
        is_pushed_down,
        req,
        clause,
        outer,
        probe_role,
        probe_ok,
        dim_d,
    }: JoinCanPlaceKeyArgs<'_, '_, '_, '_>,
) -> bool {
    if dim_d < 0
        || dim_d as usize >= shape.nd_usize()
        || mode_is_period(shape.dims[dim_d as usize].mode)
        || probe_role == ROLE_NONE
        || probe_role >= dim_d
    {
        return false;
    }
    if !is_pushed_down && shape.on_dim(req, clause, outer) != dim_d {
        return false;
    }
    if is_pushed_down
        && shape.dims[dim_d as usize].mode == MODE_SEMI_EQUI
        && shape.dim_of_rels(req) != dim_d
    {
        return false;
    }
    probe_ok && join_clause_level_ok(is_pushed_down, shape.dims[dim_d as usize].mode)
}

/// Classifies a non-key join clause for `place_other` / `place_on`.
///
/// Returns `(action, dim)`:
/// - `0`: reject
/// - `1`: skip (const-true ON clause)
/// - `2`: append to `sh->dim[dim].on`
/// - `3`: append to `sh->resid`
pub fn classify_other_clause(
    shape: &JoinShapeIr,
    is_pushed_down: bool,
    is_const_true: bool,
    may_raise: bool,
    req: &RelMask,
    clause: &RelMask,
    outer: &RelMask,
) -> (u8, i32) {
    if !is_pushed_down {
        let d = shape.on_dim(req, clause, outer);
        if d < 0 {
            return (0, -1);
        }
        return if is_const_true { (1, d) } else { (2, d) };
    }
    if shape.matches_once(req) {
        let d = shape.on_dim(req, clause, outer);
        if d >= 0 && shape.dims[d as usize].mode == MODE_SEMI_EQUI {
            return (2, d);
        }
        return (0, -1);
    }
    let d = shape.preserved_over(req, clause);
    if d == -1 {
        (3, -1)
    } else if d >= 0 && shape.dims[d as usize].mode == MODE_RIGHT_EQUI && !may_raise {
        (2, d)
    } else {
        (0, -1)
    }
}

/// Validates element types of `jsonb_build_array(...) = jsonb_build_array(...)`.
pub fn jsonb_array_key_types_ok(
    a_types: &[u32],
    b_types: &[u32],
    date_ts_pair: &[bool],
    types_agree: &[bool],
) -> bool {
    let n = a_types.len();
    if n != b_types.len() || n != date_ts_pair.len() || n != types_agree.len() {
        return false;
    }
    for i in 0..n {
        let at = a_types[i];
        let bt = b_types[i];
        if matches!(at, FLOAT4OID | FLOAT8OID | NUMERICOID)
            || matches!(bt, FLOAT4OID | FLOAT8OID | NUMERICOID)
            || date_ts_pair[i]
            || !types_agree[i]
        {
            return false;
        }
    }
    true
}

/// Returns true iff a key class/type is integer-pushable (`int_key`).
#[inline]
pub const fn join_int_key(cls: u32, typid: u32) -> bool {
    (cls == SAGG_C_I32 || cls == SAGG_C_I64) && typid != NUMERICOID
}

fn needs_lookup(shape: &JoinShapeIr) -> bool {
    if shape.elem_relid != 0
        || (shape.flags & (JSF_HAS_RESID | JSF_HAS_SPLITS | JSF_HAS_TEST_DIMS)) != 0
    {
        return true;
    }
    let rows = (shape.flags & JSF_ROWS) != 0;
    let has_aggs = (shape.flags & JSF_HAS_AGGS) != 0;
    let has_preagg = (shape.flags & JSF_HAS_PREAGG) != 0;
    for i in 0..shape.nd_usize() {
        let d = &shape.dims[i];
        if (d.flags & (JDF_LATERAL | JDF_HAS_ON | JDF_KEY_NEEDS_LOOKUP)) != 0
            || d.nkeys == 0
            || (d.flags & JDF_IS_BASEREL) == 0
            || (d.mode == MODE_INNER_EQUI && !d.rels.is_singleton())
            || (d.flags & JDF_REL_OK) == 0
        {
            return true;
        }
        if d.mode == MODE_SEMI_EQUI
            && (rows
                || shape.nd > 1
                || d.nkeys > 1
                || !has_aggs
                || !d.rels.is_singleton()
                || (d.flags & JDF_PUSH_SMALL_SIDE) == 0
                || has_preagg)
        {
            return true;
        }
        if d.mode != MODE_INNER_EQUI && d.mode != MODE_LEFT_EQUI && d.mode != MODE_SEMI_EQUI {
            return true;
        }
    }
    false
}

fn pairs_ok(shape: &JoinShapeIr) -> bool {
    for i in 0..shape.nd_usize() {
        let d = &shape.dims[i];
        if mode_is_period(d.mode) && (d.nkeys == 0 || (d.flags & JDF_HAS_ON) != 0) {
            return false;
        }
    }
    true
}

fn preserved_ok(shape: &JoinShapeIr, resid_vars: &[RelMask]) -> bool {
    let nmain = shape.eff_nmain();
    let semi = (shape.flags & JSF_SEMI) != 0;
    let has_sub_qual = (shape.flags & JSF_HAS_SUB_QUAL) != 0;
    for i in 0..shape.nd_usize() {
        let d = &shape.dims[i];
        if mode_preserves_dim(d.mode) {
            let last_pres = i + 1 == nmain
                && (0..nmain).all(|j| j == i || !mode_preserves_dim(shape.dims[j].mode));
            let reads_resid = resid_vars
                .iter()
                .any(|rv| rv.overlaps(&d.rels) || rv.is_member(d.ojrelid));
            return i < nmain
                && (nmain == 1 || ((d.flags & JDF_CLOSING) != 0 && last_pres))
                && !(semi && (!has_sub_qual || reads_resid));
        }
    }
    true
}

fn semi_resid_ok(shape: &JoinShapeIr, resid_vars: &[RelMask]) -> bool {
    let nmain = shape.nmain as usize;
    for rv in resid_vars {
        let mut sub = shape.elem_relid != 0 && rv.is_member(shape.elem_relid);
        for d in nmain..shape.nd_usize() {
            sub |= rv.overlaps(&shape.dims[d].rels);
        }
        if !sub {
            return false;
        }
    }
    true
}

/// Final join-shape validation (`pairs_ok && needs_lookup && preserved_ok &&
/// semi_resid_ok && elem_nest_ok && splits/resid && outer_covered_ok`).
pub fn validate_join_shape(shape: &JoinShapeIr, resid_vars: &[RelMask]) -> bool {
    let semi = (shape.flags & JSF_SEMI) != 0;
    let has_sub = (shape.flags & JSF_HAS_SUB_QUAL) != 0;
    let has_splits = (shape.flags & JSF_HAS_SPLITS) != 0;
    let has_resid = (shape.flags & JSF_HAS_RESID) != 0;
    let elem_nest_ok = (shape.flags & JSF_ELEM_NEST_OK) != 0;
    let outer_cov_ok = (shape.flags & JSF_OUTER_COVERED_OK) != 0;
    pairs_ok(shape)
        && needs_lookup(shape)
        && preserved_ok(shape, resid_vars)
        && (!semi || ((shape.nmain == 1 || has_sub) && semi_resid_ok(shape, resid_vars)))
        && elem_nest_ok
        && (!has_splits || !has_resid)
        && outer_cov_ok
}

/// Checks whether a dimension is eligible for lead-key pruning (`key_prune`).
#[inline]
pub const fn join_key_prune_eligible(
    lateral: bool,
    mode: u8,
    has_elem: bool,
    has_on: bool,
) -> bool {
    if lateral {
        return false;
    }
    mode == MODE_INNER_EQUI
        || mode == MODE_SEMI_EQUI
        || (mode == MODE_RIGHT_EQUI && !has_elem && !has_on)
}

/// Adjusts total lookup cost in `join_add`.
pub fn join_add_total_cost(
    base_xt: f64,
    has_elem: bool,
    elem_cost: f64,
    topk: u32,
    child_total_costs: &[f64],
    child_dim_costs: &[f64],
) -> f64 {
    let mut xt = base_xt;
    if has_elem {
        xt += elem_cost;
    }
    if topk > 0 {
        let n = child_total_costs.len().min(child_dim_costs.len());
        for i in 0..n {
            xt += child_total_costs[i] - child_dim_costs[i];
        }
    }
    xt
}

/// Checks whether a raising fact qual costs less than `sub_qual` (`join_clauses`).
#[inline]
pub fn join_subqual_cost_ok(
    sub_startup: f64,
    sub_per_tuple: f64,
    q_startup: f64,
    q_per_tuple: f64,
) -> bool {
    q_startup + q_per_tuple < sub_startup + sub_per_tuple
}
