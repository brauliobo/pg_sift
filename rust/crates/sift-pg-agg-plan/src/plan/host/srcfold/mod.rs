use super::inlines::sift_agg_vatt_is_json;
use crate::abi::consts::{SAGG_SRC_ATTR, SAGG_SRC_DIM};
use crate::plan::bridge::support::sift_agg_class;
use crate::plan::expr::lower::{
    sift_agg_input_bind, sift_agg_input_init_rel, sift_agg_input_init_table, sift_agg_vexpr_quals,
    string_lowering::CSiftAggVexprFull,
};
use crate::plan::expr::numeric::sift_vn_prefix_of;
use crate::plan::group::driver::{sift_agg_group_add_rows, sift_agg_spec_count_only};
use crate::plan::group::node::sift_agg_group_update;
use crate::plan::node::datum::sift_agg_refuse_nan;
use crate::plan::node::pipe::exports::{
    sift_agg_pipe_dim_slot, sift_agg_pipe_take_emit, sift_agg_vec_col, sift_agg_vec_fclause,
};
use crate::plan::pb::exports::join::sift_datebin_raise;
use crate::plan::pb::exports::sift_text_qual_of;
use crate::plan::qual::exports::{
    sift_agg_bq_filter, sift_agg_bq_limit_text_pruning, sift_agg_bq_open, sift_agg_bq_open_uncast,
};
use crate::plan::qual::granule_bounds::sift_agg_ranges_of;
use crate::plan::qual::jsonb::col_input_attno;
use crate::plan::s1::exports::{
    sift_agg_clause_bind, sift_agg_derive_vec_type, sift_agg_pgexpr_bind, sift_agg_pgexpr_sourceless,
};
use crate::plan::scope::scan_weights::{sift_agg_scope_emit, sift_agg_scope_fold};
use crate::plan::star::run_exports::{
    sift_agg_star_attach, sift_agg_star_found_col, sift_agg_star_joins_none, sift_agg_star_scan_end,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{
    SAGG_C_DATUM, SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SIFT_VEC_WORDS, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
};
use sift_abi::handles::{
    SiftAggBatch, SiftAggBq, SiftAggFuseCohort, SiftAggGroup, SiftAggInput, SiftAggRows, SiftAggScanArm,
    SiftAggScanStats, SiftAggSource, SiftAggStarRun, SiftAggVexpr, SiftRsOwned, SiftSrcFold, SiftSrcFoldArgs,
    SiftSrcFoldState, SiftSrcOpenArg, SiftTidBridge,
};
use sift_abi::pg::SK_SEARCHNOTNULL;
use sift_abi::pg::{BOOLOID, INT8OID, JSONBOID};
use sift_abi::{HostMemCtx, HostRel, PgExecutorState, PgList, SiftErrBuf, SiftStatus};
use sift_agg_exec::win_tseries_wire_types::CSiftDateBin;
use sift_pg_agg_abi::core_periodic::{CSiftAggBound, CSiftAggRange, CSiftAggRangeSet};
use sift_pg_agg_exec::abi::inline::sift_agg_ext_piped;
use sift_pg_agg_exec::abi::spec::{
    CSiftAggBin, CSiftAggPipe, CSiftAggScanArm, CSiftAggScanStats, CSiftAggSpec, CSiftAggXDim,
};
use sift_pg_agg_exec::abi::vec::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::common::vec_takes_nan;
use sift_pg_agg_exec::filter::eval::{CSiftClause, sift_clause_eval, sift_clause_union_rows};
use sift_pg_agg_exec::group::filter_derive::{CSiftAggDerived, sift_agg_derive_batch};
use sift_pg_agg_exec::pipe::exec::{
    sift_agg_key_takes_nan, sift_agg_pipe_finish, sift_agg_pipe_new, sift_agg_pipe_run,
};
use sift_pg_agg_exec::shared::plan::abi_unnest::CSiftAggInCol;
use sift_pg_agg_exec::shared::plan::expr_lower::CSiftAggInput;
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseCohort;
use sift_pg_agg_exec::vexpr::expr_str::{CSiftAggCol, CSiftAggDerive, sift_vx_affine_check_range, sift_vx_out_init};
use sift_pg_agg_exec::win::datebin::sift_datebin_batch;
use sift_pg_agg_exec::win::partsort::CSiftAggBatch;
use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;
use sift_pg_base::abi::engine::SiftTidBridge as CTidBridge;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::externs as pg_externs;
use sift_pg_base::pg::server as pg_server;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::am::index_api::sift_col_rel_private;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_col::fold_driver::{
    CmFoldBatch, CmFoldColumns, CmFoldDrainInfo, SiftSrcOpen, sift_rs_srcfold_add_col, sift_srcfold_batch,
    sift_srcfold_finish, sift_srcfold_heap_quals, sift_srcfold_new, sift_srcfold_run,
};
use sift_pg_col::host::types::agg::CSiftVecParts;
use sift_pg_sys::pg;
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD};

