#![cfg(all(feature = "host-pg", feature = "testing"))]

use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::c_void;
use core::{mem, ptr};

use sift_abi::SiftStatus;
use sift_pg_base::pg::wal::{RedoRead, WalRecord};
use sift_pg_sys::pg::{DecodedBkpBlock, DecodedXLogRecord, XLogReaderState};

const LSN: u64 = 0x0000_0007_0123_4567;
const NEEDS_REDO: u32 = 0;
const DONE: u32 = 1;

thread_local! {
    static FAIL: Cell<bool> = const { Cell::new(false) };
    /// What the read of a block gives: the action and the buffer. Each test has a buffer of its own.
    static FOUND: Cell<(u32, i32)> = const { Cell::new((NEEDS_REDO, 0)) };
    static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn event(what: impl Into<String>) {
    EVENTS.with_borrow_mut(|events| events.push(what.into()));
}

fn events() -> String {
    EVENTS.take().join(" ")
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn sift_guard(
    body: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
    _: *mut c_void,
) -> bool {
    if FAIL.replace(false) {
        return false;
    }
    // SAFETY: the guard passes a body with its own live argument.
    unsafe { body(arg) };
    true
}

#[unsafe(no_mangle)]
extern "C-unwind" fn sift_caught_to_status(_: *const c_void, _: *mut c_void) -> SiftStatus {
    SiftStatus::ErrLimit
}

#[unsafe(no_mangle)]
extern "C-unwind" fn sift_host_pg_mcxt_delete(_: *mut c_void, _: *mut c_void) -> SiftStatus {
    SiftStatus::Ok
}

#[repr(transparent)]
struct Shared<T>(T);
// SAFETY: every test uses one page of the pool, which no other test uses.
unsafe impl<T> Sync for Shared<T> {}

static POOL: Shared<UnsafeCell<[[u8; 8192]; 4]>> = Shared(UnsafeCell::new([[7; 8192]; 4]));
#[unsafe(no_mangle)]
static BufferBlocks: Shared<*mut c_void> = Shared(POOL.0.get().cast());
#[unsafe(no_mangle)]
static LocalBufferBlockPointers: Shared<*const c_void> = Shared(ptr::null());

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn XLogReadBufferForRedoExtended(
    _: *mut c_void,
    block: u8,
    mode: u32,
    _: bool,
    to: *mut i32,
) -> u32 {
    let (action, buffer) = FOUND.get();
    event(format!("read{block}/{mode}"));
    // SAFETY: the caller passes a place for the buffer.
    unsafe { *to = buffer };
    action
}

#[unsafe(no_mangle)]
extern "C-unwind" fn LockBuffer(_: i32, mode: i32) {
    event(["unlock", "share", "exclusive"][mode as usize]);
}

#[unsafe(no_mangle)]
extern "C-unwind" fn ReleaseBuffer(_: i32) {
    event("unpin");
}

#[unsafe(no_mangle)]
extern "C-unwind" fn MarkBufferDirty(_: i32) {
    event("dirty");
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn PageInit(page: *mut u8, size: usize, special: usize) {
    event(format!("init{special}"));
    // SAFETY: the caller passes a whole page.
    unsafe { page.write_bytes(0, size) };
}

/// A record with block 0 with data, block 1 unused, and block 2 without data, which the record makes.
fn with_record(check: impl FnOnce(WalRecord<'_>)) {
    #[repr(C)]
    struct Record {
        head: DecodedXLogRecord,
        blocks: [DecodedBkpBlock; 3],
    }
    let (mut main, mut data) = (*b"main", *b"block");
    // SAFETY: zero is a value of every field.
    let (mut record, mut reader) = unsafe { (mem::zeroed::<Record>(), mem::zeroed::<XLogReaderState>()) };
    record.head.header.xl_info = 0x23;
    (record.head.main_data, record.head.main_data_len) = (main.as_mut_ptr().cast(), 4);
    record.head.max_block_id = 2;
    (record.blocks[0].in_use, record.blocks[0].blkno) = (true, 11);
    (record.blocks[0].has_data, record.blocks[0].data) = (true, data.as_mut_ptr().cast());
    record.blocks[0].data_len = 5;
    (record.blocks[2].in_use, record.blocks[2].flags) = (true, 0x40);
    reader.record = (&raw mut record).cast();
    reader.EndRecPtr = LSN;
    // SAFETY: the reader and its record live until `check` returns.
    check(unsafe { WalRecord::new(&raw mut reader) });
}

#[test]
fn a_record_gives_its_data_and_its_blocks() {
    with_record(|record| {
        assert_eq!((record.op(), record.data()), (0x20, &b"main"[..]));
        assert_eq!([0, 1, 2, 3].map(|id| record.has_block(id)), [true, false, true, false]);
        assert_eq!([0, 1, 2, 3].map(|id| record.makes_block(id)), [false, false, true, false]);
        assert_eq!([0, 1, 2, 3].map(|id| record.block_data(id)), [Some(&b"block"[..]), None, None, None]);
        assert_eq!([0, 1, 2, 3].map(|id| record.block_number(id)), [Some(11), None, Some(0), None]);
    });
}

#[test]
fn a_changed_page_takes_the_position_of_the_record() {
    FOUND.set((NEEDS_REDO, 1));
    with_record(|record| {
        let mut block = record.redo(2, RedoRead::New).unwrap();
        let mut page = block.page().unwrap();
        assert_eq!(page[100], 7);
        page.init(16);
        page[100] = 9;
        page.finish();
        event("next");
    });
    assert_eq!(events(), "read2/1 init16 dirty next unlock unpin");
    // SAFETY: only this test uses the first page, and it is done with it.
    let page = unsafe { &(*POOL.0.get())[0] };
    assert_eq!((&page[..4], &page[4..8], page[100]), (&7u32.to_ne_bytes()[..], &0x0123_4567u32.to_ne_bytes()[..], 9));
}

#[test]
fn a_page_without_a_finished_change_is_not_dirty() {
    FOUND.set((NEEDS_REDO, 2));
    with_record(|record| assert!(record.redo(0, RedoRead::Content).unwrap().page().is_some()));
    assert_eq!(events(), "read0/0 unlock unpin");
}

#[test]
fn a_page_that_needs_no_change_stays_locked_with_its_block() {
    FOUND.set((DONE, 3));
    with_record(|record| {
        let mut block = record.redo(0, RedoRead::Content).unwrap();
        assert!(block.page().is_none());
        event("held");
    });
    assert_eq!(events(), "read0/0 held unlock unpin");
    FOUND.set((3, 0));
    with_record(|record| assert!(record.redo(0, RedoRead::ContentOrZeros).unwrap().page().is_none()));
    assert_eq!(events(), "read0/3");
    FAIL.set(true);
    with_record(|record| assert!(record.redo(0, RedoRead::Content).is_err()));
    assert_eq!(events(), "");
}
