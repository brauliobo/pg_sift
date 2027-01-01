#![cfg(feature = "host-pg")]
mod nodes;

use core::ptr;
use nodes::{borrow, cell, cells, node};
use sift_pg_base::{
    callback::Callback,
    pg::{
        borrow::{PgCells, PgIntList, PgListRef, PgOidList, PgRef, PgSet},
        nodes::OperatorKind,
    },
    sys::pg::{
        Alias, Bitmapset, Const, FuncExpr, HashPath, IncrementalSort, IncrementalSortPath, IndexOptInfo, IndexPath,
        JoinPath, ListCell, Node, NodeTag, OpExpr, Path, Plan, PlannerInfo, Query, RangeTblEntry, RelOptInfo,
        RowCompareExpr, Sort, SortPath, Var,
    },
};

#[test]
fn null_cells_keep_the_positions_of_the_others() {
    let (a, b) =
        (node(NodeTag::T_Var, |v: &mut Var| v.varattno = 3), node(NodeTag::T_Const, |c: &mut Const| c.consttype = 23));
    let mut items = [cell(&*a), ListCell { ptr_value: ptr::null_mut() }, cell(&*b)];
    let list = cells(NodeTag::T_List, &mut items);
    assert!(borrow(&*list).cells::<i32>().is_none());
    let list = borrow(&*list).list().unwrap();
    assert_eq!(
        list.iter().map(|n| n.map(PgRef::tag)).collect::<Vec<_>>(),
        [Some(NodeTag::T_Var), None, Some(NodeTag::T_Const)]
    );
    assert_eq!(list.of::<Var>().map(PgRef::<Var>::varattno).collect::<Vec<_>>(), [3]);
    assert!(list.get(1).is_none() && list.get(3).is_none() && list.get(usize::MAX).is_none());
}

