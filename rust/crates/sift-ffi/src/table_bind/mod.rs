//! The engine services `sift-pg-table` calls, bound to their implementations in this crate.

mod compact;
mod engine;
mod f2;
mod l0;
mod l0_del;
mod manifest;
mod manifest_io;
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
    l0_b: &crate::table_bind::l0_del::TABLE,
    manifest: &crate::table_bind::manifest::TABLE,
    manifest_b: &crate::table_bind::manifest_io::TABLE,
    root: &crate::table_bind::root::TABLE,
    storage: &crate::table_bind::storage::TABLE,
    sys: &crate::table_bind::sys::TABLE,
    sys_b: &crate::table_bind::sys_shm::TABLE,
};

pub(crate) fn register() {
    register_host(&HOST);
}
