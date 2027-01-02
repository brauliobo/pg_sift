//! SQL functions that test [`guard`](super::guard()) and [`pg_entry`](super::pg_entry) in a backend.

use core::{
    ffi::c_void,
    hint::black_box,
    panic::AssertUnwindSafe,
    ptr,
    sync::atomic::{AtomicI64, Ordering},
};
use sift_abi::{HostMemCtx, HostRel, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_host::{HostReport, SiftError};
use sift_pg_sys::pg::{
    self, ErrorContextCallback, FileSet, InterruptHoldoffCount, MyDatabaseTableSpace, MyProcPid, Node,
    OidFunctionCall4Coll, QueryCancelHoldoffCount, errcontext_msg,
};
use std::time::Instant;

use super::{
    ColumnIndex, FileSetRef, IndexRel, IndexScan, LockMode, McxtOps, McxtRef, OnRelation, OpenRel, Pg, PgError,
    PgMemCtx, PgOwned, PgVec, RegisteredSnap, RelFields, RelKind, SharedSpill, SiftTable, SnapFields, SpillFile,
    SqlCall, SqlState, StartedScan, TableRel, TextIndex,
    borrow::PgRef,
    budget::backend_budget,
    build::{OwnedTupleSlot, PgListBuf, PgSetBuf, SlotKind},
    entry::{CallScope, FromPg, IntoPg},
    executor::Slot,
    externs,
    frame::pg_result_out,
    guard, guard_with, pg_entry, server,
};
use crate::kept;

unsafe extern "C-unwind" {
    static TopMemoryContext: *mut HostMemCtx;
    static TopTransactionResourceOwner: *mut u8;
    static mut CurrentResourceOwner: *mut u8;
    static mut CurrentMemoryContext: *mut HostMemCtx;
}

/// The arguments of `sift._test_guard`: a function to call, its argument, and one that raises.
#[derive(Clone, Copy)]
struct Calls {
    function: u32,
    arg: i32,
    raiser: u32,
}

impl Calls {
    fn invoke(self, function: u32) -> i64 {
        let raiser = self.raiser as usize;
        // SAFETY: the function manager runs the function that SQL passed, on the backend thread.
        unsafe { OidFunctionCall4Coll(function, 0, self.arg as usize, 0, 0, raiser) as i64 }
    }

    fn nested(self) -> Result<i64, PgError> {
        guard(|| self.invoke(self.function))
    }

    fn raise(self) -> Result<i64, PgError> {
        guard(|| self.invoke(self.raiser))
    }

    fn raise_in(self, _: Pg<'_>) -> i64 {
        self.invoke(self.raiser)
    }

    fn raise_with_notes(self) -> Result<i64, PgError> {
        self.raise().map_err(|error| error.detail("another detail").context("a line below"))
    }
}

fn failed<T>(result: Result<T, PgError>) -> bool {
    result.is_err()
}

static DROPS: AtomicI64 = AtomicI64::new(0);

struct Counted;

impl Drop for Counted {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
}

struct CallsPostgres;

impl Drop for CallsPostgres {
    fn drop(&mut self) {
        DROPS.fetch_add(if failed(guard(|| ())) { 100 } else { 1 }, Ordering::Relaxed);
    }
}

fn current() -> McxtRef<'static> {
    // SAFETY: the tests run on the backend thread and use the context only within one call.
    unsafe { McxtRef::from_raw(ptr::null_mut()) }
}

/// The guard fails, and so does the entry that ignored it.
fn fails_after_a_kept_panic() -> Result<i64, PgError> {
    kept::keep(SiftError::invalid("in a callback"));
    if failed(guard(|| ())) { Ok(1) } else { Err(SiftError::invalid("the guard did not fail").into()) }
}

fn through_sift_error(calls: Calls) -> Result<i64, SiftError> {
    Ok(calls.raise()?)
}

fn error_in_switched_context(calls: Calls) -> Result<bool, PgError> {
    let outer = current();
    let mut owner = PgMemCtx::small(outer, c"sift selftest")?;
    let failed = {
        let cx = owner.mcxt();
        let mut values = PgVec::new_in(cx);
        for value in 0..1000_i32 {
            values.push(value)?;
        }
        let failed = cx.switch(|| calls.raise()).is_err() && failed(guard(|| cx.switch(|| calls.invoke(calls.raiser))));
        failed && values.iter().copied().eq(0..1000)
    };
    owner.reset()?;
    Ok(failed && current().as_ptr() == outer.as_ptr())
}

