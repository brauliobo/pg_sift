//! Pure-Rust shared-dimension lookup cache, canonical PG `nodeToString` normalizer,
//! and plan-canonicalization eligibility rules (`src/agg/join/shared_dim.c`).

use crate::join::shape_plan::SAGG_J_ANTI_EQUI;
use crate::join::shape_plan::SAGG_J_RANGE_ANTI;
use crate::join::shape_plan::SAGG_J_RANGE_SEMI;
use crate::join::shape_plan::SAGG_J_SEMI_EQUI;
use crate::star_run_plan::{star_is_period, star_preserves_dim};

pub const SHARED_DIM_MAX_KEYS: usize = 8;
pub const SHARED_DIM_MAX_PAY: usize = 16;

/// Pure-Rust mirror of the matching-relevant fields of `SiftStarShape`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SharedDimShape {
    pub mode: u32,
    pub nkeys: i32,
    pub null_safe: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
    pub kcls: [u32; SHARED_DIM_MAX_KEYS],
    pub npay: i32,
    pub pcls: [u32; SHARED_DIM_MAX_PAY],
    pub pwidth: [u8; SHARED_DIM_MAX_PAY],
    pub on: bool,
    pub budget: u64,
}

#[inline]
const fn star_filters(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_SEMI_EQUI | SAGG_J_ANTI_EQUI | SAGG_J_RANGE_SEMI | SAGG_J_RANGE_ANTI
    )
}

#[inline]
const fn is_dedup_shape(sh: &SharedDimShape) -> bool {
    star_filters(sh.mode) && !sh.on && !star_is_period(sh.mode) && sh.npay == 0
}

