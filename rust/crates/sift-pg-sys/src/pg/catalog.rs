use super::{Oid, Relation, TupleDesc};
use core::ffi::c_char;

of_live! {
    RelationGetRelid(relation: Relation) -> Oid => (*relation).rd_id;
    RelationGetDescr(relation: Relation) -> TupleDesc => (*relation).rd_att;
    RelationGetRelationName(relation: Relation) -> *const c_char => (&raw const (*(*relation).rd_rel).relname.data).cast();
    RelationGetNumberOfAttributes(relation: Relation) -> i16 => (*(*relation).rd_rel).relnatts;
}

unsafe extern "C-unwind" {
    /// # Safety
    /// `index` must be open. Can raise an error.
    #[link_name = "sift_shim_count_index_scan"]
    pub fn pgstat_count_index_scan(index: Relation);
}