fn owned_state() -> Result<bool, PgError> {
    let start = DROPS.load(Ordering::Relaxed);
    let dropped = || DROPS.load(Ordering::Relaxed) - start;
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    let opaque = owner.mcxt().own(Counted)?.as_opaque();
    // SAFETY: the state is alive, and nothing else borrows it.
    let types_checked = unsafe {
        PgOwned::<u64>::from_opaque(opaque).is_err() && PgOwned::<Counted>::from_opaque(opaque)?.get().is_some()
    };
    let alive = dropped() == 0;
    drop(owner);
    let with_context = dropped() == 1;
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    drop(owner.mcxt().own(Counted)?.take());
    let taken = dropped() == 2;
    drop(owner);
    let once = dropped() == 2;
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    owner.mcxt().own(CallsPostgres)?;
    drop(owner);
    Ok(types_checked && alive && with_context && taken && once && dropped() == 102)
}

/// The state of an index scan is dropped once: by the end of the scan, with its memory context, and after an error
/// of the start.
fn scan_state(index: u32) -> Result<bool, PgError> {
    let start = DROPS.load(Ordering::Relaxed);
    let dropped = || DROPS.load(Ordering::Relaxed) - start;
    let index = &*OpenRel::<IndexRel>::open(index, LockMode::ACCESS_SHARE)?;
    let started = |context: &PgMemCtx<'_>| {
        let scan = context.mcxt().switch(|| StartedScan::new(index, 1, Counted))?;
        // SAFETY: the context of the scan outlives its use.
        unsafe { IndexScan::from_pg(scan.into_pg(), &CallScope) }
    };
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    let mut scan = started(&owner)?;
    let types_checked = scan.state::<u64>().is_err() && scan.state::<Counted>().is_ok() && dropped() == 0;
    scan.end::<Counted>()?;
    let ended = dropped() == 1 && scan.state::<Counted>().is_err() && scan.end::<Counted>().is_err();
    drop(owner);
    let once = dropped() == 1;
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    started(&owner)?;
    drop(owner);
    let with_context = dropped() == 2;
    let too_many_keys = StartedScan::new(index, i32::MAX, Counted).is_err();
    let after_error = dropped() == 3;
    Ok(types_checked && ended && once && with_context && too_many_keys && after_error)
}

/// `fail` raises or panics after the body changed everything that a guard restores.
fn restores_backend_state(fail: impl Fn() -> i64) -> bool {
    // SAFETY: the backend thread owns these globals, and they return to their old values.
    unsafe {
        let state = || (CurrentMemoryContext, CurrentResourceOwner, InterruptHoldoffCount, QueryCancelHoldoffCount);
        InterruptHoldoffCount += 2;
        QueryCancelHoldoffCount += 3;
        let before = state();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            guard(|| {
                CurrentMemoryContext = TopMemoryContext;
                CurrentResourceOwner = TopTransactionResourceOwner;
                InterruptHoldoffCount += 5;
                QueryCancelHoldoffCount += 5;
                fail()
            })
        }));
        let same = before == state();
        InterruptHoldoffCount -= 2;
        QueryCancelHoldoffCount -= 3;
        same && !matches!(result, Ok(Ok(_)))
    }
}

/// Errors and panics in turn: each leaves the guards around it usable.
fn mixed_failures(calls: Calls) -> Result<i64, PgError> {
    let panic_in_guard = || std::panic::catch_unwind(|| guard(|| panics(7))).is_err();
    let mut worked = 0;
    for _ in 0..calls.arg {
        let error = calls.raise().is_err();
        let panic = panic_in_guard();
        let error_after_panic = calls.raise().is_err();
        let mut inner_panic = false;
        let outer = guard(|| {
            inner_panic = panic_in_guard();
            calls.invoke(calls.raiser)
        });
        worked += i64::from(error && panic && error_after_panic && inner_panic && outer.is_err());
    }
    guard(|| worked)
}

/// An error made in Rust after another one was handled as a [`SiftError`].
fn raise_after_a_handled_error(calls: Calls) -> Result<i64, PgError> {
    drop(calls.raise().map_err(SiftError::from));
    Err(PgError::new(SqlState::new(b"22012"), "made in Rust").context("a line below"))
}

/// PostgreSQL raises an error, code that returns [`SiftError`] handles it, and the call fails with `next`.
fn fails_after_a_handled_error(next: impl FnOnce() -> Result<i64, SiftError>) -> Result<i64, SiftError> {
    // SAFETY: the closure holds no value.
    drop(unsafe { super::pg_try_call(divide_by_zero) });
    next()
}

/// An error that waits in the buffer of a C caller while another one is raised and handled.
fn raise_from_a_buffer(calls: Calls) -> Result<i64, SiftError> {
    let mut buf = sift_abi::SiftErrBuf::default();
    let first = calls.raise().map_err(SiftError::from);
    // SAFETY: the buffer is local.
    let status = unsafe { crate::guard::result_to_status(&raw mut buf, first.map(drop)) };
    fails_after_a_handled_error(|| Err(crate::guard::err_from_buf(status, &buf)))
}

