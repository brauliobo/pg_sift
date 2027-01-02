mod compact;
mod engine;
mod f2;
mod l0;
mod page;
mod root;
mod storage;
mod sys;
mod sys_shm;
use sift_pg_table::host::{TableHost, register_host};
static HOST: TableHost = TableHost {
    compact: &crate::table_bind::compact::TABLE,
    engine: &crate::table_bind::engine::TABLE,
    f2: &crate::table_bind::f2::TABLE,
    l0: &crate::table_bind::l0::TABLE,
    manifest: &sift_pg_f2_storage::manifest::table::MANIFEST,
    manifest_b: &sift_pg_f2_storage::manifest::table::MANIFEST_IO,
    page: &crate::table_bind::page::TABLE,
    root: &crate::table_bind::root::TABLE,
    storage: &crate::table_bind::storage::TABLE,
    sys: &crate::table_bind::sys::TABLE,
    sys_b: &crate::table_bind::sys_shm::TABLE,
};
pub(crate) fn register() {
    register_host(&HOST);
}