const SIFT_AGG_SCALE_DATUM: i16 = -1;
const SIFT_AGG_SCORE_ATTNO: i16 = -1;
const SIFT_AGG_FOUND_ATTNO_0: i32 = -200;
const SIFT_AGG_JLEAF_VATT: i32 = 1 << 14;
const SIFT_AGG_JF8_VATT: i32 = 26624;
const SIFT_AGG_JPRES_VATT: i32 = 28672;
const SIFT_AGG_JHELD_VATT: i32 = 29696;
const SIFT_AGG_JINT_VATT: i32 = 30720;
const SIFT_AGG_MAX_SETS: c_int = 4;
const SVD_NUM_EXPR: u32 = 6;
const SVD_PG_EXPR: u32 = 7;
const COL_STRAT_NE: u16 = 6;
const COL_STRAT_LIKE: u16 = 7;
const COL_STRAT_NOT_LIKE: u16 = 9;
const COL_STRAT_JSONB_EXISTS: u16 = 30;
const COL_STRAT_JSONB_TYPE: u16 = 32;
const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const SK_SEARCHNULL: c_int = 0x0040;
const INDEX_VAR: u32 = 65002;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSrcFoldArgs {
    pub spec: *const CSiftAggSpec,
    pub group: *mut SiftAggGroup,
    pub stats: *mut CSiftAggScanStats,
    pub star: *mut SiftAggStarRun,
    pub rows: *mut SiftAggRows,
    pub gate: *const CSiftClause,
    pub emit:
        Option<unsafe extern "C" fn(*mut c_void, *const CSiftBatchSel, *const *mut CSiftVec, *const *mut CSiftVec)>,
    pub emit_arg: *mut c_void,
    pub host: *mut HostRel,
    pub is_table: bool,
    pub quals: *mut PgList,
    pub estate: *mut PgExecutorState,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSrcBound {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub nvals: c_int,
    pub vals: *const i64,
    pub isnull: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CSiftAggGranCounts {
    read: u64,
    pruned_zone: u64,
    pruned_skip: u64,
    pruned_search: u64,
    bridge_rows: u64,
    rows: u64,
    vetted: u64,
    log_vetted: u64,
    reread: u64,
    point_rows: u64,
}

#[repr(C)]
struct CSiftAggSourceFull {
    next: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull, *mut CSiftAggBatch) -> bool>,
    skip: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull, *const i64, *const bool)>,
    fetch: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull, u64, *const i16, c_int, *mut usize, *mut bool) -> bool>,
    close: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull)>,
    raise: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull, c_int, u64)>,
    granules: Option<unsafe extern "C" fn(*mut CSiftAggSourceFull, *mut CSiftAggGranCounts)>,
}

#[repr(C)]
struct FoldBin {
    key: c_int,
    bin: CSiftDateBin,
    src: *const CSiftVec,
    out: *mut i64,
    vec: CSiftVec,
}

#[repr(C)]
struct SiftSrcFoldData {
    a: CSiftSrcFoldArgs,
    cx: *mut HostMemCtx,
    input: CSiftAggInput,
    quals: *mut CSiftAggVexprFull,
    residual: *mut PgList,
    vec: [CSiftVec; SIFT_AGG_MAX_COLS],
    tidvec: CSiftVec,
    scope_member: *const CSiftVec,
    keyvec: *mut *mut CSiftVec,
    argvec: *mut *mut CSiftVec,
    fact: *mut *mut CSiftVec,
    nbins: c_int,
    nderived: c_int,
    bins: *mut FoldBin,
    derived: *mut CSiftAggDerived,
    bq: *mut SiftAggBq,
    bq_prefix: *mut SiftAggBq,
    bq_uncast: *mut SiftAggBq,
    gate_clause: *mut CSiftClause,
    pipe: *mut CSiftAggPipe,
    bs: CSiftBatchSel,
    tag: *const u64,
    src: *mut SiftAggSource,
    count_only: bool,
    into: *mut SiftAggGroup,
    gated_scratch: [u64; SIFT_VEC_WORDS],
    rs: *mut SiftSrcFoldState,
    own: *mut SiftRsOwned,
}

#[inline]
fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if i32::from(c.scale) == i32::from(SIFT_AGG_SCALE_DATUM) || c.typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        sift_agg_class(c.typid) as u32
    }
}

#[inline]
fn agg_col_batch_attno(c: &CSiftAggCol) -> c_int {
    if c.jleaf == 0 {
        i32::from(c.attno)
    } else if c.jtype {
        col_input_attno(c)
    } else {
        SIFT_AGG_JLEAF_VATT + i32::from(c.jleaf) - 1
    }
}

#[inline]
fn agg_attno_found(attno: c_int) -> c_int {
    if attno <= SIFT_AGG_FOUND_ATTNO_0 { SIFT_AGG_FOUND_ATTNO_0 - attno } else { -1 }
}

#[inline]
fn agg_vatt_raises(attno: c_int) -> bool {
    (SIFT_AGG_JF8_VATT..SIFT_AGG_JPRES_VATT).contains(&attno) || attno >= SIFT_AGG_JINT_VATT
}

#[inline]
fn agg_datebin(b: &CSiftAggBin) -> CSiftDateBin {
    CSiftDateBin {
        stride_us: b.stride_us,
        origin: b.origin,
        date_source: b.date_source,
        out_date: b.out_date,
        stride_status: b.status,
    }
}

#[inline]
fn spec_fvec(s: &CSiftAggSpec) -> c_int {
    s.filter_vec() as c_int
}

