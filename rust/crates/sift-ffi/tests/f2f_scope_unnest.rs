#![cfg(feature = "host-pg")]

#[path = "common/frame.rs"]
mod frame;

use sift_pg_base::guard::opt_slice;

use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::{STWO_PRED_GE, STWO_PRED_LT, ScopeMonthWindowC};
use sift_f2_agg::unnest::exec::XTestEngine;
use sift_f2_agg::unnest::two_stream_exec::{
    build_rollup_dag, is_outer_fixed_type, is_outer_int_type, par_arm_cap, spine_ht_insert, spine_ht_probe,
};
use sift_pg_f2_scope::scope::exec::dimensions::sift_f2_scope_window_span;
use sift_pg_f2_scope::scope::unnest::core::{
    SiftRsXtestAddConjArgs, SiftTwoBinPredC, sift_f2_unnest_bin_mask, sift_rs_two_stream_trunc_unit_ok,
    sift_rs_xtest_add_conj, sift_rs_xtest_drop, sift_rs_xtest_item_begin, sift_rs_xtest_item_commit,
    sift_rs_xtest_nactive, sift_rs_xtest_new,
};

#[test]
fn scope_window_spans() {
    let sp_all = sift_f2_scope_window_span(&ScopeMonthWindowC::default());
    assert_eq!(sp_all, ScopeSpanC::ALL);
}

#[test]
fn ffi_unnest_core_and_two_stream() {
    let bp = SiftTwoBinPredC {
        ecol: 0,
        nclauses: 2,
        is_or: false,
        want_nonnull: true,
        op: [STWO_PRED_GE, STWO_PRED_LT, 0, 0],
        val: [2.0, 4.0, 0.0, 0.0],
    };
    let mut mask = 0u8;
    // SAFETY: valid stack pointers.
    assert!(unsafe { sift_f2_unnest_bin_mask([2.0, 4.0].as_ptr(), &bp, 31, &mut mask) });
    assert_eq!(mask, 0x06);

    let mut held = [0b11u64];
    let failed = [0b10u64];
    let raised = [0u64];
    let mut bs = [0b11u64];
    let mut heap = [0u64];
    let act = sift_f2_agg::unnest::exec::drop_failed_mask(&mut held, &failed, &raised, &mut bs, &mut heap, 2);
    assert_eq!((act, bs[0]), (1, 0b01));
    // SAFETY: valid string pointer.
    assert!(unsafe { sift_rs_two_stream_trunc_unit_ok(opt_slice(b"week".as_ptr(), 4), 4) });

    let xt = sift_rs_xtest_new(1).cast::<XTestEngine>();
    // SAFETY: valid handle.
    unsafe {
        sift_rs_xtest_item_begin(xt.as_mut(), 0, 0, 1);
        sift_rs_xtest_add_conj(SiftRsXtestAddConjArgs {
            ptr: xt,
            k: 0,
            part_idx: 0,
            vcol: 0,
            kcol: -1,
            op: 0,
            is_text: true,
            str_val: b"ok".as_ptr(),
            str_len: 2,
            i64_val: 0,
        });
        sift_rs_xtest_item_commit(xt.as_mut(), 0, true);
        assert_eq!(sift_rs_xtest_nactive(xt.as_ref()), 1);
        sift_rs_xtest_drop(xt);
    }

    assert!(is_outer_int_type(23));
    assert!(is_outer_fixed_type(1082));
    assert_eq!(par_arm_cap(1_000_000, 2, 64, 512), 512);
    let mut ht = [0u32; 8];
    let jk = [42i64];
    let jv = [1u32];
    spine_ht_insert(&mut ht, 7, &jk, 1, 0);
    assert_eq!(spine_ht_probe(&ht, 7, &jk, &jv, 1, &jk, 1), 0);
    let dag = build_rollup_dag(&[0b11, 0b01], &[0, 0]);
    assert_eq!((dag.nroots, dag.nchildren, &dag.rollup_parent[..2]), (1, 1, &[-1, 0][..]));
}

#[test]
fn workers_read_the_keys_of_their_own_granule() {
    use sift_pg_f2_scope::scope::unnest::par::DictCopy;
    use std::sync::Arc;

    let offsets = [0u32, 2, 4];
    let mut bytes = *b"k1k2";
    let mut copies = DictCopy::default();
    let (first, again) = (copies.copy_of(7, &offsets, &bytes), copies.copy_of(7, &offsets, &bytes));
    assert!(Arc::ptr_eq(&first, &again));
    bytes.copy_from_slice(b"m1m2");
    let next = copies.copy_of(8, &offsets, &bytes);
    assert_eq!((next.text(0), next.text(1)), (&b"m1"[..], &b"m2"[..]));
    assert_eq!((first.text(0), first.text(1)), (&b"k1"[..], &b"k2"[..]));
}

