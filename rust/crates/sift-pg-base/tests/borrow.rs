#![cfg(feature = "host-pg")]
use core::{mem::offset_of, ptr};
use sift_pg_base::{
    callback::Callback,
    pg::{
        borrow::{PgIntList, PgListRef, PgOidList, PgRef},
        nodes::OperatorKind,
    },
    sys::{Const, FuncExpr, Node, OpExpr, RowCompareExpr, SiftPgLayout, Var},
};

const LIST: i32 = 1;
const INT_LIST: i32 = 2;
const OID_LIST: i32 = 3;
const CONST: i32 = 4;
const FUNC: i32 = 5;
const DISTINCT: i32 = 6;
const ROW_COMPARE: i32 = 7;
const OP: i32 = 8;
const NULL_IF: i32 = 9;

#[repr(C)]
struct List<T> {
    tag: i32,
    len: i32,
    cells: *const Cell<T>,
}

#[repr(C, align(8))]
struct Cell<T>(T);

/// One struct with a field of each kind stands in for every node type.
#[repr(C)]
struct AnyNode {
    tag: i32,
    oid: u32,
    list: *const List<*const AnyNode>,
}

#[unsafe(no_mangle)]
static sift_pg_layout: SiftPgLayout = SiftPgLayout {
    list_length: offset_of!(List<i32>, len),
    list_elements: offset_of!(List<i32>, cells),
    size_listcell: size_of::<Cell<i32>>(),
    t_list: LIST,
    t_intlist: INT_LIST,
    t_oidlist: OID_LIST,
    t_const: CONST,
    t_funcexpr: FUNC,
    t_distinctexpr: DISTINCT,
    t_rowcompareexpr: ROW_COMPARE,
    t_opexpr: OP,
    t_nullifexpr: NULL_IF,
    t_relabeltype: 92,
    t_var: 99,
    const_type: offset_of!(AnyNode, oid),
    func_id: offset_of!(AnyNode, oid),
    func_args: offset_of!(AnyNode, list),
    op_no: offset_of!(AnyNode, oid),
    rowcmp_opnos: offset_of!(AnyNode, list),
    // SAFETY: layout fields are integer offsets and constants.
    ..unsafe { core::mem::zeroed() }
};

fn list<T>(tag: i32, cells: &[Cell<T>]) -> List<T> {
    List { tag, len: cells.len() as i32, cells: cells.as_ptr() }
}

fn leaf(tag: i32, oid: u32) -> AnyNode {
    AnyNode { tag, oid, list: ptr::null() }
}

fn node(value: &AnyNode) -> PgRef<'_, Node> {
    // SAFETY: the test layout describes AnyNode and everything it points to is borrowed.
    unsafe { PgRef::from_raw(ptr::from_ref(value).cast()) }.unwrap()
}

#[test]
fn nullable_nodes_preserve_list_positions() {
    let nodes = [leaf(11, 0), leaf(13, 0)];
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
    let arg = leaf(CONST, 23);
    let cells = [Cell(ptr::from_ref(&arg)), Cell(ptr::null())];
    let args = list(LIST, &cells);
    let call = AnyNode { tag: FUNC, oid: 938, list: &raw const args };
    let func = node(&call).cast::<FuncExpr>().unwrap();
    assert_eq!((func.funcid(), func.args().len()), (938, 2));
    assert_eq!(func.args().get(0).and_then(PgRef::cast::<Const>).map(PgRef::<Const>::consttype), Some(23));
    assert!(func.args().get(1).is_none());
    assert!(node(&call).cast::<Var>().is_none() && node(&arg).cast::<FuncExpr>().is_none());
}

#[test]
fn operator_nodes_keep_their_meaning() {
    let distinct = leaf(DISTINCT, 96);
    assert!(node(&distinct).cast::<OpExpr>().is_none());
    let read = |n: &AnyNode| node(n).operator().map(|(kind, call)| (kind, call.opno()));
    assert_eq!(read(&distinct), Some((OperatorKind::Distinct, 96)));
    assert_eq!(read(&leaf(NULL_IF, 97)), Some((OperatorKind::NullIf, 97)));
    assert_eq!(read(&leaf(OP, 98)), Some((OperatorKind::Call, 98)));
    assert!(node(&leaf(CONST, 96)).operator().is_none());
}

#[test]
fn cell_kinds_follow_the_list_tag() {
    let oids = [Cell(16_u32), Cell(u32::MAX)];
    let oids = list(OID_LIST, &oids);
    let compare = AnyNode { tag: ROW_COMPARE, oid: 0, list: (&raw const oids).cast() };
    let opnos = node(&compare).cast::<RowCompareExpr>().unwrap().opnos();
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
