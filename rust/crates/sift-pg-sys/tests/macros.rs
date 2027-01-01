//! Each function of src/pg against the C macro or inline function of the same name, compiled from the server headers by build.rs:
//! `SIFT_PG_INCLUDE=$(pg_config --includedir-server) cargo test -p sift-pg-sys --features c-macros` (and `pg17` or `pg19`).
#![allow(clippy::undocumented_unsafe_blocks, non_snake_case)]

use sift_pg_sys::makeNode;
use sift_pg_sys::pg::*;
use std::ffi::{c_char, c_int, c_void};
use std::mem::zeroed;
use std::ptr::null;
use std::sync::Mutex;

static SERVER: Mutex<()> = Mutex::new(());

macro_rules! c {
    ($($name:ident($($ty:ty),*) $(-> $ret:ty)?;)*) => {
        mod c {
            use super::*;
            unsafe extern "C" { $(#[link_name = concat!("c_", stringify!($name))] pub fn $name($(_: $ty),*) $(-> $ret)?;)* }
        }
    };
}

c! {
    CharGetDatum(c_char) -> Datum; Int16GetDatum(i16) -> Datum; Int32GetDatum(i32) -> Datum; ObjectIdGetDatum(Oid) -> Datum;
    PointerGetDatum(*const c_void) -> Datum; DatumGetChar(Datum) -> c_char;
    DatumGetInt16(Datum) -> i16; DatumGetInt32(Datum) -> i32; DatumGetObjectId(Datum) -> Oid;
    DatumGetPointer(Datum) -> *mut c_void; fetch_att(*const c_void, bool, c_int) -> Datum;
    VARATT_IS_SHORT(*const c_void) -> bool; VARATT_IS_EXTERNAL(*const c_void) -> bool; VARTAG_EXTERNAL(*const c_void) -> u32;
    VARSIZE(*const c_void) -> usize; VARSIZE_ANY(*const c_void) -> usize; VARSIZE_ANY_EXHDR(*const c_void) -> usize;
    VARDATA_ANY(*const c_void) -> *const c_char; SET_VARSIZE(*mut c_void, usize);
    ItemPointerSet(*mut ItemPointerData, BlockNumber, OffsetNumber); ItemIdGetLength(*const ItemIdData) -> u32;
    ItemIdIsNormal(*const ItemIdData) -> bool; PageGetMaxOffsetNumber(*const c_char) -> OffsetNumber;
    PageGetItemId(*mut c_char, OffsetNumber) -> ItemId; PageGetItem(*mut c_char, *const ItemIdData) -> *mut c_void;
    BufferGetPage(Buffer) -> Page; RelationGetNumberOfBlocks(Relation) -> BlockNumber;
    TupleDescAttr(TupleDesc, c_int) -> *mut FormData_pg_attribute; att_isnull(c_int, *const u8) -> bool;
    HeapTupleHeaderGetNatts(*const HeapTupleHeaderData) -> c_int; GETSTRUCT(*const HeapTupleData) -> *mut c_void;
    heap_getattr(HeapTuple, c_int, TupleDesc, *mut bool) -> Datum; datum_flag() -> u16;
    RelationGetRelid(Relation) -> Oid; RelationGetDescr(Relation) -> TupleDesc; RelationGetRelationName(Relation) -> *const c_char;
    RelationGetNumberOfAttributes(Relation) -> c_int; PG_GETARG_DATUM(FunctionCallInfo, c_int) -> Datum;
    list_length(*const List) -> c_int; list_nth_cell(*const List, c_int) -> *mut ListCell; lfirst(*const ListCell) -> *mut c_void;
    lfirst_int(*const ListCell) -> c_int; foreach_oid(*const List) -> u64; slot_getsomeattrs(*mut TupleTableSlot, c_int);
    ExecMaterializeSlot(*mut TupleTableSlot);
    table_beginscan_strat(Relation, Snapshot, c_int, *mut ScanKeyData, bool, bool) -> TableScanDesc;
    nodeTag(*const c_void) -> u32; IsA(*const c_void) -> bool; foreach(*const List) -> u64;
    makeNode_Const() -> *mut c_void; makeNode_Query() -> *mut c_void; makeNode_CustomPath() -> *mut c_void;
    makeNode_IndexAmRoutine() -> *mut c_void; slot_ops() -> *const TupleTableSlotOps; table_routine() -> *const TableAmRoutine;
    table_beginscan(Relation, Snapshot, c_int, *mut ScanKeyData) -> TableScanDesc; table_endscan(TableScanDesc);
    table_scan_getnextslot(TableScanDesc, c_int, *mut TupleTableSlot) -> bool; slot_getattr(*mut TupleTableSlot, c_int, *mut bool) -> Datum;
    vacuum_delay();
}

#[cfg(feature = "pg19")]
unsafe extern "C" {
    fn c_MultiXactIdPrecedes(a: MultiXactId, b: MultiXactId) -> bool;
}

#[cfg(not(feature = "pg17"))]
unsafe extern "C" {
    fn c_TupleDescCompactAttr(descriptor: TupleDesc, index: c_int) -> *mut CompactAttribute;
}

unsafe extern "C" {
    fn c_tuple_desc(natts: c_int) -> TupleDesc;
    static mut seen: [u64; 8];
    static mut datum_checks: u64;
}

#[repr(align(16))]
struct Aligned<const N: usize>([u8; N]);

/// What `call` returns and which server function it reached with which arguments.
fn traced<T>(call: impl FnOnce() -> T) -> (T, [u64; 8], u64) {
    unsafe {
        (seen, datum_checks) = ([0; 8], 0);
        (call(), seen, datum_checks)
    }
}

fn server() -> std::sync::MutexGuard<'static, ()> {
    SERVER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn words() -> impl Iterator<Item = u64> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let edges = (0..64).flat_map(|bit| [1_u64 << bit, (1 << bit) - 1, !(1 << bit), u64::MAX << bit]);
    edges.chain([0, u64::MAX]).chain(
        std::iter::repeat_with(move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        })
        .take(4096),
    )
}

