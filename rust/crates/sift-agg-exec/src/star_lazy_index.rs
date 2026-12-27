//! Safe Rust logic for lazy B-tree dimension index-key & const-prefix matching
//! (`src/agg/star/ffi.h`), `#![forbid(unsafe_code)]`.

const TEXT_OID: u32 = 25;
const BPCHAR_OID: u32 = 1042;
const VARCHAR_OID: u32 = 1043;

/// Returns whether a key type OID requires exact index collation matching.
#[inline]
#[must_use]
pub(crate) const fn lazy_key_needs_collation(typid: u32) -> bool {
    typid == TEXT_OID || typid == VARCHAR_OID || typid == BPCHAR_OID
}

/// Matches `nkeys` join keys against index key columns `indkey[offset..offset + nkeys]`
/// in any permutation, querying `resolve_eq_proc(ic, key_typid)` for the equality opcode.
///
/// On success writes 1-based index column numbers into `idx_col_out[..nkeys]` and
/// equality procedure OIDs into `eq_proc_out[..nkeys]`.
#[allow(clippy::too_many_arguments)]
pub fn match_index_keys_at<F>(
    indnkeyatts: usize,
    offset: usize,
    indkey: &[i16],
    indcollation: &[u32],
    key_attnum: &[i16],
    key_typid: &[u32],
    key_coll: &[u32],
    idx_col_out: &mut [i16],
    eq_proc_out: &mut [u32],
    mut resolve_eq_proc: F,
) -> bool
where
    F: FnMut(usize, u32) -> u32,
{
    let nkeys = key_attnum.len();
    if indnkeyatts < offset.saturating_add(nkeys)
        || indkey.len() < offset + nkeys
        || indcollation.len() < offset + nkeys
        || key_typid.len() < nkeys
        || key_coll.len() < nkeys
        || idx_col_out.len() < nkeys
        || eq_proc_out.len() < nkeys
        || nkeys > 32
    {
        return false;
    }
    let mut used = 0u32;
    for k in 0..nkeys {
        let mut found = false;
        for c in 0..nkeys {
            if (used & (1u32 << c)) != 0 {
                continue;
            }
            let ic = offset + c;
            if indkey[ic] != key_attnum[k] {
                continue;
            }
            if lazy_key_needs_collation(key_typid[k]) && indcollation[ic] != key_coll[k] {
                continue;
            }
            let proc = resolve_eq_proc(ic, key_typid[k]);
            if proc == 0 {
                continue;
            }
            idx_col_out[k] = (ic + 1) as i16;
            eq_proc_out[k] = proc;
            used |= 1u32 << c;
            found = true;
            break;
        }
        if !found {
            return false;
        }
    }
    true
}

/// Validates whether a candidate equality operator matches a B-tree index column's
/// strategy and collation.
#[inline]
#[must_use]
pub const fn lazy_const_op_matches(
    opno: u32,
    strategy: i32,
    bt_equal_strategy: i32,
    indcollation: u32,
    op_inputcollid: u32,
    opcode: u32,
) -> bool {
    opno != 0
        && strategy == bt_equal_strategy
        && (indcollation == 0 || indcollation == op_inputcollid)
        && opcode != 0
}
