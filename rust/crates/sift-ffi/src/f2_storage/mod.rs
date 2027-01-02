use sift_pg_f2_storage::host::{self, F2StorageHost};
mod agg;
mod crt;
mod csys;
mod cube;
mod derived_exec;
mod f1;
mod maint;
mod preagg;
mod root;
mod runtime;
mod scope;
mod sections;
mod shm;
static TABLE: F2StorageHost = F2StorageHost {
    agg: crate::f2_storage::agg::AGG_HOST,
    f1: crate::f2_storage::f1::F1_HOST,
    cube: crate::f2_storage::cube::CUBE_HOST,
    preagg: crate::f2_storage::preagg::PREAGG_HOST,
    scope: crate::f2_storage::scope::SCOPE_HOST,
    crt: crate::f2_storage::crt::CRT_HOST,
    csys: crate::f2_storage::csys::CSYS_HOST,
    maint: crate::f2_storage::maint::MAINT_HOST,
    sections: crate::f2_storage::sections::SECTIONS_HOST,
    root: crate::f2_storage::root::ROOT_HOST,
    runtime: crate::f2_storage::runtime::RUNTIME_HOST,
    shm: crate::f2_storage::shm::SHM_HOST,
    derived_exec: crate::f2_storage::derived_exec::DERIVED_EXEC_HOST,
};
pub(crate) fn register() {
    host::register_host(&TABLE);
}
