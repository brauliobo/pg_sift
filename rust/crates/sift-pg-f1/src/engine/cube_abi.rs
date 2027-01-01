use sift_host::SiftError;
use sift_pg_base::pg::{IndexRel, LockMode, OpenRel, RelFields, TableRel};
pub(super) const CUBE_KEYS: usize = 2;
pub use crate::abi::ws::{SiftSrcPresenceC, SiftSrcRollupNeedC};
pub(super) use crate::consts::SIFT_SRC_MAX_RDIMS;
pub(crate) fn with_f1_rel<T>(
    relid: u32,
    is_table: bool,
    body: impl FnOnce(&sift_abi::HostRel) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if is_table {
        let heap = OpenRel::<TableRel>::open(relid, LockMode::ACCESS_SHARE)?.locked_to_commit();
        return body(&heap);
    }
    let index = OpenRel::<IndexRel>::open(relid, LockMode::ACCESS_SHARE)?.locked_to_commit();
    let oid = index.indexed_table().ok_or_else(|| SiftError::invariant("index has no table"))?;
    let _heap = OpenRel::<TableRel>::open(oid, LockMode::ACCESS_SHARE)?.locked_to_commit();
    body(&index)
}
