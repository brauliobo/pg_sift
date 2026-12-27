#[cfg(feature = "host-pg")]
pub(crate) mod direct;
#[cfg(feature = "host-pg")]
mod direct_q;
pub mod dist;
pub mod dist_rows;
pub mod dist_tiered;
pub mod first_cells;
pub mod grp_compact;
pub mod grp_rec_out;
mod leaves;
pub mod rows_th;
pub mod spill_stream;
pub mod win_topk;

use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

pub use dist::*;
pub use dist_rows::*;
pub use dist_tiered::*;
pub use first_cells::*;
pub use rows_th::*;
pub use spill_stream::*;
pub use win_topk::*;

#[derive(Default, Debug, Copy, Clone)]
pub struct SiftAggLeafArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
}

impl SiftAggLeafArgs {
    fn new(p: &[*mut c_void], u: &[u64], i: &[i64]) -> Self {
        let mut args = Self::default();
        crate::common::copy_prefix(&mut args.p, p);
        crate::common::copy_prefix(&mut args.u, u);
        crate::common::copy_prefix(&mut args.i, i);
        args
    }
    unsafe fn dispatch(mut self, op: u32) -> Result<Self, sift_host::SiftError> {
        // SAFETY: Each typed leaf supplies the fields required by its C operation.
        unsafe { sift_pg_base::host_result!(leaves::run(op, &mut self)) }?;
        Ok(self)
    }
}

/// Runs leaf opcode `op` and hands its results to `take` when it succeeds.
///
/// # Safety
/// `a` must hold the arguments `op` reads.
pub unsafe fn leaf_take(
    op: u32,
    mut a: SiftAggLeafArgs,
    err: *mut SiftErrBuf,
    take: impl FnOnce(&SiftAggLeafArgs),
) -> SiftStatus {
    // SAFETY: forwarded to the caller's contract.
    let st = unsafe { leaf_op(op, &mut a, err) };
    if st.is_ok() {
        take(&a);
    }
    st
}

#[inline]
pub unsafe fn leaf_op(op: u32, a: &mut SiftAggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { leaves::run(op, a, err) }
}

#[inline]
pub unsafe fn leaf_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe { direct_q::query(op, p0, p1, i0) }
}

#[inline]
pub unsafe fn leaf_call(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> Result<SiftAggLeafArgs, SiftStatus> {
    let mut a = SiftAggLeafArgs::new(p, u, i);
    let st = unsafe { leaf_op(op, &mut a, err) };
    if st.is_ok() { Ok(a) } else { Err(st) }
}

#[inline]
pub unsafe fn leaf_void(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(_) => SiftStatus::Ok,
        Err(st) => st,
    }
}

pub(super) unsafe fn leaf_output<T>(
    op: u32,
    p: &[*mut c_void],
    u: &[u64],
    i: &[i64],
    out: *mut T,
    err: *mut SiftErrBuf,
    decode: impl FnOnce(SiftAggLeafArgs) -> T,
) -> SiftStatus {
    match unsafe { leaf_call(op, p, u, i, err) } {
        Ok(args) => {
            unsafe { *out = decode(args) };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
#[inline]
pub unsafe fn drop_tx_guarded(
    rs: *mut c_void,
    drop_tx: unsafe extern "C" fn(*mut c_void),
    drop_mem: unsafe extern "C" fn(*mut c_void),
) {
    if !rs.is_null() {
        unsafe {
            if leaf_q(LQ_TX_LIVE, core::ptr::null(), core::ptr::null(), 0) != 0 {
                drop_tx(rs);
            } else {
                drop_mem(rs);
            }
        }
    }
}

#[inline]
pub unsafe fn call_group_acc_fn(
    fn_cb: *mut c_void,
    g: *const c_void,
    acc: *const c_void,
    mask: u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            native_call_group_acc_fn(fn_cb, g, acc, mask, found_out),
            err,
        )
    }
}

pub(crate) unsafe fn native_call_group_acc_fn(
    fn_cb: *mut c_void,
    g: *const c_void,
    acc: *const c_void,
    mask: u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::direct::try_out(
            || {
                let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr(fn_cb);
                u64::from(f(g.cast_mut(), mask, acc.cast_mut()))
            },
            |value| *found_out = value != 0,
        )
    }
}