unsafe extern "C-unwind" fn note_the_way(_: *mut c_void) {
    // SAFETY: PostgreSQL calls this while it makes a report, and the text has no place for a value.
    unsafe { errcontext_msg(c"on the way".as_ptr()) };
}

/// Runs `f` below an error context of PostgreSQL, and completes its error there.
fn on_the_way(f: impl FnOnce() -> Result<i64, PgError>) -> Result<i64, PgError> {
    // SAFETY: the context is on the stack of PostgreSQL only while `f` runs, which does not raise.
    unsafe {
        let previous = externs::error_context_stack;
        let mut context =
            ErrorContextCallback { previous: previous.cast(), callback: Some(note_the_way), arg: ptr::null_mut() };
        externs::error_context_stack = (&raw mut context).cast();
        let result = f().map_err(PgError::in_current_context);
        externs::error_context_stack = previous;
        result
    }
}

fn report(result: Result<i64, PgError>) -> HostReport {
    result.err().and_then(|error| error.report().cloned()).unwrap_or_default()
}

/// A digit for each way of an error, 1 where no field of its report is lost: caught, through an error of Rust, through
/// a buffer, raised by an entry again, below a context, and made in Rust below a context.
fn fields_kept(calls: Calls) -> i64 {
    let caught = report(calls.raise());
    let HostReport { filename, funcname, domain, context_domain, message, detail, detail_log, hint, .. } = &caught;
    let HostReport { context, message_id, schema_name, table_name, column_name, datatype_name, .. } = &caught;
    let texts = [filename, funcname, domain, context_domain, message, detail, detail_log, hint, context, message_id]
        .into_iter()
        .chain([schema_name, table_name, column_name, datatype_name, &caught.constraint_name, &caught.internalquery]);
    let numbers = (caught.cursorpos, caught.internalpos, caught.lineno > 0, caught.sqlerrcode != 0);
    let context_of = |report: &HostReport| report.context.as_ref().map(|text| text.to_string_lossy().into_owned());
    let below = report(on_the_way(|| calls.raise()));
    let made = report(on_the_way(|| Err(SiftError::limit("too many", "Use fewer.").with_detail("a detail").into())));
    let kept = [
        texts.into_iter().all(Option::is_some) && numbers == (8, 4, true, true),
        report(through_sift_error(calls).map_err(PgError::from)) == caught,
        report(raise_from_a_buffer(calls).map_err(PgError::from)) == caught,
        report(calls.nested()) == caught,
        context_of(&below) == context_of(&caught).map(|text| text + "\non the way")
            && HostReport { context: context.clone(), ..below } == caught,
        context_of(&made).as_deref() == Some("on the way") && made.detail.is_some() && made.hint.is_some(),
    ];
    kept.iter().fold(0, |digits, &kept| digits * 10 + i64::from(kept))
}

/// The error of a status, read back from a buffer that has no report.
fn from_text_fields(status: u32) -> SiftError {
    let mut buf = sift_abi::SiftErrBuf::default();
    buf.set(sift_abi::SiftStatus::from_u32(status), "a message", "a detail", "a hint");
    crate::guard::err_from_buf(sift_abi::SiftStatus::from_u32(status), &buf)
}

/// The error of an entry that refuses its arguments, through a status.
fn refused_entry() -> Result<i64, SiftError> {
    // SAFETY: the entry refuses the count, and the closure holds only plain values.
    unsafe { super::pg_try_call(|| slice_entry(0, -1, ptr::null_mut(), ptr::null_mut(), 0)) }
}

struct RaisesDirectly;

impl Drop for RaisesDirectly {
    fn drop(&mut self) {
        divide_by_zero();
    }
}

/// A destructor that breaks the rules: guards fail until the transaction ends.
fn guard_fails_after_a_raising_destructor() -> Result<bool, PgError> {
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    owner.mcxt().own(RaisesDirectly)?;
    drop(owner);
    Ok(failed(guard(|| ())))
}

/// An error that is kept while another one is caught and dropped.
fn raise_after_another(calls: Calls) -> Result<i64, PgError> {
    let kept = calls.raise();
    // SAFETY: the entry refuses the count, and the closure holds only plain values.
    let other = guard(|| unsafe { slice_entry(0, -1, ptr::null_mut(), ptr::null_mut(), 0) });
    drop(other);
    kept
}

