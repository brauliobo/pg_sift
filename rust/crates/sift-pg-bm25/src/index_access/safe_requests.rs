//! Calls of C whose requests hold only numbers and borrows. A request is made and run in one function of this
//! module, so C sees no pointer of a caller and keeps none after the call.
use crate::SiftSegEntry;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::seg_abi::SIFT_ATTR_MAXCOLS;
use core::ffi::{CStr, c_char, c_int};
use core::marker::PhantomData;
use sift_abi::{HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_bm25::segment::attributes::AttributeState;
use sift_host::SiftError;
use std::ffi::CString;

/// A field with the layout that C reads, which is valid for the whole call in each of its values.
///
/// # Safety
/// The type must be a number or a borrow.
pub(super) unsafe trait Field {}
macro_rules! fields { ($($ty:ty),+) => { $(
    // SAFETY: a number, or a borrow that is a pointer for C.
    unsafe impl Field for $ty {}
)+ } }
pub(super) use fields;
fields!(bool, i64, u64, &HostRel, &c_char, Option<&c_char>, Option<&SiftSegEntry>, &mut Bm25aIndexInfo);
fields!(&mut [u32; SIFT_ATTR_MAXCOLS], &mut [i16; SIFT_ATTR_MAXCOLS]);
fields!(&mut [u32; MAX_LISTED_INDEXES]);

/// The start of a slice, for C. Its length goes in another field.
#[repr(transparent)]
pub(crate) struct Items<'a, T>(*const T, PhantomData<&'a [T]>);
impl<'a, T> Items<'a, T> {
    const fn of(items: &'a [T]) -> Self {
        Self(items.as_ptr(), PhantomData)
    }
}
#[repr(transparent)]
pub(crate) struct ItemsMut<'a, T>(*mut T, PhantomData<&'a mut [T]>);
impl<'a, T> ItemsMut<'a, T> {
    const fn of(items: &'a mut [T]) -> Self {
        Self(items.as_mut_ptr(), PhantomData)
    }
}
fields!(
    Items<'_, bool>,
    Items<'_, u16>,
    Items<'_, i16>,
    Items<'_, u32>,
    ItemsMut<'_, i64>,
    ItemsMut<'_, AttributeState>
);
fields!(Option<&HostSlot>);

macro_rules! safe_request {
    ($name:ident $(<$life:lifetime>)?, $call:ident, $($field:ident : $ty:ty),+) => {
        #[repr(C)]
        pub(crate) struct $name $(<$life>)? { $(pub(crate) $field: $ty),+ }
        unsafe extern "C" {
            fn $call $(<$life>)?(request: &mut $name $(<$life>)?, err: *mut SiftErrBuf) -> SiftStatus;
        }
        impl $(<$life>)? $name $(<$life>)? {
            fn run(mut self) -> Result<Self, SiftError> {
                const fn is_field<T: Field>() {}
                const { $(is_field::<$ty>();)+ }
                // SAFETY: every field is valid for the call, and C returns its errors as the status.
                crate::bm25_call_host!(err, { $call(&mut self, err) })?;
                Ok(self)
            }
        }
    };
}

pub(super) use safe_request;

const MAX_LISTED_INDEXES: usize = 128;

safe_request!(Limit, bm25_pg_limit, kind: i64, value: u64);
/// The limit `kind` that a test has set, else `default`.
pub(crate) fn limit(kind: c_int, default: u64) -> u64 {
    Limit { kind: kind.into(), value: default }.run().map_or(default, |request| request.value)
}

safe_request!(TestSetting, bm25_pg_test_setting, setting: i64);
/// The value of a test setting. It is 0 in a build without tests.
pub(crate) fn test_setting(setting: c_int) -> i64 {
    if cfg!(not(feature = "testing")) {
        return 0;
    }
    TestSetting { setting: setting.into() }.run().map_or(0, |request| request.setting)
}

safe_request!(CountVisit, bm25_pg_resource_id, resource: i64);
/// Counts a step of a loop, for the tests of its cost.
#[inline]
pub(crate) fn count_visit(resource: c_int) {
    if cfg!(feature = "testing") {
        let counted = CountVisit { resource: resource.into() }.run();
        debug_assert!(counted.is_ok(), "the count of a visit reports no errors");
    }
}

safe_request!(VisitPhase, bm25_pg_visit_phase, phase: i64);
pub(crate) fn visit_phase(phase: c_int) -> Result<(), SiftError> {
    VisitPhase { phase: phase.into() }.run().map(drop)
}

