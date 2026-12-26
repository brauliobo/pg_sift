use sift_pg_f2_storage::host::{self, F2StorageHost};
mod agg;
mod am;
mod compress;
mod crt;
mod csys;
mod cube;
mod f1;
mod f2;
mod gran;
mod maint;
mod pg_prim;
mod preagg;
mod root;
mod runtime;
mod scope;
mod shm;
mod table;
static TABLE: F2StorageHost = F2StorageHost {
    agg: agg::AGG_HOST,
    am: am::AM_HOST,
    compress: compress::COMPRESS_HOST,
    f2: f2::F2_HOST,
    gran: gran::GRAN_HOST,
    pg_prim: pg_prim::PG_PRIM_HOST,
    f1: f1::F1_HOST,
    cube: cube::CUBE_HOST,
    preagg: preagg::PREAGG_HOST,
    scope: scope::SCOPE_HOST,
    crt: crt::CRT_HOST,
    csys: csys::CSYS_HOST,
    maint: maint::MAINT_HOST,
    root: root::ROOT_HOST,
    runtime: runtime::RUNTIME_HOST,
    shm: shm::SHM_HOST,
    table: table::TABLE_HOST,
};
pub(crate) fn register() {
    host::register_host(&TABLE);
}
