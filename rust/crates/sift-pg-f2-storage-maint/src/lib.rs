//! Format 2 cold storage maintenance, S3/remote tiering, compaction runners, and test SQL.
#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
#[cfg(feature = "host-pg")]
use sift_pg_base::{abi, c};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use sift_pg_core::{codec, codec_policy};
#[cfg(feature = "host-pg")]
pub use sift_pg_f2_storage::{consts, host, manifest};
#[cfg(feature = "host-pg")]
mod guard {
    pub(crate) use sift_pg_f2_storage::guard::*;
}
#[cfg(feature = "host-pg")]
pub mod storage {
    pub use sift_pg_f2_storage::storage::{
        abi, build, codec, col_delta, common, cube, derived, exports, granule, l0, leaf, lookup,
        meta, ops_vtables, part, preagg, root, source_root, store,
    };
    pub mod compact {
        pub use sift_pg_f2_storage::storage::compact::{
            core, corr_row, dict, digest, epoch, exec, hybrid, lineage, plan, sink, skip,
            vac_req_seal, vacuum_vm, walk, xform,
        };
        pub mod vac_orch;
        pub mod vac_run;
        pub mod runner {
            pub use sift_pg_f2_storage::storage::compact::runner::part_io;
            pub use sift_pg_f2_storage::storage::compact::runner::{
                CCompactDead, adopt_api, batch_api, compact_api, drop_api, f2cv_op, f2cv_vac_op,
                hybrid, online, par_api, pg_leaves, pg_try, plan_api, rust_deps, sink, write,
                xform_lineage_api, xform_log_api, xform_rcache_api,
            };
            pub mod vac {
                pub use sift_pg_f2_storage::storage::compact::runner::vac::{
                    req_plan_api, run_types,
                };
                #[cfg(feature = "testing")]
                pub mod pg_leaves_test;
                pub mod pg_leaves {
                    #[cfg(feature = "testing")]
                    pub use super::pg_leaves_test::*;
                    pub use sift_pg_f2_storage::storage::compact::runner::vac::pg_leaves::*;
                }
                pub mod maint;
                pub mod maint_step;
                pub mod maint_api {
                    #[cfg(feature = "testing")]
                    pub use super::maint_step::sift_f2v_has_sub_l2_parts;
                    pub use super::maint_step::{
                        sift_f2_maint_note_flushes, sift_f2_maint_step, sift_f2_rescan_rel,
                        vac_maint_op_try,
                    };
                    pub use sift_pg_f2_storage::storage::compact::runner::vac::maint_api::*;
                }
                pub mod par_api;
                pub mod run;
                pub mod run_api;
                pub mod run_clean;
            }
        }
    }
    #[cfg(feature = "testing")]
    pub mod test_sql;
    pub mod tier {
        pub use sift_pg_f2_storage::storage::tier::{
            build_anchor, core, misc, obj, obj_parse, page, vac,
        };
        pub mod cache;
        pub mod cache_api;
        pub mod cache_batch;
        pub mod cache_io;
        pub mod curl_cb;
        pub mod curl_policy;
        pub mod fc_api;
        pub mod fc_shm;
        pub mod io;
        pub mod nvmeseg;
        pub mod policy;
        pub mod prefetch;
        pub mod remote;
        pub mod remote_api;
        pub mod remote_batch;
        pub mod s3;
        pub mod s3_api;
        pub mod s3_multi;
        pub mod s3_open;
        pub mod step;
        pub mod step_run;
        pub mod sweep;
        pub mod upload;
    }
}
#[cfg(feature = "host-pg")]
mod f2 {
    pub use crate::{consts, manifest, storage};
}
#[cfg(feature = "host-pg")]
mod host_callbacks;
