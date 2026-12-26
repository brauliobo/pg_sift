//! Builds and registers the `AggPlanHost` table of `sift-pg-agg-plan`.

use sift_pg_agg_plan::hooks::{AggPlanHost, register};

mod f1;
mod f2;
mod sys_crt;
mod sys_crt_host;
mod sys_csys;
mod sys_maint;
mod sys_root;
mod sys_shm;
mod sys_shm_agg;
mod sys_shm_agg_exports;

static HOST: AggPlanHost = AggPlanHost {
    f1: f1::PLAN_F1,
    f2: f2::PLAN_F2,
    sys_crt: sys_crt::SYS_CRT,
    sys_crt_host: sys_crt_host::SYS_CRT_HOST,
    sys_csys: sys_csys::SYS_CSYS,
    sys_maint: sys_maint::SYS_MAINT,
    sys_root: sys_root::SYS_ROOT,
    sys_shm: sys_shm::SYS_SHM,
    sys_shm_agg: sys_shm_agg::SYS_SHM_AGG,
    sys_shm_agg_exports: sys_shm_agg_exports::SYS_SHM_AGG_EXPORTS,
};

pub(crate) fn install() {
    register(&HOST);
}
