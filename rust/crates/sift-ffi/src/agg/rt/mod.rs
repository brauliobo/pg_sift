//! Builds and registers the `AggPlanHost` table of `sift-pg-agg-plan`.

use sift_pg_agg_plan::hooks::{AggPlanHost, register};

mod f1;
mod f2;
pub(crate) mod sys;

static HOST: AggPlanHost = AggPlanHost {
    f1: crate::agg::rt::f1::PLAN_F1,
    f2: crate::agg::rt::f2::PLAN_F2,
    sys_crt: crate::agg::rt::sys::crt::SYS_CRT,
    sys_crt_host: crate::agg::rt::sys::crt_host::SYS_CRT_HOST,
    sys_csys: crate::agg::rt::sys::csys::SYS_CSYS,
    sys_maint: crate::agg::rt::sys::maint::SYS_MAINT,
    sys_root: crate::agg::rt::sys::root::SYS_ROOT,
    sys_shm: crate::agg::rt::sys::shm::SYS_SHM,
    sys_shm_agg: crate::agg::rt::sys::shm_agg::SYS_SHM_AGG,
    sys_shm_agg_exports: crate::agg::rt::sys::shm_agg_exports::SYS_SHM_AGG_EXPORTS,
};

pub(crate) fn install() {
    register(&HOST);
}