#[inline]
pub unsafe fn leaf_sort_put(
    op: u32,
    sub_op: u64,
    sort: *mut c_void,
    in_slot: *mut c_void,
    n: i32,
    values: *const u64,
    isnull: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_void(
            op,
            &[
                sort,
                in_slot,
                values.cast_mut().cast(),
                isnull.cast_mut().cast(),
            ],
            &[sub_op],
            &[i64::from(n)],
            err,
        )
    }
}

#[inline]
pub unsafe fn resolve_genkeys_if_any(
    gkeys: *mut c_void,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), sift_host::SiftError> {
    if gkeys.is_null() {
        return Ok(());
    }
    // SAFETY: The key vectors match the live generic key descriptor.
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::host::sift_agg_genkeys_resolve(gkeys, values.cast(), isnull, want)
        })
    }
}

pub const LQ_HASH_BUDGET: u32 = 1;
pub const LQ_WORK_BUDGET: u32 = 2;
pub const LQ_SPILL_ARENA_LIMIT: u32 = 3;
pub const LQ_GPU_MODE: u32 = 4;
pub const LQ_COLLATE_IS_C: u32 = 5;
pub const LQ_VET_IS_MVCC: u32 = 6;
pub const LQ_VET_PREFETCH_DIST: u32 = 7;
pub const LQ_GPU_PID_ALIVE: u32 = 8;
pub const LQ_GPU_PID_GONE: u32 = 9;
pub const LQ_GPU_NOW_US: u32 = 10;
pub const LQ_GPU_MY_PID: u32 = 11;
pub const LQ_GPU_MY_PROCNO: u32 = 12;
pub const LQ_GPU_SET_LATCH: u32 = 13;
pub const LQ_TH_PLAN_ROWS: u32 = 17;
pub const LQ_GENKEYS_IS: u32 = 18;
pub const LQ_TOPK_TMP_RELEASE: u32 = 19;
pub const LQ_STORE_MIN_TUP: u32 = 20;
pub const LQ_SET_OUTER_TUPLE: u32 = 21;
pub const LQ_F4_DATUM_WIDE: u32 = 22;
pub const LQ_INT_KEY_DATUM: u32 = 23;
pub const LQ_GTOPK_SSUP_AT: u32 = 24;
pub const LQ_FIRST_OVER_BUDGET: u32 = 25;
pub const LQ_FIRST_ROW_CX_RESET: u32 = 26;
pub const LQ_FIRST_TSTORE_END: u32 = 27;
pub const LQ_FIRST_FREE_PG: u32 = 28;
pub const LQ_FIRST_PASS_FREE_PG: u32 = 29;
pub const LQ_PS_SRC_CLOSE: u32 = 30;
pub const LQ_PS_SPILL_END: u32 = 31;
pub const LQ_TH_FINISH_EVAL: u32 = 32;
pub const LQ_TH_CLOSE_PG: u32 = 33;
pub const LQ_TH_STORE_SLOT: u32 = 34;
pub const LQ_GTOPK_SORT_END: u32 = 35;
pub const LQ_RELEASE_SLOT: u32 = 36;
pub const LQ_BSORT_END: u32 = 37;
pub const LQ_OWN_DROP: u32 = 39;
pub const LQ_TX_LIVE: u32 = 40;
pub const LQ_TARENA_RESET: u32 = 41;
pub const LQ_INSTALL_OWN_CBS: u32 = 42;
pub const LQ_TH_SPILL_DROP: u32 = 44;
pub const LQ_GROUP_ACC_OP: u32 = 46;
pub const LQ_SPEC_NVEC: u32 = 47;
pub const LQ_GROUP_ROW_TAKES: u32 = 48;
pub const LQ_FMASKS_ROWS: u32 = 49;
pub const LQ_GROUP_SET_NEEDS_CHECK: u32 = 50;
pub const LQ_AGG_SET_BYTES: u32 = 51;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LeafOp {
    McxtCreate = 1,
    ExecProcNode = 12,
    PutDatumByref = 15,
    Du64gOp = 19,
    FusedOp = 22,
    HbytesOp = 23,
    MemOp = 25,
    CellsEnter = 27,
    RwInitSlot = 32,
    RwSortOp = 33,
    RwFifoOp = 34,
    FirstInit = 41,
    FirstPassNew = 42,
    FirstRowHash = 43,
    FirstSameHeld = 44,
    FirstBeforeHeld = 45,
    FirstSortOffer = 48,
    FirstSortNext = 49,
    FirstTstoreGet = 50,
    PsInitDatumCol = 55,
    GtopkInit = 58,
    GtopkCmp = 59,
    GtopkRow = 60,
    GtopkSort = 61,
    TopkHaving = 62,
    RowsInit = 63,
    RowsBsort = 64,
    RowsDatum = 65,
    ThInit = 66,
    ThEvalSpine = 67,
    ThSaveRow = 68,
    ThEq = 69,
    ThProbeEval = 70,
    ThSpillRow = 71,
    ThPutCell = 72,
    ThRestoreRow = 73,
    TfPutStrview = 76,
    TfEvalExpr = 78,
    TfSlotGetattr = 79,
    WinCb = 82,
    VetOp = 84,
    GpuOp = 85,
    GroupDatumOp = 86,
    DistCallbackOp = 94,
}