#[test]
fn descriptor_initialization_precedes_finalization() {
    let _server = server();
    for n in [0, 1, 16] {
        unsafe {
            let actual = traced(|| tuple_desc(n, |desc| seen[1] = desc as u64));
            assert_eq!(actual, traced(|| c_tuple_desc(n)));
        }
    }
}

#[test]
fn datums() {
    for word in words() {
        let datum = word as Datum;
        unsafe {
            assert_eq!(CharGetDatum(word as c_char), c::CharGetDatum(word as c_char), "{word:#x}");
            assert_eq!(Int16GetDatum(word as i16), c::Int16GetDatum(word as i16), "{word:#x}");
            assert_eq!(Int32GetDatum(word as i32), c::Int32GetDatum(word as i32), "{word:#x}");
            assert_eq!(ObjectIdGetDatum(word as Oid), c::ObjectIdGetDatum(word as Oid), "{word:#x}");
            assert_eq!(DatumGetChar(datum), c::DatumGetChar(datum), "{word:#x}");
            assert_eq!(DatumGetInt16(datum), c::DatumGetInt16(datum), "{word:#x}");
            assert_eq!(DatumGetInt32(datum), c::DatumGetInt32(datum), "{word:#x}");
            assert_eq!(DatumGetObjectId(datum), c::DatumGetObjectId(datum), "{word:#x}");
            assert_eq!(DatumGetPointer::<c_void>(datum), c::DatumGetPointer(datum), "{word:#x}");
            assert_eq!(
                PointerGetDatum(datum as *const c_void),
                c::PointerGetDatum(datum as *const c_void),
                "{word:#x}"
            );
            let at = (&raw const word).cast();
            for (by_value, length) in
                [(true, 1), (true, 2), (true, 4), (true, 8), (false, -1), (false, -2), (false, 16)]
            {
                assert_eq!(fetch_att(at, by_value, length), c::fetch_att(at, by_value, length), "{word:#x} {length}");
            }
        }
    }
}

#[test]
fn varlena_size_is_stored() {
    for size in [4, 5, 127, 128, 0xffff, 0x3fff_ffff] {
        let (mut ours, mut theirs) = (Aligned([0xa5_u8; 16]), Aligned([0xa5_u8; 16]));
        unsafe {
            SET_VARSIZE(ours.0.as_mut_ptr().cast(), size);
            c::SET_VARSIZE(theirs.0.as_mut_ptr().cast(), size);
            assert_eq!(VARSIZE(ours.0.as_ptr().cast()), size);
        }
        assert_eq!(ours.0, theirs.0, "{size}");
    }
}

