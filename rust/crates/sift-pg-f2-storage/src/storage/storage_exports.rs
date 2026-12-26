pub use super::codec as flip3;
#[cfg(feature = "host-pg")]
pub use crate::storage as f2d_storage_ffi;

pub mod storage {
    pub use crate::storage::cube::{core as cube, fit as cube_fit};
    pub use crate::storage::meta::{
        aux_budget, daymask, key_enc, key_marks, key_plan, key_plan_probe, lazy, mstats,
        mstats_build, stats, ttl, ux,
    };
    pub use crate::storage::tier::{core as tier, obj as tier_obj, obj_parse as tier_obj_parse};
}

#[cfg(feature = "host-pg")]
pub mod derived_compact {
    pub use crate::storage::abi::{
        INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SiftColDeltaAnchor, SiftPartBuf, SiftPartDesc,
        SiftPartitionEntry,
    };
    pub use crate::storage::compact::{core as compact, epoch as compact_epoch};
    pub use crate::storage::cube::scope;
    pub use crate::storage::derived::core as derived;
    pub use crate::storage::preagg::{
        rollup as preagg_rollup, soa as preagg_soa, types as preagg_types,
    };
}

#[cfg(feature = "host-pg")]
pub mod part_l0 {
    pub use crate::storage::codec::{cfilt_kern, cfilt_vert};
    pub use crate::storage::l0::{
        delvec_wire as delvec_l0_wire, rdep, rdep_read, rowbuf_reorder, rowbuf_sort, vers_codec,
        zone_verdict,
    };
}

#[cfg(feature = "host-pg")]
pub mod pc {
    pub use crate::storage::common::pg_rs_call;
}

#[cfg(feature = "host-pg")]
pub mod r3_f2_gp_ffi {
    pub use crate::storage::granule::part as granule_part_ffi;
    pub use crate::storage::l0::uniq as uniq_ffi;
    pub use crate::storage::part::base as f2_part_ffi;
}
