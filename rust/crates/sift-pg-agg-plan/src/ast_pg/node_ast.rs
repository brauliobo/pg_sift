//! PostgreSQL AST construction, mutation, and walker leaves ported from `postgres/ast/node.c`.
use crate::ast_pg::pg_try_status;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg;

const COERCION_IMPLICIT: u32 = 0;
const COERCION_EXPLICIT: u32 = 3;
const QTW_DONT_COPY_QUERY: c_int = 1 << 4;

type ApWalk = unsafe extern "C" fn(*mut pg::Node, *mut c_void, *mut SiftStatus, *mut SiftErrBuf) -> bool;
type ApMutate = unsafe extern "C" fn(*mut pg::Node, *mut c_void, *mut SiftStatus, *mut SiftErrBuf) -> *mut pg::Node;
type RawWalk = unsafe extern "C-unwind" fn(*mut pg::Node, *mut c_void) -> bool;
type RawMutate = unsafe extern "C-unwind" fn(*mut pg::Node, *mut c_void) -> *mut pg::Node;

#[repr(C)]
pub struct ApExpandedRte {
    pub names: *mut pg::List,
    pub columns: *mut pg::List,
}

#[repr(C)]
struct ApTreeBuf {
    buf: *mut u64,
    n: usize,
    cap: usize,
    apply: bool,
}

#[repr(C)]
struct ApCbCtx {
    walk: Option<ApWalk>,
    mutate: Option<ApMutate>,
    ctx: *mut c_void,
    st: SiftStatus,
    err: *mut SiftErrBuf,
}