impl LeafOp {
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::McxtCreate),
            12 => Some(Self::ExecProcNode),
            15 => Some(Self::PutDatumByref),
            19 => Some(Self::Du64gOp),
            22 => Some(Self::FusedOp),
            23 => Some(Self::HbytesOp),
            25 => Some(Self::MemOp),
            27 => Some(Self::CellsEnter),
            32 => Some(Self::RwInitSlot),
            33 => Some(Self::RwSortOp),
            34 => Some(Self::RwFifoOp),
            41 => Some(Self::FirstInit),
            42 => Some(Self::FirstPassNew),
            43 => Some(Self::FirstRowHash),
            44 => Some(Self::FirstSameHeld),
            45 => Some(Self::FirstBeforeHeld),
            48 => Some(Self::FirstSortOffer),
            49 => Some(Self::FirstSortNext),
            50 => Some(Self::FirstTstoreGet),
            55 => Some(Self::PsInitDatumCol),
            58 => Some(Self::GtopkInit),
            59 => Some(Self::GtopkCmp),
            60 => Some(Self::GtopkRow),
            61 => Some(Self::GtopkSort),
            62 => Some(Self::TopkHaving),
            63 => Some(Self::RowsInit),
            64 => Some(Self::RowsBsort),
            65 => Some(Self::RowsDatum),
            66 => Some(Self::ThInit),
            67 => Some(Self::ThEvalSpine),
            68 => Some(Self::ThSaveRow),
            69 => Some(Self::ThEq),
            70 => Some(Self::ThProbeEval),
            71 => Some(Self::ThSpillRow),
            72 => Some(Self::ThPutCell),
            73 => Some(Self::ThRestoreRow),
            76 => Some(Self::TfPutStrview),
            78 => Some(Self::TfEvalExpr),
            79 => Some(Self::TfSlotGetattr),
            82 => Some(Self::WinCb),
            84 => Some(Self::VetOp),
            85 => Some(Self::GpuOp),
            86 => Some(Self::GroupDatumOp),
            94 => Some(Self::DistCallbackOp),
            _ => None,
        }
    }
}