#[inline]
fn spec_nvec(s: &CSiftAggSpec) -> c_int {
    s.vectors() as c_int
}

fn raise_pg_err(code: c_int, msg: &str, hint: Option<&str>) -> ! {
    sift_pg_base::pg::error::pg_ereport(pg::ERROR, sift_host::SqlState(code), msg, hint);
    unreachable!()
}

fn rel_label(relid: u32) -> String {
    unsafe {
        let name = pg::get_rel_name(relid);
        if name.is_null() { format!("OID {relid}") } else { sift_pg_base::cstr::cstr_lossy(name).into_owned() }
    }
}

fn pg_unwrap<T>(r: Result<T, sift_host::SiftError>) -> T {
    match r {
        Ok(v) => v,
        Err(e) => unsafe {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e));
            core::hint::unreachable_unchecked()
        },
    }
}

unsafe extern "C" fn fold_reads_vatt(n: *mut pg::Node, vatt: *mut u8) -> bool {
    unsafe {
        if n.is_null() {
            return false;
        }
        if (*n).type_ == pg::NodeTag::T_Var && i32::from((*n.cast::<pg::Var>()).varattno) == *vatt.cast::<c_int>() {
            return true;
        }
        pg_externs::expression_tree_walker_impl(n, fold_reads_vatt, vatt)
    }
}

fn fold_sl(s: &CSiftAggSpec, c: CSiftAggCol) -> bool {
    c.derive > 0
        && unsafe {
            let d: *const CSiftAggDerive = &s.derive[(c.derive - 1) as usize];
            sift_agg_pgexpr_sourceless((s as *const CSiftAggSpec).cast(), d.cast())
        }
}

fn member_path(s: &CSiftAggSpec, jmember: c_int) -> *mut PgList {
    unsafe {
        let jm = PgListRef::<pg::List>::from_raw(s.jmembers.cast());
        let Some(item) = jm.iter().nth((jmember - 1) as usize).flatten() else {
            return ptr::null_mut();
        };
        let path = pg::list_copy_tail(item.as_ptr(), 3);
        let pref = PgListRef::<pg::Node>::from_raw(path.cast());
        if let Some(last) = pref.iter().last().flatten()
            && (*last.as_ptr()).type_ == pg::NodeTag::T_Const
        {
            return pg::list_truncate(path, (pref.len() - 1) as c_int).cast();
        }
        path.cast()
    }
}

fn member_numeric_match(s: &CSiftAggSpec, jmember: c_int) -> *const pg::Const {
    unsafe {
        let jm = PgListRef::<pg::List>::from_raw(s.jmembers.cast());
        let Some(item) = jm.iter().nth((jmember - 1) as usize).flatten() else {
            return ptr::null();
        };
        let iref = PgListRef::<pg::Node>::from_raw(item.as_ptr().cast());
        if let Some(last) = iref.iter().last().flatten()
            && (*last.as_ptr()).type_ == pg::NodeTag::T_Const
        {
            return last.as_ptr().cast();
        }
        ptr::null()
    }
}

fn fold_col_for(f: &mut SiftSrcFoldData, mut c: CSiftAggCol, takes_nan: bool, gate: c_int) -> c_int {
    unsafe {
        let spec = &*f.a.spec;
        if c.derive > 0 {
            c = spec.derive[(c.derive - 1) as usize].src;
        }
        let cls = agg_col_class(&c);
        let attno = agg_col_batch_attno(&c);
        let mut vatt = col_input_attno(&c);
        if !((c.attno > 0
            || i32::from(c.attno) == i32::from(SIFT_AGG_SCORE_ATTNO)
            || agg_attno_found(i32::from(c.attno)) >= 0)
            && cls != SAGG_C_NONE)
        {
            let lbl = rel_label(spec.relid);
            raise_pg_err(
                pg::ERRCODE_INTERNAL_ERROR,
                &format!("column {} of relation {lbl} is not one the source fold reads", c.attno),
                None,
            );
        }
        let reads_vatt = fold_reads_vatt(spec.vqual.cast(), (&raw mut vatt).cast());
        let (mut slot, mut is_new) = (0 as c_int, false);
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_srcfold_add_col(
            f.rs.cast(),
            attno,
            i32::from(c.jmember),
            cls as c_int,
            takes_nan,
            gate,
            vatt,
            c.jsonb_cast,
            c.jint,
            agg_vatt_raises(vatt),
            reads_vatt,
            f.input.ncols,
            &mut slot,
            &mut is_new,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(sift_pg_base::guard::err_from_buf(st, &eb)));
        }
        if is_new {
            let idx = f.input.ncols as usize;
            f.input.ncols += 1;
            f.input.col[idx] = CSiftAggInCol {
                attno: attno as i16,
                typid: c.typid,
                scale: c.scale as i16,
                prec: 0,
                path: if c.jmember > 0 { member_path(spec, i32::from(c.jmember)).cast() } else { ptr::null_mut() },
                numeric_match: if c.jmember > 0 {
                    member_numeric_match(spec, i32::from(c.jmember)).cast()
                } else {
                    ptr::null()
                },
                r#type: match cls {
                    SAGG_C_F64 => SVEC_F64,
                    SAGG_C_TEXT => SVEC_STRVIEW,
                    SAGG_C_DATUM => SVEC_DATUM,
                    _ => SVEC_I64,
                },
                jsonb_cast: c.jsonb_cast,
                jint: c.jint,
            };
        }
        slot
    }
}

