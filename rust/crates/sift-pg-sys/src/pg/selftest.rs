//! The declarations against a live server: test/sql/core/pg_bindings.sql compares what this reads with what SQL reads.
use super::*;
use crate::makeNode;
use core::ffi::{CStr, c_void};
use core::ptr::null_mut;

struct Table {
    rows: i64,
    nulls: i64,
    sum: i64,
    text_bytes: i64,
}

/// # Safety
/// The relation must be open, with an int4 and a text column first. Can raise an error.
unsafe fn read_rows(relation: Relation) -> Table {
    let mut read = Table { rows: 0, nulls: 0, sum: 0, text_bytes: 0 };
    // SAFETY: the relation is open, and the slot and the scan are used until they are closed here.
    unsafe {
        let slot = table_slot_create(relation, null_mut());
        let scan = table_beginscan(relation, GetActiveSnapshot(), 0, null_mut());
        while table_scan_getnextslot(scan, ScanDirection::ForwardScanDirection, slot) {
            let (mut number_null, mut text_null) = (false, false);
            let number = slot_getattr(slot, 1, &mut number_null);
            let text = slot_getattr(slot, 2, &mut text_null);
            read.rows += 1;
            read.nulls += i64::from(number_null) + i64::from(text_null);
            if !number_null {
                read.sum += i64::from(DatumGetInt32(number));
            }
            if !text_null {
                read.text_bytes += VARSIZE_ANY_EXHDR(pg_detoast_datum(DatumGetPointer(text)).cast()) as i64;
            }
        }
        table_endscan(scan);
        ExecDropSingleTupleTableSlot(slot);
    }
    read
}

/// The tuples of the pages that have storage, read through the buffer manager, and the sum of their first column.
///
/// # Safety
/// The relation must be an open heap table with an int4 column first. Can raise an error.
unsafe fn read_pages(relation: Relation) -> (i64, i64) {
    let (mut tuples, mut sum) = (0, 0);
    // SAFETY: each page is read under its pin and share lock; a normal line pointer addresses a tuple of the relation.
    unsafe {
        for block in 0..RelationGetNumberOfBlocks(relation) {
            let buffer = ReadBuffer(relation, block);
            LockBuffer(buffer, BufferLockMode::BUFFER_LOCK_SHARE);
            let page = BufferGetPage(buffer);
            for offset in FirstOffsetNumber as OffsetNumber..=PageGetMaxOffsetNumber(page) {
                let item = PageGetItemId(page, offset);
                if !ItemIdIsNormal(&*item) {
                    continue;
                }
                let header = PageGetItem(page, item).cast::<HeapTupleHeaderData>();
                let mut t_self = (*header).t_ctid;
                ItemPointerSet(&mut t_self, block, offset);
                let mut tuple = HeapTupleData {
                    t_len: ItemIdGetLength(&*item),
                    t_self,
                    t_tableOid: RelationGetRelid(relation),
                    t_data: header,
                };
                let mut is_null = false;
                let number = heap_getattr(&raw mut tuple, 1, RelationGetDescr(relation), &mut is_null);
                tuples += 1;
                sum += if is_null { 0 } else { i64::from(DatumGetInt32(number)) };
            }
            UnlockReleaseBuffer(buffer);
        }
    }
    (tuples, sum)
}

/// # Safety
/// Needs a transaction. Can raise an error.
unsafe fn catalog_name_matches(relation: Relation) -> bool {
    // SAFETY: the catalog tuple is read before it is released, and both names end in a zero byte.
    unsafe {
        let tuple = SearchSysCache1(SysCacheIdentifier::RELOID, ObjectIdGetDatum(RelationGetRelid(relation)));
        if tuple.is_null() {
            return false;
        }
        let class = GETSTRUCT::<FormData_pg_class>(tuple);
        let same = CStr::from_ptr((*class).relname.data.as_ptr()) == CStr::from_ptr(RelationGetRelationName(relation))
            && (*class).relnatts == RelationGetNumberOfAttributes(relation);
        ReleaseSysCache(tuple);
        same
    }
}

/// # Safety
/// Can raise an error.
unsafe fn nodes_and_lists_work() -> bool {
    // SAFETY: the nodes and the list are allocated here and read while the context lives.
    unsafe {
        let constant = makeNode!(Const);
        (*constant).consttype = INT4OID;
        (*constant).constlen = 4;
        (*constant).constbyval = true;
        (*constant).constvalue = Int32GetDatum(-7);
        let mut list = lappend(null_mut(), constant.cast());
        list = lappend(lappend(list, makeNode!(Query).cast()), constant.cast());
        let constants = foreach::<c_void>(list).filter(|node| IsA::<Const>(*node)).count();
        let copy = copyObject(constant.cast());
        let same_value = DatumGetInt32((*copy.cast::<Const>()).constvalue) == -7;
        list_length(list) == 3 && constants == 2 && equal(copy, constant.cast()) && same_value
    }
}

/// # Safety
/// `frame` must be the frame of a call with one relation identifier.
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_rs_test_pg_bindings(frame: FunctionCallInfo) -> Datum {
    // SAFETY: nothing here owns a value when the server raises an error.
    unsafe {
        let relation = table_open(DatumGetObjectId(PG_GETARG_DATUM(frame, 0)), AccessShareLock);
        let rows = read_rows(relation);
        let (tuples, page_sum) = read_pages(relation);
        let indexes = list_length(RelationGetIndexList(relation));
        let checks = [catalog_name_matches(relation), nodes_and_lists_work()];
        table_close(relation, AccessShareLock);
        let text = psprintf(
            c"rows=%lld nulls=%lld sum=%lld bytes=%lld tuples=%lld page_sum=%lld indexes=%d checks=%d".as_ptr(),
            rows.rows,
            rows.nulls,
            rows.sum,
            rows.text_bytes,
            tuples,
            page_sum,
            indexes,
            checks.iter().filter(|passed| **passed).count() as i32,
        );
        PointerGetDatum(cstring_to_text(text))
    }
}