#[cfg(feature = "testing")]
safe_request!(BuildProgress, bm25_pg_build_progress, phase: i64);
/// Waits while a test holds a build in `phase`.
#[cfg(feature = "testing")]
pub(crate) fn hold_build(phase: c_int) -> Result<(), SiftError> {
    BuildProgress { phase: phase.into() }.run().map(drop)
}

safe_request!(IndexInfo<'a>, bm25_pg_index_info, relation: &'a HostRel, info: &'a mut Bm25aIndexInfo);
/// The properties of an open index. A table has only its id and kind.
pub(crate) fn index_info(relation: &HostRel) -> Result<Bm25aIndexInfo, SiftError> {
    let mut info = Bm25aIndexInfo::default();
    IndexInfo { relation, info: &mut info }.run()?;
    Ok(info)
}

safe_request!(IncludedColumns<'a>, bm25_pg_included_columns, keys: i64, count: i64, index: &'a HostRel,
    types: &'a mut [u32; SIFT_ATTR_MAXCOLS], attributes: &'a mut [i16; SIFT_ATTR_MAXCOLS]);
/// The columns that an index stores beside its keys.
#[derive(Debug)]
pub(crate) struct StoredColumns {
    pub count: usize,
    pub types: [u32; SIFT_ATTR_MAXCOLS],
    /// Their numbers in the table.
    pub attributes: [i16; SIFT_ATTR_MAXCOLS],
}
pub(crate) fn stored_columns(index: &HostRel) -> Result<StoredColumns, SiftError> {
    let (mut types, mut attributes) = ([0; SIFT_ATTR_MAXCOLS], [0; SIFT_ATTR_MAXCOLS]);
    let request = IncludedColumns { keys: 0, count: 0, index, types: &mut types, attributes: &mut attributes };
    let count = request.run()?.count as usize;
    Ok(StoredColumns { count, types, attributes })
}

safe_request!(ReadAttributes<'a>, bm25_pg_read_attributes, rows: i64, columns: i64, heap: &'a HostRel,
    offsets: Items<'a, u16>, attributes: Items<'a, i16>, types: Items<'a, u32>, intlike: Items<'a, bool>,
    values: ItemsMut<'a, i64>, status: ItemsMut<'a, AttributeState>, slot: Option<&'a HostSlot>, block: u64,
    use_table: bool);
/// Reads `columns` of the rows at `offsets` of a page: all rows of a column, then the next. Only `integers` are read.
/// A table that is not a heap needs a `slot` of its kind.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_attributes(
    heap: &HostRel,
    slot: Option<&HostSlot>,
    columns: &StoredColumns,
    integers: &[bool; SIFT_ATTR_MAXCOLS],
    block: u32,
    offsets: &[u16],
    values: &mut [i64],
    states: &mut [AttributeState],
) -> Result<(), SiftError> {
    let cells = offsets.len() * columns.count;
    if columns.count > SIFT_ATTR_MAXCOLS || values.len() != cells || states.len() != cells {
        return Err(SiftError::invariant("sift: no room for the stored columns of a page"));
    }
    let request = ReadAttributes {
        rows: offsets.len() as i64,
        columns: columns.count as i64,
        heap,
        offsets: Items::of(offsets),
        attributes: Items::of(&columns.attributes),
        types: Items::of(&columns.types),
        intlike: Items::of(integers),
        values: ItemsMut::of(values),
        status: ItemsMut::of(states),
        slot,
        block: block.into(),
        use_table: slot.is_some(),
    };
    request.run().map(drop)
}

safe_request!(CheckHeap<'a>, bm25_pg_check_heap, heap: &'a HostRel);
/// Fails when the rows of `heap` cannot be indexed.
pub(crate) fn check_heap(heap: &HostRel) -> Result<(), SiftError> {
    CheckHeap { heap }.run().map(drop)
}

safe_request!(BuildNotice<'a>, bm25_pg_build_notice, message: &'a c_char);
pub(crate) fn notice(message: &str) -> Result<(), SiftError> {
    BuildNotice { message: first(&c_string(message)?) }.run().map(drop)
}