fn fold_slot_of(f: &mut SiftSrcFoldData, c: &CSiftAggCol, tn: bool) -> c_int {
    unsafe {
        if c.derive > 0 {
            f.input.ncols + i32::from(c.derive) - 1
        } else if c.src == SAGG_SRC_DIM {
            sift_agg_pipe_dim_slot(f.pipe.cast(), i32::from(c.dim), i32::from(c.slot))
        } else {
            fold_col_for(f, *c, tn, 0)
        }
    }
}

fn spec_vatt_col(spec: &CSiftAggSpec, attno: c_int, typid: u32, scale: i16) -> CSiftAggCol {
    for k in &*spec.keys {
        if col_input_attno(k) == attno {
            return *k;
        }
    }
    for a in &*spec.calls {
        if col_input_attno(&a.arg) == attno {
            return a.arg;
        }
    }
    for f in &spec.fcol[..spec.nfcols.max(0) as usize] {
        if col_input_attno(f) == attno {
            return *f;
        }
    }
    CSiftAggCol { attno, typid, scale: i32::from(scale), ..CSiftAggCol::new_zeroed() }
}

unsafe extern "C" fn fold_bq_col(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    unsafe {
        let f = &mut *arg.cast::<SiftSrcFoldData>();
        let col = &*c;
        let spec = &*f.a.spec;
        let ac = if sift_agg_vatt_is_json(i64::from(col.attno)) {
            spec_vatt_col(spec, i32::from(col.attno), col.typid, col.scale)
        } else {
            CSiftAggCol {
                attno: i32::from(col.attno),
                typid: col.typid,
                scale: i32::from(col.scale),
                ..CSiftAggCol::new_zeroed()
            }
        };
        let slot = fold_col_for(f, ac, false, 0) as usize;
        &raw const f.vec[slot]
    }
}

fn fold_setup_quals(f: &mut SiftSrcFoldData) {
    unsafe {
        let mut source: *mut PgList = ptr::null_mut();
        let pli =
            if !f.a.estate.is_null() { (*f.a.estate.cast::<pg::EState>()).es_param_list_info } else { ptr::null_mut() };
        if f.a.is_table {
            sift_agg_input_init_table((&raw mut f.input).cast(), f.a.host.cast());
        } else {
            sift_agg_input_init_rel((&raw mut f.input).cast(), f.a.host.cast());
        }
        if !f.a.estate.is_null() {
            sift_agg_input_bind((&raw mut f.input).cast(), f.a.estate.cast());
        }
        for cl in PgListRef::<pg::Node>::from_raw(f.a.quals.cast()).iter().flatten() {
            let mut sc = f.input;
            let pr =
                pg_server::MemoryContextAllocZero(f.cx, size_of::<CSiftAggVexprFull>()).cast::<CSiftAggVexprFull>();
            let mut tq = [0u8; 64];
            let mut col: *const pg::Var = ptr::null();
            let tr = pg_unwrap(sift_pg_base::pg::mcxt::mcxt_create_small(f.cx, c"sift source fold trial"));
            let old = sift_pg_base::pg::PgMcxtGuard::switch(tr);
            let ok = !sift_text_qual_of(
                PgRef::from_raw(cl.as_ptr().cast()),
                1,
                tq.as_mut_ptr().cast(),
                (&raw mut col).cast(),
            ) && sift_agg_vexpr_quals(
                tr.cast(),
                pg_server::lappend(ptr::null_mut(), cl.as_ptr().cast()).cast(),
                1,
                pli.cast(),
                (&raw mut sc).cast(),
                pr.cast(),
            );
            drop(old);
            pg::pfree(pr.cast());
            sift_pg_base::pg::mcxt::pg_mcxt_delete(tr);
            if ok {
                source = pg_server::lappend(source, cl.as_ptr().cast());
            } else {
                f.residual = pg_server::lappend(f.residual, cl.as_ptr().cast());
            }
        }
        if !source.is_null() {
            f.quals = pg_server::MemoryContextAllocZero(f.cx, size_of::<CSiftAggVexprFull>()).cast();
            if !sift_agg_vexpr_quals(
                f.cx.cast(),
                source.cast(),
                1,
                pli.cast(),
                (&raw mut f.input).cast(),
                f.quals.cast(),
            ) {
                let lbl = rel_label((*f.a.spec).relid);
                raise_pg_err(
                    pg::ERRCODE_INTERNAL_ERROR,
                    &format!("the quals of the aggregate scan of {lbl} compiled when each was tried alone"),
                    None,
                );
            }
        }
        let spec = &*f.a.spec;
        let vq = PgListRef::<pg::Node>::from_raw(spec.vqual.cast());
        for (i, cl) in vq.iter().take(spec.vqual_prune_n.max(0) as usize).enumerate() {
            let _ = i;
            let Some(cl) = cl else { continue };
            let mut set = CSiftAggRangeSet { range: ptr::null_mut(), nranges: 0, periodic: false };
            if !sift_agg_ranges_of(
                &*f.cx,
                Some(cl),
                1,
                PgRef::from_raw(pli),
                (&raw const f.input).cast::<SiftAggInput>().as_ref(),
                Some(&mut set),
            ) {
                continue;
            }
            if f.quals.is_null() {
                f.quals = pg_server::MemoryContextAllocZero(f.cx, size_of::<CSiftAggVexprFull>()).cast();
            }
            if (*f.quals).nsets == SIFT_AGG_MAX_SETS {
                return;
            }
            let ns = (*f.quals).nsets as usize;
            (*f.quals).nsets += 1;
            let sets =
                opt_slice_mut((*f.quals)._sets.as_mut_ptr().cast::<CSiftAggRangeSet>(), SIFT_AGG_MAX_SETS as usize);
            sets[ns] = set;
            (*f.a.stats).src_filters += u64::from(set.periodic);
        }
    }
}

