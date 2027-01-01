use crate::plan::join::pg::u64_p;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_sys as pg;
pub(crate) mod read {
    use sift_abi::{PgList, PgNode};
    use sift_pg_base::pg::borrow::PgRef;
    use sift_pg_sys::pg as sys;
    macro_rules! input {
        ($ty:ident) => { Option<PgRef<'_, sys::$ty>> };
        () => { *const impl Sized };
        ($ptr:ident; $ty:ident) => { $ptr.map(PgRef::as_ptr) };
        ($ptr:ident;) => { core::ptr::NonNull::new($ptr.cast_mut()).map(core::ptr::NonNull::as_ptr) };
    }
    macro_rules! pointers {
        ($target:ty; $($name:ident $(: $ty:ident)? => $getter:ident);* $(;)?) => {$(
            #[inline]
            pub(crate) fn $name(ptr: input!($($ty)?)) -> *mut $target {
                let Some(ptr) = input!(ptr; $($ty)?) else { return core::ptr::null_mut(); };
                unsafe { sift_pg_sys::$getter(ptr.cast()).cast() }
            }
        )*};
    }
    macro_rules! fields {
        ($($name:ident $(: $ty:ident)? => $getter:ident $(, $convert:ident)?);* $(;)?) => {$(
            #[inline]
            pub(crate) fn $name(ptr: input!($($ty)?)) -> u64 {
                let Some(ptr) = input!(ptr; $($ty)?) else { return 0; };
                unsafe { fields!(@value sift_pg_sys::$getter(ptr.cast()) $(, $convert)?) }
            }
        )*};
        (@value $value:expr) => { $value as u64 };
        (@value $value:expr, to_bits) => { $value.to_bits() };
        (@value $value:expr, cast_unsigned) => { u64::from($value.cast_unsigned()) };
    }
    fields! {
        path_safe: Path => pg_path_safe;
        path_aware: Path => pg_path_aware;
        path_type: Path => pg_path_type;
        special_join_type => pg_special_join_type;
        join_type: JoinExpr => pg_join_type;
        join_index: JoinExpr => pg_join_index;
        range_index: RangeTblRef => pg_range_index;
        sublink_type: SubLink => pg_sublink_type;
        sublink_location: SubLink => pg_sublink_location;
        param_id: Param => pg_param_id;
        param_type: Param => pg_param_type;
        relopt_eclass: RelOptInfo => pg_relopt_eclass;
        relopt_parallel: RelOptInfo => pg_relopt_parallel;
        relopt_visible: RelOptInfo => pg_relopt_visible, to_bits;
        relopt_startup: RelOptInfo => pg_relopt_startup, to_bits;
        relopt_per_tuple: RelOptInfo => pg_relopt_per_tuple, to_bits;
        target_width: PathTarget => pg_target_width;
        bool_op: BoolExpr => pg_bool_op;
        boolean_test: BooleanTest => pg_boolean_test;
        null_test: NullTest => pg_null_test;
        null_row: NullTest => pg_null_row;
        query_has_aggs: Query => pg_query_has_aggs;
        query_has_sub_links: Query => pg_query_has_sub_links;
        query_has_window_funcs: Query => pg_query_has_window_funcs;
        query_has_target_srfs: Query => pg_query_has_target_srfs;
        query_has_distinct_on: Query => pg_query_has_distinct_on;
        query_has_modifying_cte: Query => pg_query_has_modifying_cte;
        query_has_row_security: Query => pg_query_has_row_security;
        query_command_type: Query => pg_query_command_type;
        query_limit_option: Query => pg_query_limit_option;
        rte_inh: RangeTblEntry => pg_rte_inh;
        rte_lateral: RangeTblEntry => pg_rte_lateral;
        rte_security_barrier: RangeTblEntry => pg_rte_security_barrier;
        rte_self_reference: RangeTblEntry => pg_rte_self_reference;
        rte_in_from_cl: RangeTblEntry => pg_rte_in_from_cl;
        rte_funcordinality: RangeTblEntry => pg_rte_funcordinality;
        rte_relkind: RangeTblEntry => pg_rte_relkind;
        rte_perminfoindex: RangeTblEntry => pg_rte_perminfoindex;
        rte_jointype: RangeTblEntry => pg_rte_jointype;
        agg_levelsup: Aggref => pg_agg_levelsup;
        agg_kind: Aggref => pg_agg_kind;
        agg_star: Aggref => pg_agg_star;
        agg_variadic: Aggref => pg_agg_variadic;
        agg_location: Aggref => pg_agg_location;
        agg_no: Aggref => pg_agg_no;
        relopt_reloptkind: RelOptInfo => pg_relopt_reloptkind;
        relopt_rtekind: RelOptInfo => pg_relopt_rtekind;
        relopt_max_attr: RelOptInfo => pg_relopt_max_attr;
        relopt_reltablespace: RelOptInfo => pg_relopt_reltablespace;
        relopt_pages: RelOptInfo => pg_relopt_pages;
        relopt_tuples: RelOptInfo => pg_relopt_tuples, to_bits;
        var_nosyn: Var => pg_var_nosyn;
        const_typmod: Const => pg_const_typmod;
        const_collid: Const => pg_const_collid;
        const_byval: Const => pg_const_byval;
        const_len: Const => pg_const_len;
        op_funcid => pg_op_funcid;
        op_resulttype => pg_op_resulttype;
        op_inputcollid => pg_op_inputcollid;
        op_retset => pg_op_retset;
        func_resulttype: FuncExpr => pg_func_resulttype;
        func_inputcollid: FuncExpr => pg_func_inputcollid;
        agg_type: Aggref => pg_agg_type;
        agg_collid: Aggref => pg_agg_collid;
        agg_inputcollid: Aggref => pg_agg_inputcollid;
        tle_sortgroupref: TargetEntry => pg_tle_sortgroupref;
        agg_fnoid: Aggref => pg_agg_fnoid;
        const_isnull: Const => pg_const_isnull;
        const_type: Const => pg_const_type;
        const_value: Const => pg_const_value;
        func_id: FuncExpr => pg_func_id;
        op_no => pg_op_no;
        param_kind: Param => pg_param_kind;
        relopt_relid: RelOptInfo => pg_relopt_relid;
        node_tag => pg_node_tag;
        rte_ctelevelsup: RangeTblEntry => pg_rte_ctelevelsup;
        array_multidims: ArrayExpr => pg_array_multidims;
        rte_kind: RangeTblEntry => pg_rte_kind;
        rte_relid: RangeTblEntry => pg_rte_relid;
        tle_resjunk: TargetEntry => pg_tle_resjunk;
        tle_resno: TargetEntry => pg_tle_resno;
        path_rows: Path => pg_path_rows, to_bits;
        path_startup: Path => pg_path_startup, to_bits;
        path_total: Path => pg_path_total, to_bits;
        relopt_rows: RelOptInfo => pg_relopt_rows, to_bits;
        var_no => pg_var_no, cast_unsigned;
        var_attno => pg_var_attno;
        var_collid => pg_var_collid;
        var_levelsup => pg_var_levelsup;
        var_location: Var => pg_var_location;
        var_type => pg_var_type;
        var_typmod => pg_var_typmod;
    }
    pointers! { PgList;
        path_keys: Path => pg_path_keys;
        planner_joins: PlannerInfo => pg_planner_joins;
        planner_classes: PlannerInfo => pg_planner_classes;
        planner_groups: PlannerInfo => pg_planner_groups;
        planner_group_keys: PlannerInfo => pg_planner_group_keys;
        planner_sort_keys: PlannerInfo => pg_planner_sort_keys;
        from_list: FromExpr => pg_from_list;
        target_exprs: PathTarget => pg_target_exprs;
        bool_args: BoolExpr => pg_bool_args;
        query_group_clause: Query => pg_query_group_clause;
        query_grouping_sets: Query => pg_query_grouping_sets;
        query_distinct_clause: Query => pg_query_distinct_clause;
        query_sort_clause: Query => pg_query_sort_clause;
        query_cte_list: Query => pg_query_cte_list;
        query_window_clause: Query => pg_query_window_clause;
        query_rteperminfos: Query => pg_query_rteperminfos;
        query_row_marks: Query => pg_query_row_marks;
        rte_security_quals: RangeTblEntry => pg_rte_security_quals;
        rte_functions: RangeTblEntry => pg_rte_functions;
        rte_values_lists: RangeTblEntry => pg_rte_values_lists;
        agg_distinct: Aggref => pg_agg_distinct;
        agg_order: Aggref => pg_agg_order;
        agg_directargs: Aggref => pg_agg_directargs;
        relopt_indexlist: RelOptInfo => pg_relopt_indexlist;
        relopt_joininfo: RelOptInfo => pg_relopt_joininfo;
        agg_args: Aggref => pg_agg_args;
        func_args: FuncExpr => pg_func_args;
        op_args => pg_op_args;
        query_rtable: Query => pg_query_rtable;
        query_target_list: Query => pg_query_target_list;
        rte_joinaliasvars: RangeTblEntry => pg_rte_joinaliasvars;
        array_elements: ArrayExpr => pg_array_elements;
    }
    pointers! { PgNode;
        query_having_qual: Query => pg_query_having_qual;
        query_set_operations: Query => pg_query_set_operations;
        query_limit_count: Query => pg_query_limit_count;
        query_limit_offset: Query => pg_query_limit_offset;
        rte_subquery: RangeTblEntry => pg_rte_subquery_ptr;
        agg_filter: Aggref => pg_agg_filter;
        planner_parse: PlannerInfo => pg_planner_parse;
        tle_expr: TargetEntry => pg_tle_expr;
    }
    pointers! { core::ffi::c_void;
        planner_parent: PlannerInfo => pg_planner_parent;
        planner_baserels: PlannerInfo => pg_planner_baserels;
        join_left: JoinExpr => pg_join_left;
        join_right: JoinExpr => pg_join_right;
        join_quals: JoinExpr => pg_join_quals;
        sublink_test: SubLink => pg_sublink_test;
        sublink_select: SubLink => pg_sublink_select;
        path_param: Path => pg_path_param;
        relopt_subroot: RelOptInfo => pg_relopt_subroot;
        relopt_scheme: RelOptInfo => pg_relopt_scheme;
        from_quals: FromExpr => pg_from_quals;
        boolean_arg: BooleanTest => pg_boolean_arg;
        null_arg: NullTest => pg_null_arg;
        query_jointree: Query => pg_query_jointree;
        rte_tablesample: RangeTblEntry => pg_rte_tablesample;
        rte_alias: RangeTblEntry => pg_rte_alias;
        rte_eref: RangeTblEntry => pg_rte_eref;
        relopt_relids: RelOptInfo => pg_relopt_relids;
        relopt_lateral_relids: RelOptInfo => pg_relopt_lateral_relids;
        relopt_top_parent_relids: RelOptInfo => pg_relopt_top_parent_relids;
        relopt_cheapest_total_path: RelOptInfo => pg_relopt_cheapest_total_path;
        relopt_reltarget: RelOptInfo => pg_relopt_reltarget;
        tle_resname: TargetEntry => pg_tle_resname;
        path_parent: Path => pg_path_parent;
        rte_ctename: RangeTblEntry => pg_rte_ctename;
        var_nulling => pg_var_nulling;
    }
}
#[inline]
pub(crate) fn field_pointer<T>(base: *const T, id: u16) -> *mut T {
    unsafe { pg::pg_ap_field(id).read_pointer(base) }
}
#[inline]
pub fn fd_set_ptr<T>(p: *mut PgNode, id: u16, val: *mut T) {
    unsafe { pg::pg_ap_field(id).write_pointer(p, val) }
}
#[inline(always)]
pub fn fd_ptrs<const N: usize>(p: *const PgNode, ids: [u16; N]) -> [*mut PgNode; N] {
    ids.map(|id| fd_ptr(p, id))
}
#[inline(always)]
pub fn fd_batch<const N: usize>(p: *const PgNode, ids: [u16; N]) -> [u64; N] {
    let mut values = [0; N];
    for (value, id) in values.iter_mut().zip(ids) {
        *value = fd_get(p, id);
    }
    values
}
#[inline]
pub fn fd_set_batch<const N: usize>(p: *mut PgNode, pairs: [(u16, u64); N]) {
    for (id, value) in pairs {
        fd_set(p, id, value);
    }
}
#[inline]
pub fn arr_rw(base: *mut PgNode, elem_sz: u64, idx: u64, wr: bool, val_or_sgn: u64) -> u64 {
    let field = pg::ApField::element(elem_sz as u8, val_or_sgn != 0);
    let p = base.wrapping_byte_add((elem_sz * idx) as usize);
    if base.is_null() {
        return 0;
    }
    unsafe {
        if wr {
            field.write(p.cast(), val_or_sgn);
            0
        } else {
            field.read(p.cast_const().cast())
        }
    }
}
#[inline]
pub fn node_tags(mut n: *const PgNode, strip_relabel: bool) -> (u32, u8, u8, u8, *mut PgNode) {
    while !n.is_null() {
        unsafe {
            let tag = pg::pg_node_tag(n.cast());
            if !strip_relabel || tag != pg::pg_layout().t_relabeltype {
                let [ast, plan, path] = pg::pg_ap_tags(tag);
                return (tag as u32, ast, plan, path, n.cast_mut());
            }
            n = pg::pg_relabel_arg(n.cast()).cast();
        }
    }
    (0, 0, 0, 0, ptr::null_mut())
}
#[inline]
pub(crate) fn list_ptrs(l: *const PgNode) -> sift_pg_base::pg::ast::PgListPtrIter<PgNode> {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL pointer `List`.
    unsafe { sift_pg_base::pg::ast::list_iter_ptr(l.cast()) }
}
#[inline]
pub(crate) fn list_ints(l: *const PgNode) -> sift_pg_base::pg::ast::PgListIntIter {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL `IntList`.
    unsafe { sift_pg_base::pg::ast::list_iter_int(l.cast()) }
}
#[inline]
pub(crate) fn list_oids(l: *const PgNode) -> sift_pg_base::pg::ast::PgListOidIter {
    // SAFETY: Caller guarantees `l` is null or a live PostgreSQL `OidList`.
    unsafe { sift_pg_base::pg::ast::list_iter_oid(l.cast()) }
}
#[inline]
pub(crate) fn ptr_list_ptrs<'a>(l: *const PgList) -> &'a [*mut PgNode] {
    let n = list_length(l) as usize;
    if n == 0 {
        return &[];
    }
    unsafe { crate::guard::opt_slice(pg::pg_list_elements(l.cast()).cast::<*mut PgNode>(), n) }
}
#[inline]
pub(crate) fn ptr_list_slice<'a>(l: *const PgList) -> &'a [u64] {
    let n = list_length(l) as usize;
    if n == 0 {
        return &[];
    }
    unsafe {
        {
            let ptr: *const u64 = pg::pg_list_elements(l.cast()).cast();
            crate::guard::opt_slice(ptr, n)
        }
    }
}
#[inline]
fn emit_node<E>(
    v: *mut PgNode,
    mutate: bool,
    visit: &mut impl FnMut(*mut PgNode) -> Result<bool, E>,
) -> Result<bool, E> {
    if !mutate && v.is_null() {
        return Ok(false);
    }
    visit(v)
}
#[inline(always)]
fn emit_list<E>(
    list: *mut PgList,
    mutate: bool,
    visit: &mut impl FnMut(*mut PgNode) -> Result<bool, E>,
) -> Result<bool, E> {
    if mutate {
        return emit_node(list.cast(), true, visit);
    }
    for &item in ptr_list_ptrs(list) {
        if !item.is_null() && visit(item)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn extra_expr_children(node: *const PgNode, ast: u8) -> Option<([*mut PgNode; 2], [*mut PgNode; 2])> {
    use crate::plan::host::fields::{
        FD_ALTERNATIVESUBPLAN_SUBPLANS, FD_RANGETBLFUNCTION_FUNCEXPR, FD_SETOPERATIONSTMT_LARG,
        FD_SETOPERATIONSTMT_RARG, FD_SUBPLAN_ARGS, FD_SUBPLAN_TESTEXPR, FD_WINDOWCLAUSE_ENDOFFSET,
        FD_WINDOWCLAUSE_ORDERCLAUSE, FD_WINDOWCLAUSE_PARTITIONCLAUSE, FD_WINDOWCLAUSE_STARTOFFSET,
    };
    let n = ptr::null_mut();
    Some(match ast {
        5 => ([n, n], [fd_ptr(node, FD_SETOPERATIONSTMT_LARG), fd_ptr(node, FD_SETOPERATIONSTMT_RARG)]),
        26 => ([n, n], [fd_ptr(node, FD_RANGETBLFUNCTION_FUNCEXPR), n]),
        27 => ([fd_ptr(node, FD_SUBPLAN_ARGS), n], [fd_ptr(node, FD_SUBPLAN_TESTEXPR), n]),
        28 => ([fd_ptr(node, FD_ALTERNATIVESUBPLAN_SUBPLANS), n], [n, n]),
        63 => (
            [fd_ptr(node, FD_WINDOWCLAUSE_PARTITIONCLAUSE), fd_ptr(node, FD_WINDOWCLAUSE_ORDERCLAUSE)],
            [fd_ptr(node, FD_WINDOWCLAUSE_STARTOFFSET), fd_ptr(node, FD_WINDOWCLAUSE_ENDOFFSET)],
        ),
        _ => return None,
    })
}

#[inline(always)]
pub(crate) fn try_visit_expr_children<E>(
    node: *mut PgNode,
    mutate: bool,
    mut visit: impl FnMut(*mut PgNode) -> Result<bool, E>,
) -> Result<Option<bool>, E> {
    if node.is_null() {
        return Ok(Some(false));
    }
    let ast = unsafe { pg::pg_ap_tags(pg::pg_node_tag(node.cast()))[0] };
    let l = pg::pg_layout();
    // SAFETY: `node` is non-null and `off` is a valid pointer field offset from `sift_pg_layout`.
    let ptr_at = |off: usize| unsafe { core::ptr::read_unaligned(node.cast::<u8>().add(off).cast::<*mut PgNode>()) };
    let stopped = match ast {
        2 | 6 | 7 | 8 | 32 | 41 | 43 | 52 | 53 | 54 | 55 | 56 | 57 | 60 | 61 | 62 | 64 => false,
        20 => {
            let mut hit = false;
            for &item in ptr_list_ptrs(node.cast()) {
                if (mutate || !item.is_null()) && visit(item)? {
                    hit = true;
                    break;
                }
            }
            hit
        }
        9 | 38 | 39 => emit_list(ptr_at(l.op_args).cast(), mutate, &mut visit)?,
        10 => emit_list(ptr_at(l.func_args).cast(), mutate, &mut visit)?,
        12 => emit_list(ptr_at(l.bool_args).cast(), mutate, &mut visit)?,
        19 => emit_node(ptr_at(l.tle_expr), mutate, &mut visit)?,
        16 => emit_node(ptr_at(l.relabel_arg), mutate, &mut visit)?,
        11 => emit_node(ptr_at(l.null_arg), mutate, &mut visit)?,
        13 => emit_node(ptr_at(l.boolean_arg), mutate, &mut visit)?,
        3 => {
            emit_list(ptr_at(l.from_list).cast(), mutate, &mut visit)?
                || emit_node(ptr_at(l.from_quals), mutate, &mut visit)?
        }
        4 => {
            emit_node(ptr_at(l.join_left), mutate, &mut visit)?
                || emit_node(ptr_at(l.join_right), mutate, &mut visit)?
                || emit_node(ptr_at(l.join_quals), mutate, &mut visit)?
        }
        15 => {
            emit_node(ptr_at(l.sublink_test), mutate, &mut visit)?
                || emit_node(ptr_at(l.sublink_select), mutate, &mut visit)?
        }
        14 | 18 | 22 | 46 | 51 => {
            let off = match ast {
                14 => l.saop_args,
                18 => l.coalesce_args,
                22 => l.grouping_args,
                46 => l.array_elements,
                _ => l.row_args,
            };
            emit_list(ptr_at(off).cast(), mutate, &mut visit)?
        }
        21 | 33 | 36 | 50 => {
            let off = match ast {
                21 => l.phv_expr,
                33 => l.coerceio_arg,
                36 => l.fieldselect_arg,
                _ => l.collate_arg,
            };
            emit_node(ptr_at(off), mutate, &mut visit)?
        }
        25 | 42 if !mutate => {
            let off = if ast == 25 { l.cte_query } else { l.rinfo_clause };
            emit_node(ptr_at(off), false, &mut visit)?
        }
        29 if !mutate => {
            emit_list(ptr_at(l.winfunc_args).cast(), false, &mut visit)?
                || emit_node(ptr_at(l.winfunc_aggfilter), false, &mut visit)?
        }
        30 => {
            emit_node(ptr_at(l.case_arg), mutate, &mut visit)?
                || emit_list(ptr_at(l.case_args).cast(), mutate, &mut visit)?
                || emit_node(ptr_at(l.case_defresult), mutate, &mut visit)?
        }
        31 => {
            emit_node(ptr_at(l.casewhen_expr), mutate, &mut visit)?
                || emit_node(ptr_at(l.casewhen_result), mutate, &mut visit)?
        }
        17 if !mutate => {
            emit_list(ptr_at(l.agg_directargs).cast(), false, &mut visit)?
                || emit_list(ptr_at(l.agg_args).cast(), false, &mut visit)?
                || emit_list(ptr_at(l.agg_order).cast(), false, &mut visit)?
                || emit_list(ptr_at(l.agg_distinct).cast(), false, &mut visit)?
                || emit_node(ptr_at(l.agg_filter), false, &mut visit)?
        }
        5 | 26 | 27 | 28 | 63 if !mutate => {
            let Some((lists, nodes)) = extra_expr_children(node, ast) else {
                return Ok(None);
            };
            emit_list(lists[0].cast(), false, &mut visit)?
                || emit_list(lists[1].cast(), false, &mut visit)?
                || emit_node(nodes[0], false, &mut visit)?
                || emit_node(nodes[1], false, &mut visit)?
        }
        _ => return Ok(None),
    };
    Ok(Some(stopped))
}
#[inline]
pub fn try_expr_children_ptrs(node: *mut PgNode, mutate: bool, out: &mut sift_host::StackVec<*mut PgNode, 16>) -> bool {
    matches!(
        try_visit_expr_children::<core::convert::Infallible>(node, mutate, |val| {
            out.push(val);
            Ok(false)
        }),
        Ok(Some(_))
    )
}
#[inline]
pub fn try_expr_children_fast(node: *mut PgNode, mutate: bool, out: &mut sift_host::StackVec<u64, 16>) -> bool {
    matches!(
        try_visit_expr_children::<core::convert::Infallible>(node, mutate, |val| {
            out.push(u64_p(val));
            Ok(false)
        }),
        Ok(Some(_))
    )
}
#[inline(always)]
pub(crate) fn bitmap(p: *const sift_abi::PgBitmapset) -> Bitmap {
    Bitmap(p)
}
#[derive(Clone, Copy)]
pub(crate) struct Bitmap(*const sift_abi::PgBitmapset);
impl Bitmap {
    #[inline(always)]
    fn words(&self) -> &[usize] {
        unsafe { pg::pg_bitmap_words(self.0.cast()) }
    }
    pub(crate) fn equals(&self, other: Self) -> bool {
        self.words() == other.words()
    }
    pub(crate) fn count(&self) -> u64 {
        self.words().iter().map(|word| u64::from(word.count_ones())).sum()
    }
    pub(crate) fn membership(&self) -> u64 {
        let Some((last, rest)) = self.words().split_last() else {
            return 0;
        };
        if last.is_power_of_two() && rest.iter().all(|word| *word == 0) { 1 } else { 2 }
    }
    pub(crate) fn member(&self, index: i32) -> bool {
        let bit = index as usize;
        self.words().get(bit / usize::BITS as usize).is_some_and(|w| w & (1usize << (bit % usize::BITS as usize)) != 0)
    }
    pub(crate) fn next(&self, prev: i32) -> i32 {
        let start = (prev + 1) as usize;
        let width = usize::BITS as usize;
        let first = start / width;
        for (i, &word) in self.words().iter().enumerate().skip(first) {
            let bits = if i == first { word & (usize::MAX << (start % width)) } else { word };
            if bits != 0 {
                return (i * width) as i32 + bits.trailing_zeros() as i32;
            }
        }
        -2
    }
    pub(crate) fn subset(&self, other: Self) -> bool {
        self.words().len() <= other.words().len() && self.words().iter().zip(other.words()).all(|(a, b)| a & !b == 0)
    }
    pub(crate) fn overlaps(&self, other: Self) -> bool {
        self.words().iter().zip(other.words()).any(|(a, b)| a & b != 0)
    }
    pub(crate) fn window(&self, start: i32) -> [u64; 4] {
        let mut out = [0; 4];
        let mut bit = self.next(start - 1);
        while bit >= 0 {
            let offset = (bit - start) as usize;
            if offset >= 192 {
                out[3] = bit as u64;
                break;
            }
            out[offset / 64] |= 1 << (offset % 64);
            bit = self.next(bit);
        }
        out
    }
}
pub use super::inspect::struct_size;
pub fn fd_ptr(p: *const PgNode, id: u16) -> *mut PgNode {
    field_pointer(p, id)
}
pub(crate) fn contains_int(l: *const PgList, v: i64) -> u64 {
    u64::from((0..list_length(l)).any(|i| list_int(l, i as i64) as i32 == v as i32))
}
pub(crate) fn contains_oid(l: *const PgList, v: u64) -> u64 {
    u64::from((0..list_length(l)).any(|i| list_oid(l, i as i64) == v))
}
pub(crate) fn list_ptr(l: *const PgList, idx: i64) -> *mut PgList {
    (list_node(l, idx)).cast::<PgList>()
}
pub fn fd_get(p: *const PgNode, id: u16) -> u64 {
    unsafe { pg::pg_ap_field(id).read(p.cast()) }
}
fn list_cell(l: *const PgList, idx: i64) -> Option<*mut sift_pg_sys::ListCell> {
    usize::try_from(idx).ok().and_then(|i| unsafe { pg::pg_list_nth_cell(l.cast(), i) })
}
pub(crate) fn list_int(l: *const PgList, idx: i64) -> u64 {
    list_cell(l, idx).map_or(0, |c| unsafe { pg::pg_cell_int(c) as u64 })
}
pub(crate) fn list_oid(l: *const PgList, idx: i64) -> u64 {
    list_cell(l, idx).map_or(0, |c| unsafe { pg::pg_cell_oid(c) as u64 })
}
pub(crate) fn list_slot(l: *const PgList, idx: i64) -> *mut PgNode {
    list_cell(l, idx).map_or(core::ptr::null_mut(), |c| unsafe { c.byte_add(pg::pg_layout().cell_ptr).cast() })
}
pub(crate) fn list_length(l: *const PgList) -> u64 {
    unsafe { pg::pg_list_len(l.cast()) as u64 }
}
pub(crate) fn list_node(l: *const PgList, idx: i64) -> *mut PgNode {
    usize::try_from(idx)
        .ok()
        .and_then(|i| unsafe { pg::pg_list_nth_ptr::<PgNode>(l.cast(), i) })
        .map_or(core::ptr::null_mut(), |p| p.cast())
}
pub(crate) fn slot_has_row(slot: *const sift_abi::HostSlot) -> bool {
    !slot.is_null() && unsafe { pg::pg_slot_flags(slot.cast()) } & pg::pg_layout().tts_flag_empty as u16 == 0
}
pub fn fd_set(p: *mut PgNode, id: u16, val: u64) {
    unsafe { pg::pg_ap_field(id).write(p.cast(), val) }
}
pub fn fd_addr(p: *const PgNode, id: u16) -> *mut PgNode {
    pg::pg_ap_field(id).addr(p as *mut u8).cast()
}
pub fn list_replace(l: *const PgList, idx: i64, value: *mut PgNode) {
    unsafe { list_slot(l, idx).cast::<*mut PgNode>().write(value) }
}
pub(crate) fn contains_ptr(l: *const PgList, v: *const PgNode) -> u64 {
    u64::from(ptr_list_ptrs(l).contains(&v.cast_mut()))
}

pub fn child(node: crate::pg::NodeOpt<'_>, field: u16) -> crate::pg::NodeOpt<'_> {
    let parent = node?;
    unsafe { crate::pg::borrow_node(field_pointer(parent.as_ptr(), field)) }
}
