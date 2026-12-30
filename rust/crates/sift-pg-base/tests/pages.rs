#![cfg(all(feature = "host-pg", feature = "testing"))]

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr;

use sift_abi::SiftStatus;
use sift_host::RelHandle;
use sift_page::{BlockNo, Fork, PageAt, PageBytes, PageEdit, PageEditor, PageId, PageSource, PinnedPage};
use sift_pg_base::pg::pages::{PgPages, Runs};
use sift_pg_sys::pg::{BufferUsage, ReadStreamBlockNumberCB};

thread_local! {
    static FAIL: Cell<bool> = const { Cell::new(false) };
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
// SAFETY: the tests never write through these pointers.
unsafe impl<T> Sync for Shared<T> {}

static POOL: [PageBytes; 4] = [[1; 8192], [2; 8192], [3; 8192], [4; 8192]];
static LOCAL: PageBytes = [9; 8192];
static LOCALS: Shared<[*const PageBytes; 1]> = Shared([&raw const LOCAL]);
#[unsafe(no_mangle)]
static BufferBlocks: Shared<*const PageBytes> = Shared((&raw const POOL).cast());
#[unsafe(no_mangle)]
static LocalBufferBlockPointers: Shared<*const *const PageBytes> = Shared((&raw const LOCALS).cast());
#[unsafe(no_mangle)]
static NBuffers: i32 = 128;
#[unsafe(no_mangle)]
static sift_maint_ring: Shared<*mut c_void> = Shared(ptr::null_mut());
#[unsafe(no_mangle)]
static mut pgBufferUsage: core::mem::MaybeUninit<BufferUsage> = core::mem::MaybeUninit::zeroed();

#[unsafe(no_mangle)]
extern "C-unwind" fn sift_progress_requests(_: u64) {}

#[unsafe(no_mangle)]
extern "C-unwind" fn sift_progress_page() {}

#[unsafe(no_mangle)]
extern "C-unwind" fn sift_f2_pace_pages(_: u64) {
    event("pace");
}

/// Block 0 is in a local buffer, every other one in the shared buffer of its number.
#[unsafe(no_mangle)]
extern "C-unwind" fn ReadBufferExtended(_: *mut c_void, _: i32, block: u32, mode: i32, _: *mut c_void) -> i32 {
    let buffer = if block == 0 { -1 } else { block as i32 };
    event(format!("{}{buffer}", if mode == 0 { "pin" } else { "new" }));
    buffer
}

#[unsafe(no_mangle)]
extern "C-unwind" fn BufferGetBlockNumber(buffer: i32) -> u32 {
    buffer as u32
}

#[unsafe(no_mangle)]
extern "C-unwind" fn LockBuffer(buffer: i32, mode: i32) {
    event(format!("{}{buffer}", ["unlock", "share", "exclusive"][mode as usize]));
}

#[unsafe(no_mangle)]
extern "C-unwind" fn ReleaseBuffer(buffer: i32) {
    event(format!("unpin{buffer}"));
}

#[unsafe(no_mangle)]
extern "C-unwind" fn PrefetchBuffer(_: *mut c_void, _: i32, block: u32) -> u64 {
    event(format!("prefetch{block}"));
    0
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GetAccessStrategy(_: i32) -> *mut c_void {
    event("ring");
    ptr::dangling_mut()
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GetAccessStrategyWithSize(kind: i32, _: i32) -> *mut c_void {
    GetAccessStrategy(kind)
}

#[unsafe(no_mangle)]
extern "C-unwind" fn FreeAccessStrategy(_: *mut c_void) {
    event("free");
}

struct Stream(ReadStreamBlockNumberCB, *mut c_void);

#[unsafe(no_mangle)]
extern "C-unwind" fn read_stream_begin_relation(
    _: i32,
    _: *mut c_void,
    _: *mut c_void,
    _: i32,
    next: ReadStreamBlockNumberCB,
    arg: *mut c_void,
    _: usize,
) -> *mut c_void {
    event("begin");
    Box::into_raw(Box::new(Stream(next, arg))).cast()
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn read_stream_next_buffer(stream: *mut c_void, _: *mut c_void) -> i32 {
    // SAFETY: the reader passes the stream that begin returned.
    let block = unsafe {
        let stream = &*stream.cast::<Stream>();
        stream.0.unwrap()(ptr::null_mut(), stream.1, ptr::null_mut())
    };
    if block == u32::MAX { 0 } else { block as i32 }
}

#[unsafe(no_mangle)]
unsafe extern "C-unwind" fn read_stream_end(stream: *mut c_void) {
    event("end");
    // SAFETY: the stream comes from begin and ends once.
    drop(unsafe { Box::from_raw(stream.cast::<Stream>()) });
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GenericXLogStart(_: *mut c_void) -> *mut c_void {
    event("start");
    ptr::dangling_mut()
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GenericXLogRegisterBuffer(_: *mut c_void, buffer: i32, flags: i32) -> *mut PageBytes {
    event(format!("register{buffer}/{flags}"));
    Box::leak(Box::new([buffer as u8; 8192]))
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GenericXLogFinish(_: *mut c_void) -> u64 {
    event("finish");
    77
}

#[unsafe(no_mangle)]
extern "C-unwind" fn GenericXLogAbort(_: *mut c_void) {
    event("abort");
}

fn pages() -> PgPages<'static> {
    // SAFETY: the stubs never read the relation.
    unsafe { PgPages::new(RelHandle::from_raw(ptr::dangling_mut()), |_, _, _, found| found) }
}

fn blocks(list: &[u32]) -> impl Iterator<Item = BlockNo> {
    list.iter().map(|&block| BlockNo::new(block))
}

#[test]
fn a_page_is_unlocked_before_its_pin_goes() {
    {
        let shared = pages().pin(PageAt::main(2)).unwrap();
        let local = pages().pin(PageAt::main(0)).unwrap();
        assert_eq!((shared.read().unwrap()[0], local.read().unwrap()[8191]), (2, 9));
    }
    assert_eq!(events(), "pin2 pin-1 share2 share-1 unlock-1 unlock2 unpin-1 unpin2");
}

#[test]
fn a_failed_call_leaves_nothing_to_release() {
    let pin = pages().pin(PageAt::main(1)).unwrap();
    FAIL.set(true);
    assert!(pin.read().is_err());
    FAIL.set(true);
    assert!(pages().pin(PageAt::main(2)).is_err());
    assert!(pages().pin(PageAt::main(u32::MAX)).is_err());
    drop(pin);
    assert_eq!(events(), "pin1 unpin1");
}

#[test]
fn unwinding_unlocks_and_unpins() {
    let result = std::panic::catch_unwind(|| {
        let pin = pages().pin(PageAt::main(1)).unwrap();
        let _page = pin.read().unwrap();
        panic!("stop");
    });
    assert!(result.is_err());
    assert_eq!(events(), "pin1 share1 unlock1 unpin1");
}

#[test]
fn a_prefetch_pins_nothing() {
    pages().prefetch(Fork::Main, &[1, 2].map(BlockNo::new)).unwrap();
    assert_eq!(events(), "prefetch1 prefetch2");
}

#[test]
fn a_run_holds_one_page_at_a_time() {
    let mut seen = Vec::new();
    pages()
        .visit(Fork::Main, &mut blocks(&[3, 1]), &mut |block, page| {
            seen.push((block.as_u32(), page[7]));
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, [(3, 3), (1, 1)]);
    assert_eq!(events(), "begin share3 unlock3 unpin3 share1 unlock1 unpin1 end");
}

#[test]
fn a_run_that_fails_ends_its_stream() {
    let stop = &mut |_: BlockNo, _: &PageBytes| Err(sift_host::SiftError::invalid("stop"));
    let found = pages().with_runs(Runs::Maintenance).visit(Fork::Main, &mut blocks(&[2, 1]), stop);
    assert!(format!("{:?}", found.unwrap_err()).contains("stop"));
    assert_eq!(events(), "ring begin pace share2 unlock2 unpin2 end free");
}

#[test]
fn the_owner_of_the_pages_names_the_error() {
    let refuse = |_: &PgPages<'_>, at: PageAt, id: Option<PageId>, _| {
        sift_host::SiftError::invalid(format!("block {} is not {:?}", at.block.as_u32(), id.map(|id| id.kind)))
    };
    // SAFETY: the stubs never read the relation.
    let pages = unsafe { PgPages::new(RelHandle::from_raw(ptr::dangling_mut()), refuse) };
    let found = pages.copy_page(PageAt::main(1), PageId::new(4, 1), &mut [0; _]).unwrap_err();
    assert!(format!("{found:?}").contains("block 1 is not Some(4)"));
    let found = pages.pin(PageAt::main(u32::MAX)).unwrap_err();
    assert!(format!("{found:?}").contains("block 4294967295 is not None"));
    assert_eq!(events(), "pin1 share1 unlock1 unpin1");
}

#[test]
fn an_edit_unlocks_its_pages_after_the_record() {
    let mut edit = pages().edit().unwrap();
    let changed = edit.change(PageAt::main(2)).unwrap();
    let new = edit.replace(PageAt::main(3)).unwrap();
    assert_eq!((edit.page(changed)[5], edit.page(new)[5]), (2, 0));
    edit.page_mut(new)[5] = 8;
    assert_eq!(edit.page(new)[5], 8);
    assert_eq!(edit.commit().unwrap(), 77);
    assert_eq!(events(), "start pin2 exclusive2 register2/0 new3 register3/1 finish unlock2 unpin2 unlock3 unpin3");
}

#[test]
fn a_dropped_edit_writes_no_record() {
    let mut edit = pages().edit().unwrap();
    edit.change(PageAt::main(1)).unwrap();
    FAIL.set(true);
    assert!(edit.commit().is_err());
    let mut edit = pages().edit().unwrap();
    edit.change(PageAt::main(1)).unwrap();
    drop(edit);
    assert_eq!(
        events(),
        "start pin1 exclusive1 register1/0 unlock1 unpin1 start pin1 exclusive1 register1/0 abort unlock1 unpin1"
    );
}
