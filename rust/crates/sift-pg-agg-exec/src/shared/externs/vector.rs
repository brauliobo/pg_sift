use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_extern! {
    pub fn sift_vx_index(input: *mut sift_abi::handles::SiftAggInput, ix: *mut sift_abi::HostIndexOptInfo) -> SiftStatus;
    pub fn sift_vx_relation(input: *mut sift_abi::handles::SiftAggInput, idx: *mut sift_abi::HostRel) -> SiftStatus;
    pub fn sift_vx_table(input: *mut sift_abi::handles::SiftAggInput, rel: *mut sift_abi::HostRel) -> SiftStatus;
    pub fn sift_vx_holds(input: *mut sift_abi::handles::SiftAggInput, att: i64, cls: u64, ok: *mut bool) -> SiftStatus;
    pub fn sift_vx_constant(expr: *mut sift_abi::PgNode, found: *mut bool, value: *mut u64, isnull: *mut bool) -> SiftStatus;
    pub fn sift_vx_nth(list: *mut sift_abi::PgList, index: i64, item: *mut *mut c_void) -> SiftStatus;
    pub fn sift_vx_when(list: *mut sift_abi::PgList, index: i64, expr: *mut *mut sift_abi::handles::Expr, result: *mut *mut sift_abi::handles::Expr) -> SiftStatus;
    pub fn sift_vx_function(f: *mut sift_abi::handles::FuncExpr, coll: *mut u64, variadic: *mut bool) -> SiftStatus;
    pub fn sift_vx_elements(list: *mut sift_abi::PgList, count: i64, items: *mut *mut sift_abi::PgList) -> SiftStatus;
    pub fn sift_vx_length(list: *mut sift_abi::PgList, count: *mut i64) -> SiftStatus;
    pub fn sift_vx_meta(src: *mut u8, indexed: *mut bool, limit: *mut f64) -> SiftStatus;
    pub fn sift_vx_explain(es: *mut sift_abi::PgExplainState, analyze: *mut bool, text_format: *mut bool, verbose: *mut bool) -> SiftStatus;
}
sift_pg_base::pg_status! {
    pub fn sift_vx_inspect(node: *mut sift_abi::PgNode, kind: *mut i64, detail: *mut i64, att: *mut i64, typid: *mut u64, base: *mut u64, result: *mut u64, coll: *mut u64, value: *mut u64, flag: *mut bool, catalog: *mut bool, args: *mut *mut c_void, arg: *mut *mut sift_abi::handles::Expr, fallback: *mut *mut sift_abi::handles::Expr, name: *mut *mut core::ffi::c_char);
    pub fn sift_vx_var(var: *mut sift_abi::handles::Var, att: *mut i64, typmod: *mut i64, typid: *mut u64);
    pub fn sift_vx_copy(ctx: *mut sift_abi::HostMemCtx, value: u64, result: *mut u64);
    pub fn sift_vx_pattern(ctx: *mut sift_abi::HostMemCtx, data: *mut core::ffi::c_char, len: u64, icase: bool, result: *mut *mut c_void, flags: *mut i64);
    pub fn sift_vx_numeric_copy(ctx: *mut sift_abi::HostMemCtx, value: u64, result: *mut u64, nan: *mut bool);
    pub fn sift_vx_scale(value: u64, special: *mut bool, factor: i64, scale: *mut i64, result: *mut i64, failed: *mut bool);
    pub fn sift_vx_text(value: u64, data: *mut *mut core::ffi::c_char, len: *mut u64);
    pub fn sift_vx_param(param: *mut sift_abi::handles::Param, params: *mut sift_abi::handles::ParamListInfoData, estate: *mut sift_abi::PgExecutorState, found: *mut bool, null_out: *mut bool, value: *mut u64);
    pub fn sift_vx_zone(ctx: *mut sift_abi::HostMemCtx, name: *mut core::ffi::c_char, named: bool, found: *mut bool, utc: *mut bool, zone: *mut *mut sift_abi::handles::ZoneOff);
    pub fn sift_vx_date(expr: *mut sift_abi::PgNode, unwrap: bool, typid: *mut u64, arg: *mut *mut c_void);
    pub fn sift_vx_array(expr: *mut sift_abi::handles::ScalarArrayOpExpr, limit: i64, isnull: *mut bool, typid: *mut u64, large: *mut bool, count: *mut i64, values: *mut *mut u64, flags: *mut *mut bool);
    pub fn sift_vx_bounds(ctx: *mut sift_abi::HostMemCtx, expr: *mut sift_abi::PgNode, params: *mut sift_abi::handles::ParamListInfoData, result: *mut sift_abi::handles::SiftAggVexpr, rel: u64, input: u64, added: *mut bool);
    pub fn sift_vx_cstring(expr: *mut sift_abi::PgNode, ok: *mut bool, result: *mut *mut core::ffi::c_char);
    pub fn sift_vx_collation(oid: u64, binary: *mut bool, deterministic: *mut bool, ctype: *mut bool, ascii: *mut bool);
    pub fn sift_vx_type(e: *mut sift_abi::PgNode, typid: *mut u64);
    pub fn sift_vx_literal(expr: *mut sift_abi::PgNode, mode: i64, kind: *mut i64, typid: *mut u64, len: *mut u64, found: *mut bool, arg: *mut *mut c_void, value: *mut *mut core::ffi::c_char);
    pub fn sift_vx_add(set: *mut sift_abi::handles::SiftInSet, value: u64, scale: i64);
    pub fn sift_vx_filter(ctx: *mut sift_abi::handles::SiftVexprCtx, prog: *mut sift_abi::handles::SiftVexprProg, cols: *mut sift_abi::handles::SiftVec, masks: *mut sift_abi::handles::SiftVexprMaskIn, mask: *mut u64, count: u64, result: *mut u64);
    pub fn sift_vx_order(ctx: *mut sift_abi::HostMemCtx, plan: *mut sift_abi::handles::SiftAggSpec, slot: *mut sift_abi::HostSlot, states: *mut sift_abi::handles::ExprState, desc: *mut *mut sift_abi::PgTupleDesc, input: *mut *mut sift_abi::HostSlot, minimal: *mut u64, context: *mut u64, count: *mut i64);
    pub fn sift_vx_step(ctx: *mut sift_abi::HostMemCtx, src: *mut sift_abi::HostSlot, dest: *mut sift_abi::HostSlot, context: *mut sift_abi::PgExprContext, states: *mut sift_abi::handles::ExprState, group: *mut sift_abi::handles::SiftAggGroup, attrs: i64, orders: i64, grouped: bool, next: u64, result: *mut bool);
    pub fn sift_vx_slot(src: *mut sift_abi::HostSlot, dest: *mut sift_abi::HostSlot, count: i64);
    pub fn sift_vx_end(sweep: *mut sift_abi::handles::SiftAggSweep, input: *mut sift_abi::HostSlot, output: *mut sift_abi::HostSlot, ctx: *mut sift_abi::PgExprContext);
    pub fn sift_vx_spread(scan: *mut sift_abi::handles::SiftAggScanSrc, att: i64, freq: *mut f64, distinct: *mut f64, found: *mut bool, rows: *mut u64);
    pub fn sift_vx_next(sweep: *mut sift_abi::handles::SiftAggSweep, result: *mut *mut sift_abi::handles::SiftAggGroup);
    pub fn sift_vx_done(sweep: *mut sift_abi::handles::SiftAggSweep, group: *mut sift_abi::handles::SiftAggGroup, spills: *mut u64);
    pub fn sift_vx_begin(handle: *mut *mut c_void, src: *mut sift_abi::handles::SiftAggScanSrc, snapshot: *mut sift_abi::HostSnap, stats: *mut sift_abi::handles::SiftAggScanStats, desc: *mut sift_abi::PgTupleDesc, key: *mut sift_abi::handles::SiftAggSweepLead, oid: u64, first: bool);
}
