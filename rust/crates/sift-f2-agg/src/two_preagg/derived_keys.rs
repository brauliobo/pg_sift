//! Safe Rust lookup-key matching for derived list pre-aggregates
//! (`src/col/f2/agg/two_preagg_derived_keys.c`).

/// `SAGG_SRC_DIM` from `src/agg/engine.h`.
pub const SAGG_SRC_DIM: u8 = 1;
/// `SAGG_SRC_ELEM` from `src/agg/engine.h`.
pub const SAGG_SRC_ELEM: u8 = 2;
/// `SAGG_J_INNER_EQUI` from `src/agg/star/star.h`.
pub const SAGG_J_INNER_EQUI: u32 = 1;
/// `SIFT_COLOP_EQ` from `src/col/api/source.h`.
pub use sift_abi::col::SIFT_COLOP_EQ;
/// PostgreSQL `TEXTOID`.
pub const PG_TEXT_OID: u32 = 25;

/// Flattened descriptor for one dead-lookup key slot in `two_preagg_derived_keys_match`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DerivedKeySlotInput {
    pub att: i16,
    pub src: u8,
    pub typid: u32,
    pub phys_leaf: i32,
}

/// Validates that `keys` cover the exact required derived-list lookup key set
/// (entity attr key + 1 or 2 text raw element keys, with no duplicates).
///
/// Returns `Some(entity_key_idx)` identifying the slot `k` whose entity-key plan
/// binding must be verified against the query's dimension `PlanState`.
pub fn match_derived_key_slots(
    dim_null_safe: u32,
    lk_attr_attnum: i16,
    lk_key_attnum: [i16; 2],
    raw_key_leaf: [i32; 2],
    keys: &[DerivedKeySlotInput],
) -> Option<usize> {
    if dim_null_safe != 0 {
        return None;
    }
    let mut seen = 0u32;
    let mut entity_idx = None;
    for (k, item) in keys.iter().enumerate() {
        let bit = if item.att == lk_attr_attnum && item.src == SAGG_SRC_DIM {
            entity_idx = Some(k);
            0u32
        } else if item.src == SAGG_SRC_ELEM && item.typid == PG_TEXT_OID && item.phys_leaf >= 0 {
            let b = if item.att == lk_key_attnum[0] {
                1u32
            } else if item.att == lk_key_attnum[1] {
                2u32
            } else {
                0u32
            };
            if b == 0 || item.phys_leaf != raw_key_leaf[(b - 1) as usize] {
                return None;
            }
            b
        } else {
            return None;
        };
        if (seen & (1u32 << bit)) != 0 {
            return None;
        }
        seen |= 1u32 << bit;
    }
    let want = if lk_key_attnum[1] != 0 { 7u32 } else { 3u32 };
    if seen == want { entity_idx } else { None }
}

/// Outcome of the pure pre-check for `entity_key_matches`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EntityKeyPlan {
    Reject = 0,
    CheckConstEntity = 1,
    CheckBasePair = 2,
}

/// Decides whether the entity dimension join can match a derived list part and
/// which PlanState check (`CheckConstEntity` vs `CheckBasePair`) is required.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn plan_entity_key_match(
    mapping_entity_dim: i32,
    lookup_dims: u32,
    key_src: u8,
    key_dim: i32,
    dim_mode: u32,
    dim_null_safe: u32,
    dim_nkeys: i32,
    fk_raw_leaf: i32,
    fk_phys_leaf: i32,
    hdr_fk_leaf: i32,
) -> EntityKeyPlan {
    if key_src != SAGG_SRC_DIM || !(0..32).contains(&key_dim) {
        return EntityKeyPlan::Reject;
    }
    let entity_dims = if (0..32).contains(&mapping_entity_dim) {
        1u32 << (mapping_entity_dim as u32)
    } else {
        lookup_dims
    };
    if ((entity_dims >> (key_dim as u32)) & 1) == 0 {
        return EntityKeyPlan::Reject;
    }
    if dim_mode != SAGG_J_INNER_EQUI || dim_null_safe != 0 {
        return EntityKeyPlan::Reject;
    }
    if dim_nkeys == 0 {
        return EntityKeyPlan::CheckConstEntity;
    }
    if fk_raw_leaf < 0 || fk_phys_leaf != hdr_fk_leaf {
        return EntityKeyPlan::Reject;
    }
    EntityKeyPlan::CheckBasePair
}

/// Flattened predicate descriptor for `const_entity_matches`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ConstEqPred {
    pub op: u32,
    pub nvals: i32,
    pub isnull: bool,
    pub overflow: bool,
    pub phys_leaf: i32,
    pub val_i64: i64,
}

/// Returns `true` if any predicate in `preds` equates `fk_leaf` to constant `pk_val`.
#[inline]
pub fn const_entity_pred_matches(preds: &[ConstEqPred], fk_leaf: i32, pk_val: i64) -> bool {
    preds.iter().any(|p| {
        p.op == SIFT_COLOP_EQ
            && p.nvals == 1
            && !p.isnull
            && !p.overflow
            && p.phys_leaf == fk_leaf
            && p.val_i64 == pk_val
    })
}

/// One candidate binary btree-equality clause between two non-nulling level-0 Vars.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinEqVarPair {
    pub a_varno: u32,
    pub a_attno: i16,
    pub b_varno: u32,
    pub b_attno: i16,
}

/// Finds an equivalent slot on `pvarno` equated to `(kvarno, kattno)` (`join_clause_equiv_slot`).
#[inline]
pub fn find_join_equiv_slot(
    pairs: &[JoinEqVarPair],
    kvarno: u32,
    kattno: i16,
    pvarno: u32,
) -> Option<i16> {
    for p in pairs {
        if p.a_varno == kvarno && p.a_attno == kattno && p.b_varno == pvarno {
            return Some(p.b_attno);
        }
        if p.b_varno == kvarno && p.b_attno == kattno && p.a_varno == pvarno {
            return Some(p.a_attno);
        }
    }
    None
}
