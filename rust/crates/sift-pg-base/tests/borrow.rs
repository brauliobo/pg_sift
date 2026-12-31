#![cfg(feature = "host-pg")]
use core::{mem::offset_of, ptr};
use sift_pg_base::{
    callback::Callback,
    pg::{
        borrow::{PgIntList, PgListRef, PgOidList, PgRef},
        nodes::OperatorKind,
    },
    sys::{Node, SiftPgLayout, pg},
};

const LIST: i32 = 1;
const INT_LIST: i32 = 2;
const OID_LIST: i32 = 3;

#[repr(C)]
struct List<T> {
    tag: i32,
    len: i32,
    cells: *const Cell<T>,
}

#[repr(C, align(8))]
struct Cell<T>(T);

#[unsafe(no_mangle)]
static sift_pg_layout: SiftPgLayout = SiftPgLayout {
    list_length: offset_of!(List<i32>, len),
    list_elements: offset_of!(List<i32>, cells),
    size_listcell: size_of::<Cell<i32>>(),
    bitmap_nwords: offset_of!(pg::Bitmapset, nwords),
    bitmap_words: offset_of!(pg::Bitmapset, words),
    t_list: LIST,
    t_intlist: INT_LIST,
    t_oidlist: OID_LIST,
    t_relabeltype: 92,
    t_var: 99,
    // SAFETY: layout fields are integer offsets and constants.
    ..unsafe { core::mem::zeroed() }
};

fn list<T>(tag: i32, cells: &[Cell<T>]) -> List<T> {
    List { tag, len: cells.len() as i32, cells: cells.as_ptr() }
}

fn tagged(tag: i32) -> pg::Node {
    pg::Node { type_: pg::NodeTag(tag as _) }
}

/// A node with every field but its tag zero.
fn blank<T: pg::TaggedNode>(tag: pg::NodeTag) -> T {
    // SAFETY: the node structs are plain C structs that are valid when zero, and start with their tag.
    unsafe {
        let mut node = core::mem::MaybeUninit::<T>::zeroed();
        node.as_mut_ptr().cast::<pg::Node>().write(pg::Node { type_: tag });
        node.assume_init()
    }
}

fn operator(tag: pg::NodeTag, opno: u32) -> pg::OpExpr {
    pg::OpExpr { opno, ..blank(tag) }
}

fn node<T>(value: &T) -> PgRef<'_, Node> {
    // SAFETY: every value here starts with a tag, and everything it points to is borrowed.
    unsafe { PgRef::from_raw(ptr::from_ref(value).cast()) }.unwrap()
}

#[test]
fn nullable_nodes_preserve_list_positions() {
    let nodes = [tagged(11), tagged(13)];
    let cells = [Cell(ptr::from_ref(&nodes[0])), Cell(ptr::null()), Cell(ptr::from_ref(&nodes[1]))];
    let header = list(LIST, &cells);
    // SAFETY: the test layout describes the immutable cells and node headers.
    let list = unsafe { PgListRef::<Node>::from_raw(ptr::from_ref(&header).cast()) };
    assert_eq!(list.iter().map(|n| n.map(PgRef::tag)).collect::<Vec<_>>(), [Some(11), None, Some(13)]);
    assert_eq!(list.iter().len(), 3);
    assert!(list.get(1).is_none() && list.get(3).is_none() && list.get(usize::MAX).is_none());
    assert!(list.get(0).unwrap().var().is_none());
}

#[test]
fn nil_lists_are_empty() {
    // SAFETY: NIL is empty.
    let (nodes, ints) = unsafe { (PgListRef::<Node>::from_raw(ptr::null()), PgIntList::from_raw(ptr::null())) };
    assert!(nodes.is_empty() && nodes.iter().next().is_none() && nodes.get(0).is_none());
    assert!(ints.is_empty() && PgOidList::NIL.is_empty());
}

#[test]
fn fields_are_read_only_through_the_right_tag() {
    let arg = pg::Const { consttype: 23, ..blank(pg::NodeTag::T_Const) };
    let cells = [Cell(ptr::from_ref(&arg)), Cell(ptr::null())];
    let args = list(LIST, &cells);
    let call =
        pg::FuncExpr { funcid: 938, args: ptr::from_ref(&args).cast_mut().cast(), ..blank(pg::NodeTag::T_FuncExpr) };
    let func = node(&call).cast::<pg::FuncExpr>().unwrap();
    assert_eq!((func.funcid(), func.args().len()), (938, 2));
    let first = func.args().get(0).and_then(PgRef::cast::<pg::Const>).unwrap();
    assert_eq!((first.consttype(), first.value()), (23, Some(0)));
    assert!(func.args().get(1).is_none());
    assert!(node(&call).cast::<pg::Var>().is_none() && node(&arg).cast::<pg::FuncExpr>().is_none());
}

