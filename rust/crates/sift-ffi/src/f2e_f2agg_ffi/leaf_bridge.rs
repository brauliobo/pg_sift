//! Unified flat PG C-API leaf bridge for Wave-33 F2 Agg (non-F2AS).
//!
//! All throwing PostgreSQL C-API calls across `f2e_f2agg_ffi`, `r3_f2su_ffi`,
//! `f2f_scope_unnest_ffi`, and `r3_f2as_ffi::{agg_two_*,proj_sort_open}` route through
//! three `SIFT_HOST_TRY`-guarded C leaf dispatchers (`sift_f2agg_leaf_{a,b,c}`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

/// Shared C-ABI argument block matching `F2AggLeafArgs` in `src/host_pg/f2_agg_pg_leaf_{a,b,c}.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct F2AggLeafArgs {
    pub p: [*mut c_void; 10],
    pub u: [u64; 8],
    pub i: [i64; 4],
    pub w: [u32; 6],
    pub s: [i32; 4],
    pub f: [f64; 4],
    pub b: [bool; 6],
}

impl Default for F2AggLeafArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 10],
            u: [0; 8],
            i: [0; 4],
            w: [0; 6],
            s: [0; 4],
            f: [0.0; 4],
            b: [false; 6],
        }
    }
}

#[allow(dead_code)]
impl F2AggLeafArgs {
    #[inline]
    pub(crate) fn ws(w0: u32, s0: i32) -> Self {
        let mut a = Self::default();
        a.w[0] = w0;
        a.s[0] = s0;
        a
    }
    #[inline]
    pub(crate) fn ps<const N: usize>(mut self, ps: [*mut c_void; N]) -> Self {
        self.p[..N].copy_from_slice(&ps);
        self
    }
    #[inline]
    pub(crate) fn ws_arr<const N: usize>(mut self, ws: [u32; N]) -> Self {
        self.w[..N].copy_from_slice(&ws);
        self
    }
    #[inline]
    pub(crate) fn ss_arr<const N: usize>(mut self, ss: [i32; N]) -> Self {
        self.s[..N].copy_from_slice(&ss);
        self
    }
    #[inline]
    pub(crate) fn us_arr<const N: usize>(mut self, us: [u64; N]) -> Self {
        self.u[..N].copy_from_slice(&us);
        self
    }
    #[inline]
    pub(crate) fn is_arr<const N: usize>(mut self, is: [i64; N]) -> Self {
        self.i[..N].copy_from_slice(&is);
        self
    }
    #[inline]
    pub(crate) fn fs_arr<const N: usize>(mut self, fs: [f64; N]) -> Self {
        self.f[..N].copy_from_slice(&fs);
        self
    }
    #[inline]
    pub(crate) fn bs_arr<const N: usize>(mut self, bs: [bool; N]) -> Self {
        self.b[..N].copy_from_slice(&bs);
        self
    }
    #[inline]
    pub(crate) unsafe fn run_a(mut self, op: u32, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
        let st = unsafe { call_a(op, &mut self, err) };
        (st, self)
    }
    #[inline]
    pub(crate) unsafe fn run_b(mut self, op: u32, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
        let st = unsafe { call_b(op, &mut self, err) };
        (st, self)
    }
    #[inline]
    pub(crate) unsafe fn run_c(mut self, op: u32, err: *mut SiftErrBuf) -> (SiftStatus, Self) {
        let st = unsafe { call_c(op, &mut self, err) };
        (st, self)
    }
    #[inline]
    pub(crate) unsafe fn ptr_a<T>(self, op: u32, err: *mut SiftErrBuf) -> *mut T {
        let (st, a) = unsafe { self.run_a(op, err) };
        if st == SiftStatus::Ok {
            a.p[0].cast()
        } else {
            ptr::null_mut()
        }
    }
    #[inline]
    pub(crate) unsafe fn ptr_b<T>(self, op: u32, err: *mut SiftErrBuf) -> *mut T {
        let (st, a) = unsafe { self.run_b(op, err) };
        if st == SiftStatus::Ok {
            a.p[0].cast()
        } else {
            ptr::null_mut()
        }
    }
    #[inline]
    pub(crate) unsafe fn ptr_c<T>(self, op: u32, err: *mut SiftErrBuf) -> *mut T {
        let (st, a) = unsafe { self.run_c(op, err) };
        if st == SiftStatus::Ok {
            a.p[0].cast()
        } else {
            ptr::null_mut()
        }
    }
    #[inline]
    pub(crate) unsafe fn ok_a(self, op: u32, err: *mut SiftErrBuf) -> bool {
        let (st, a) = unsafe { self.run_a(op, err) };
        st == SiftStatus::Ok && a.b[0]
    }
    #[inline]
    pub(crate) unsafe fn ok_b(self, op: u32, err: *mut SiftErrBuf) -> bool {
        let (st, a) = unsafe { self.run_b(op, err) };
        st == SiftStatus::Ok && a.b[0]
    }
    #[inline]
    pub(crate) unsafe fn ok_c(self, op: u32, err: *mut SiftErrBuf) -> bool {
        let (st, a) = unsafe { self.run_c(op, err) };
        st == SiftStatus::Ok && a.b[0]
    }
    #[inline]
    pub(crate) unsafe fn qa(self, op: u32) -> Self {
        unsafe { self.run_a(op, ptr::null_mut()).1 }
    }
    #[inline]
    pub(crate) unsafe fn qb(self, op: u32) -> Self {
        unsafe { self.run_b(op, ptr::null_mut()).1 }
    }
    #[inline]
    pub(crate) unsafe fn qc(self, op: u32) -> Self {
        unsafe { self.run_c(op, ptr::null_mut()).1 }
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn la(
    op: u32,
    w0: u32,
    s0: i32,
    ps: &[*mut c_void],
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AggLeafArgs) {
    let mut a = F2AggLeafArgs::ws(w0, s0);
    a.p[..ps.len()].copy_from_slice(ps);
    unsafe { a.run_a(op, err) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn lb(
    op: u32,
    w0: u32,
    s0: i32,
    ps: &[*mut c_void],
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AggLeafArgs) {
    let mut a = F2AggLeafArgs::ws(w0, s0);
    a.p[..ps.len()].copy_from_slice(ps);
    unsafe { a.run_b(op, err) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn lc(
    op: u32,
    w0: u32,
    s0: i32,
    ps: &[*mut c_void],
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AggLeafArgs) {
    let mut a = F2AggLeafArgs::ws(w0, s0);
    a.p[..ps.len()].copy_from_slice(ps);
    unsafe { a.run_c(op, err) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn qb(op: u32, w0: u32, s0: i32, ps: &[*mut c_void]) -> F2AggLeafArgs {
    unsafe { lb(op, w0, s0, ps, ptr::null_mut()).1 }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn qc(op: u32, w0: u32, s0: i32, ps: &[*mut c_void]) -> F2AggLeafArgs {
    unsafe { lc(op, w0, s0, ps, ptr::null_mut()).1 }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn pg_slot_getattr(
    slot: *mut c_void,
    att: i32,
    err: *mut SiftErrBuf,
) -> (SiftStatus, u64, bool) {
    let (st, r) = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([2])
            .ss_arr([7, att])
            .ps([slot])
            .run_c(201, err)
    };
    (st, r.u[0], r.b[0])
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn pg_init_expr_at(
    exprs: *const c_void,
    idx: i32,
    ps: *mut c_void,
) -> *mut c_void {
    let e = unsafe { pg_list_nth(exprs, idx) };
    unsafe { qc(201, 2, 4, &[e, ps]).p[0] }
}

#[allow(dead_code)]
pub(crate) unsafe fn pg_create_small_mcxt(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> (SiftStatus, *mut HostMemCtx) {
    let (st, r) = unsafe {
        la(
            A_MCXT_CREATE,
            2,
            0,
            &[parent.cast(), name.cast_mut().cast()],
            err,
        )
    };
    (st, r.p[0].cast())
}

#[allow(dead_code)]
pub(crate) unsafe fn pg_bind_single_pred(
    spec: *const c_void,
    fidx: c_int,
    err: *mut SiftErrBuf,
) -> Option<F2AggLeafArgs> {
    let (_, a9) = unsafe {
        lb(
            106,
            0,
            9,
            &[ptr::null_mut(), ptr::null_mut(), spec.cast_mut()],
            err,
        )
    };
    let mut cl_buf = vec![0u8; a9.u[0] as usize];
    let expr = unsafe { pg_list_nth(a9.p[1], fidx) };
    let (st, ba) = unsafe {
        lb(
            104,
            1,
            0,
            &[expr, spec.cast_mut(), cl_buf.as_mut_ptr().cast()],
            err,
        )
    };
    if st != SiftStatus::Ok || !ba.b[0] {
        return None;
    }
    let (_, pi) = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([2, 0, 0])
            .ps([cl_buf.as_mut_ptr().cast()])
            .run_b(106, err)
    };
    (pi.s[0] == 1).then_some(pi)
}

unsafe extern "C" {
    pub(crate) fn sift_f2agg_leaf_a(
        op: u32,
        a: *mut F2AggLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2agg_leaf_b(
        op: u32,
        a: *mut F2AggLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2agg_leaf_c(
        op: u32,
        a: *mut F2AggLeafArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Calls `sift_f2agg_leaf_a` with caller-provided `err` (or a scratch buffer when null).
#[inline]
pub(crate) unsafe fn call_a(op: u32, a: &mut F2AggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f2agg_leaf_a` wraps all throwing PG calls in `SIFT_HOST_TRY`.
    unsafe { sift_f2agg_leaf_a(op, a, err) }
}

/// Calls `sift_f2agg_leaf_b` with caller-provided `err` (or null).
#[inline]
pub(crate) unsafe fn call_b(op: u32, a: &mut F2AggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f2agg_leaf_b` wraps all throwing PG calls in `SIFT_HOST_TRY`.
    unsafe { sift_f2agg_leaf_b(op, a, err) }
}

/// Calls `sift_f2agg_leaf_c` with caller-provided `err` (or null).
#[inline]
pub(crate) unsafe fn call_c(op: u32, a: &mut F2AggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `sift_f2agg_leaf_c` wraps all throwing PG calls in `SIFT_HOST_TRY`.
    unsafe { sift_f2agg_leaf_c(op, a, err) }
}

// ---- Universal PG primitive opcodes (`sift_f2agg_leaf_a`) ----
// 0..9: MemoryContext, Allocation, SiftMemTracker
pub(crate) const A_MCXT_QUERY: u32 = 0; // w[0]: 0=cur, 1=switch(p[0]), 2=parent(p[0]), 3=chunk_cx(p[0]), 4=mem_allocated(p[0])
pub(crate) const A_MCXT_CREATE: u32 = 1; // w[0]: 0=allocset, 1=exact, 2=small, 3=cache_cx, 4=cache_cx_in
pub(crate) const A_MEM_ALLOC: u32 = 2; // w[0]: 0=alloc(p[0]=cx,u[0]=sz,u[1]=align,b[0]=zero), 1=huge, 2=repalloc, 3=repalloc0, 4=pfree, 5=reg_cb
pub(crate) const A_MEM_TRACKER: u32 = 3; // w[0]: 0=init, 1=end, 2=would_exceed, 3=alloc, 4=pressure, 5=used, 6=budget_bytes, 7=init_sub, 8=topk_new, 9=topk_end
// 10..19: List, Bitmapset, String, Node copy/make
pub(crate) const A_LIST_OP: u32 = 10; // w[0]: 0=len, 1=nth, 2=nth_int, 3=nth_oid, 4=free, 5=lappend, 6=lappend_oid, 7=lappend_int, 8=append_uniq_ptr, 9=append_uniq_oid, 10=list_concat_copy, 11=list_member, 12=lcons_del_oid, 13=list_make1/2/5
pub(crate) const A_BMS_OP: u32 = 11; // w[0]: 0=is_member, 1=free, 2=copy, 3=del_member, 4=equal, 5=next_member, 6=is_empty, 7=singleton, 8=pull_varattnos, 9=pull_var_clause
pub(crate) const A_STR_NODE: u32 = 12; // w[0]: 0=strVal, 1=intVal, 2=pstrdup, 3=makeString, 4=copyObject, 5=equal, 6=pg_strcasecmp, 7=makeBoolConst, 8=makeNullConst, 9=makeConst, 10=makeFuncExpr, 11=makeRelabelType
// 20..29: Relation, Catalog, Env, Stats, Errors
pub(crate) const A_REL_OPEN_CLOSE: u32 = 20; // w[0]: 0=table_open, 1=index_open, 2=rel_open, 3=try_rel_open, 4=try_index_open, 5=try_index_nowait, 6=table_close, 7=index_close, 8=rel_close
pub(crate) const A_REL_META: u32 = 21; // w[0]: 0=basic(rel->oid/am/kind/indrelid/natts/nblocks/tuples/name/descr/loc), 1=indpred/opts, 2=indkey_find, 3=indkey_at, 4=get_rel_name, 5=relid_relam, 6=ns_relname_relid, 7=get_atttype, 8=pgstat_idx_scan, 9=tupdesc_attr, 10=rel_index_list
pub(crate) const A_STORE_META: u32 = 22; // w[0]: 0=scan_rel_meta, 1=host_schema, 2=store_open, 3=col_rel_priv, 4=has_emb_preagg, 5=store_attr_leaves, 6=store_headerless
pub(crate) const A_ENV_GLOBALS: u32 = 23; // w[0]: 0=pp_env, 1=globals(wm/hm/exact/force/gran_rows/pid/inval/cid/am_leaf/utc/xact_snap)
pub(crate) const A_STAT_PHASE: u32 = 24; // w[0]: 0=phase_visit(s[0]), 1=el_add, 2=dict_stat, 3=sift_stat_add, 4=rstat_inc, 5=preagg_stat_svec, 6=topn_cap_phase, 7=pp_note_stat
pub(crate) const A_ERR_OP: u32 = 25; // w[0]: 0=CFI, 1=float_ovf, 2=corrupt, 3=err_rethrow, 4=feat_not_sup, 5=bigint_oor, 6=invariant
// 30..39: Types, Datums, Arrays, Functions, Dates/TZ, Collations
pub(crate) const A_TYPE_OP: u32 = 30; // w[0]: 0=base_type, 1=elem_type, 2=array_type, 3=typlenbyval, 4=typlenbyvalalign, 5=lookup_tc_eq_hash, 6=lookup_tc_cmp_lt, 7=lookup_tc_btree_opf, 8=commutator, 9=opcode, 10=op_strat, 11=op_props, 12=def_btree_opfam, 13=op_strategies_bt, 14=opfam_member_eq
pub(crate) const A_DATUM_OP: u32 = 31; // w[0]: 0=datumCopy+size, 1=datum_image_eq, 2=cstring_to_text, 3=detoast_packed, 4=text_to_cstring, 5=interval_unpack, 6=varlena_bytes, 7=jsonb_detoast, 8=placeholder
pub(crate) const A_ARRAY_OP: u32 = 32; // w[0]: 0=deconstruct, 1=store_deconstruct, 2=construct, 3=nitems_nulls, 4=iter_create, 5=iter_next
pub(crate) const A_FUNC_TZ_OP: u32 = 33; // w[0]: 0=fc1_coll, 1=fc2_coll_bool, 2=fc2_coll_i32, 3=fc1_text_invoke, 4=datum_conv(s[0]), 5=tz_op(s[0]), 6=tz_date_trunc_eq, 7=jsonb_op(s[0])
pub(crate) const A_COLL_OP: u32 = 34; // w[0]: 0=det, 1=collate_c, 2=ctype_c, 3=ascii_lower, 4=icontains_utf8, 5=text_bytes_eq
// 40..49: Unified PG AST Node Unpacker, Expr/Qual, SysCache
pub(crate) const A_NODE_UNPACK: u32 = 40; // w[0]: 0=generic unpack (strip if b[0]), 1=zone clause unpack, 2=strip_relabel, 3=exprType, 4=is_orclause
pub(crate) const A_EXPR_PRED: u32 = 41; // w[0]: 0=pred_implied, 1=eval_const_canon, 2=fix_opfuncids, 3=node_pred(s[0]), 4=date_in_range, 5=tle_by_resno
pub(crate) const A_SYSCACHE_OP: u32 = 42; // w[0]: 0=hist_span_days, 1=att_notnull_settled

// ---- Ergonomic universal helpers ----

#[inline]
pub(crate) unsafe fn pg_mcxt_current() -> *mut HostMemCtx {
    let mut a = F2AggLeafArgs::default();
    unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn pg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 1;
    a.p[0] = cx.cast();
    unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 2;
    a.p[0] = cx.cast();
    unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn pg_chunk_cx(p: *const c_void) -> *mut HostMemCtx {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 3;
    a.p[0] = p.cast_mut();
    unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn pg_mcxt_mem_allocated(cx: *mut HostMemCtx) -> usize {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 4;
    a.p[0] = cx.cast();
    unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
    a.u[0] as usize
}

#[inline]
pub(crate) unsafe fn pg_mcxt_create(
    kind: u32,
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = kind;
    a.p[0] = parent.cast();
    a.p[1] = name.cast_mut().cast();
    if unsafe { call_a(A_MCXT_CREATE, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn pg_mcxt_alloc(
    cx: *mut HostMemCtx,
    sz: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    a.p[0] = cx.cast();
    a.u[0] = sz as u64;
    a.u[1] = align as u64;
    a.b[0] = zero;
    if unsafe { call_a(A_MEM_ALLOC, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[inline]
pub(crate) unsafe fn pg_mcxt_alloc_huge(
    cx: *mut HostMemCtx,
    sz: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 1;
    a.p[0] = cx.cast();
    a.u[0] = sz as u64;
    if unsafe { call_a(A_MEM_ALLOC, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[inline]
pub(crate) unsafe fn pg_repalloc(
    ptr_in: *mut c_void,
    sz: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 2;
    a.p[0] = ptr_in;
    a.u[0] = sz as u64;
    if unsafe { call_a(A_MEM_ALLOC, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[inline]
pub(crate) unsafe fn pg_repalloc0(
    ptr_in: *mut c_void,
    old_sz: usize,
    sz: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 3;
    a.p[0] = ptr_in;
    a.u[0] = old_sz as u64;
    a.u[1] = sz as u64;
    if unsafe { call_a(A_MEM_ALLOC, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[inline]
pub(crate) unsafe fn pg_pfree(p: *mut c_void) {
    if !p.is_null() {
        let mut a = F2AggLeafArgs::default();
        a.w[0] = 4;
        a.p[0] = p;
        unsafe { call_a(A_MEM_ALLOC, &mut a, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn pg_list_len(l: *const c_void) -> c_int {
    if l.is_null() {
        return 0;
    }
    let mut a = F2AggLeafArgs::default();
    a.p[0] = l.cast_mut();
    unsafe { call_a(A_LIST_OP, &mut a, ptr::null_mut()) };
    a.s[0]
}

#[inline]
pub(crate) unsafe fn pg_list_nth(l: *const c_void, idx: c_int) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 1;
    a.p[0] = l.cast_mut();
    a.s[0] = idx;
    unsafe { call_a(A_LIST_OP, &mut a, ptr::null_mut()) };
    a.p[0]
}

#[inline]
pub(crate) unsafe fn pg_list_nth_int(l: *const c_void, idx: c_int) -> c_int {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 2;
    a.p[0] = l.cast_mut();
    a.s[0] = idx;
    unsafe { call_a(A_LIST_OP, &mut a, ptr::null_mut()) };
    a.s[0]
}

#[inline]
pub(crate) unsafe fn pg_list_nth_oid(l: *const c_void, idx: c_int) -> u32 {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 3;
    a.p[0] = l.cast_mut();
    a.s[0] = idx;
    unsafe { call_a(A_LIST_OP, &mut a, ptr::null_mut()) };
    a.w[0]
}

#[inline]
pub(crate) unsafe fn pg_list_free(l: *mut c_void) {
    if !l.is_null() {
        let mut a = F2AggLeafArgs::default();
        a.w[0] = 4;
        a.p[0] = l;
        unsafe { call_a(A_LIST_OP, &mut a, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn pg_bms_is_member(x: c_int, bms: *const c_void) -> bool {
    if bms.is_null() {
        return false;
    }
    let mut a = F2AggLeafArgs::default();
    a.p[0] = bms.cast_mut();
    a.s[0] = x;
    unsafe { call_a(A_BMS_OP, &mut a, ptr::null_mut()) };
    a.b[0]
}

#[inline]
pub(crate) unsafe fn pg_bms_free(bms: *mut c_void) {
    if !bms.is_null() {
        let mut a = F2AggLeafArgs::default();
        a.w[0] = 1;
        a.p[0] = bms;
        unsafe { call_a(A_BMS_OP, &mut a, ptr::null_mut()) };
    }
}

#[inline]
pub(crate) unsafe fn pg_phase_visit(id: i32) {
    let mut a = F2AggLeafArgs::default();
    a.s[0] = id;
    unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
}

#[inline]
pub(crate) unsafe fn pg_varlena_bytes(p: *const c_char, len_out: *mut u32) -> *const c_char {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = 6;
    a.p[0] = p.cast_mut().cast();
    unsafe { call_a(A_DATUM_OP, &mut a, ptr::null_mut()) };
    if !len_out.is_null() {
        unsafe { *len_out = a.w[0] };
    }
    a.p[0].cast()
}

/// Pure-Rust orchestration of PG placeholder datum construction (replaces `leaf_a_placeholder`).
pub(crate) unsafe fn pg_placeholder_datum(
    typid: u32,
    non_empty_text: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> (SiftStatus, u64) {
    unsafe { *ok_out = true };
    let mut et = F2AggLeafArgs::default();
    et.w[0] = 1;
    et.w[1] = typid;
    let st = unsafe { call_a(A_TYPE_OP, &mut et, err) };
    if st != SiftStatus::Ok {
        return (st, 0);
    }
    let elem = et.w[0];
    if elem != 0 {
        let mut eok = false;
        let (st, mut d) = unsafe { pg_placeholder_datum(elem, non_empty_text, &mut eok, err) };
        unsafe { *ok_out = eok };
        if st != SiftStatus::Ok || !eok {
            return (st, 0);
        }
        let mut ca = F2AggLeafArgs::default();
        ca.w[0] = 2;
        ca.w[1] = elem;
        ca.s[0] = 1;
        ca.p[0] = (&raw mut d).cast();
        let st = unsafe { call_a(A_ARRAY_OP, &mut ca, err) };
        return (st, ca.u[0]);
    }
    // TEXTOID=25, VARCHAROID=1043, BYTEAOID=17, UUIDOID=2950, NUMERICOID=1700
    if typid == 25 || typid == 1043 || (typid == 17 && non_empty_text) {
        let mut ct = F2AggLeafArgs::default();
        ct.w[0] = 2;
        let use_a = (typid == 25 || typid == 1043) && non_empty_text;
        ct.p[0] = if use_a { c"a".as_ptr() } else { c"".as_ptr() }
            .cast_mut()
            .cast();
        ct.s[0] = if use_a { 1 } else { 0 };
        let st = unsafe { call_a(A_DATUM_OP, &mut ct, err) };
        return (st, ct.u[0]);
    }
    if typid == 2950 {
        let p = unsafe { pg_mcxt_alloc(ptr::null_mut(), 16, 0, true, err) };
        let st = if p.is_null() {
            SiftStatus::ErrOom
        } else {
            SiftStatus::Ok
        };
        return (st, p as usize as u64);
    }
    if typid == 1700 && non_empty_text {
        let mut nc = F2AggLeafArgs::default();
        nc.w[0] = 4;
        nc.s[0] = 13;
        let st = unsafe { call_a(A_FUNC_TZ_OP, &mut nc, err) };
        return (st, nc.u[0]);
    }
    let mut ti = F2AggLeafArgs::default();
    ti.w[0] = 4;
    ti.w[1] = typid;
    let st = unsafe { call_a(A_TYPE_OP, &mut ti, err) };
    unsafe { *ok_out = ti.b[0] };
    (st, 0)
}
