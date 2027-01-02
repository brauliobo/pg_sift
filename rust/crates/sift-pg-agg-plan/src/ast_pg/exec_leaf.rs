//! PostgreSQL executor, slot, qual, JSONB, and datebin leaves (ported from `postgres/plan/join/semi.c`).
use crate::pg::NodeOpt;
use crate::plan::host::pg::{ApJsonScalar, ApMinimalTuple, ApProcNode, ApSlotInfo, pg_direct, try_pg};
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg;
use sift_plan_ir::pg_ext_types::ApEvalValue;

type Ptr = *mut PgNode;
type ConstPtr = *const PgNode;
unsafe extern "C-unwind" {
    fn sift_cb_raise_ed(ed: ConstPtr, rethrow: bool);
}

pg_direct!(pub(crate) raise_error(error: NodeOpt<'_>) -> () => sift_cb_raise_ed(PgRefOpt::as_ptr(error).cast(), false));
pg_direct!(pub(crate) extra_slot(estate: Ptr, desc: Ptr) -> Ptr => {
    pg::ExecInitExtraTupleSlot(estate.cast(), desc.cast(), &raw const pg::TTSOpsVirtual).cast()
});
pg_direct!(pub(crate) init_node(plan: Ptr, estate: Ptr, flags: i64) -> Ptr => {
    pg::ExecInitNode(plan.cast(), estate.cast(), flags as c_int).cast()
});
pg_direct!(pub init_expr(expr: Ptr, state: Ptr) -> Ptr => {
    pg::fix_opfuncids(expr.cast());
    pg::ExecInitExpr(expr.cast(), state.cast()).cast()
});
pg_direct!(pub(crate) init_qual(qual: Ptr, state: Ptr) -> Ptr => pg::ExecInitQual(qual.cast(), state.cast()).cast());
pg_direct!(plain pub store_virtual(slot: Ptr) -> Ptr => {
    let sl = slot.cast::<pg::TupleTableSlot>();
    (*sl).tts_flags &= !(pg::TTS_FLAG_EMPTY as u16);
    (*sl).tts_nvalid = (*(*sl).tts_tupleDescriptor).natts as i16;
    slot
});
pg_direct!(pub(crate) copy_slot(dest: Ptr, src: Ptr) -> Ptr => pg::ExecCopySlot(dest.cast(), src.cast()).cast());
pg_direct!(pub(crate) project(projection: NodeOpt<'_>) -> Ptr => pg::ExecProject(PgRefOpt::as_ptr(projection).cast()).cast());
pg_direct!(pub single_slot(desc: Ptr, minimal: i64) -> Ptr => {
    let ops = if minimal != 0 { &raw const pg::TTSOpsMinimalTuple } else { &raw const pg::TTSOpsVirtual };
    pg::MakeSingleTupleTableSlot(desc.cast(), ops).cast()
});
pg_direct!(pub(crate) null_tuple(slot: Ptr) -> Ptr => pg::ExecStoreAllNullTuple(slot.cast()).cast());
pg_direct!(plain pub(crate) result_desc(state: NodeOpt<'_>) -> Ptr => {
    (*PgRefOpt::as_ptr(state).cast::<pg::PlanState>()).ps_ResultTupleDesc.cast()
});
pub(crate) fn route_callback() -> Result<Ptr, SiftError> {
    Ok(crate::plan::scope::route_plan::sift_rs_scope_route_cx_gone as *const () as Ptr)
}
pg_direct!(pub(crate) rescan(state: Ptr) -> () => pg::ExecReScan(state.cast()));
pg_direct!(pub(crate) runtime_keys(context: Ptr, keys: Ptr, count: i64) -> () => {
    pg::ExecIndexEvalRuntimeKeys(context.cast(), keys.cast(), count as c_int)
});
pg_direct!(pub(crate) custom_rescan(state: NodeOpt<'_>) -> () => {
    let css = PgRefOpt::as_ptr(state).cast::<pg::CustomScanState>();
    let ps = &mut (*css).ss.ps;
    if !ps.ps_ProjInfo.is_null() {
        let sl = (*css).ss.ss_ScanTupleSlot;
        if let Some(clear) = (*(*sl).tts_ops).clear {
            clear(sl);
        }
    }
    pg::ExecScanReScan(&mut (*css).ss);
});
pg_direct!(pub clear_tuple(slot: Ptr) -> () => {
    let sl = slot.cast::<pg::TupleTableSlot>();
    if let Some(clear) = (*(*sl).tts_ops).clear {
        clear(sl);
    }
});
pg_direct!(pub(crate) store_minimal(tuple: NodeOpt<'_>, slot: NodeOpt<'_>) -> () => {
    pg::ExecStoreMinimalTuple(PgRefOpt::as_ptr(tuple).cast(), PgRefOpt::as_ptr(slot).cast(), false);
});
pg_direct!(pub(crate) proc_node(state: Ptr) -> ApProcNode => {
    let ps = state.cast::<pg::PlanState>();
    if !(*ps).chgParam.is_null() {
        pg::ExecReScan(ps);
    }
    let s = match (*ps).ExecProcNode {
        Some(f) => f(ps),
        None => ptr::null_mut(),
    };
    let is_null = s.is_null() || ((*s).tts_flags & (pg::TTS_FLAG_EMPTY as u16)) != 0;
    ApProcNode { slot: s.cast(), is_null: ptr::with_exposed_provenance_mut(usize::from(is_null)) }
});
pg_direct!(pub(crate) eval_switch(expr: Ptr, context: Ptr) -> ApEvalValue => {
    let state = expr.cast::<pg::ExprState>();
    let ec = context.cast::<pg::ExprContext>();
    let ty = u64::from(pg::exprType((*state).expr.cast()));
    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*ec).ecxt_per_tuple_memory.cast());
    let mut nl = false;
    let val = match (*state).evalfunc {
        Some(f) => f(state, ec, &mut nl),
        None => {
            nl = true;
            0
        }
    };
    ApEvalValue { value: val as u64, ty, is_null: u64::from(nl) }
});
pg_direct!(pub(crate) eval_expr(expr: Ptr, context: Ptr) -> ApEvalValue => {
    let state = expr.cast::<pg::ExprState>();
    let ec = context.cast::<pg::ExprContext>();
    let mut nl = false;
    let val = match (*state).evalfunc {
        Some(f) => f(state, ec, &mut nl),
        None => {
            nl = true;
            0
        }
    };
    ApEvalValue { value: val as u64, ty: 0, is_null: u64::from(nl) }
});
pg_direct!(pub(crate) exec_qual(expr: Ptr, context: Ptr, slot: Ptr) -> u64 => {
    let ec = context.cast::<pg::ExprContext>();
    let saved = (*ec).ecxt_scantuple;
    if !slot.is_null() {
        (*ec).ecxt_scantuple = slot.cast();
    }
    let ok = pg::ExecQual(expr.cast(), ec);
    (*ec).ecxt_scantuple = saved;
    u64::from(ok)
});
pg_direct!(raw pub(crate) slot_info(slot: Ptr, all: i64) -> ApSlotInfo => {
    let s = slot.cast::<pg::TupleTableSlot>();
    let td = (*s).tts_tupleDescriptor;
    let natts = if td.is_null() { 0 } else { (*td).natts };
    if all != 0 && natts > i32::from((*s).tts_nvalid) {
        try_pg(|| pg::slot_getsomeattrs(s, natts))?;
    }
    let is_null = s.is_null() || ((*s).tts_flags & (pg::TTS_FLAG_EMPTY as u16)) != 0;
    Ok(ApSlotInfo {
        values: (*s).tts_values.cast(),
        nulls: (*s).tts_isnull.cast(),
        desc: td.cast(),
        is_null: u64::from(is_null),
        natts: natts.max(0) as u64,
    })
});
pg_direct!(raw pub(crate) slot_attr(slot: Ptr, att: i64) -> ApEvalValue => {
    let s = slot.cast::<pg::TupleTableSlot>();
    if att > 0 && att <= i64::from((*s).tts_nvalid) {
        let idx = (att - 1) as usize;
        let val = *(*s).tts_values.add(idx);
        let nl = *(*s).tts_isnull.add(idx);
        return Ok(ApEvalValue { value: val as u64, ty: 0, is_null: u64::from(nl) });
    }
    try_pg(|| {
        let mut nl = false;
        let val = pg::slot_getattr(s, att as c_int, &mut nl);
        ApEvalValue { value: val as u64, ty: 0, is_null: u64::from(nl) }
    })
});
pg_direct!(pub(crate) minimal_tuple(slot: Ptr) -> ApMinimalTuple => {
    let sl = slot.cast::<pg::TupleTableSlot>();
    let mt = match (*(*sl).tts_ops).get_minimal_tuple {
        Some(f) => f(sl),
        None => pg::ExecCopySlotMinimalTuple(sl),
    };
    ApMinimalTuple { tuple: mt.cast(), len: ptr::with_exposed_provenance_mut((*mt).t_len as usize) }
});

#[repr(C)]
struct ApScopeShell {
    css: pg::CustomScanState,
    rs: Ptr,
}

pg_direct!(plain pub(crate) scope_shell(shell: Ptr, state: Ptr, write: i64) -> Ptr => {
    let sh = &mut *shell.cast::<ApScopeShell>();
    if write != 0 {
        sh.rs = state;
    }
    sh.rs
});

pub(crate) fn json_scalar(data: &[u8], render: bool) -> Result<ApJsonScalar, SiftError> {
    try_pg(|| unsafe {
        let len = data.len();
        let jb = pg::palloc(len).cast::<pg::Jsonb>();
        copy_opt(data.as_ptr(), jb.cast::<u8>(), len);
        let mut value = pg::JsonbValue { type_: pg::jbvType(0), val: pg::JsonbValue__bindgen_ty_1 { boolean: false } };
        if !pg::JsonbExtractScalar(&mut (*jb).root, &mut value) {
            let rendered = if render {
                pg::JsonbToCString(ptr::null_mut(), &mut (*jb).root, len as c_int).cast()
            } else {
                ptr::null_mut()
            };
            return ApJsonScalar { data: rendered, length: 0, kind: 0, scalar: false, boolean: false };
        }
        let kind = value.type_.0;
        let (out_data, out_len, out_bool) = match kind {
            1 => (value.val.string.val.cast(), value.val.string.len as u64, false),
            2 => (value.val.numeric.cast(), 0, false),
            3 => (ptr::null_mut(), 0, value.val.boolean),
            _ => (ptr::null_mut(), 0, false),
        };
        ApJsonScalar { data: out_data, length: out_len, kind, scalar: true, boolean: out_bool }
    })
}

pub(crate) fn datebin_check(status: u64) -> Result<(), SiftError> {
    if status == 0 {
        return Ok(());
    }
    // SAFETY: `sift_datebin_message` returns a static NUL-terminated C string.
    let msg =
        unsafe { sift_pg_base::cstr::cstr_lossy(sift_pg_agg_exec::win::datebin::sift_datebin_message(status as u32)) }
            .into_owned();
    if status == 3 { Err(SiftError::unsupported(msg, "")) } else { Err(SiftError::range(msg)) }
}

pub(crate) fn bigint_overflow() -> Result<(), SiftError> {
    Err(SiftError::range("bigint out of range"))
}
