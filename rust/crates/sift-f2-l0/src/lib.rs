#![forbid(unsafe_code)]

//! Format 2.0–2.5 L0 Write Path, Sharded Slab Chains (`L0SD`), Hot-L0 Promotion,
//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails), Pending Deletes (`PDEL`),
//! Safe `RowBuf` & `GBuf`, Bulk Staged Builder (`LoserTree` + `P1Summary`), and
//! Unique Constraint Enforcement (`sift-f2-l0`).

pub mod batch_codec;
pub mod del_route;
pub mod delvec;
pub mod delvec_algo;
pub mod delvec_codec;
pub mod delvec_io;
pub mod gbuf_algo;
pub mod l0_flush;
pub mod l0_href;
pub mod l0_shard;
pub mod l0_stage_algo;
pub mod l0_wire;
pub mod p1_observe;
pub mod pend_del;
pub mod proj_algo;
pub mod rowbuf;
pub mod rowbuf_algo;
pub mod scan_algo;
pub mod stage_slice;
pub mod wire;

pub use batch_codec::decode_batch;
pub use del_route::{SIFT_BULK_DEL_MIN, del_slab_hits};
pub use delvec::{
    DelVec, DvCoverage, DvGran, DvHeader, DvMark, DvXmaxEntry, SIFT_DV_COV_SIZE,
    SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_HDR_SIZE,
    SIFT_DV_MAGIC, SIFT_DV_MASK_WORDS,
};
pub use delvec_codec::{append_delta_tail, check_v2_coverage, dv_base_crc};
pub use delvec_io::{DvExtentRef, read_delvec, write_dv_stream};
pub use l0_flush::l0_scan;
pub use l0_shard::FsmL0Store;
pub use l0_wire::{
    L0BatchHeader, L0SlabPageHeader, SIFT_L0_FLUSH_RUNNING, SIFT_L0_HEAPREF_CAP,
    SIFT_L0_SHARD_ABS_MAX, SIFT_L0_SHARD_DIR_MAGIC, SIFT_L0_SHARD_DIR_SIZE,
    SIFT_L0_SLAB_FLUSH_ROWS, SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_ROOM, SIFT_L0_SLAB_SEALED, format_batch_slab_page,
    l0_slab_sum_ok, seal_slab_page,
};
pub use pend_del::{
    PendDelRec, SIFT_PD_TID_MASK, SIFT_PD_TID_SUCC, SIFT_PD_TID_UPDATED, SIFT_PEND_DEL_FOLD_PAGES,
    pd_read_chain,
};
pub use rowbuf::{Cell, ColValues, PartSpec, RowBuf, cmp_f8};
pub use wire::{
    FIRST_NORMAL_XID, FROZEN_XID, INVALID_BLOCK_NO, INVALID_FULL_XID, INVALID_XID, MvccSnapshot,
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
    SIFT_KEY_ORDER_MAX, StaticXidOracle, XidOracle, XidStatus, fmix64, pack_tid, put_varint,
    tid_block, tid_block_bit, tid_offset, unzigzag, xid_is_normal, xid_is_valid, zigzag,
};