/// Strips `:location <int>`, `:varnosyn <int>`, and `:varattnosyn <int>` outside
/// quoted strings and `[...]` byte-array literals so `nodeToString` matches PG `equal()`.
pub fn normalize_node_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    let mut bracket_depth = 0usize;
    let mut in_quote = false;

    while i < n {
        let b = bytes[i];
        if in_quote {
            out.push(b as char);
            if b == b'\\' && i + 1 < n {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'"' {
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quote = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'[' {
            bracket_depth += 1;
            out.push('[');
            i += 1;
            continue;
        }
        if b == b']' {
            bracket_depth = bracket_depth.saturating_sub(1);
            out.push(']');
            i += 1;
            continue;
        }
        if bracket_depth == 0 && b == b':' {
            let rest = &raw[i..];
            let skip_key = if rest.starts_with(":location ") {
                Some(":location ".len())
            } else if rest.starts_with(":varnosyn ") {
                Some(":varnosyn ".len())
            } else if rest.starts_with(":varattnosyn ") {
                Some(":varattnosyn ".len())
            } else {
                None
            };
            if let Some(klen) = skip_key {
                let mut j = i + klen;
                if j < n && bytes[j] == b'-' {
                    j += 1;
                }
                while j < n && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if out.ends_with(' ') && j < n && bytes[j] == b' ' {
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        out.push(b as char);
        i += 1;
    }
    out
}

#[derive(Clone, Debug)]
struct SharedDimEntry {
    id: u64,
    estate_id: usize,
    relid: u32,
    sig: Option<String>,
    qual: String,
    key: String,
    pay: Vec<String>,
    shape: SharedDimShape,
    dim_bytes: u64,
    ready: bool,
}

impl SharedDimEntry {
    fn keys_equal(&self, sh: &SharedDimShape, key: &str) -> bool {
        let e_dedup = is_dedup_shape(&self.shape);
        let sh_dedup = is_dedup_shape(sh);
        if (e_dedup && !sh_dedup)
            || star_is_period(self.shape.mode) != star_is_period(sh.mode)
            || self.shape.nkeys != sh.nkeys
            || self.shape.null_safe != sh.null_safe
            || self.shape.date_to_ts_mask != sh.date_to_ts_mask
            || self.shape.dim_date_to_ts_mask != sh.dim_date_to_ts_mask
            || self.dim_bytes > sh.budget
            || self.key != key
        {
            return false;
        }
        let nk = sh.nkeys.clamp(0, SHARED_DIM_MAX_KEYS as i32) as usize;
        self.shape.kcls[..nk] == sh.kcls[..nk]
    }

    fn pay_found(&self, sh: &SharedDimShape, pay: &[String]) -> Option<[i32; SHARED_DIM_MAX_PAY]> {
        let mut pay_of = [-1i32; SHARED_DIM_MAX_PAY];
        let np = sh.npay.clamp(0, SHARED_DIM_MAX_PAY as i32) as usize;
        let enp = self.shape.npay.clamp(0, SHARED_DIM_MAX_PAY as i32) as usize;
        for (c, slot) in pay_of.iter_mut().enumerate().take(np) {
            let target = pay.get(c)?;
            let mut found = -1i32;
            for j in 0..enp {
                if self.shape.pcls[j] == sh.pcls[c]
                    && self.shape.pwidth[j] == sh.pwidth[c]
                    && self.pay.get(j) == Some(target)
                {
                    found = j as i32;
                    break;
                }
            }
            if found < 0 {
                return None;
            }
            *slot = found;
        }
        Some(pay_of)
    }
}

/// Statement-scoped shared-dimension registry (`shared_dims` in `shared_dim.c`).
#[derive(Default, Debug)]
pub struct SharedDimCache {
    next_id: u64,
    entries: Vec<SharedDimEntry>,
}

/// Result of [`SharedDimCache::open`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SharedDimOpenResult {
    NotShareable,
    Hit {
        id: u64,
        pay_of: [i32; SHARED_DIM_MAX_PAY],
    },
    Miss {
        id: u64,
    },
}

impl SharedDimCache {
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            entries: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up a compatible ready entry or registers a new pending entry.
    pub fn open(
        &mut self,
        estate_id: usize,
        relid: u32,
        sig: Option<&str>,
        qual_raw: &str,
        key_raw: &str,
        pay_raw: &[&str],
        shape: SharedDimShape,
    ) -> SharedDimOpenResult {
        if star_preserves_dim(shape.mode) {
            return SharedDimOpenResult::NotShareable;
        }
        let qual = normalize_node_str(qual_raw);
        let key = normalize_node_str(key_raw);
        let pay: Vec<String> = pay_raw.iter().map(|s| normalize_node_str(s)).collect();

        // Match newest-first (same LIFO insertion order as C's linked list).
        for e in self.entries.iter().rev() {
            if e.ready
                && e.estate_id == estate_id
                && e.relid == relid
                && e.sig.as_deref() == sig
                && e.qual == qual
                && e.keys_equal(&shape, &key)
                && let Some(pay_of) = e.pay_found(&shape, &pay)
            {
                return SharedDimOpenResult::Hit { id: e.id, pay_of };
            }
        }

        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.entries.push(SharedDimEntry {
            id,
            estate_id,
            relid,
            sig: sig.map(String::from),
            qual,
            key,
            pay,
            shape,
            dim_bytes: 0,
            ready: false,
        });
        SharedDimOpenResult::Miss { id }
    }

    pub fn publish(&mut self, id: u64, dim_bytes: u64) -> bool {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.dim_bytes = dim_bytes;
            e.ready = true;
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            self.entries.swap_remove(pos);
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
pub struct RewriteVarRuleArgs {
    pub mode: u8,
    pub varno: u32,
    pub rti: u32,
    pub varlevelsup: u32,
    pub varattno: i16,
    pub outer_var: u32,
    pub inner_var: u32,
    pub index_var: u32,
}
/// Rewrites a `Var`'s `(varno, ok)` according to `mode`:
/// - `0` (renumber): requires `varlevelsup == 0 && varno == rti`, maps to `1`.
/// - `1` (canon) / `2` (canon_keyed): maps `rti` (if non-zero) to `1`, allows `OUTER/INNER/INDEX`,
///   requires `varlevelsup == 0` and (if keyed) `varattno > 0`.
pub const fn rewrite_var_rule(
    RewriteVarRuleArgs {
        mode,
        varno,
        rti,
        varlevelsup,
        varattno,
        outer_var,
        inner_var,
        index_var,
    }: RewriteVarRuleArgs,
) -> (u32, bool) {
    if mode == 0 {
        (1, varlevelsup == 0 && varno == rti)
    } else {
        let (new_varno, varno_ok) = if varno == rti && rti != 0 {
            (1, true)
        } else if varno == outer_var || varno == inner_var || varno == index_var {
            (varno, true)
        } else {
            (varno, false)
        };
        let ok = varno_ok && varlevelsup == 0 && (mode != 2 || varattno > 0);
        (new_varno, ok)
    }
}

/// Rewrites a `Param` for `mode` (`0` renumber, `1` canon, `2` canon_keyed):
/// returns `Some(new_paramid)` if allowed, `None` if rejected.
pub fn rewrite_param_rule(
    mode: u8,
    is_extern: bool,
    is_exec: bool,
    paramid: i32,
    nlp_paramnos: &[i32],
) -> Option<i32> {
    if mode == 0 {
        return None;
    }
    if is_extern && mode != 2 {
        return Some(paramid);
    }
    if is_exec {
        for (i, &pno) in nlp_paramnos.iter().enumerate() {
            if pno == paramid {
                return Some(i as i32);
            }
        }
    }
    None
}

/// Checks `canon_agg` eligibility from packed bitmask flags + scalars.
#[inline]
pub const fn canon_agg_eligible_packed(
    flags: u32,
    topk: i64,
    lock_k: i64,
    par_strategy: i32,
    nparts: i32,
    ext_ndims: i32,
    custom_ps_len: i32,
) -> bool {
    flags == 0
        && topk == 0
        && lock_k == 0
        && par_strategy == 0
        && nparts <= 0
        && ext_ndims == custom_ps_len
}

#[derive(Debug)]
pub struct NestloopHeaderOkArgs {
    pub is_inner_join: bool,
    pub has_qual: bool,
    pub has_joinqual: bool,
    pub has_initplan: bool,
    pub has_subplan: bool,
    pub has_leaf: bool,
    pub parallel_aware: bool,
    pub plain_proj: bool,
}
/// Checks `nestloop_open` top-level join eligibility flags (`shared_dim.c`).
#[inline]
pub const fn nestloop_header_ok(
    NestloopHeaderOkArgs {
        is_inner_join,
        has_qual,
        has_joinqual,
        has_initplan,
        has_subplan,
        has_leaf,
        parallel_aware,
        plain_proj,
    }: NestloopHeaderOkArgs,
) -> bool {
    is_inner_join
        && !has_qual
        && !has_joinqual
        && !has_initplan
        && !has_subplan
        && has_leaf
        && !parallel_aware
        && plain_proj
}

/// Checks `nestloop_open` leaf scan eligibility flags.
#[inline]
pub const fn nestloop_leaf_ok(
    has_leaf: bool,
    is_seq_or_idx: bool,
    has_initplan: bool,
    has_subplan: bool,
    parallel_aware: bool,
    plain_proj: bool,
) -> bool {
    has_leaf && is_seq_or_idx && !has_initplan && !has_subplan && !parallel_aware && plain_proj
}

#[derive(Debug)]
pub struct NestloopLimitOneOkArgs {
    pub leaf_eq_inner: bool,
    pub is_limit_count: bool,
    pub has_offset: bool,
    pub count_is_const: bool,
    pub count_is_null: bool,
    pub count_is_int8: bool,
    pub count_val: i64,
    pub has_qual: bool,
    pub has_initplan: bool,
    pub has_subplan: bool,
}
/// Checks `nestloop_open` optional `LIMIT 1` node eligibility (`shared_dim.c`).
#[inline]
pub const fn nestloop_limit_one_ok(
    NestloopLimitOneOkArgs {
        leaf_eq_inner,
        is_limit_count,
        has_offset,
        count_is_const,
        count_is_null,
        count_is_int8,
        count_val,
        has_qual,
        has_initplan,
        has_subplan,
    }: NestloopLimitOneOkArgs,
) -> bool {
    leaf_eq_inner
        && is_limit_count
        && !has_offset
        && count_is_const
        && !count_is_null
        && count_is_int8
        && count_val == 1
        && !has_qual
        && !has_initplan
        && !has_subplan
}
