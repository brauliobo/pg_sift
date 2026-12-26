use sift_pg_f2_storage::host::PgPrimHost;
pub(super) const PG_PRIM_HOST: PgPrimHost = PgPrimHost {
    sift_cpg_mcxt_current: crate::f1::abi::bm::sift_r3_mcxt_current,
    sift_cpg_mcxt_switch: crate::f1::abi::bm::sift_r3_mcxt_switch,
};
