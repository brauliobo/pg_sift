//! The engine services `sift-pg-table` calls, bound to their implementations in this crate.

mod compact;
mod engine;
mod f2;
mod l0;
mod l0_b;
mod manifest;
mod manifest_b;
mod root;
mod storage;
mod sys;
mod sys_b;

use sift_pg_table::host::{TableHost, register_host};

static HOST: TableHost = TableHost {
    compact: &compact::TABLE,
    engine: &engine::TABLE,
    f2: &f2::TABLE,
    l0: &l0::TABLE,
    l0_b: &l0_b::TABLE,
    manifest: &manifest::TABLE,
    manifest_b: &manifest_b::TABLE,
    root: &root::TABLE,
    storage: &storage::TABLE,
    sys: &sys::TABLE,
    sys_b: &sys_b::TABLE,
};

pub(crate) fn register() {
    register_host(&HOST);
}
