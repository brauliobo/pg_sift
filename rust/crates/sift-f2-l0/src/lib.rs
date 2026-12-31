#![forbid(unsafe_code)]

//! Format 2.0–2.5 L0 Write Path, Sharded Slab Chains (`L0SD`), Hot-L0 Promotion,
//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails), Pending Deletes (`PDEL`),
//! Safe `RowBuf` & `GBuf`, Bulk Staged Builder (`LoserTree` + `P1Summary`), and
//! Unique Constraint Enforcement (`sift-f2-l0`).

pub mod batch_wire;
pub mod cluster_order;
pub mod del_route;
pub mod delvec;
pub mod delvec_abi_types;
pub mod delvec_algo;
pub mod delvec_codec;
pub mod gbuf_algo;
pub mod l0_del_delete_wire_types;
pub mod l0_ops_shard_dir_apply_records;
pub mod l0_stage_algo;
pub mod l0_vers_codec_wire_types;
pub mod l0_wire;
pub mod oldest;
pub mod p1_observe;
pub mod pend_del;
pub mod proj_algo;
pub mod rowbuf;
pub mod rowbuf_algo;
pub mod rows;
pub mod scan_algo;
pub mod shard_page;
pub mod slab_page;
pub mod slab_read;
pub mod stage_slice;
pub mod staged;
pub mod staged_deletes;
pub mod wire;

pub use del_route::{SIFT_BULK_DEL_MIN, del_slab_hits};
pub use delvec::{
    DvCoverage, DvHeader, DvXmaxEntry, SIFT_DV_COV_SIZE, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC, SIFT_DV_MASK_WORDS,
};
pub use delvec_codec::{check_v2_coverage, dv_base_crc};
pub use l0_wire::{
    L0SlabPageHeader, SIFT_L0_FLUSH_RUNNING, SIFT_L0_HEAPREF_CAP, SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SHARD_DIR_MAGIC,
    SIFT_L0_SHARD_DIR_SIZE, SIFT_L0_SLAB_FLUSH_ROWS, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_ROOM, SIFT_L0_SLAB_SEALED, l0_slab_sum_ok,
};
pub use pend_del::{PendDelRec, SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_FOLD_PAGES};
pub use rowbuf::cmp_f8;
pub use wire::{
    FIRST_NORMAL_XID, FROZEN_XID, INVALID_BLOCK_NO, INVALID_FULL_XID, INVALID_XID, SIFT_BOUND_BYTES, SIFT_BOUND_COMPS,
    SIFT_BOUND_PAYLOAD, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_KEY_ORDER_MAX, fmix64, pack_tid, put_varint,
    tid_block, tid_block_bit, tid_offset, unzigzag, xid_is_normal, xid_is_valid, zigzag,
};