fn fold_bind_cols(f: &mut SiftSrcFoldData) {
    unsafe {
        let spec = &*f.a.spec;
        let x = spec.ext;
        let nvec = spec_nvec(spec);
        let (keyvec, argvec) =
            (opt_slice_mut(f.keyvec, spec.keys.len()), opt_slice_mut(f.argvec, nvec.max(0) as usize));
        for (i, key) in (&*spec.keys).iter().enumerate() {
            if key.src != SAGG_SRC_DIM && !fold_sl(spec, *key) {
                keyvec[i] = &raw mut f.vec[fold_col_for(f, *key, sift_agg_key_takes_nan(spec, i as c_int), 0) as usize];
            }
        }
        for (v, slot) in argvec.iter_mut().enumerate() {
            let vc = sift_agg_vec_col((spec as *const CSiftAggSpec).cast(), v as c_int).cast::<CSiftAggCol>();
            if !vc.is_null() && (*vc).src != SAGG_SRC_DIM && !fold_sl(spec, *vc) {
                let fc = sift_agg_vec_fclause((spec as *const CSiftAggSpec).cast(), v as c_int);
                *slot = &raw mut f.vec[fold_col_for(f, *vc, vec_takes_nan(spec, v as c_int), fc) as usize];
            }
        }
        if !x.is_null() {
            let xr = &*x;
            for d in 0..xr.ndims.max(0) as usize {
                let dim = &xr.dim[d];
                for k in 0..dim.nkeys.max(0) as usize {
                    if dim.kx[k] == 0 && dim.fsrc[k] == SAGG_SRC_ATTR {
                        let kc = crate::ile::host_spec::sift_agg_xdim_key_col(
                            (dim as *const CSiftAggXDim).cast(),
                            k as c_int,
                        );
                        fold_col_for(f, kc, false, 0);
                    }
                }
                let mut flag = CSiftAggCol::new_zeroed();
                if sift_agg_star_found_col(
                    f.a.star.cast::<crate::plan::star::run::CSiftAggStarRun>().as_ref(),
                    d as c_int,
                    Some(&mut flag),
                ) {
                    fold_col_for(f, flag, false, 0);
                }
            }
            for i in 0..xr.nrcol.max(0) as usize {
                let rc = xr.rcol[i];
                if rc.src == SAGG_SRC_ATTR && rc.derive == 0 {
                    fold_col_for(f, rc, false, 0);
                }
            }
        }
        if !spec.scope_weights.is_null() {
            let sw_col = (*spec.scope_weights).col;
            let sl = fold_col_for(f, sw_col, false, 0) as usize;
            f.scope_member = &raw const f.vec[sl];
        }
        let nder = spec.nderive.max(0) as usize;
        f.derived = pg_server::MemoryContextAllocZero(f.cx, nder.max(1) * size_of::<CSiftAggDerived>()).cast();
        f.nderived = spec.nderive;
        let sp_p = (spec as *const CSiftAggSpec).cast();
        let derived = opt_slice_mut(f.derived, nder);
        for k in 0..nder {
            let sd = &spec.derive[k];
            let sd_p = ptr::from_ref(sd).cast::<c_void>();
            let prefix = (0..k)
                .find(|&j| sift_vn_prefix_of(ptr::from_ref(&spec.derive[j]).cast(), sd_p.cast()))
                .map_or(ptr::null_mut(), |j| &raw mut derived[j]);
            let src = if !sift_agg_pgexpr_sourceless(sp_p, sd_p) {
                &raw const f.vec[fold_col_for(f, sd.src, sd.kind == SVD_PG_EXPR || sd.kind == SVD_NUM_EXPR, 0) as usize]
            } else {
                ptr::null()
            };
            let mut cond = [ptr::null_mut(); 4];
            for (slot, &c) in cond.iter_mut().zip(&sd.cond[..sd.ncond.max(0) as usize]) {
                *slot = &raw mut f.vec[fold_col_for(f, c, sd.kind == SVD_NUM_EXPR, 0) as usize];
            }
            let dv = &mut derived[k];
            (dv.d, dv.prefix, dv.src, dv.cond) = (sd, prefix, src, cond);
            sift_vx_out_init(&mut dv.out, f.cx);
        }
        let (keyvec, argvec) =
            (opt_slice_mut(f.keyvec, spec.keys.len()), opt_slice_mut(f.argvec, nvec.max(0) as usize));
        for (slot, key) in keyvec.iter_mut().zip(&*spec.keys) {
            if key.derive > 0 {
                *slot = &raw mut derived[(key.derive - 1) as usize].out.vec;
            }
        }
        for (slot, call) in argvec.iter_mut().zip(&*spec.calls) {
            if call.arg.derive > 0 {
                *slot = &raw mut derived[(call.arg.derive - 1) as usize].out.vec;
            }
        }
        let fv = spec_fvec(spec) as usize;
        for (slot, fc) in argvec[fv..].iter_mut().zip(&spec.fcol[..spec.nfcols.max(0) as usize]) {
            if fc.derive > 0 {
                *slot = &raw mut derived[(fc.derive - 1) as usize].out.vec;
            }
        }
        if !spec.vqual.is_null() || !f.residual.is_null() {
            let mut inp = CSiftAggInput::new_zeroed();
            if f.a.is_table {
                sift_agg_input_init_table((&raw mut inp).cast(), f.a.host.cast());
            } else {
                sift_agg_input_init_rel((&raw mut inp).cast(), f.a.host.cast());
            }
            if !f.residual.is_null() {
                f.bq_prefix = sift_agg_bq_open(
                    f.cx,
                    f.residual,
                    (&raw mut inp).cast(),
                    fold_bq_col,
                    (f as *mut SiftSrcFoldData).cast(),
                    ptr::null_mut(),
                    false,
                )
                .cast();
            }
            if !spec.vqual.is_null() {
                f.bq = sift_agg_bq_open(
                    f.cx,
                    spec.vqual.cast(),
                    (&raw mut inp).cast(),
                    fold_bq_col,
                    (f as *mut SiftSrcFoldData).cast(),
                    spec.exec.cast(),
                    spec.vqual_ordered,
                )
                .cast();
                let vq_len = PgListRef::<pg::Node>::from_raw(spec.vqual.cast()).len() as c_int;
                sift_agg_bq_limit_text_pruning(
                    f.bq.cast::<crate::plan::qual::batch_pipe::RustBq<'_>>().as_mut(),
                    spec.vqual_prune_n,
                    vq_len,
                );
                f.bq_uncast = sift_agg_bq_open_uncast(
                    PgRef::from_raw(f.cx.cast()),
                    PgListRef::from_raw(spec.vqual.cast()),
                    Some(&inp),
                    fold_bq_col,
                    PgRef::from_raw((f as *mut SiftSrcFoldData).cast()),
                    spec.exec.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>().as_ref(),
                    spec.vqual_ordered,
                )
                .cast();
            }
        }
        for dv in opt_slice_mut(f.derived, f.nderived.max(0) as usize) {
            if (*dv.d).kind == SVD_PG_EXPR {
                dv.pg = sift_agg_pgexpr_bind(
                    PgRef::from_raw(f.cx.cast()),
                    Some(spec),
                    dv.d.as_ref(),
                    fold_bq_col,
                    PgRef::from_raw((f as *mut SiftSrcFoldData).cast()),
                    dv.pgin.as_mut_ptr().cast(),
                )
                .cast();
            }
        }
        let nb = spec.nbins.max(0) as usize;
        f.bins = pg_server::MemoryContextAllocZero(f.cx, nb.max(1) * size_of::<FoldBin>()).cast();
        let (bins, keyvec) = (opt_slice_mut(f.bins, nb), opt_slice_mut(f.keyvec, spec.keys.len()));
        for (idx, sbin) in spec.bin[..nb].iter().enumerate() {
            let out = pg::MemoryContextAllocAligned(f.cx.cast(), VEC_LEN * size_of::<i64>() + VEC_PAD, VEC_ALIGN, 0)
                .cast::<i64>();
            bins[idx] = FoldBin {
                key: sbin.key,
                bin: agg_datebin(sbin),
                src: keyvec[sbin.key as usize],
                out,
                vec: CSiftVec::new_zeroed(),
            };
            keyvec[sbin.key as usize] = &raw mut bins[idx].vec;
            f.nbins += 1;
        }
        if sift_agg_ext_piped(x.as_ref()) {
            let xr = &*x;
            let nbin = f.input.ncols + f.nderived;
            let nfact = nbin + f.nbins + c_int::from(!f.a.rows.is_null());
            let nf = nfact.max(1) as usize;
            let types = pg_server::MemoryContextAlloc(f.cx, nf * size_of::<u32>()).cast::<u32>();
            f.fact = pg_server::MemoryContextAlloc(f.cx, nf * size_of::<*mut CSiftVec>()).cast();
            let (types_s, fact_s) = (opt_slice_mut(types, nf), opt_slice_mut(f.fact, nf));
            let derived = opt_slice_mut(f.derived, f.nderived.max(0) as usize);
            let bins = opt_slice_mut(f.bins, f.nbins.max(0) as usize);
            for i in 0..f.input.ncols.max(0) as usize {
                types_s[i] = f.input.col[i].r#type;
                fact_s[i] = &raw mut f.vec[i];
            }
            for (k, dv) in derived.iter_mut().enumerate() {
                let idx = f.input.ncols as usize + k;
                types_s[idx] = sift_agg_derive_vec_type((spec as *const CSiftAggSpec).cast(), dv.d.cast());
                fact_s[idx] = &raw mut dv.out.vec;
            }
            for (b, bn) in bins.iter_mut().enumerate() {
                let idx = nbin as usize + b;
                types_s[idx] = SVEC_I64;
                fact_s[idx] = &raw mut bn.vec;
            }
            if !f.a.rows.is_null() {
                let last = (nfact - 1) as usize;
                types_s[last] = SVEC_I64;
                let data =
                    pg::MemoryContextAllocAligned(f.cx.cast(), VEC_LEN * size_of::<u64>() + VEC_PAD, VEC_ALIGN, 0);
                f.tidvec = pg_unwrap(CSiftVec::from_parts(CSiftVecParts {
                    r#type: SVEC_I64,
                    all_valid: true,
                    dense: true,
                    data: data.cast(),
                    ..CSiftVecParts::default()
                }));
                fact_s[last] = &raw mut f.tidvec;
            }
            f.pipe = sift_agg_pipe_new(f.cx.cast(), spec, f.a.group.cast(), f.a.rows.cast(), nfact, types).cast();
            sift_agg_pipe_take_emit(f.pipe.cast(), (&raw mut f.a.emit).cast(), &raw mut f.a.emit_arg);
            sift_agg_star_attach(f.a.star.cast(), f.pipe.cast());
            let pipe = &mut *f.pipe;
            for d in 0..xr.ndims.max(0) as usize {
                let dim = &xr.dim[d];
                for k in 0..dim.nkeys.max(0) as usize {
                    if dim.kx[k] == 0 {
                        let key = crate::ile::host_spec::sift_agg_xdim_key_col(
                            (dim as *const CSiftAggXDim).cast(),
                            k as c_int,
                        );
                        pipe.fslot[d][k] = fold_slot_of(f, &key, key.scale == i32::from(SIFT_AGG_SCALE_DATUM));
                    }
                }
                let mut flag = CSiftAggCol::new_zeroed();
                pipe.found_slot[d] = if sift_agg_star_found_col(
                    f.a.star.cast::<crate::plan::star::run::CSiftAggStarRun>().as_ref(),
                    d as c_int,
                    Some(&mut flag),
                ) {
                    fold_slot_of(f, &flag, false)
                } else {
                    -1
                };
            }
            for i in 0..xr.nrcol.max(0) as usize {
                pipe.rslot[i] = fold_slot_of(f, &xr.rcol[i], true);
            }
            let key_slots = opt_slice_mut(pipe.key_slot, spec.keys.len());
            for (i, key) in (&*spec.keys).iter().enumerate() {
                key_slots[i] = fold_slot_of(f, key, sift_agg_key_takes_nan(spec, i as c_int));
            }
            for (b, bn) in opt_slice(f.bins, f.nbins.max(0) as usize).iter().enumerate() {
                key_slots[bn.key as usize] = nbin + b as c_int;
            }
            let arg_slots = opt_slice_mut(pipe.arg_slot, nvec.max(0) as usize);
            for (v, slot) in arg_slots.iter_mut().enumerate() {
                let vc = sift_agg_vec_col((spec as *const CSiftAggSpec).cast(), v as c_int).cast::<CSiftAggCol>();
                *slot = if !vc.is_null() { fold_slot_of(f, &*vc, vec_takes_nan(spec, v as c_int)) } else { -1 };
            }
        }
    }
}

