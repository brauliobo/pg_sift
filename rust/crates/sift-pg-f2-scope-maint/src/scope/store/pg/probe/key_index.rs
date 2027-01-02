//! The choice of the index that finds the pairs of a key.
use super::pair_scan::{PairColumn, index_position};
use super::{AttrMeta, index_oids};
use crate::scope::store::pg::storage;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, RelFields};

/// The column that an index sorts by first, and whether it sorts it downwards. `None` for a table.
pub(crate) fn leading_column(index: &HostRel) -> Option<(i16, bool)> {
    index.indexed_table()?;
    let mut columns = core::ptr::null_mut();
    // SAFETY: an open index has at least one column and one option.
    unsafe {
        super::reads::sift_f2s_pg_rel_indkey_find(index.as_ptr(), &raw mut columns);
        let options = *sift_pg_sys::pg_relation_indoption(index.as_ptr().cast());
        Some((columns.cast::<i16>().read_unaligned(), options & 1 != 0))
    }
}

crate::scope::store::pg::pg_safe_fns! {
/// The index to look up `key` with: valid, sorted by `key` first, and with the rows of the index `btree` of the pairs.
/// One that also has `cover` is better, because it needs no table row.
    pub(crate) key_index(
    rel: &HostRel,
    btree: u32,
    key: i16,
    cover: i16,
) -> Result<Option<OpenRel<IndexRel>>, SiftError> => {
        let attr = AttrMeta::of(rel, key)?;
        let equality = PairColumn::equality_function(attr)?;
        let leads = |index: &HostRel| {
            let mut leads = 0;
            // SAFETY: the relation is an open index.
            call_host(|err| {
                let (collation, equality) = (u64::from(attr.collation), u64::from(equality));
                let index = index.as_ptr();
                storage::sift_f2s_pg_transaction_id_precedes(
                    i64::from(key),
                    index,
                    collation,
                    equality,
                    &raw mut leads,
                    err,
                )
            })?;
            Ok::<_, SiftError>(leads != 0)
        };
        let covers = |index: &HostRel| index_position(index, cover).map(|position| position > 0);
        let pairs = OpenRel::<IndexRel>::open(btree, LockMode::ACCESS_SHARE)?;
        let has_rows_of_pairs = |index: &HostRel| {
            let mut same = 0;
            // SAFETY: the relations are open.
            call_host(|err| {
                let (key, cover) = (i64::from(key), i64::from(cover));
                let (rel, index, pairs) = (rel.as_ptr(), index.as_ptr(), pairs.as_ptr());
                storage::sift_f2s_pg_f2s_pred_with_nonnull(key, cover, rel, index, pairs, &raw mut same, err)
            })?;
            Ok::<_, SiftError>(same != 0)
        };
        let pairs_lead = leads(&pairs)?;
        if pairs_lead && covers(&pairs)? {
            return Ok(Some(pairs.locked_to_commit()));
        }
        let mut found = None;
        for oid in index_oids(rel)?.into_iter().filter(|&oid| oid != btree) {
            let index = OpenRel::<IndexRel>::open(oid, LockMode::ACCESS_SHARE)?;
            if !leads(&index)? || !has_rows_of_pairs(&index)? {
                continue;
            }
            if covers(&index)? {
                return Ok(Some(index.locked_to_commit()));
            }
            if found.is_none() && !pairs_lead {
                found = Some(index);
            }
        }
        let found = if pairs_lead { Some(pairs) } else { found };
        Ok(found.map(OpenRel::locked_to_commit))
    };
}
