pub use crate::preagg::core::abi::CSiftPreaggIndexSpec;
pub use sift_f2_agg::map_abi_ext_wire_types::{CMapAggPgIn, CMapCellCountsHdr, CMapPreaggCubeStats};
pub use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;
pub use sift_pg_agg_plan::plan::abi::unnest::CSiftTwoExtPlan;
pub use sift_pg_f2_scope::scope::unnest::run::abi::CUnRun;
pub use sift_pg_f2_scope::shared::{CSiftPreaggBindLayout, CSiftPreaggStored};
pub use sift_pg_f2_storage::host::SiftDerivedListPart;
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_PREAGG_MAX_CUBES;
pub use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
pub use sift_pg_table::types::CSiftF2Store;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapLazyStored {
    pub oid: u32,
    pub _pad0: [u8; 4],
    pub plan_layout: CSiftPreaggBindLayout,
    pub implied: *mut sift_abi::PgBitmapset,
    pub opened: bool,
    pub _pad1: [u8; 7],
    pub rej_part_gen: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapFamilyMeta {
    pub _pad0: [u8; 6],
    pub ncubes: u16,
    pub _pad1: [u8; 24],
    pub cube: [[u8; 72]; SIFT_PREAGG_MAX_CUBES],
}
sift_pg_base::from_zeros!(CMapFamilyMeta);