#[test]
fn varlena_headers() {
    let mut value = Aligned([0_u8; 32]);
    let at = value.0.as_mut_ptr();
    let compare = |bytes: &[u8; 8]| unsafe {
        at.cast::<[u8; 8]>().write(*bytes);
        let datum = at.cast::<c_void>().cast_const();
        assert_eq!(VARATT_IS_SHORT(datum), c::VARATT_IS_SHORT(datum), "{bytes:x?}");
        assert_eq!(VARATT_IS_EXTERNAL(datum), c::VARATT_IS_EXTERNAL(datum), "{bytes:x?}");
        assert_eq!(VARSIZE(datum), c::VARSIZE(datum), "{bytes:x?}");
        assert_eq!(VARSIZE_ANY(datum), c::VARSIZE_ANY(datum), "{bytes:x?}");
        assert_eq!(VARDATA_ANY(datum), c::VARDATA_ANY(datum), "{bytes:x?}");
        if VARATT_IS_EXTERNAL(datum) {
            assert_eq!(VARTAG_EXTERNAL(datum).0 as u32, c::VARTAG_EXTERNAL(datum), "{bytes:x?}");
        }
        if VARATT_IS_SHORT(datum) || VARSIZE(datum) >= 4 {
            assert_eq!(VARSIZE_ANY_EXHDR(datum), c::VARSIZE_ANY_EXHDR(datum), "{bytes:x?}");
        }
    };
    let tags = [
        vartag_external::VARTAG_INDIRECT,
        vartag_external::VARTAG_EXPANDED_RO,
        vartag_external::VARTAG_EXPANDED_RW,
        vartag_external::VARTAG_ONDISK,
    ];
    for tag in tags {
        compare(&[1, tag.0 as u8, 0xFF, 0xFF, 0, 0, 0, 0]);
    }
    for word in words().filter(|word| word & 0xFF != 1) {
        compare(&word.to_le_bytes());
    }
    for first in (0..=255).filter(|first| *first != 1) {
        compare(&[first, 0xFF, 0, 0, 0, 0, 0, 0]);
    }
}

#[test]
fn pages_and_line_pointers() {
    let mut page = Aligned([0_u8; BLCKSZ as usize]);
    let at = page.0.as_mut_ptr().cast::<c_char>();
    for word in words() {
        let (mut ours, mut theirs): (ItemPointerData, ItemPointerData) = unsafe { (zeroed(), zeroed()) };
        let mut item = word as u32;
        let item = (&raw mut item).cast::<ItemIdData>();
        unsafe {
            ItemPointerSet(&mut ours, (word >> 16) as u32, word as u16);
            c::ItemPointerSet(&raw mut theirs, (word >> 16) as u32, word as u16);
            assert_eq!(
                (&raw const ours).cast::<[u8; 6]>().read(),
                (&raw const theirs).cast::<[u8; 6]>().read(),
                "{word:#x}"
            );
            assert_eq!(ItemIdGetLength(&*item), c::ItemIdGetLength(item), "{word:#x}");
            assert_eq!(ItemIdIsNormal(&*item), c::ItemIdIsNormal(item), "{word:#x}");
            assert_eq!(PageGetItem(at, item), c::PageGetItem(at, item), "{word:#x}");
        }
    }
    for lower in 0..=u16::MAX {
        unsafe {
            (*at.cast::<PageHeaderData>()).pd_lower = lower;
            assert_eq!(PageGetMaxOffsetNumber(at), c::PageGetMaxOffsetNumber(at), "{lower}");
        }
    }
    for offset in 1..=2048 {
        assert_eq!(unsafe { PageGetItemId(at, offset) }, unsafe { c::PageGetItemId(at, offset) }, "{offset}");
    }
}

#[test]
fn buffers() {
    let _server = server();
    let mut pool = [0_u8; 1];
    let mut local: [Block; 3] = [1000 as Block, 2000 as Block, 3000 as Block];
    unsafe {
        BufferBlocks = pool.as_mut_ptr().cast();
        LocalBufferBlockPointers = local.as_mut_ptr();
        for buffer in [1, 2, 262_144, i32::MAX, -1, -2, -3] {
            if buffer < 262_145 {
                assert_eq!(BufferGetPage(buffer), c::BufferGetPage(buffer), "{buffer}");
            }
            #[cfg(feature = "pg19")]
            for mode in 0..=3 {
                unsafe extern "C" {
                    fn c_LockBuffer(buffer: Buffer, mode: c_int);
                }
                let ours = traced(|| LockBuffer(buffer, BufferLockMode(mode)));
                assert_eq!(ours, traced(|| c_LockBuffer(buffer, mode as c_int)), "{buffer} {mode}");
            }
        }
    }
}