#[test]
fn operator_nodes_keep_their_meaning() {
    use pg::NodeTag;
    let distinct = operator(NodeTag::T_DistinctExpr, 96);
    assert!(node(&distinct).cast::<pg::OpExpr>().is_none());
    let read = |n: &pg::OpExpr| node(n).operator().map(|(kind, call)| (kind, call.opno()));
    assert_eq!(read(&distinct), Some((OperatorKind::Distinct, 96)));
    assert_eq!(read(&operator(NodeTag::T_NullIfExpr, 97)), Some((OperatorKind::NullIf, 97)));
    assert_eq!(read(&operator(NodeTag::T_OpExpr, 98)), Some((OperatorKind::Call, 98)));
    assert!(node(&tagged(NodeTag::T_Const.0 as i32)).operator().is_none());
}

#[test]
fn sets_give_their_members_in_order() {
    #[repr(C)]
    struct Set(pg::NodeTag, i32, [u64; 2]);
    let words = Set(pg::NodeTag::T_Bitmapset, 2, [1 | 1 << 63, 1 << 6]);
    let set = pg::Var { varnullingrels: ptr::from_ref(&words).cast_mut().cast(), ..blank(pg::NodeTag::T_Var) };
    let members = |var: &pg::Var| node(var).cast::<pg::Var>().unwrap().varnullingrels().iter().collect::<Vec<_>>();
    assert_eq!(members(&set), [0, 63, 70]);
    assert!(members(&blank(pg::NodeTag::T_Var)).is_empty());
}

#[test]
fn sets_compare_across_words() {
    #[repr(C)]
    struct Set<const N: usize>(pg::NodeTag, i32, [usize; N]);
    let long = Set(pg::NodeTag::T_Bitmapset, 2, [1 << 3, 1 << 6]);
    let short = Set(pg::NodeTag::T_Bitmapset, 1, [1 << 3]);
    let other = Set(pg::NodeTag::T_Bitmapset, 1, [1 << 4]);
    let column =
        |set: *const core::ffi::c_void| pg::Var { varnullingrels: set.cast_mut().cast(), ..blank(pg::NodeTag::T_Var) };
    let columns = [
        column(ptr::from_ref(&long).cast()),
        column(ptr::from_ref(&short).cast()),
        column(ptr::from_ref(&other).cast()),
        column(ptr::null()),
    ];
    let [long, short, other, empty] =
        columns.each_ref().map(|var| node(var).cast::<pg::Var>().unwrap().varnullingrels());
    assert!(long.contains(3) && long.contains(70) && !long.contains(6) && !long.contains(500));
    assert!(long.overlaps(short) && short.overlaps(long) && !long.overlaps(other) && !long.overlaps(empty));
    assert!(empty.is_empty() && !short.is_empty() && !empty.contains(0));
}

#[test]
fn relations_are_found_by_their_index() {
    let rel = pg::RelOptInfo { relid: 2, ..blank(pg::NodeTag::T_RelOptInfo) };
    let mut cells = [ptr::null_mut(), ptr::null_mut(), ptr::from_ref(&rel).cast_mut()];
    let root = pg::PlannerInfo {
        simple_rel_array: cells.as_mut_ptr(),
        simple_rel_array_size: 3,
        ..blank(pg::NodeTag::T_PlannerInfo)
    };
    let root = node(&root).cast::<pg::PlannerInfo>().unwrap();
    assert_eq!(root.rel(2).map(|rel| rel.relid()), Some(2));
    assert!([0, 1, 3, u32::MAX].iter().all(|&rti| root.rel(rti).is_none()));
}

#[test]
fn cell_kinds_follow_the_list_tag() {
    let oids = [Cell(16_u32), Cell(u32::MAX)];
    let oids = list(OID_LIST, &oids);
    let compare =
        pg::RowCompareExpr { opnos: ptr::from_ref(&oids).cast_mut().cast(), ..blank(pg::NodeTag::T_RowCompareExpr) };
    let opnos = node(&compare).cast::<pg::RowCompareExpr>().unwrap().opnos();
    assert_eq!(opnos.iter().collect::<Vec<_>>(), [16, u32::MAX]);
    let ints = [Cell(-1), Cell(7)];
    let ints = list(INT_LIST, &ints);
    // SAFETY: a list is a node with this tag.
    let ints = unsafe { PgRef::<Node>::from_raw(ptr::from_ref(&ints).cast()) }.unwrap();
    assert_eq!(ints.int_list().unwrap().iter().collect::<Vec<_>>(), [-1, 7]);
    assert!(ints.list().is_none() && ints.oid_list().is_none());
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