unsafe extern "C" {
    fn sift_mem_allocset_create(parent: pg::MemoryContext, name: *const c_char) -> pg::MemoryContext;
    fn sift_rs_own(
        context: pg::MemoryContext,
        value: *mut c_void,
        dropper: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> *mut c_void;
    fn sift_on_reset(context: pg::MemoryContext, callback: Option<unsafe extern "C" fn(*mut c_void)>, arg: *mut c_void);
    fn ap_j_expr_walk(node: *mut pg::Node, ctx: *mut c_void) -> bool;
}

unsafe extern "C-unwind" fn ap_path_cost_cmp(a: *const pg::ListCell, b: *const pg::ListCell) -> c_int {
    unsafe {
        pg::compare_path_costs(
            (*a).ptr_value.cast::<pg::Path>(),
            (*b).ptr_value.cast::<pg::Path>(),
            pg::CostSelector::TOTAL_COST,
        )
    }
}

unsafe extern "C-unwind" fn ap_mut_buf_cb(n: *mut pg::Node, ctx: *mut c_void) -> *mut pg::Node {
    unsafe {
        let m = &mut *ctx.cast::<ApTreeBuf>();
        let slot = sift_pg_base::guard::opt_slice_mut(m.buf, m.cap).get_mut(m.n);
        if m.apply {
            if let Some(s) = slot {
                m.n += 1;
                return *s as usize as *mut pg::Node;
            }
            return n;
        }
        if let Some(s) = slot {
            *s = n as usize as u64;
        }
        m.n += 1;
        n
    }
}

unsafe extern "C-unwind" fn ap_mut_visit_cb(child: *mut pg::Node, ctx: *mut c_void) -> bool {
    unsafe {
        ap_mut_buf_cb(child, ctx);
    }
    false
}

unsafe extern "C-unwind" fn ap_cb_mut(n: *mut pg::Node, ctx: *mut c_void) -> *mut pg::Node {
    unsafe {
        let mc = &mut *ctx.cast::<ApCbCtx>();
        if mc.st != SiftStatus::Ok {
            return n;
        }
        match mc.mutate {
            Some(f) => f(n, mc.ctx, &raw mut mc.st, mc.err),
            None => n,
        }
    }
}

unsafe extern "C-unwind" fn ap_cb_walk(n: *mut pg::Node, ctx: *mut c_void) -> bool {
    unsafe {
        let wc = &mut *ctx.cast::<ApCbCtx>();
        if wc.st != SiftStatus::Ok {
            return true;
        }
        match wc.walk {
            Some(f) => f(n, wc.ctx, &raw mut wc.st, wc.err),
            None => false,
        }
    }
}

#[inline]
fn is_leaf_node(n: Option<&pg::Node>) -> bool {
    n.is_none_or(|n| matches!(n.type_, pg::NodeTag::T_Var | pg::NodeTag::T_Const | pg::NodeTag::T_Param))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_node_special(
    kind: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let (sz, tag): (usize, u32) = if kind == 17 { (24, 47) } else { sift_pg_sys::version::AGG_STATE_SIZE_TAG };
        let dst = pg::MemoryContextAllocZero(pg::CurrentMemoryContext, sz);
        (*dst.cast::<pg::Node>()).type_ = pg::NodeTag(tag);
        *out = dst;
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_insert(
    list: *mut pg::List,
    index: i64,
    item: *mut c_void,
    out: *mut *mut pg::List,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::list_insert_nth(list, index as c_int, item) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_difference(
    list: *mut pg::List,
    other: *mut pg::List,
    out: *mut *mut pg::List,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::list_difference_ptr(list, other) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_sort_paths(
    list: *mut pg::List,
    out: *mut *mut pg::List,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        pg::list_sort(list, Some(ap_path_cost_cmp));
        *out = list;
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_append_unique(
    list: *mut pg::List,
    item: *mut c_void,
    out: *mut *mut pg::List,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::list_append_unique(list, item) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_bms_add_range(
    set: *mut pg::Bitmapset,
    member: i64,
    last: i64,
    out: *mut *mut pg::Bitmapset,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::bms_add_range(set, member as c_int, last as c_int) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_resize(
    value: *mut c_void,
    bytes: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::repalloc(value, bytes as usize) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_create_context(
    context: pg::MemoryContext,
    label: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let cx = if context.is_null() { pg::CurrentMemoryContext } else { context };
        *out = sift_mem_allocset_create(cx, label).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_own(
    context: pg::MemoryContext,
    value: *mut c_void,
    dropper: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let cx = if context.is_null() { pg::CurrentMemoryContext } else { context };
        let drop_fn: Option<unsafe extern "C" fn(*mut c_void)> = core::mem::transmute(dropper);
        *out = sift_rs_own(cx, value, drop_fn);
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_on_reset(
    context: pg::MemoryContext,
    callback: *mut c_void,
    arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let cx = if context.is_null() { pg::CurrentMemoryContext } else { context };
        let cb: Option<unsafe extern "C" fn(*mut c_void)> = core::mem::transmute(callback);
        sift_on_reset(cx, cb, if arg.is_null() { cx.cast() } else { arg });
        *out = context.cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_has_vars(n: *mut pg::Node, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if n.is_null() || (*n).type_ == pg::NodeTag::T_Const || (*n).type_ == pg::NodeTag::T_Param {
            *out = 0;
            return SiftStatus::Ok;
        }
        if (*n).type_ == pg::NodeTag::T_Var {
            *out = 1;
            return SiftStatus::Ok;
        }
    }
    pg_try_status(err, || unsafe { *out = u64::from(pg::contain_var_clause(n)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_agg(n: *mut pg::Node, out: &mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    if is_leaf_node(unsafe { n.as_ref() }) {
        *out = 0;
        return SiftStatus::Ok;
    }
    pg_try_status(err, || unsafe { *out = u64::from(pg::contain_agg_clause(n)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_window(n: *mut pg::Node, out: &mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    if is_leaf_node(unsafe { n.as_ref() }) {
        *out = 0;
        return SiftStatus::Ok;
    }
    pg_try_status(err, || unsafe { *out = u64::from(pg::contain_window_function(n)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_leaked_vars(n: *mut pg::Node, out: &mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    if is_leaf_node(unsafe { n.as_ref() }) {
        *out = 0;
        return SiftStatus::Ok;
    }
    pg_try_status(err, || unsafe { *out = u64::from(pg::contain_leaked_vars(n)) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_implied(
    n: *mut pg::Node,
    other: *mut c_void,
    first: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = u64::from(pg::predicate_implied_by(n.cast(), other.cast(), first != 0));
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_refuted(
    n: *mut pg::Node,
    other: *mut c_void,
    first: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = u64::from(pg::predicate_refuted_by(n.cast(), other.cast(), first != 0));
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_set_op(n: *mut pg::Node, err: *mut SiftErrBuf) -> SiftStatus {
    pg_try_status(err, || unsafe { pg::set_opfuncid(n.cast()) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_varattnos(
    n: *mut pg::Node,
    first: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let mut vars: *mut pg::Bitmapset = ptr::null_mut();
        pg::pull_varattnos(n, first as pg::Index, &raw mut vars);
        *out = vars.cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_combine_tables(
    query: *mut pg::Query,
    source: *const pg::Query,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        pg::CombineRangeTables(
            &raw mut (*query).rtable,
            &raw mut (*query).rteperminfos,
            (*source).rtable,
            (*source).rteperminfos,
        );
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_map_attnos(
    n: *mut pg::Node,
    other: *mut c_void,
    first: u64,
    index: i64,
    level: i64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let mut whole_row = false;
        *out = pg::map_variable_attnos(
            n,
            index as c_int,
            level as c_int,
            other.cast(),
            first as pg::Oid,
            &raw mut whole_row,
        )
        .cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_expand_rte(
    n: *mut pg::Node,
    index: i64,
    out: *mut ApExpandedRte,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        sift_pg_sys::version::expand_rte_dropped(
            n.cast(),
            index as c_int,
            &raw mut (*out).names,
            &raw mut (*out).columns,
        );
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_and_qual(
    n: *mut pg::Node,
    other: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::make_and_qual(n, other.cast()).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_strip_coercions(
    n: *mut pg::Node,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::strip_implicit_coercions(n).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_varnos(
    n: *mut pg::Node,
    other: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::pull_varnos(other.cast(), n).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_varnos_at_level(
    n: *mut pg::Node,
    other: *mut c_void,
    index: i64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::pull_varnos_of_level(other.cast(), n, index as c_int).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_vars_of_level(
    n: *mut pg::Node,
    index: i64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::pull_vars_of_level(n, index as c_int).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_nonnullable(
    n: *mut pg::Node,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::find_nonnullable_vars(n).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_jointree_relids(
    n: *mut pg::Node,
    first: u64,
    second: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::get_relids_in_jointree(n, first != 0, second != 0).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_add_nulling(
    n: *mut pg::Node,
    other: *mut c_void,
    parent: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::add_nulling_relids(n, other.cast(), parent.cast()).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_permissions(
    n: *mut pg::Node,
    other: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::getRTEPermissionInfo(n.cast(), other.cast()).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_attrmap(index: i64, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::make_attrmap(index as c_int).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_coerce(
    n: *mut pg::Node,
    first: u64,
    second: u64,
    index: i64,
    explicit_cast: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::coerce_to_target_type(
            ptr::null_mut(),
            n,
            first as pg::Oid,
            second as pg::Oid,
            index as i32,
            (if explicit_cast != 0 { COERCION_EXPLICIT } else { COERCION_IMPLICIT }) as c_int,
            pg::CoercionForm::COERCE_IMPLICIT_CAST.0 as c_int,
            -1,
        )
        .cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_actual_clauses(
    n: *mut pg::Node,
    first: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::extract_actual_clauses(n.cast(), first != 0).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_ast_adjust_appendrel(
    n: *mut pg::Node,
    other: *mut c_void,
    parent: *mut c_void,
    child: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::adjust_appendrel_attrs_multilevel(other.cast(), n, parent.cast(), child.cast()).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_mutate_expr_buffer(
    node: *mut pg::Node,
    buffer: *mut u64,
    capacity: usize,
    apply: bool,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tb = ApTreeBuf { buf: buffer, n: 0, cap: capacity, apply };
    if !apply {
        unsafe {
            if is_leaf_node(node.as_ref()) {
                *out = 0;
                return SiftStatus::Ok;
            }
            if !pg::stack_is_too_deep() {
                let mut stopped = false;
                let handled = sift_pg_base::pg::tree::sift_expr_visit_children(
                    sift_pg_base::pg::borrow::PgRef::from_raw(node),
                    false,
                    Some(ap_mut_visit_cb),
                    (&raw mut tb).cast(),
                    Some(&mut stopped),
                );
                if handled {
                    *out = tb.n as u64;
                    return SiftStatus::Ok;
                }
            }
        }
    }
    pg_try_status(err, || unsafe {
        let res = pg::expression_tree_mutator_impl(node, Some(ap_mut_buf_cb), (&raw mut tb).cast());
        if !apply && res != node && !res.is_null() {
            pg::pfree(res.cast());
        }
        *out = if apply { res as usize as u64 } else { tb.n as u64 };
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_walk_expr(
    node: *mut pg::Node,
    callback: ApWalk,
    context: *mut c_void,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if node.is_null() {
        *out = 0;
        return SiftStatus::Ok;
    }
    let mut cb = ApCbCtx { walk: Some(callback), mutate: None, ctx: context, st: SiftStatus::Ok, err };
    let mut hit = false;
    unsafe {
        if core::ptr::read_volatile(&raw const pg::InterruptPending) == 0 {
            let handled = sift_pg_base::pg::tree::sift_expr_visit_children(
                sift_pg_base::pg::borrow::PgRef::from_raw(node),
                false,
                Some(ap_cb_walk),
                (&raw mut cb).cast(),
                Some(&mut hit),
            );
            if handled {
                *out = u64::from(hit);
                return cb.st;
            }
        }
    }
    let st = pg_try_status(err, || unsafe {
        *out = u64::from(pg::expression_tree_walker_impl(node, Some(ap_cb_walk), (&raw mut cb).cast()));
    });
    if st != SiftStatus::Ok { st } else { cb.st }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_mutate_expr(
    node: *mut pg::Node,
    callback: ApMutate,
    context: *mut c_void,
    out: *mut *mut pg::Node,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cb = ApCbCtx { walk: None, mutate: Some(callback), ctx: context, st: SiftStatus::Ok, err };
    let st = pg_try_status(err, || unsafe {
        *out = pg::expression_tree_mutator_impl(node, Some(ap_cb_mut), (&raw mut cb).cast());
    });
    if st != SiftStatus::Ok { st } else { cb.st }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_raw_walk_expr(
    node: *mut pg::Node,
    context: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let f: RawWalk = core::mem::transmute(ap_j_expr_walk as *const ());
        *out = u64::from(pg::expression_tree_walker_impl(node, Some(f), context));
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_mutate_query_buffer(
    node: *mut pg::Query,
    buffer: *mut u64,
    capacity: usize,
    apply: bool,
    flags: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let mut tb = ApTreeBuf { buf: buffer, n: 0, cap: capacity, apply };
        let qflags = if apply { flags } else { flags & !QTW_DONT_COPY_QUERY };
        let res = pg::query_tree_mutator_impl(node, Some(ap_mut_buf_cb), (&raw mut tb).cast(), qflags);
        *out = if apply { res as usize as u64 } else { tb.n as u64 };
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_walk_query(
    node: *mut pg::Query,
    callback: ApWalk,
    context: *mut c_void,
    flags: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cb = ApCbCtx { walk: Some(callback), mutate: None, ctx: context, st: SiftStatus::Ok, err };
    let st = pg_try_status(err, || unsafe {
        *out = u64::from(pg::query_tree_walker_impl(node, Some(ap_cb_walk), (&raw mut cb).cast(), flags));
    });
    if st != SiftStatus::Ok { st } else { cb.st }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_mutate_query(
    node: *mut pg::Query,
    callback: ApMutate,
    context: *mut c_void,
    flags: c_int,
    out: *mut *mut pg::Node,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cb = ApCbCtx { walk: None, mutate: Some(callback), ctx: context, st: SiftStatus::Ok, err };
    let st = pg_try_status(err, || unsafe {
        *out = pg::query_tree_mutator_impl(node, Some(ap_cb_mut), (&raw mut cb).cast(), flags).cast();
    });
    if st != SiftStatus::Ok { st } else { cb.st }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_raw_walk_query(
    node: *mut pg::Query,
    context: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let f: RawWalk = core::mem::transmute(ap_j_expr_walk as *const ());
        *out = u64::from(pg::query_tree_walker_impl(node, Some(f), context, 0));
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_short_mutate(
    node: *mut pg::Node,
    callback: ApMutate,
    context: *mut c_void,
    root: *mut pg::PlannerInfo,
    count: *mut c_int,
    out: *mut *mut pg::Node,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cb = ApCbCtx { walk: None, mutate: Some(callback), ctx: context, st: SiftStatus::Ok, err };
    let st = pg_try_status(err, || unsafe {
        let m: crate::plan::host::pg::Mutator = core::mem::transmute(ap_cb_mut as *const ());
        *out = crate::plan::tail::lateral_arms::sift_agg_short_mutator(
            node.cast(),
            m,
            (&raw mut cb).cast(),
            root.cast(),
            count,
        )
        .cast();
    });
    if st != SiftStatus::Ok { st } else { cb.st }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_raw_mutate_expr(
    node: *mut pg::Node,
    callback: RawMutate,
    context: *mut c_void,
    out: *mut *mut pg::Node,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::expression_tree_mutator_impl(node, Some(callback), context);
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_var(
    varno: u64,
    attno: i64,
    ty: u64,
    typmod: i64,
    coll: u64,
    level: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::makeVar(
            varno as c_int,
            attno as pg::AttrNumber,
            ty as pg::Oid,
            typmod as i32,
            coll as pg::Oid,
            level as pg::Index,
        )
        .cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_op(
    op: u64,
    ty: u64,
    returns_set: u64,
    left: *mut c_void,
    right: *mut c_void,
    coll: u64,
    input_coll: u64,
    resolve: i64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let oe = pg::make_opclause(
            op as pg::Oid,
            ty as pg::Oid,
            returns_set != 0,
            left.cast(),
            right.cast(),
            coll as pg::Oid,
            input_coll as pg::Oid,
        )
        .cast::<pg::OpExpr>();
        if resolve != 0 {
            pg::set_opfuncid(oe);
        }
        *out = oe.cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_bool_const(
    value: u64,
    is_null: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::makeBoolConst(value != 0, is_null != 0).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_null_const(
    ty: u64,
    typmod: i64,
    coll: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::makeNullConst(ty as pg::Oid, typmod as i32, coll as pg::Oid).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_var_from_entry(
    varno: u64,
    entry: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::makeVarFromTargetEntry(varno as c_int, entry.cast()).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_from_expr(
    from_list: *mut c_void,
    quals: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::makeFromExpr(from_list.cast(), quals.cast()).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_string(
    value: *mut c_void,
    duplicate: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let s = if duplicate != 0 { pg::pstrdup(value.cast()) } else { value.cast() };
        *out = pg::makeString(s).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_integer(value: i64, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::makeInteger(value as c_int).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_make_alias(
    name: *mut c_void,
    duplicate: u64,
    columns: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let s = if duplicate != 0 { pg::pstrdup(name.cast()) } else { name.cast() };
        *out = pg::makeAlias(s, columns.cast()).cast();
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_grouping_set(
    kind: i64,
    content: *mut c_void,
    location: i64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = pg::makeGroupingSet(kind as u32, content.cast(), location as c_int);
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_copy_entry(
    entry: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::flatCopyTargetEntry(entry.cast()).cast() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_quote_name(
    name: *const c_char,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe { *out = pg::quote_identifier(name).cast_mut() })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_format_string(
    fmt: *const c_char,
    value: *const c_char,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let fmt_b = CStr::from_ptr(fmt).to_bytes();
        let val_b = if value.is_null() { b"" } else { CStr::from_ptr(value).to_bytes() };
        if let Some(pos) = fmt_b.windows(2).position(|w| w == b"%s") {
            let tail = &fmt_b[pos + 2..];
            let total = pos + val_b.len() + tail.len() + 1;
            let dst = pg::MemoryContextAlloc(pg::CurrentMemoryContext, total).cast::<u8>();
            let buf = core::slice::from_raw_parts_mut(dst, total);
            buf[..pos].copy_from_slice(&fmt_b[..pos]);
            buf[pos..pos + val_b.len()].copy_from_slice(val_b);
            buf[pos + val_b.len()..total - 1].copy_from_slice(tail);
            buf[total - 1] = 0;
            *out = dst.cast();
        } else {
            *out = pg::pstrdup(fmt);
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_report_error(code: c_int, msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    pg_try_status(err, || unsafe {
        if pg::errstart(pg::ERROR as c_int, ptr::null()) {
            pg::errcode(code);
            pg::errmsg_internal(c"%s".as_ptr(), msg);
            pg::errfinish(c"node_ast.rs".as_ptr(), 1, c"sift_ap_report_error".as_ptr());
        }
    })
}