fn fold_heap_var(index: &pg::RelationData, att: c_int) -> *mut pg::Var {
    unsafe {
        let rd_ix = &*index.rd_index;
        if att < 1 || att > i32::from(rd_ix.indnatts) {
            raise_pg_err(pg::ERRCODE_INTERNAL_ERROR, &format!("fold_heap_var: index attno {att} out of range"), None);
        }
        let ha = opt_slice(rd_ix.indkey.values.as_ptr(), rd_ix.indnatts.max(0) as usize)[(att - 1) as usize];
        if ha == 0 {
            let name = sift_pg_base::cstr::cstr_lossy((*index.rd_rel).relname.data.as_ptr());
            raise_pg_err(
                pg::ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("a scan key of index \"{name}\" is on an expression the stored columns do not give"),
                Some("Run the statement with sift.enable_agg = off."),
            );
        }
        let (mut tid, mut tm, mut coll) = (0u32, 0i32, 0u32);
        pg::get_atttypetypmodcoll(rd_ix.indrelid, ha, &mut tid, &mut tm, &mut coll);
        pg::makeVar(1, ha, pg::getBaseType(tid), tm, coll, 0)
    }
}

fn fold_key_clause(index: &pg::RelationData, k: &pg::ScanKeyData) -> *mut pg::Node {
    unsafe {
        let var = fold_heap_var(index, i32::from(k.sk_attno));
        let a = (k.sk_attno - 1) as usize;
        let base = if k.sk_strategy == COL_STRAT_NE {
            pg::BTEqualStrategyNumber as u16
        } else if k.sk_strategy == COL_STRAT_NOT_LIKE {
            COL_STRAT_LIKE
        } else {
            k.sk_strategy
        };
        let right = if k.sk_subtype != 0 { k.sk_subtype } else { (*var).vartype };
        if (k.sk_flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL as c_int)) != 0 {
            let nt = pg_server::MemoryContextAllocZero(pg_externs::CurrentMemoryContext, size_of::<pg::NullTest>())
                .cast::<pg::NullTest>();
            (*nt).xpr.type_ = pg::NodeTag::T_NullTest;
            let mut arg = var;
            if (*var).vartype == JSONBOID {
                let cr = sift_col_rel_private(
                    (index as *const pg::RelationData).cast_mut().cast(),
                    pg_externs::CurrentMemoryContext,
                )
                .cast::<CSiftColRel>();
                let sch = &*(*cr).schema;
                arg = ptr::null_mut();
                for (c, cd) in sch.cols().iter().enumerate() {
                    let path = cd.path_bytes();
                    if cd.attno == k.sk_attno && path.ends_with(b"#present") {
                        arg = pg::makeVar(1, (SIFT_AGG_JHELD_VATT + c as c_int) as i16, INT8OID, -1, 0, 0);
                        break;
                    }
                }
                if arg.is_null() {
                    let name = sift_pg_base::cstr::cstr_lossy((*index.rd_rel).relname.data.as_ptr());
                    raise_pg_err(
                        pg::ERRCODE_FEATURE_NOT_SUPPORTED,
                        &format!("a scan key of index \"{name}\" tests a document that has no presence leaf"),
                        Some("Run the statement with sift.enable_agg = off."),
                    );
                }
            }
            (*nt).arg = arg.cast();
            (*nt).nulltesttype = if (k.sk_flags & SK_SEARCHNULL) != 0 {
                pg::NullTestType::IS_NULL
            } else {
                pg::NullTestType::IS_NOT_NULL
            };
            return nt.cast();
        }
        let nkey = (*index.rd_index).indnkeyatts.max(0) as usize;
        let opfam = opt_slice(index.rd_opfamily, nkey)[a];
        let mut opno = pg::get_opfamily_member(opfam, (*var).vartype, right, base as i16);
        let opcintype = opt_slice(index.rd_opcintype, nkey)[a];
        if opno == 0 && opcintype != (*var).vartype {
            opno = pg::get_opfamily_member(opfam, opcintype, right, base as i16);
        }
        if base != k.sk_strategy && opno != 0 {
            opno = pg::get_negator(opno);
        }
        if opno == 0 {
            let name = sift_pg_base::cstr::cstr_lossy((*index.rd_rel).relname.data.as_ptr());
            raise_pg_err(
                pg::ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("a scan key of index \"{name}\" is not one the stored columns decide"),
                Some("Run the statement with sift.enable_agg = off."),
            );
        }
        let (mut tl, mut bv) = (0i16, false);
        if (k.sk_flags & SK_SEARCHARRAY) != 0 {
            let sa =
                pg_server::MemoryContextAllocZero(pg_externs::CurrentMemoryContext, size_of::<pg::ScalarArrayOpExpr>())
                    .cast::<pg::ScalarArrayOpExpr>();
            (*sa).xpr.type_ = pg::NodeTag::T_ScalarArrayOpExpr;
            let arr = pg::get_array_type(right);
            pg::get_typlenbyval(arr, &mut tl, &mut bv);
            (*sa).opno = opno;
            (*sa).opfuncid = pg::get_opcode(opno);
            (*sa).useOr = true;
            (*sa).inputcollid = k.sk_collation;
            let cnode = pg::makeConst(arr, -1, 0, i32::from(tl), k.sk_argument, (k.sk_flags & SK_ISNULL) != 0, bv);
            let l = pg_server::lappend(ptr::null_mut(), var.cast());
            (*sa).args = pg_server::lappend(l, cnode.cast()).cast();
            return sa.cast();
        }
        pg::get_typlenbyval(right, &mut tl, &mut bv);
        let cnode =
            pg::makeConst(right, -1, k.sk_collation, i32::from(tl), k.sk_argument, (k.sk_flags & SK_ISNULL) != 0, bv);
        pg::make_opclause(opno, BOOLOID, false, var.cast(), cnode.cast(), 0, k.sk_collation).cast()
    }
}

unsafe extern "C-unwind" fn fold_heap_vars_mut(node: *mut pg::Node, host: *mut c_void) -> *mut pg::Node {
    unsafe {
        if node.is_null() {
            return ptr::null_mut();
        }
        if (*node).type_ == pg::NodeTag::T_RestrictInfo {
            return fold_heap_vars_mut((*node.cast::<pg::RestrictInfo>()).clause.cast(), host);
        }
        if (*node).type_ == pg::NodeTag::T_Var && (*node.cast::<pg::Var>()).varno == INDEX_VAR as c_int {
            let v = pg::copyObjectImpl(node.cast()).cast::<pg::Var>();
            (*v).varno = 1;
            (*v).varnosyn = 1;
            let rel = host.cast::<pg::RelationData>();
            if !(*rel).rd_index.is_null() {
                let ha = (*fold_heap_var(&*rel, i32::from((*v).varattno))).varattno;
                (*v).varattno = ha;
                (*v).varattnosyn = ha;
            }
            return v.cast();
        }
        pg::expression_tree_mutator_impl(node, Some(fold_heap_vars_mut), host)
    }
}

mod cm_fold;
pub use cm_fold::*;
