#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;
#[path = "../../sift-ffi/tests/common/try_call.rs"]
mod try_call;

#[link(name = "lz4")]
#[link(name = "zstd")]
unsafe extern "C" {}

use core::cell::{Cell, RefCell};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope_maint::cube::abi::{Section, SectionRead, SiftScopeMetaC, record_bytes};
use sift_pg_f2_scope_maint::cube::ent_month_read::em_header;
use sift_pg_f2_scope_maint::cube::object::query::sift_rs_f2a_scope_key_days_cubes_stored;

const PREFIX: u64 = 8;

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(
    _cx: *mut u8,
    _tracker: *mut u8,
    _bytes: usize,
    _align: usize,
    _zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut u8 {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_realloc(_ptr: *mut u8, _tracker: *mut u8, _bytes: usize, _err: *mut SiftErrBuf) -> *mut u8 {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_ptr: *mut u8) {}

#[unsafe(no_mangle)]
extern "C" fn sift_host_codec_context() -> *mut HostMemCtx {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_pg_cube_read_f2a_phase_visit(_phase: u32) {}

struct Stored<'a>(Vec<u8>, &'a Cell<u32>);

impl SectionRead for Stored<'_> {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.1.set(self.1.get() + 1);
        dst.copy_from_slice(&self.0[off as usize..][..dst.len()]);
        Ok(())
    }
}

fn entity_months(npart_ids: u32) -> Vec<u8> {
    let mut object = vec![0u8; PREFIX as usize + 64];
    let magic = sift_f2_cube::abi_consts::SIFT_ENT_MONTH_MAGIC;
    let words = [magic, 0, 0, npart_ids, 0, 0, 0, 0, 0, 0];
    object.extend_from_slice(record_bytes(&words));
    object
}

fn opened(set: impl FnOnce(&SiftScopeMetaC)) -> SiftScopeMetaC {
    let meta: SiftScopeMetaC = FromZeros::new_zeroed();
    set(&meta);
    meta
}

fn part_ids(section: Section<'_>) -> u32 {
    let meta = opened(|meta| unsafe { meta.entity_month.set(section) });
    let read = [(); 3].map(|()| em_header(&meta).unwrap().unwrap().npart_ids);
    assert_eq!(read, [read[0]; 3]);
    read[0]
}

fn has_valid_dayblocks(section: Section<'_>) -> bool {
    let meta = opened(|meta| unsafe { meta.dayblocks.set(section) });
    let mut ok = false;
    let (days, has) = (core::ptr::null_mut(), core::ptr::null_mut());
    unsafe { sift_rs_f2a_scope_key_days_cubes_stored(&meta, 0, 1, 2, days, has, &mut ok) }.unwrap();
    ok
}

fn read_after_prefix<T>(reader: &RefCell<Stored<'_>>, object: Vec<u8>, read: impl Fn(Section<'_>) -> T) -> T {
    let len = object.len() as u64;
    reader.borrow_mut().0 = object;
    read(Section::stream(reader, len).range(PREFIX, len - PREFIX).unwrap())
}

#[test]
fn a_new_reader_at_an_old_address_reads_its_own_entity_months() {
    let reads = Cell::new(0);
    let reader = RefCell::new(Stored(Vec::new(), &reads));
    let read = [1, 2].map(|n| read_after_prefix(&reader, entity_months(n), part_ids));
    assert_eq!((read, reads.get()), ([1, 2], 2));
}

#[test]
fn a_new_reader_at_an_old_address_reads_its_own_day_blocks() {
    let reads = Cell::new(0);
    let reader = RefCell::new(Stored(Vec::new(), &reads));
    let read = [0, u8::MAX].map(|byte| read_after_prefix(&reader, vec![byte; 24], has_valid_dayblocks));
    assert_eq!(read, [true, false]);
}

#[test]
fn a_buffer_filled_again_is_read_again() {
    let mut buffer = [0u8; 16];
    let valid = has_valid_dayblocks(Section::from(&buffer[..]));
    buffer.fill(u8::MAX);
    assert_eq!([valid, has_valid_dayblocks(Section::from(&buffer[..]))], [true, false]);
}
