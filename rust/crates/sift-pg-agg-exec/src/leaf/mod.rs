#[cfg(feature = "host-pg")]
pub(crate) mod direct;
#[cfg(feature = "host-pg")]
mod direct_q;
pub(crate) use direct_q::{
    agg_set_bytes, bsort_end, collate_is_c, f4_datum_wide, first_free_pg, first_over_budget,
    first_pass_free_pg, first_row_cx_reset, first_tstore_end, fmasks_rows, genkeys_is, gpu_mode,
    gpu_my_pid, gpu_my_procno, gpu_now_us, gpu_pid_alive, gpu_pid_gone, gpu_set_latch,
    group_acc_op, group_row_takes, group_set_needs_check, gtopk_sort_end, gtopk_ssup_at,
    hash_budget, install_own_cbs, int_key_datum, own_drop, ps_spill_end, ps_src_close,
    release_slot, set_outer_tuple, spec_nvec, spill_arena_limit, store_min_tup, tarena_reset,
    th_close_pg, th_finish_eval, th_plan_rows, th_spill_drop, th_store_slot, topk_tmp_release,
    tx_live, vet_is_mvcc, vet_prefetch_dist, work_budget,
};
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
pub use dist::*;
pub use dist_rows::*;
pub use dist_tiered::*;
pub use first_cells::*;
pub use rows_th::*;
use sift_abi::{SiftErrBuf, SiftStatus};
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
        unsafe { sift_pg_base::host_result!(leaves::run(op, &mut self)) }?;
        Ok(self)
    }
}
pub unsafe fn leaf_take(
    op: u32,
    mut a: SiftAggLeafArgs,
    err: *mut SiftErrBuf,
    take: impl FnOnce(&SiftAggLeafArgs),
) -> SiftStatus {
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
    unsafe {
        match leaf_call(op, p, u, i, err) {
            Ok(args) => {
                *out = decode(args);
                SiftStatus::Ok
            }
            Err(st) => st,
        }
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
            if tx_live() != 0 {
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
    found_out: &mut bool,
    err: &mut SiftErrBuf,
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
    found_out: &mut bool,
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
#[derive(Debug)]
pub struct LeafSortPutArgs<'a0> {
    pub op: u32,
    pub sub_op: u64,
    pub sort: *mut c_void,
    pub in_slot: *mut c_void,
    pub n: i32,
    pub values: *const u64,
    pub isnull: *const bool,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn leaf_sort_put(
    LeafSortPutArgs {
        op,
        sub_op,
        sort,
        in_slot,
        n,
        values,
        isnull,
        err,
    }: LeafSortPutArgs<'_>,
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
    unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::host::sift_agg_genkeys_resolve(gkeys, values.cast(), isnull, want)
        })
    }
}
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