struct Attributes {
    descriptor: TupleDesc,
    _memory: Vec<u128>,
}

fn attributes(count: usize) -> Attributes {
    let mut memory = vec![0_u128; 512];
    let descriptor = memory.as_mut_ptr().cast::<TupleDescData>();
    unsafe { (*descriptor).natts = count as c_int };
    Attributes { descriptor, _memory: memory }
}

#[test]
fn descriptors() {
    for count in 1..=16 {
        let Attributes { descriptor, _memory } = attributes(count);
        for index in 0..count {
            unsafe {
                assert_eq!(TupleDescAttr(descriptor, index), c::TupleDescAttr(descriptor, index as c_int));
                #[cfg(not(feature = "pg17"))]
                assert_eq!(TupleDescCompactAttr(descriptor, index), c_TupleDescCompactAttr(descriptor, index as c_int));
            }
        }
    }
}

#[test]
fn tuples() {
    let _server = server();
    let Attributes { descriptor, _memory } = attributes(3);
    for (index, (offset, by_value, length)) in [(0, true, 4), (8, true, 8), (-1, false, -1)].into_iter().enumerate() {
        unsafe {
            #[cfg(feature = "pg17")]
            let layout = &mut *TupleDescAttr(descriptor, index);
            #[cfg(not(feature = "pg17"))]
            let layout = &mut *TupleDescCompactAttr(descriptor, index);
            (layout.attcacheoff, layout.attbyval, layout.attlen) = (offset, by_value, length);
        }
    }
    let mut bytes = Aligned([0_u8; 128]);
    let header = bytes.0.as_mut_ptr().cast::<HeapTupleHeaderData>();
    let mut tuple = HeapTupleData { t_len: 128, t_self: unsafe { zeroed() }, t_tableOid: 1, t_data: header };
    for word in words() {
        unsafe {
            (*header).t_infomask2 = word as u16;
            assert_eq!(HeapTupleHeaderGetNatts(&*header), c::HeapTupleHeaderGetNatts(header), "{word:#x}");
            for index in 0..64 {
                let bits = (&raw const word).cast();
                assert_eq!(att_isnull(index, bits), c::att_isnull(index as c_int, bits), "{word:#x} {index}");
            }
        }
    }
    let tuple = &raw mut tuple;
    let datum = unsafe { c::datum_flag() };
    let mut versions_checked = 0;
    for (stored, nulls, bitmap, position) in
        tuple_cases(&[0, 1, 2, 3], &[0, HEAP_HASNULL as u16, datum, datum | HEAP_HASNULL as u16], &[0, 0b101, 0xFF])
    {
        unsafe {
            (*header).t_infomask2 = stored;
            (*header).t_infomask = nulls;
            (*header).t_hoff = 32;
            (*header).t_ctid.ip_posid = position;
            header.cast::<u8>().add(23).write(bitmap);
            header.byte_add(32).cast::<[i32; 4]>().write([-7, 0, i32::MIN, -1]);
            assert_eq!(GETSTRUCT::<c_void>(tuple), c::GETSTRUCT(tuple));
            for attribute in [-6, -1, 1, 2, 3, 4] {
                let (mut ours, mut theirs) = (true, true);
                let a = traced(|| heap_getattr(tuple, attribute, descriptor, &mut ours));
                let b = traced(|| c::heap_getattr(tuple, attribute, descriptor, &raw mut theirs));
                versions_checked += a.2;
                let asks_server_for_null = a.1[0] == 2;
                assert_eq!(
                    a, b,
                    "attribute {attribute} of {stored}, nulls {nulls:#x} {bitmap:#x}, position {position:#x}"
                );
                assert!(asks_server_for_null || ours == theirs, "attribute {attribute}");
            }
        }
    }
    assert!(versions_checked > 0 || datum == 0);
}

type Case = (u16, u16, u8, u16);

