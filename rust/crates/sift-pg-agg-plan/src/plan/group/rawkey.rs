use sift_host::SiftError;
use sift_ht::hash::hash_bytes;
use sift_plan_ir::rawkey::RawKeysCore;

pub fn raw_key_code<'a>(keys: &'a mut RawKeysCore, key: &[u8]) -> Result<&'a mut u32, SiftError> {
    keys.code_mut(key, hash_bytes).map_err(|_| {
        SiftError::limit(
            "an aggregate key column has more distinct values than one interner holds",
            "Group by fewer keys, or run the statement with sift.enable_agg = off.",
        )
    })
}