#[test]
fn nested_lists_keep_empty_sets_in_place() {
    let mut keys = [ListCell { int_value: 3 }];
    let key = cells(NodeTag::T_IntList, &mut keys);
    assert_eq!(borrow(&*key).cells::<i32>().unwrap().get(0), Some(3));
    let mut items = [cell(&*key), ListCell { ptr_value: ptr::null_mut() }, cell(&*key)];
    let sets = cells(NodeTag::T_List, &mut items);
    // SAFETY: each cell holds NIL or a live integer list.
    let sets = unsafe { PgCells::<PgIntList<'_>>::from_raw(&*sets) };
    assert_eq!(sets.iter().map(|set| set.get(0)).collect::<Vec<_>>(), [Some(3), None, Some(3)]);
}

#[test]
fn nil_and_null_are_empty() {
    // SAFETY: NIL and NULL are empty.
    let (list, set) = unsafe { (PgListRef::<Node>::from_raw(ptr::null()), PgSet::from_raw(ptr::null())) };
    assert!(
        list.is_empty() && list.iter().next().is_none() && PgIntList::NIL.is_empty() && PgOidList::NIL.get(0).is_none()
    );
    assert!(set.is_empty() && !set.contains(0));
}

#[test]
fn a_list_that_shrinks_is_not_read_past_its_end() {
    let mut items = [ListCell { int_value: 1 }, ListCell { int_value: 2 }];
    let mut list = cells(NodeTag::T_IntList, &mut items);
    let raw = &raw mut *list;
    // SAFETY: the list outlives the handle.
    let ints = unsafe { PgIntList::from_raw(raw) };
    let mut walk = ints.iter();
    assert_eq!(walk.next(), Some(1));
    // SAFETY: as list_truncate does.
    unsafe { (*raw).length = 1 };
    assert_eq!((walk.next(), ints.len(), ints.get(1)), (None, 1, None));
}

#[test]
fn fields_are_read_only_through_the_right_tag() {
    let arg = node(NodeTag::T_Const, |c: &mut Const| c.consttype = 23);
    let mut items = [cell(&*arg)];
    let mut args = cells(NodeTag::T_List, &mut items);
    let call = node(NodeTag::T_FuncExpr, |f: &mut FuncExpr| (f.funcid, f.args) = (938, &raw mut *args));
    let func = borrow(&*call).cast::<FuncExpr>().unwrap();
    assert_eq!((func.funcid(), func.args().len()), (938, 1));
    let first = func.args().get(0).and_then(PgRef::cast::<Const>).unwrap();
    assert_eq!((first.consttype(), first.value()), (23, Some(0)));
    let null = node(NodeTag::T_Const, |c: &mut Const| c.constisnull = true);
    assert_eq!(borrow(&*null).cast::<Const>().unwrap().value(), None);
    assert!(borrow(&*call).cast::<Var>().is_none() && borrow(&*arg).cast::<FuncExpr>().is_none());
}

#[test]
fn every_kind_of_path_is_a_path() {
    let index = node(NodeTag::T_IndexPath, |p: &mut IndexPath| (p.path.rows, p.indextotalcost) = (7.0, 2.5));
    let mut inner = node(NodeTag::T_Path, |p: &mut Path| p.rows = 9.0);
    let hash = node(NodeTag::T_HashPath, |p: &mut HashPath| {
        (p.jpath.path.rows, p.jpath.innerjoinpath) = (5.0, &raw mut *inner)
    });
    assert_eq!(borrow(&*index).cast::<Path>().unwrap().rows(), 7.0);
    assert_eq!(borrow(&*index).cast::<IndexPath>().unwrap().path().rows(), 7.0);
    let join = borrow(&*hash).cast::<Path>().unwrap().cast::<JoinPath>().unwrap();
    assert_eq!((join.path().rows(), join.innerjoinpath().unwrap().rows()), (5.0, 9.0));
    assert!(join.outerjoinpath().is_none() && borrow(&*index).cast::<JoinPath>().is_none());
    let var = node(NodeTag::T_Var, |_: &mut Var| ());
    assert!(borrow(&*var).cast::<Path>().is_none());
}

#[test]
fn sort_downcasts_require_the_exact_tag() {
    let path = node(NodeTag::T_SortPath, |_: &mut SortPath| ());
    let plan = node(NodeTag::T_Sort, |_: &mut Sort| ());
    assert!(borrow(&*path).cast::<SortPath>().is_some());
    assert!(borrow(&*plan).cast::<Sort>().is_some());
    let inc_path = node(NodeTag::T_IncrementalSortPath, |p: &mut IncrementalSortPath| p.spath.path.rows = 11.0);
    assert_eq!(borrow(&*inc_path).cast::<Path>().unwrap().rows(), 11.0);
    assert!(borrow(&*inc_path).cast::<SortPath>().is_none());
    assert_eq!(borrow(&*inc_path).cast::<IncrementalSortPath>().unwrap().spath().path().rows(), 11.0);
    let inc_plan = node(NodeTag::T_IncrementalSort, |p: &mut IncrementalSort| p.sort.plan.plan_rows = 13.0);
    assert_eq!(borrow(&*inc_plan).cast::<Plan>().unwrap().plan_rows(), 13.0);
    assert!(borrow(&*inc_plan).cast::<Sort>().is_none());
    assert_eq!(borrow(&*inc_plan).cast::<IncrementalSort>().unwrap().sort().plan().plan_rows(), 13.0);
}

#[test]
fn planner_arrays_are_checked() {
    let mut rte = node(NodeTag::T_RangeTblEntry, |r: &mut RangeTblEntry| r.relid = 42);
    let mut rel = node(NodeTag::T_RelOptInfo, |r: &mut RelOptInfo| r.relid = 1);
    let mut items = [cell(&*rte)];
    let mut rtable = cells(NodeTag::T_List, &mut items);
    let mut query = node(NodeTag::T_Query, |q: &mut Query| q.rtable = &raw mut *rtable);
    let mut root = node(NodeTag::T_PlannerInfo, |r: &mut PlannerInfo| r.parse = &raw mut *query);
    let relids = |root: &PlannerInfo| {
        let root = borrow(root).cast::<PlannerInfo>().unwrap();
        [0, 1, 2].map(|i| (root.rel(i).map(PgRef::<RelOptInfo>::relid), root.rte(i).map(PgRef::<RangeTblEntry>::relid)))
    };
    assert_eq!(relids(&root), [(None, None), (None, Some(42)), (None, None)]);
    let mut rels = [ptr::null_mut(), &raw mut *rel];
    let mut rtes = [ptr::null_mut(), &raw mut *rte];
    (root.simple_rel_array, root.simple_rte_array, root.simple_rel_array_size) =
        (rels.as_mut_ptr(), rtes.as_mut_ptr(), 2);
    assert_eq!(relids(&root), [(None, None), (Some(1), Some(42)), (None, None)]);
    assert!(borrow(&*root).cast::<PlannerInfo>().unwrap().rel(u32::MAX).is_none());
    let (mut keys, mut collations) = ([2, 0, 5], [100]);
    let index = node(NodeTag::T_IndexOptInfo, |i: &mut IndexOptInfo| {
        (i.ncolumns, i.nkeycolumns) = (3, 1);
        (i.indexkeys, i.indexcollations) = (keys.as_mut_ptr(), collations.as_mut_ptr());
    });
    let index = borrow(&*index).cast::<IndexOptInfo>().unwrap();
    assert_eq!(index.key_columns().iter().collect::<Vec<_>>(), [2, 0, 5]);
    assert_eq!((index.key_collations().get(0), index.key_collations().get(1)), (Some(100), None));
    assert!(index.key_opfamilies().is_empty());
}

#[test]
fn operator_nodes_keep_their_meaning() {
    let op = |tag, opno| node(tag, |op: &mut OpExpr| op.opno = opno);
    let read = |n: &OpExpr| borrow(n).operator().map(|(kind, call)| (kind, call.opno()));
    assert!(borrow(&*op(NodeTag::T_DistinctExpr, 96)).cast::<OpExpr>().is_none());
    assert_eq!(read(&op(NodeTag::T_DistinctExpr, 96)), Some((OperatorKind::Distinct, 96)));
    assert_eq!(read(&op(NodeTag::T_NullIfExpr, 97)), Some((OperatorKind::NullIf, 97)));
    assert_eq!(read(&op(NodeTag::T_OpExpr, 98)), Some((OperatorKind::Call, 98)));
}

#[test]
fn sets_compare_across_words() {
    #[repr(C)]
    struct Set<const N: usize>(NodeTag, i32, [u64; N]);
    let long = Set(NodeTag::T_Bitmapset, 2, [1 << 3, 1 << 6]);
    let short = Set(NodeTag::T_Bitmapset, 1, [1 << 3]);
    let other = Set(NodeTag::T_Bitmapset, 1, [1 << 4]);
    let column = |set: *const Bitmapset| node(NodeTag::T_Var, |v: &mut Var| v.varnullingrels = set.cast_mut());
    let columns = [
        column(ptr::from_ref(&long).cast()),
        column(ptr::from_ref(&short).cast()),
        column(ptr::from_ref(&other).cast()),
        column(ptr::null()),
    ];
    let [long, short, other, empty] =
        columns.each_ref().map(|var| borrow(&**var).cast::<Var>().unwrap().varnullingrels());
    assert!(long.contains(3) && long.contains(70) && !long.contains(6) && !long.contains(500));
    assert!(long.overlaps(short) && short.overlaps(long) && !long.overlaps(other) && !long.overlaps(empty));
    assert!(empty.is_empty() && !short.is_empty() && !empty.contains(0));
}

#[test]
fn cell_kinds_follow_the_list_tag() {
    let mut oids = [ListCell { oid_value: 16 }, ListCell { oid_value: u32::MAX }];
    let mut oids = cells(NodeTag::T_OidList, &mut oids);
    let compare = node(NodeTag::T_RowCompareExpr, |r: &mut RowCompareExpr| r.opnos = &raw mut *oids);
    assert_eq!(borrow(&*compare).cast::<RowCompareExpr>().unwrap().opnos().iter().collect::<Vec<_>>(), [16, u32::MAX]);
    assert!(borrow(&*oids).list().is_none() && borrow(&*oids).cells::<i32>().is_none());
}

#[test]
fn strings_and_sets_are_borrowed() {
    let alias = node(NodeTag::T_Alias, |a: &mut Alias| a.aliasname = c"t".as_ptr().cast_mut());
    assert_eq!(borrow(&*alias).cast::<Alias>().unwrap().aliasname(), Some(c"t"));
    #[repr(C)]
    struct Words(NodeTag, i32, [u64; 2]);
    let words = Words(NodeTag::T_Bitmapset, 2, [1 | 1 << 63, 1 << 1]);
    // SAFETY: a set is a tag, the number of words and the words.
    let set = unsafe { PgSet::from_raw(ptr::from_ref(&words).cast::<Bitmapset>()) };
    assert_eq!(set.iter().collect::<Vec<_>>(), [0, 63, 65]);
    assert!(set.contains(65) && !set.contains(64) && !set.contains(128) && !set.is_empty());
}

#[test]
fn callback_reborrows_stack_state() {
    let mut value = 2;
    let mut callback = Callback::new(&mut value);
    for delta in [3, 5] {
        // SAFETY: synchronous invocation uses the matching type once.
        unsafe { Callback::<i32>::invoke(callback.as_arg(), |v| *v += delta) }
    }
    assert_eq!(value, 10);
}

#[test]
fn subplan_ids_include_unused_slots() {
    use sift_pg_base::sys::pg::Plan;
    let first = node(NodeTag::T_Result, |_: &mut sift_pg_base::sys::pg::Result| {});
    let last = node(NodeTag::T_Result, |_: &mut sift_pg_base::sys::pg::Result| {});
    let mut slots = [cell(&*first), ListCell { ptr_value: ptr::null_mut() }, cell(&*last)];
    let list = cells(NodeTag::T_List, &mut slots);
    let plans = borrow(&*list).list().unwrap();
    let ids = plans.indexed::<Plan>().map(|(slot, _)| slot + 1).collect::<Vec<_>>();
    assert_eq!(ids, [1, 3]);
}