fn tuple_cases(stored: &[u16], flags: &[u16], bitmaps: &[u8]) -> Vec<Case> {
    let mut cases = Vec::new();
    for &count in stored {
        for &flag in flags {
            for &bitmap in bitmaps {
                let positions = [1, SpecTokenOffsetNumber as u16, VersionedDatumOffsetNumber, u16::MAX];
                cases.extend(positions.map(|position| (count, flag, bitmap, position)));
            }
        }
    }
    cases
}

#[test]
fn errors() {
    unsafe extern "C" {
        fn c_caught(call: unsafe extern "C" fn()) -> bool;
        fn c_raise();
        static raised: [c_char; 13];
    }
    unsafe extern "C" fn ours() {
        unsafe { raise(|| _ = errmsg_internal((&raw const raised).cast(), 7)) }
    }
    let _server = server();
    let [rust, c] = [ours as unsafe extern "C" fn(), c_raise].map(|call| traced(|| unsafe { c_caught(call) }));
    assert!(rust.0 && rust.1[0] == 12);
    assert_eq!(rust, c);
}

#[test]
fn relations_and_call_frames() {
    let _server = server();
    let mut class: FormData_pg_class = unsafe { zeroed() };
    let mut data: RelationData = unsafe { zeroed() };
    (data.rd_id, data.rd_att, data.rd_rel) = (Oid::MAX, 64 as TupleDesc, &raw mut class);
    let relation = &raw mut data;
    unsafe {
        (*data.rd_rel).relnatts = -3;
        assert_eq!(RelationGetRelid(relation), c::RelationGetRelid(relation));
        assert_eq!(RelationGetDescr(relation), c::RelationGetDescr(relation));
        assert_eq!(RelationGetRelationName(relation), c::RelationGetRelationName(relation));
        assert_eq!(c_int::from(RelationGetNumberOfAttributes(relation)), c::RelationGetNumberOfAttributes(relation));
        assert_eq!(traced(|| RelationGetNumberOfBlocks(relation)), traced(|| c::RelationGetNumberOfBlocks(relation)));
        let mut memory = (0..64).collect::<Vec<u64>>();
        let frame: FunctionCallInfo = memory.as_mut_ptr().cast();
        for index in 0..8 {
            assert_eq!(PG_GETARG_DATUM(frame, index), c::PG_GETARG_DATUM(frame, index as c_int), "{index}");
        }
    }
}

#[test]
fn table_scans_and_slots() {
    let _server = server();
    unsafe {
        let mut data: RelationData = zeroed();
        (data.rd_id, data.rd_tableam) = (4321, c::table_routine());
        let relation = &raw mut data;
        let (snapshot, keys) = (48 as Snapshot, 96 as *mut ScanKeyData);
        for count in [0, 1, c_int::MAX] {
            let ours = traced(|| table_beginscan(relation, snapshot, count, keys));
            assert_eq!(ours, traced(|| c::table_beginscan(relation, snapshot, count, keys)));
            for (strategy, sync) in [(false, false), (false, true), (true, false), (true, true)] {
                let ours = traced(|| table_beginscan_strat(relation, snapshot, count, keys, strategy, sync));
                let theirs = traced(|| c::table_beginscan_strat(relation, snapshot, count, keys, strategy, sync));
                assert_eq!(ours, theirs, "{strategy} {sync}");
            }
        }
        let mut scan: TableScanDescData = zeroed();
        scan.rs_rd = relation;
        let scan: TableScanDesc = (&raw mut scan).cast();
        assert_eq!(traced(|| table_endscan(scan)), traced(|| c::table_endscan(scan)));

        let (mut values, mut nulls) = ([11_usize, 22, 33], [false, true, false]);
        let mut slot: TupleTableSlot = zeroed();
        (slot.tts_ops, slot.tts_values, slot.tts_isnull) = (c::slot_ops(), values.as_mut_ptr(), nulls.as_mut_ptr());
        let slot = &raw mut slot;
        for (xid, system_scan) in [(0, false), (5, true)] {
            (CheckXidAlive, bsysscan) = (xid, system_scan);
            for direction in [ScanDirection::ForwardScanDirection, ScanDirection::BackwardScanDirection] {
                let ours = traced(|| table_scan_getnextslot(scan, direction, slot));
                assert_eq!(std::mem::take(&mut (*slot).tts_tableOid), 4321);
                assert_eq!(ours, traced(|| c::table_scan_getnextslot(scan, direction.0 as c_int, slot)));
                assert_eq!(std::mem::take(&mut (*slot).tts_tableOid), 4321);
            }
        }
        assert_eq!(traced(|| ExecMaterializeSlot(slot)), traced(|| c::ExecMaterializeSlot(slot)));
        for valid in 0..=3 {
            for attribute in 1..=3 {
                let (mut ours, mut theirs) = (false, false);
                (*slot).tts_nvalid = valid;
                let a = traced(|| slot_getattr(slot, attribute, &mut ours));
                (*slot).tts_nvalid = valid;
                let b = traced(|| c::slot_getattr(slot, attribute, &raw mut theirs));
                assert_eq!((a, ours), (b, theirs), "{valid} {attribute}");
                (*slot).tts_nvalid = valid;
                let a = (traced(|| slot_getsomeattrs(slot, attribute)), (*slot).tts_nvalid);
                (*slot).tts_nvalid = valid;
                let b = (traced(|| c::slot_getsomeattrs(slot, attribute)), (*slot).tts_nvalid);
                assert_eq!(a, b, "{valid} {attribute}");
            }
        }
    }
}