safe_request!(PublishDirectory<'a>, bm25_pg_publish_directory, count: i64, index: &'a HostRel,
    segments: Option<&'a SiftSegEntry>);
/// Publishes the segments of a new index.
pub(crate) fn publish_directory(index: &HostRel, segments: &[SiftSegEntry]) -> Result<(), SiftError> {
    PublishDirectory { count: segments.len() as i64, index, segments: segments.first() }.run().map(drop)
}

safe_request!(PartitionSize, bm25_pg_partition_size, size: u64);
/// The bytes that one worker of a build shares.
pub(crate) fn partition_size() -> Result<usize, SiftError> {
    PartitionSize { size: 0 }.run().map(|request| request.size as usize)
}

safe_request!(LockConflicts, bm25_pg_lock_conflicts, wait: bool, conflict: bool, relation: u64);
/// Tells if another transaction with an id has a lock on `table` that lets it write. With `wait`, waits for its end.
pub(crate) fn other_writers(table: u32, wait: bool) -> Result<bool, SiftError> {
    LockConflicts { wait, conflict: false, relation: table.into() }.run().map(|request| request.conflict)
}

safe_request!(RegConfig<'a>, bm25_pg_reg_config, valid: bool, name: &'a c_char, oid: u64);
/// The text search configuration of `name`.
pub(crate) fn text_config(name: &CStr) -> Result<Option<u32>, SiftError> {
    let request = RegConfig { valid: false, name: first(name), oid: 0 }.run()?;
    Ok(request.valid.then_some(request.oid as u32))
}

safe_request!(ConfigMap, bm25_pg_config_map, token: i64, count: i64, config: u64, lookup_token: bool);
/// The number of token types of a text search configuration.
pub(crate) fn token_types(config: u32) -> Result<c_int, SiftError> {
    let request = ConfigMap { token: 0, count: 0, config: config.into(), lookup_token: false };
    request.run().map(|request| request.token as c_int)
}
/// The number of dictionaries that a text search configuration has for `token`.
pub(crate) fn token_dictionaries(config: u32, token: c_int) -> Result<c_int, SiftError> {
    let request = ConfigMap { token: token.into(), count: 0, config: config.into(), lookup_token: true };
    request.run().map(|request| request.count as c_int)
}

/// The error of a key that is in a unique index already. `key` names its columns and values.
pub(crate) fn unique_error(heap: &HostRel, index: &HostRel, key: Option<&str>, building: bool) -> SiftError {
    let key = match key.map(c_string).transpose() {
        Ok(key) => key,
        Err(error) => return error,
    };
    let res = crate::bm25_try! {
        let idx = index.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        let h = heap.as_ptr().cast::<sift_pg_sys::pg::RelationData>();
        let idx_name = (*(*idx).rd_rel).relname.data.as_ptr();
        if sift_pg_sys::pg::errstart(sift_pg_sys::pg::ERROR, core::ptr::null()) {
            sift_pg_sys::pg::errcode(sift_pg_base::sys::pg_layout().errcode_unique_violation);
            if building {
                sift_pg_sys::pg::errmsg_internal(c"could not create unique index \"%s\"".as_ptr(), idx_name);
            } else {
                sift_pg_sys::pg::errmsg_internal(
                    c"duplicate key value violates unique constraint \"%s\"".as_ptr(),
                    idx_name,
                );
            }
            if let Some(detail) = key.as_deref() {
                if building {
                    sift_pg_sys::pg::errdetail(c"Key %s is duplicated.".as_ptr(), detail.as_ptr());
                } else {
                    sift_pg_sys::pg::errdetail(c"Key %s already exists.".as_ptr(), detail.as_ptr());
                }
            }
            sift_pg_sys::pg::errtableconstraint(h, idx_name);
            sift_pg_sys::pg::errfinish(core::ptr::null(), 0, core::ptr::null());
        }
    };
    match res {
        Err(error) => error,
        Ok(()) => SiftError::invariant("a duplicate key raised no error"),
    }
}

safe_request!(ListIndexes<'a>, bm25_pg_list_indexes, capacity: i64, count: i64, relation: &'a HostRel,
    indexes: &'a mut [u32; MAX_LISTED_INDEXES]);
/// The first indexes of a table.
pub(crate) fn indexes_of(relation: &HostRel) -> Result<Vec<u32>, SiftError> {
    let mut indexes = [0; MAX_LISTED_INDEXES];
    let request = ListIndexes { capacity: MAX_LISTED_INDEXES as i64, count: 0, relation, indexes: &mut indexes };
    let count = request.run()?.count as usize;
    Ok(indexes[..count].to_vec())
}

crate::pg_safe_fns! {
/// The first byte of `text`, which C reads up to its end.
fn first(text: &CStr) -> &c_char { &*text.as_ptr() }
}
fn c_string(text: &str) -> Result<CString, SiftError> {
    CString::new(text).map_err(|_| SiftError::invariant("a message has a zero byte"))
}