#[unsafe(no_mangle)]
extern "C" fn MemoryContextReset(_cx: *mut sift_abi::HostMemCtx) {}
#[unsafe(no_mangle)]
extern "C" fn MemoryContextDelete(_cx: *mut sift_abi::HostMemCtx) {}
#[unsafe(no_mangle)]
extern "C" fn MemoryContextAlloc(_cx: *mut sift_abi::HostMemCtx, _size: usize) -> *mut core::ffi::c_void {
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocZero(_cx: *mut sift_abi::HostMemCtx, _size: usize) -> *mut core::ffi::c_void {
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn MemoryContextAllocAligned(
    _cx: *mut sift_abi::HostMemCtx,
    _size: usize,
    _align: usize,
    _flags: i32,
) -> *mut core::ffi::c_void {
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
static mut CurrentMemoryContext: *mut sift_abi::HostMemCtx = core::ptr::null_mut();
#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_ptr: *mut core::ffi::c_void) {}
#[unsafe(no_mangle)]
extern "C" fn sift_host_realloc(_ptr: *mut core::ffi::c_void, _size: usize) -> *mut core::ffi::c_void {
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_f2agg_datum_get_size(_d: usize, _typbyval: bool, _typlen: i16) -> usize {
    0
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_f2store_agg_pgexpr_derive(
    _expr: *mut core::ffi::c_void,
    _args: *const *const core::ffi::c_void,
    _bs: *const core::ffi::c_void,
    _out: *mut core::ffi::c_void,
    _err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    sift_abi::SiftStatus::Ok
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_plan_agg_numeric_nan() -> usize {
    0
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_try_call(
    _thunk: unsafe extern "C" fn(*mut core::ffi::c_void),
    _arg: *mut core::ffi::c_void,
    _err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    sift_abi::SiftStatus::Ok
}
#[unsafe(no_mangle)]
extern "C" fn sift_pg_attach_report(
    _err: *mut sift_abi::SiftErrBuf,
    _msg: *const core::ffi::c_char,
    _detail: *const core::ffi::c_char,
    _hint: *const core::ffi::c_char,
) {
}

#[test]
fn workers_leave_elements_to_the_scan_when_the_memory_has_no_room_for_their_keys() {
    use core::ptr;
    use sift_pg_agg_exec::shared::exec::CSiftAggBudget;
    use sift_pg_base::abi::agg_types::{CSiftAggExt, CSiftAggSpec};
    use sift_pg_base::abi::sift_types::SiftGranuleDict;
    use sift_pg_base::zero::FromZeros;
    use sift_pg_f2_scope::scope::unnest::dict_map::slot::dict_fill_slot_inner;
    use sift_pg_f2_scope::scope::unnest::dict_map::{UnDictDim, UnDictDrv, UnDictMapState};
    use sift_pg_f2_scope::scope::unnest::par::UnParSlotFull;
    use sift_pg_f2_scope::scope::unnest::run::abi::CUnRun;
    use sift_pg_f2_storage::host::{CSiftF2ElemStream, CSiftF2ExtBatch};

    let (offsets, texts, codes) = ([0u32, 2, 4], *b"k1k2", [0u32, 1]);
    let dict = SiftGranuleDict { n: 2, off: offsets.as_ptr(), bytes: texts.as_ptr().cast(), part: false, gcx_gen: 7 };
    let mut stream: CSiftF2ElemStream = FromZeros::new_zeroed();
    (stream.n_elems, stream.elem_hi) = (2, 2);
    stream.child_type[0] = sift_abi::agg::SVEC_DICT32;
    stream.child_dict[0] = &dict;
    stream.child_data[0] = codes.as_ptr().cast();
    let batch = CSiftF2ExtBatch {
        n: 1,
        col: ptr::null(),
        masks: ptr::null(),
        tid: ptr::null(),
        live: ptr::null(),
        elem: (&raw const stream).cast(),
        visible: true,
        part: ptr::null(),
        granule: 0,
    };
    let mut map = UnDictMapState {
        cx: ptr::null_mut(),
        gcx: ptr::null_mut(),
        dict_gen: 0,
        batch_active: false,
        dict: ptr::null(),
        codes: ptr::null(),
        valid0: ptr::null(),
        dict_sv: ptr::null_mut(),
        seen: ptr::null_mut(),
        codes_out: [0; _],
        todo: [0; _],
        need_elem0_sv: false,
        any_drv: true,
        direct_sink: false,
        fact_need: Vec::new(),
        drv: [UnDictDrv::default(); _],
        dim_mask: 0,
        dims: core::array::from_fn(|_| UnDictDim::default()),
        keep_gen: 0,
        gcx_reserved: 0,
        dict_keep: ptr::null_mut(),
        batch_keep: ptr::null_mut(),
        batch_keep_cap: 0,
    };
    (map.drv[0].active, map.drv[0].width) = (true, 8);
    let mut budget: CSiftAggBudget = FromZeros::new_zeroed();
    // SAFETY: zeros are an extension without a join.
    let ext = unsafe { core::mem::MaybeUninit::<CSiftAggExt>::zeroed().assume_init() };
    let mut spec: CSiftAggSpec = FromZeros::new_zeroed();
    spec.nderive = 1;
    let mut run: Box<CUnRun> = Box::new(FromZeros::new_zeroed());
    (run.spec, run.x) = (&spec, &ext);
    run.budget = (&raw mut budget).cast();
    run.dict_map = (&raw mut map).cast();
    let mut slot = Box::new(UnParSlotFull::default());
    // SAFETY: the run has its statement and a budget of nothing, and the batch two elements with keys.
    unsafe { dict_fill_slot_inner(&mut run, &batch, &mut slot, 0, 2) }.unwrap();
    assert!(slot.serial_only && !slot.has_dict);
}