#[test]
fn nodes_and_lists() {
    let _server = server();
    unsafe {
        for tag in [0, NodeTag::T_Const.0, NodeTag::T_List.0, NodeTag::T_Query.0, u32::MAX] {
            let node = (&raw const tag).cast::<c_void>();
            assert_eq!(nodeTag(node).0, c::nodeTag(node));
            assert_eq!(IsA::<Const>(node), c::IsA(node), "{tag}");
        }
        assert_eq!(IsA::<Const>(null()), c::IsA(null()));
        macro_rules! same_node {
            ($($node:ident $in_c:ident)*) => { $(
                let (ours, ours_seen, _) = traced(|| makeNode!($node));
                let (theirs, theirs_seen, _) = traced(|| c::$in_c());
                assert_eq!(ours_seen, theirs_seen, stringify!($node));
                let bytes = |node: *const c_void| std::slice::from_raw_parts(node.cast::<u8>(), size_of::<$node>());
                assert_eq!(bytes(ours.cast()), bytes(theirs), stringify!($node));
            )* };
        }
        same_node!(Const makeNode_Const Query makeNode_Query CustomPath makeNode_CustomPath IndexAmRoutine makeNode_IndexAmRoutine);

        assert_eq!(list_length(null()), c::list_length(null()));
        assert_eq!(foreach::<c_void>(null()).count(), 0);
        let mut cells = [8_usize, 0, 24, usize::MAX].map(|value| ListCell { ptr_value: value as *mut c_void });
        for length in 0..=4 {
            let mut list: List = zeroed();
            (list.type_, list.length, list.max_length, list.elements) =
                (NodeTag::T_List, length, 4, cells.as_mut_ptr());
            assert_eq!(list_length(&raw const list), c::list_length(&raw const list));
            let sum = foreach::<c_void>(&raw const list)
                .fold(0_u64, |sum, value| sum.wrapping_mul(31).wrapping_add(value as u64));
            assert_eq!(sum, c::foreach(&raw const list), "{length}");
            let sum = foreach_oid(&raw const list)
                .fold(0_u64, |sum, value| sum.wrapping_mul(31).wrapping_add(u64::from(value)));
            assert_eq!(sum, c::foreach_oid(&raw const list), "{length}");
            for index in 0..length {
                let cell = list_nth_cell(&raw const list, index as usize);
                assert_eq!(cell, c::list_nth_cell(&raw const list, index));
                assert_eq!(lfirst::<c_void>(cell), c::lfirst(cell));
                assert_eq!(lfirst_int(cell), c::lfirst_int(cell));
            }
        }
    }
}

#[test]
fn vacuum_delay_calls_the_server() {
    let _server = server();
    let ours = traced(|| unsafe { vacuum_delay() });
    assert_eq!(ours, traced(|| unsafe { c::vacuum_delay() }));
    assert_eq!(ours.1[0], 13);
}

#[cfg(feature = "pg19")]
#[test]
fn multixact_order() {
    let ids = [0, 1, 2, i32::MAX as u32, 1 << 31, (1 << 31) + 1, u32::MAX - 1, u32::MAX];
    for (a, b) in ids.iter().flat_map(|&a| ids.map(|b| (a, b))) {
        unsafe { assert_eq!(sift_abi::xid::mxid_precedes(a, b), c_MultiXactIdPrecedes(a, b), "{a} {b}") };
    }
}