fn token(calls: Calls) -> Result<bool, PgError> {
    let mut rounds = 0;
    // SAFETY: the bodies hold only plain values.
    let (looped, nested) = unsafe {
        let looped = guard_with(|pg| {
            loop {
                rounds += 1;
                if rounds == 3 {
                    calls.raise_in(pg);
                }
            }
        });
        let nested = guard_with(|pg| failed(guard(|| calls.raise_in(pg))))?;
        (looped, nested)
    };
    Ok(failed::<()>(looped) && rounds == 3 && nested)
}

struct Handle<'a>(McxtRef<'a>);

impl<'a> FromPg<'a> for Handle<'a> {
    type Raw = *mut HostMemCtx;

    unsafe fn from_pg(raw: *mut HostMemCtx, call: &'a CallScope) -> Result<Self, PgError> {
        // SAFETY: the caller upholds the same contract.
        unsafe { McxtRef::from_pg(raw, call) }.map(Self)
    }
}

impl IntoPg for Handle<'_> {
    type Raw = *mut HostMemCtx;

    fn into_pg(self) -> *mut HostMemCtx {
        self.0.as_ptr()
    }
}

#[pg_entry]
fn handle_entry(handle: Handle<'_>) -> Result<Handle<'_>, PgError> {
    Ok(handle)
}

#[pg_entry(slice(count, values), slice(more, more_count))]
fn slice_entry(mut sum: i64, values: &mut [i64], more: Option<&[i64]>) -> Result<i64, PgError> {
    for value in values {
        *value += 1;
        sum += *value;
    }
    Ok(more.map_or(-sum, |more| sum + more.iter().sum::<i64>()))
}

/// Rust callers get the error, and C callers of `count_down_entry` have it raised.
#[pg_entry(entry = count_down_entry, abi = "C")]
fn count_down(step: &i64, left: Option<&mut i64>) -> Result<i64, SiftError> {
    let left = left.ok_or_else(|| SiftError::invalid("nothing to count"))?;
    *left -= step;
    Ok(*left)
}

#[pg_entry(entry = next_entry)]
unsafe fn next(value: *const i64) -> Result<*const i64, SiftError> {
    // SAFETY: the caller passes a value that is not the last one of its array.
    Ok(unsafe { value.add(1) })
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Pair {
    first: i32,
    second: i64,
}
crate::pg_plain!(Pair);

/// C and Rust call it by the same name.
#[pg_entry(entry = swap_entry)]
#[unsafe(no_mangle)]
fn sift_test_swap(pair: Pair, visit: Option<unsafe extern "C" fn(i64) -> i64>) -> Result<Pair, SiftError> {
    let visit = visit.ok_or_else(|| SiftError::invalid("no function to call"))?;
    // SAFETY: the callers pass a function that takes any value.
    Ok(Pair { first: unsafe { visit(pair.second) } as i32, second: pair.first.into() })
}

extern "C" fn double(value: i64) -> i64 {
    value * 2
}

#[pg_entry(relation = rel)]
fn damage_of(rel: *const HostRel) -> Result<(), SiftError> {
    Err(SiftError::corrupt_index(if rel.is_null() { "no relation" } else { "bad page" }))
}

fn entry_by_symbol() -> Result<bool, PgError> {
    mod c {
        unsafe extern "C-unwind" {
            pub(super) fn sift_test_swap(
                pair: super::Pair,
                visit: Option<unsafe extern "C" fn(i64) -> i64>,
            ) -> super::Pair;
        }
    }
    let (pair, swapped) = (Pair { first: 1, second: 2 }, Pair { first: 4, second: 1 });
    // SAFETY: the declarations match the entries, `double` takes any value, and `damage_of` accepts null.
    let (in_c, refused, unnamed) = unsafe {
        (
            guard(|| c::sift_test_swap(pair, Some(double)))?,
            failed(guard(|| c::sift_test_swap(pair, None))),
            failed(guard(|| damage_of(ptr::null()))),
        )
    };
    Ok(unnamed && in_c == swapped && sift_test_swap(pair, Some(double))? == swapped && refused)
}

fn entry_for_both_languages() -> Result<bool, PgError> {
    let (steps, mut left) = ([3, 4], 10);
    let in_rust = count_down(&steps[0], Some(&mut left))? == 7 && count_down(&3, None).is_err();
    let (step, at, none) = (steps.as_ptr(), &raw mut left, ptr::null_mut::<i64>());
    let in_c: unsafe extern "C" fn(*const i64, *mut i64) -> i64 = count_down_entry;
    // SAFETY: the pointers are null or name live values, and `steps` has two values.
    let (in_c, refused, second) = unsafe {
        let refused = [(step, none), (none.cast_const(), at)];
        (
            guard(|| in_c(next_entry(step), at))?,
            refused.map(|(step, left)| failed(guard(|| in_c(step, left)))),
            next(step)?,
        )
    };
    Ok(in_rust && in_c == 3 && refused == [true, true] && second == &raw const steps[1])
}

fn entry_arguments() -> Result<bool, PgError> {
    let (mut values, mut more, none) = ([1, 2, 3], [10, 20], ptr::null_mut());
    let (first, second) = (values.as_mut_ptr(), more.as_mut_ptr());
    // SAFETY: the arrays hold as many values as the counts say, and a refused array is not read.
    let (results, refused, handle) = unsafe {
        (
            guard(|| {
                [
                    slice_entry(100, 3, first, second, 2),
                    slice_entry(100, 0, none, none, 5),
                    slice_entry(0, 3, first, none, 0),
                ]
            })?,
            [(1, none), (-1, first)].map(|(count, at)| failed(guard(|| slice_entry(0, count, at, none, 0)))),
            guard(|| handle_entry(current().as_ptr()))?,
        )
    };
    let calls_worked = results == [139, -100, -12] && refused == [true, true] && values == [3, 4, 5];
    Ok(calls_worked && entry_for_both_languages()? && entry_by_symbol()? && handle == current().as_ptr())
}

/// A system table and its first index through the owners of a relation and a snapshot.
fn open_relations() -> Result<bool, PgError> {
    const PG_CLASS_OID_INDEX: u32 = 2662;
    let table = OpenRel::<TableRel>::open(PG_CLASS, LockMode::ACCESS_SHARE)?;
    let index = OpenRel::<IndexRel>::open(PG_CLASS_OID_INDEX, LockMode::ACCESS_SHARE)?;
    let fields = table.oid() == PG_CLASS
        && (table.kind(), index.kind()) == (b'r', b'i')
        && table.name() == "pg_class"
        && (table.indexed_table(), index.indexed_table()) == (None, Some(PG_CLASS))
        && table.locator() != index.locator()
        && table.blocks()? > 0;
    let refused = OpenRel::<TableRel>::open(PG_CLASS_OID_INDEX, LockMode::ACCESS_SHARE).is_err()
        && index.narrow::<ColumnIndex>().is_err()
        && table.narrow::<IndexRel>().is_err()
        && table.narrow::<SiftTable>().is_err()
        && OpenRel::<HostRel>::existing(1, LockMode::ACCESS_SHARE)?.is_none()
        && OpenRel::<HostRel>::open(1, LockMode::ACCESS_SHARE).is_err();
    let snapshot = RegisteredSnap::latest()?;
    let frozen = [snapshot.is_running(2)?, snapshot.register()?.is_running(2)?];
    Ok(fields && refused && frozen == [false, false])
}

/// Lists, sets and slots that Rust makes: what they hold, what a failed change leaves, and that they lie in their context.
fn built_values(calls: Calls) -> Result<bool, PgError> {
    let owner = PgMemCtx::small(current(), c"sift selftest")?;
    let cx = owner.mcxt();
    let mut ints = PgListBuf::<i32>::new_in(cx);
    let nil = ints.list().is_empty() && PgListBuf::<u32>::list_in(cx, &[])?.is_empty();
    ints.push(-1)?;
    ints.extend(&[7; 40])?;
    let ints = ints.into_list();
    let oids = PgListBuf::<u32>::list_in(cx, &[PG_CLASS, u32::MAX])?;
    let numbers = ints.len() == 41 && ints.get(0) == Some(-1) && ints.iter().sum::<i32>() == 279;
    let numbers = numbers && oids.iter().eq([PG_CLASS, u32::MAX]);
    let (node, slots) = unsafe {
        // SAFETY: the new node lives in the context; the open table keeps its descriptor.
        let node = PgRef::<Node>::from_raw(cx.switch(|| guard(|| pg::makeBoolConst(true, false)))?);
        let table = OpenRel::<TableRel>::open(PG_CLASS, LockMode::ACCESS_SHARE)?;
        let slot = OwnedTupleSlot::for_table(cx, &table)?;
        let columns = &*(*table.as_ptr().cast::<pg::RelationData>()).rd_att.cast::<PgTupleDesc>();
        let kept = OwnedTupleSlot::new_in(cx, columns, SlotKind::Virtual)?;
        let failed = calls.raise().is_err();
        let slots =
            failed && slot.is_empty() && slot.column_count() > 30 && slot.same_columns(&kept) && !slot.same_kind(&kept);
        (node, slots)
    };
    let nodes = PgListBuf::<PgRef<'_, Node>>::list_in(cx, &[node, None])?;
    let typed = nodes.get(0).map(PgRef::expr_type).transpose()? == Some(pg::BOOLOID);
    let typed =
        typed && (nodes.len(), nodes.get(1)) == (2, None) && nodes.node().is_some_and(|l| l.expr_type().is_err());
    let mut set = PgSetBuf::new_in(cx);
    for member in [3, 200, 64] {
        set.insert(member)?;
    }
    set.remove(64)?;
    let refused = set.insert(u32::MAX).is_err();
    let members = refused && set.set().contains(200) && set.into_set().iter().eq([3, 200]);
    Ok(nil && numbers && typed && members && slots)
}

/// The kinds that accept the relation: 1 index, 2 table, 4 `sift`, 8 `sift_col`, 16 `sift_table`.
fn kinds(oid: u32) -> Result<i64, PgError> {
    fn is<R: RelKind>(rel: &HostRel, bit: i64) -> i64 {
        rel.narrow::<R>().map_or(0, |_| bit)
    }
    let rel = &*OpenRel::<HostRel>::open(oid, LockMode::ACCESS_SHARE)?;
    let ours = is::<TextIndex>(rel, 4) | is::<ColumnIndex>(rel, 8) | is::<SiftTable>(rel, 16);
    Ok(is::<IndexRel>(rel, 1) | is::<TableRel>(rel, 2) | ours)
}

fn allocated() -> i64 {
    // SAFETY: the top context lives as long as the backend.
    unsafe { externs::MemoryContextMemAllocated(TopMemoryContext, true) as i64 }
}

fn leaked(calls: Calls) -> i64 {
    let warm_up = (0..10).filter(|_| calls.raise_with_notes().is_err()).count();
    let before = allocated();
    let caught = (0..calls.arg).filter(|_| calls.raise_with_notes().is_err()).count();
    black_box((warm_up, caught));
    allocated() - before
}

#[allow(unconditional_panic, clippy::out_of_bounds_indexing)]
fn panics(index: usize) -> i64 {
    [1, 2][black_box(index)]
}

const PG_CLASS: u32 = 1259;

/// Opens the relation of `arg` and that of a caller further out, and fails with damage of the first.
fn damaged(case: i32, calls: Calls) -> Result<i64, PgError> {
    // SAFETY: the test passes the oid of a relation, which stays open until the error of this function ends the statement.
    let open = |oid| -> Result<&HostRel, PgError> { guard(|| unsafe { &*server::relation_open(oid, 1) }) };
    let (rel, outer) = (open(calls.arg as u32)?, open(PG_CLASS)?);
    let error = match case {
        33 => SiftError::corrupt_index("bad page"),
        34 => SiftError::corrupt_data("bad value"),
        35 => SiftError::limit("too many", "Use fewer."),
        42 => SiftError::corrupt_index("bad page").with_detail("byte 7"),
        43 => SiftError::corrupt_index("sift index \"x\" is corrupted").with_detail("byte 7 of a bad page"),
        44 => {
            let named = Err(SiftError::corrupt_index("bad page")).on_relation(rel);
            return named.map_err(|error| PgError::from(error).detail("byte 7, found later"));
        }
        36 => calls.raise().err().map_or_else(|| SiftError::invalid("not raised"), SiftError::from),
        _ => return Err(PgError::from(SiftError::corrupt_data("bad value"))).on_relation(rel),
    };
    Ok(Err(error).on_relation(None::<&HostRel>).on_relation(rel).on_relation(outer)?)
}

/// A budget in the current context, and a charge of `arg` MB on it whose destructor never runs.
fn budget_with_forgotten_charge(calls: Calls) -> Result<i64, SiftError> {
    let budget = backend_budget(1 << 30, 1 << 20)?;
    core::mem::forget(budget.charge((calls.arg as usize) << 20)?);
    let used = budget.used() as i64 >> 20;
    current().own(budget)?;
    Ok(used)
}

#[pg_entry(sql)]
pub fn sift_test_guard(call: SqlCall<'_>) -> Result<Option<i64>, PgError> {
    let case = call.arg::<i32>(0).unwrap_or_default();
    let calls = Calls {
        function: call.arg(1).unwrap_or_default(),
        arg: call.arg(2).unwrap_or_default(),
        raiser: call.arg(3).unwrap_or_default(),
    };
    let _counted = (case < 90).then(|| Counted);
    let value = match case {
        0 => DROPS.load(Ordering::Relaxed),
        1 => calls.raise()?,
        2 => i64::from(guard(|| calls.raise())?.is_err()),
        3 => through_sift_error(calls)?,
        4 => guard(|| panics(7))?,
        5 => i64::from(error_in_switched_context(calls)?),
        6 => i64::from(owned_state()?),
        7 => calls.nested()?,
        8 => calls.nested().err().map_or(0, |error| i64::from(error.sqlstate().0)),
        9 => {
            current().own(Counted)?;
            calls.raise()?
        }
        10 => leaked(calls),
        11 => return Err(PgError::new(SqlState::new(b"22012"), "made in Rust")),
        12 => return Ok(None),
        13 => return Err(SiftError::limit("too many", "Use fewer.").into()),
        14 => {
            let after_error = restores_backend_state(|| calls.invoke(calls.raiser));
            i64::from(after_error && restores_backend_state(|| panics(7)))
        }
        15 => panics(8),
        16 => i64::from(token(calls)?),
        17 => i64::from(entry_arguments()?),
        18 => calls.raise_with_notes()?,
        19 => Err(SiftError::from(calls.raise_with_notes().err().ok_or_else(|| SiftError::invalid("not raised"))?))?,
        22 => mixed_failures(calls)?,
        23 => raise_after_another(calls)?,
        24 => std::thread::scope(|scope| scope.spawn(|| i64::from(failed(guard(|| ())))).join()).unwrap_or(-1),
        25 => fails_after_a_kept_panic()?,
        26 => {
            kept::keep(SiftError::invalid("in a callback"));
            calls.raise()?
        }
        28 => raise_after_a_handled_error(calls)?,
        30 => fails_after_a_handled_error(|| Err(SiftError::limit("too many", "Use fewer.")))?,
        31 => fails_after_a_handled_error(refused_entry)?,
        32 => raise_from_a_buffer(calls)?,
        33..=37 | 42..=44 => damaged(case, calls)?,
        38 => return Err(from_text_fields(calls.arg as u32).into()),
        29 => i64::from(guard_fails_after_a_raising_destructor()?),
        39 => budget_with_forgotten_charge(calls)?,
        40 => {
            budget_with_forgotten_charge(calls)?;
            calls.raise()?
        }
        41 => i64::from(open_relations()?),
        45 => fields_kept(calls),
        46 => i64::from(built_values(calls)?),
        47 => {
            clean_up_in_a_report()?;
            0
        }
        48 => kinds(calls.arg as u32)?,
        20 => Err(PgError::new(SqlState::new(b"22012"), "made in Rust").detail("a detail").hint("a hint"))?,
        21 => Err(PgError::from(SiftError::limit("too many", "Use fewer.")).context("while counting"))?,
        27 => i64::from(scan_state(calls.arg as u32)?),
        _ => return Err(SiftError::invalid("unknown case").into()),
    };
    Ok(Some(value))
}

#[pg_entry]
fn row_entry(value: i64) -> Result<i64, PgError> {
    Ok(value ^ 1)
}

/// `1 / 0` through the function manager of PostgreSQL.
fn divide_by_zero() -> i64 {
    // SAFETY: 154 is int4div, called with its argument types on the backend thread.
    unsafe { OidFunctionCall4Coll(154, 0, 1, 0, 0, 0) as i64 }
}

type Direct = fn(i64) -> i64;

/// One call: 0 direct, 1 entry, 2 entry of code that returns [`SiftError`], 3 guard, 4 guard that returns [`SiftError`],
/// 5 guard that catches an error, 6 guard with an error buffer, 7 host call with a leased buffer, 8 callback.
fn one_call(kind: i32, value: i64) -> Result<i64, SiftError> {
    let direct: Direct = black_box(|value| value ^ 1);
    let entry: unsafe extern "C-unwind" fn(i64) -> i64 = black_box(row_entry);
    let mut err = SiftErrBuf::zero();
    // SAFETY: the entry takes a plain value, and no closure fails or holds a value that needs Drop.
    Ok(unsafe {
        match kind {
            0 => direct(value),
            1 => entry(value),
            2 => pg_result_out(ptr::null_mut(), value, |out| {
                *out = direct(*out);
                Ok(())
            }),
            3 => guard(|| direct(value))?,
            4 => super::pg_try_call(|| direct(value))?,
            5 => i64::from(failed(guard(divide_by_zero))),
            6 => super::pg_try_eb_or(&raw mut err, 0, || direct(value)).1,
            7 => crate::guard::host_out(value, |out, _| {
                *out = direct(*out);
                SiftStatus::Ok
            })?,
            _ => {
                let mut out = value;
                crate::guard::run_ffi(&raw mut err, || {
                    out = direct(out);
                    Ok(())
                });
                out
            }
        }
    })
}

/// Nanoseconds for one call of `kind`.
#[pg_entry(sql)]
pub fn sift_test_guard_cost(call: SqlCall<'_>) -> Result<f64, SiftError> {
    let kind = call.arg::<i32>(0).unwrap_or_default();
    let rounds = call.arg::<i32>(1).unwrap_or(1).max(1);
    let start = Instant::now();
    (0..rounds).try_fold(0, |value, _| one_call(kind, black_box(value)))?;
    Ok(start.elapsed().as_nanos() as f64 / f64::from(rounds))
}

/// Instructions that a guard of `kind` adds to a direct call, or NULL where the test cannot step through them.
#[pg_entry(sql)]
pub fn sift_test_guard_instructions(call: SqlCall<'_>) -> Result<Option<i64>, SiftError> {
    let kind = call.arg::<i32>(0).unwrap_or_default();
    Ok(super::step::instructions(|| one_call(kind, 1))
        .zip(super::step::instructions(|| one_call(0, 1)))
        .map(|(a, b)| a - b))
}

/// The file set that `make_shared_files` made, as another process finds it by its number.
fn shared_files(key: i64) -> FileSet {
    // SAFETY: reads a global of the backend.
    let tablespace = unsafe { MyDatabaseTableSpace };
    FileSet { creator_pid: key as i32, number: (key >> 32) as u32, ntablespaces: 1, tablespaces: [tablespace; 8] }
}

fn make_shared_files() -> Result<i64, SiftError> {
    let mut set = shared_files(0);
    // SAFETY: the set is a value of this function.
    pg_guard!(FileSetInit(&raw mut set))?;
    Ok(i64::from(set.number) << 32 | i64::from(set.creator_pid))
}

/// Works on a file `part` of a file set: 0 makes the set, 1 writes 3000 numbers, 2 returns their sum in another
/// process, 3 writes to the finished file, 4 removes the files of the set, 5 writes one number,
/// 6 deletes the file.
#[pg_entry(sql)]
pub fn sift_test_shared_spill(call: SqlCall<'_>) -> Result<i64, SiftError> {
    let key = call.arg::<i64>(1).unwrap_or_default();
    let mut files = shared_files(key);
    let step = call.arg::<i32>(0).unwrap_or_default();
    // SAFETY: `files` lives as long as this function; `MyProcPid` is a backend global.
    let (set, my_pid) = unsafe { (FileSetRef::from_raw(ptr::NonNull::from(&mut files)), MyProcPid) };
    match step {
        0 => return make_shared_files(),
        1 | 5 => {
            let file = SharedSpill::create_in(set, c"part")?;
            (0..if step == 1 { 3000 } else { 1 }).try_for_each(|number: i64| file.write(&number.to_ne_bytes()))?;
            file.finish()?;
        }
        2 => {
            if my_pid == files.creator_pid {
                return Err(SiftError::invalid("not in another process"));
            }
            let file = SpillFile::open_in(set, c"part")?;
            let (mut sum, mut number) = (0, [0; 8]);
            while file.read_unless_end(&mut number)? {
                sum += i64::from_ne_bytes(number);
            }
            return Ok(sum);
        }
        3 => match SpillFile::open_in(set, c"part")?.write(&[0]) {
            Ok(()) => {}
            Err(err) if matches!(err.kind(), sift_host::SiftErrorKind::Invariant { .. }) => {
                return Err(SiftError::invalid(err.to_string()));
            }
            Err(err) => return Err(err),
        },
        6 => set.delete(c"part")?,
        // SAFETY: the set is valid, and no process has a file of it open.
        4 => pg_guard!(FileSetDeleteAll(&raw mut files))?,
        _ => return Err(SiftError::invalid("unknown case")),
    }
    Ok(key)
}

/// Nested `ereport(NOTICE)` that creates and deletes a context with a reset callback inside the inner report.
fn clean_up_in_a_report() -> Result<(), SiftError> {
    // SAFETY: backend thread; mirrors `ereport(NOTICE, (errdetail(...), errmsg(..., report_and_clean_up())))`.
    guard(|| unsafe {
        if pg::errstart(pg::NOTICE as i32, ptr::null()) {
            pg::errdetail(c"%s".as_ptr(), c"The outer detail.".as_ptr());
            if pg::errstart(pg::NOTICE as i32, ptr::null()) {
                pg::errdetail(c"%s".as_ptr(), c"The inner detail.".as_ptr());
                let cx = super::mcxt::mcxt_create_small_here(c"sift cleanup in a report")?;
                let _ = super::McxtRef::from_raw(cx).own(())?;
                super::mcxt::host_mcxt_delete(cx)?;
                pg::errmsg_internal(c"inner message %s".as_ptr(), c"after a cleanup".as_ptr());
                pg::errfinish(c"selftest.rs".as_ptr(), line!() as i32, c"clean_up_in_a_report".as_ptr());
            }
            pg::errmsg_internal(c"outer message %s".as_ptr(), c"after the inner one".as_ptr());
            pg::errfinish(c"selftest.rs".as_ptr(), line!() as i32, c"clean_up_in_a_report".as_ptr());
        }
        Ok::<(), SiftError>(())
    })??;
    Ok(())
}
