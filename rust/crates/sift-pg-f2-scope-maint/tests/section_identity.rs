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

static TEST_CONTEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[unsafe(export_name = "CurrentMemoryContext")]
static CURRENT_CONTEXT: core::sync::atomic::AtomicPtr<HostMemCtx> =
    core::sync::atomic::AtomicPtr::new(TEST_CONTEXT.as_ptr().cast());

thread_local! {
    static BUFFERS: RefCell<Vec<Box<[u64]>>> = const { RefCell::new(Vec::new()) };
    static FREES: Cell<usize> = const { Cell::new(0) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(
    _cx: *mut u8,
    _tracker: *mut u8,
    bytes: usize,
    _align: usize,
    _zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut u8 {
    if ALLOCATIONS.get() == 0 {
        return core::ptr::null_mut();
    }
    ALLOCATIONS.set(ALLOCATIONS.get() - 1);
    let mut buf = vec![0u64; bytes.div_ceil(8)].into_boxed_slice();
    let p = buf.as_mut_ptr().cast();
    BUFFERS.with_borrow_mut(|buffers| buffers.push(buf));
    p
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_realloc(_ptr: *mut u8, _tracker: *mut u8, _bytes: usize, _err: *mut SiftErrBuf) -> *mut u8 {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_ptr: *mut u8) {
    FREES.set(FREES.get() + 1);
}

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

#[test]
fn day_index_can_be_absent_but_not_damaged() {
    use sift_f2_cube::l1_dayindex::{L1DayIndexEntry, encode_l1_dayindex};
    use sift_pg_f2_scope_maint::cube::native_v3_read::open_l1_dayindex;
    let mut meta = opened(|_| {});
    meta.hdr.nl1_nodes = 1;
    assert!(open_l1_dayindex(&meta).unwrap().is_none());
    let bytes = encode_l1_dayindex(&[L1DayIndexEntry::empty()], 0);
    for bad in [&bytes[..1], &bytes[..bytes.len() - 1], &[0u8; 32][..]] {
        unsafe { meta.l1_dayindex.set(Section::from(bad)) };
        assert!(open_l1_dayindex(&meta).is_err());
    }
    unsafe { meta.l1_dayindex.set(Section::from(bytes.as_slice())) };
    assert!(open_l1_dayindex(&meta).unwrap().is_some());
    meta.hdr.nl1_nodes = 2;
    assert!(open_l1_dayindex(&meta).is_err());
}

#[test]
fn damaged_list_sections_are_not_missing() {
    use sift_pg_f2_scope_maint::cube::abi::{SIFT_SMETA_LIST_CUBE, SIFT_SMETA_MEMBER_LIST_CUBE};
    use sift_pg_f2_scope_maint::scope::store::list::cube::open_list_cube;
    let mut meta = opened(|_| {});
    for member in [false, true] {
        assert!(open_list_cube(&meta, member).unwrap().is_none());
    }
    meta.hdr.flags = SIFT_SMETA_LIST_CUBE | SIFT_SMETA_MEMBER_LIST_CUBE;
    let bad = Section::from(&[0u8; 8][..]);
    unsafe {
        meta.list_cube.set(bad);
        meta.member_list_cube.set(bad);
    }
    for member in [false, true] {
        assert!(open_list_cube(&meta, member).is_err());
    }
}

#[test]
fn day_index_propagates_reader_errors() {
    struct FailedRead;
    impl SectionRead for FailedRead {
        fn read_at(&mut self, _: u64, _: &mut [u8]) -> Result<(), SiftError> {
            Err(SiftError::corrupt_data("day index read failed"))
        }
    }
    let reader = RefCell::new(FailedRead);
    let meta = opened(|meta| unsafe { meta.l1_dayindex.set(Section::stream(&reader, 32)) });
    let err = sift_pg_f2_scope_maint::cube::native_v3_read::open_l1_dayindex(&meta).unwrap_err();
    assert!(format!("{err:?}").contains("day index read failed"));
}

#[test]
fn cube_init_returns_oom_when_alloc_fails() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
    use sift_pg_f2_scope_maint::cube::cube::sift_rs_f2a_scube_init;
    let mut acc: SiftScopeCubeAccC = FromZeros::new_zeroed();
    let shape = SiftScopeShapeC { nmeas: 1, ..SiftScopeShapeC::default() };
    let res = unsafe { sift_rs_f2a_scube_init(&mut acc, shape) };
    assert_eq!(res.unwrap_err().status(), sift_abi::SiftStatus::ErrOom);
}

#[test]
fn failed_distinct_growth_preserves_ids_and_capacity() {
    use sift_pg_f2_scope_maint::cube::abi::SiftScopeCubeAccC;
    let mut acc = SiftScopeCubeAccC::default();
    let ids = [3, 1, 3, 2];
    for allowed in [0, 1] {
        ALLOCATIONS.set(allowed);
        let error = unsafe { acc.append_dset(0, Some(&ids)) }.unwrap_err();
        assert_eq!(error.status(), sift_abi::SiftStatus::ErrOom);
    }
    ALLOCATIONS.set(1);
    unsafe { acc.append_dset(0, Some(&ids)) }.unwrap();
    let set = unsafe { &mut *acc.dset[0] };
    let bytes = set.bytes();
    assert_eq!(set.normalized(), &[1, 2, 3]);
    let error = unsafe { acc.append_dset(0, Some(&[7; 14])) }.unwrap_err();
    assert_eq!(error.status(), sift_abi::SiftStatus::ErrOom);
    let set = unsafe { &mut *acc.dset[0] };
    assert_eq!(set.bytes(), bytes);
    assert_eq!(set.normalized(), &[1, 2, 3]);
    unsafe { core::ptr::drop_in_place(acc.dset[0]) };
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn dimension_growth_failure_preserves_the_previous_group() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeDimC, SiftScopeShapeC};
    use sift_pg_f2_scope_maint::cube::dim::{sift_sdim_group_for, sift_sdim_release};
    let shape = SiftScopeShapeC::default();
    let mut dim = SiftScopeDimC { nk: 1, ..Default::default() };
    ALLOCATIONS.set(1);
    unsafe {
        assert_eq!(sift_sdim_group_for(&shape, &mut dim, &[12]).unwrap(), Some(0));
        let groups = dim.groups;
        let error = sift_sdim_group_for(&shape, &mut dim, &[10]).unwrap_err();
        assert_eq!(error.status(), sift_abi::SiftStatus::ErrOom);
        assert_eq!((dim.ngroups, dim.cap, dim.groups), (1, 1, groups));
        assert_eq!(sift_sdim_group_for(&shape, &mut dim, &[12]).unwrap(), Some(0));
        sift_sdim_release(&mut dim);
    }
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn dimension_index_failure_keeps_existing_keys_searchable() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeDimC, SiftScopeShapeC};
    use sift_pg_f2_scope_maint::cube::dim::{sift_sdim_group_for, sift_sdim_sort};
    let shape = SiftScopeShapeC::default();
    let mut groups = [[0_i64; 2]; 65];
    let mut dim = SiftScopeDimC { nk: 1, cap: 65, groups: groups.as_mut_ptr().cast(), ..Default::default() };
    let mut insert = |key| unsafe { sift_sdim_group_for(&shape, &mut dim, &[key]) };
    for i in 0..32 {
        assert_eq!(insert(64 - i).unwrap(), Some(0));
    }
    assert_eq!(insert(32).unwrap_err().status(), sift_abi::SiftStatus::ErrOom);
    ALLOCATIONS.set(1);
    for i in 32..64 {
        assert_eq!(insert(64 - i).unwrap(), Some(i as u32));
    }
    assert_eq!(insert(0).unwrap_err().status(), sift_abi::SiftStatus::ErrOom);
    for key in 1..=64 {
        assert_eq!(insert(key).unwrap(), Some(key as u32 - 1));
    }
    ALLOCATIONS.set(1);
    assert_eq!(insert(0).unwrap(), Some(64));
    unsafe { sift_sdim_sort(&shape, &dim) };
    assert_eq!(groups.map(|group| group[0]), core::array::from_fn(|i| i as i64));
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn sparse_day_blocks_skip_outside_days_and_merge_repeated_slots() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeCubeAccC, SiftScopeDayBlockEntryC};
    use sift_pg_f2_scope_maint::cube::cube::scope_month_of;
    use sift_pg_f2_scope_maint::cube::dayblock::{SIFT_DAYBLOCK_SPARSE, sift_scope_day_of, sift_scope_month_start};

    let month_id = scope_month_of(0);
    let start = sift_scope_day_of(sift_scope_month_start(month_id));
    let mut bytes = vec![0u8; 8];
    let entry = SiftScopeDayBlockEntryC {
        month_id,
        day_mask: 0b10101,
        len: 8,
        raw_len: 8,
        flags: SIFT_DAYBLOCK_SPARSE,
        ..Default::default()
    };
    bytes.extend_from_slice(record_bytes(&[entry]));
    bytes.extend_from_slice(record_bytes(&[1u32, 0, 0, 0]));
    let meta = opened(|meta| unsafe { meta.dayblocks.set(Section::from(bytes.as_slice())) });
    let mut days = [(); 3].map(|_| SiftScopeCubeAccC::default());
    let mut filled = [false; 3];
    ALLOCATIONS.set(2);
    for count in 1..=2 {
        let mut ok = false;
        unsafe {
            sift_rs_f2a_scope_key_days_cubes_stored(
                &meta,
                0,
                start + 1,
                start + 3,
                days.as_mut_ptr(),
                filled.as_mut_ptr(),
                &mut ok,
            )
        }
        .unwrap();
        assert!(ok);
        assert_eq!(filled, [false, true, false]);
        assert_eq!(days[1].row_count, count);
    }
    assert_eq!(ALLOCATIONS.get(), 0);
    unsafe { sift_pg_f2_scope_maint::cube::cube::sift_scube_free(&mut days[1]) };
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn day_table_init_does_not_free_stale_pointers_in_reused_storage() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
    use sift_pg_f2_scope_maint::cube::dayblock::{SiftScopeDayTableC, sift_rs_f2a_sday_merge_cube, sift_sday_init};

    let mut table = SiftScopeDayTableC::default();
    let shape = SiftScopeShapeC { nmeas: 1, ..Default::default() };
    let cube = SiftScopeCubeAccC { row_count: 1, ..Default::default() };
    ALLOCATIONS.set(2);
    unsafe { sift_rs_f2a_sday_merge_cube(&mut table, shape, 7, &cube) }.unwrap();
    let mut slot = core::mem::MaybeUninit::new(table);
    BUFFERS.with_borrow_mut(Vec::clear);
    FREES.set(0);
    unsafe { sift_sday_init(slot.as_mut_ptr()) };
    let empty = unsafe { slot.assume_init() };
    assert_eq!((empty.n, empty.cap, empty.bytes), (0, 0, 0));
    drop(empty);
    assert_eq!(FREES.get(), 0);
}

#[test]
fn day_table_merges_rows_across_measure_widths_without_growing_the_day_index() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeCubeAccC, SiftScopeShapeC};
    use sift_pg_f2_scope_maint::cube::dayblock::{SiftScopeDayTableC, sift_rs_f2a_sday_merge_cube};

    let mut table = SiftScopeDayTableC::default();
    let shape = SiftScopeShapeC { nmeas: 1, ..Default::default() };
    let cube = SiftScopeCubeAccC { row_count: 3, ..Default::default() };
    ALLOCATIONS.set(2);
    for rows in [3, 6] {
        unsafe { sift_rs_f2a_sday_merge_cube(&mut table, shape, 7, &cube) }.unwrap();
        assert_eq!((table.n, table.cap, table.entries()[0].row_count), (1, 1, rows));
        assert_eq!(table.leaf_slice(0)[0].nnull, rows);
    }
    assert_eq!(ALLOCATIONS.get(), 0);
    drop(table);
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn ring_counts_and_exclusions_follow_newest_first_wire_order() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeL2RootC, SiftScopeNewestC, SiftTopKHeapC};
    use sift_pg_f2_scope_maint::cube::topk::{sift_ring_count, sift_rings_excl_masks, sift_rs_f2a_rings_write};

    let mut rows = [7, 12].map(|time| SiftScopeNewestC { time, ..Default::default() });
    let rings = [
        SiftTopKHeapC { n: 2, cap: 2, e: rows.as_mut_ptr(), excl_bits: 1, ..Default::default() },
        SiftTopKHeapC { n: 1, cap: 1, e: rows.as_mut_ptr(), excl_bits: 1, ..Default::default() },
    ];
    let masks = unsafe { sift_rings_excl_masks(&rings) };
    assert_eq!(&masks[..2], &[2, 1]);
    assert!(masks[2..].iter().all(|&m| m == 0));
    for (wide, width) in [(false, 12), (true, 16)] {
        let mut root = SiftScopeL2RootC::default();
        let mut bytes = Vec::new();
        unsafe { sift_rs_f2a_rings_write(&rings, 0, wide, &mut bytes, &mut root) }.unwrap();
        assert_eq!([0, 1].map(|r| sift_ring_count(&root, r)), [2, 1]);
        let mut expected = vec![0; 3 * width];
        for (record, time) in expected.chunks_exact_mut(width).zip([12_i64, 5, 7]) {
            record[..8].copy_from_slice(&time.to_le_bytes());
        }
        assert_eq!(bytes, expected);
    }
}

#[test]
fn failed_heap_growth_preserves_the_eviction_candidate() {
    use sift_pg_f2_scope_maint::cube::abi::SiftMaxHeapC;
    let sizes = [10usize, 30, 20, 40];
    let mut heap = SiftMaxHeapC { size: sizes.as_ptr(), ..Default::default() };
    ALLOCATIONS.set(2);
    unsafe {
        heap.grow(2).unwrap();
        heap.set(0);
        heap.set(1);
        assert_eq!(heap.top(), 1);
        let before = (heap.ord, heap.pos, heap.cap);
        let error = heap.grow(4).unwrap_err();
        assert_eq!(error.status(), sift_abi::SiftStatus::ErrOom);
        assert_eq!((heap.ord, heap.pos, heap.cap), before);
        assert_eq!(heap.top(), 1);
        heap.remove(1);
        assert_eq!(heap.top(), 0);
        heap.release();
        assert_eq!(heap.top(), u32::MAX);
    }
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn failed_heap_position_allocation_leaves_no_published_capacity() {
    use sift_pg_f2_scope_maint::cube::abi::SiftMaxHeapC;
    let mut heap = SiftMaxHeapC::default();
    ALLOCATIONS.set(1);
    unsafe {
        let error = heap.grow(2).unwrap_err();
        assert_eq!(error.status(), sift_abi::SiftStatus::ErrOom);
        assert_eq!((heap.cap, heap.top()), (0, u32::MAX));
        heap.release();
    }
    BUFFERS.with_borrow_mut(Vec::clear);
}

#[test]
fn cursor_round_trips_varints_and_rejects_each_truncated_prefix() {
    use sift_pg_f2_scope_maint::cube::wire::{WireCursor, put_var, put_var128};
    for bit in 0..128 {
        for value in [(1u128 << bit) - 1, 1u128 << bit, u128::MAX] {
            let mut bytes = Vec::new();
            put_var128(&mut bytes, value);
            let mut full = WireCursor::new(&bytes);
            assert_eq!(full.get_var128(), value);
            assert!(full.is_empty() && !full.bad);
            for end in 0..bytes.len() {
                let mut prefix = WireCursor::new(&bytes[..end]);
                prefix.get_var128();
                assert!(prefix.bad && prefix.is_empty());
            }
        }
    }
    for value in [0, 1, 127, 128, 16383, 16384, u64::MAX] {
        let mut bytes = Vec::new();
        put_var(&mut bytes, value);
        bytes.push(42);
        let mut cursor = WireCursor::new(&bytes);
        let mut skipped = cursor;
        assert_eq!(cursor.get_var(), value);
        skipped.skip_vars(1);
        assert_eq!(skipped.remaining(), cursor.remaining());
        assert_eq!(cursor.remaining(), &[42]);
        assert!(!cursor.bad && !skipped.bad);
    }
}

#[test]
fn cursor_subframes_and_failed_reads_stay_within_their_input() {
    use sift_pg_f2_scope_maint::cube::wire::WireCursor;
    let mut frame = WireCursor::new(&[0x80, 3, 4]);
    let mut sub = WireCursor::new(frame.take(1).unwrap());
    assert_eq!(sub.get_var(), 0);
    assert!(sub.bad && sub.is_empty());
    assert!(frame.take(3).is_none());
    assert_eq!(frame.remaining(), &[3, 4]);
    let mut dst = [1; 3];
    frame.get_bytes(&mut dst);
    assert_eq!(dst, [0; 3]);
    assert_eq!(frame.get_u8(), 3);
    assert!(frame.bad);
    frame.skip_bytes(2);
    assert!(frame.bad && frame.is_empty());
    let mut overlong = WireCursor::new(&[0x80; 20]);
    overlong.skip_vars128(1);
    assert!(overlong.bad);
    assert_eq!(overlong.avail(), 1);
}

#[test]
fn checkpoint_repeats_skips_rewinds_and_counts_beyond_capacity() {
    use sift_f2_cube::abi_consts::{SIFT_PAIR_CKPT_V2_MAGIC, SIFT_PAIR_CKPT_V2_VER};
    use sift_pg_f2_scope_maint::cube::abi::{SiftPairBlockV2C, SiftPairCkptV2HdrC};
    use sift_pg_f2_scope_maint::scope::store::route_members::CheckpointCursor;

    let header = SiftPairCkptV2HdrC {
        magic: SIFT_PAIR_CKPT_V2_MAGIC,
        version: SIFT_PAIR_CKPT_V2_VER,
        flags: 0,
        nmembers: 4,
        npairs: 7,
        nblocks: 2,
        blocks_off: 48,
        data_off: 96,
    };
    let blocks = [
        SiftPairBlockV2C { first_member: 10, data_off: 0, data_len: 5, nmembers: 3, flags: 1 },
        SiftPairBlockV2C { first_member: 20, data_off: 5, data_len: 5, nmembers: 1, flags: 2 },
    ];
    let bytes = [record_bytes(&[header]), record_bytes(&blocks), &[4, 3, 6, 4, 8, 2, 4, 2, 5, 0]].concat();
    let mut c = CheckpointCursor::open(Section::from(bytes.as_slice())).unwrap();
    for (member, expected) in [
        (10, Some(2)),
        (11, None),
        (12, None),
        (13, Some(3)),
        (13, Some(3)),
        (17, Some(4)),
        (18, None),
        (13, Some(3)),
        (10, Some(2)),
    ] {
        let mut keys = [0];
        let count = c.lookup(member, &mut keys).unwrap();
        assert_eq!(&keys[..count as usize], expected.as_slice());
    }
    for n in 0..=4 {
        let mut keys = [0; 4];
        assert_eq!(c.lookup(20, &mut keys[..n]).unwrap(), 4);
        assert_eq!(keys[..n], [2, 2, 2, 7][..n]);
    }
    let mut keys = [0];
    assert_eq!(c.lookup(13, &mut keys).unwrap(), 1);
    assert_eq!(keys, [3]);
}

#[test]
fn coalescing_reads_evicted_nodes_without_a_final_node() {
    use sift_pg_f2_scope_maint::cube::abi::NodeRecC;
    use sift_pg_f2_scope_maint::cube::build_end::raw_node_val;

    let nodes = [NodeRecC { pm_ord: 7, ..Default::default() }, NodeRecC { pm_ord: 8, ..Default::default() }];
    let bytes = record_bytes(&nodes);
    let section = Section::from(bytes);
    assert_eq!(raw_node_val(section, 2, None, 0).unwrap().pm_ord, 7);
    assert_eq!(raw_node_val(section, 2, None, 1).unwrap().pm_ord, 8);
    assert!(raw_node_val(section, 2, None, 2).is_err());
    assert_eq!(raw_node_val(section, 1, Some(&nodes[1]), 1).unwrap().pm_ord, 8);
}

#[test]
fn spilled_nodes_need_exclusion_state_only_for_exclusion_blocks() {
    use sift_pg_f2_scope_maint::cube::abi::{NodeRecC, SiftScopeDayTableC};
    use sift_pg_f2_scope_maint::cube::evict::read_spill_node_days;

    let mut node = NodeRecC::default();
    let mut days = SiftScopeDayTableC::default();
    let section = Section::from(&[0u8][..]);
    unsafe { read_spill_node_days(section, &node, &mut days, None) }.unwrap();
    node.d.excl_len = 1;
    let err = unsafe { read_spill_node_days(section, &node, &mut days, None) }.unwrap_err();
    assert_eq!(err.status(), sift_abi::SiftStatus::ErrInvariant);
}

#[test]
fn month_lookup_preserves_indexed_entry_positions() {
    use sift_pg_f2_scope_maint::cube::abi::{SiftScopeMonthEntryC, SiftScopeMonthTableC};
    use sift_pg_f2_scope_maint::cube::{cube::sift_smonth_find, dim::sift_idix_note};

    let mut entries = [9, 1, -7].map(|month_id| SiftScopeMonthEntryC { month_id, cube: Default::default() });
    let mut index = [0u32; 8];
    let table = SiftScopeMonthTableC {
        n: 3,
        cap: 3,
        unsorted: true,
        ht: index.as_mut_ptr(),
        ht_cap: 8,
        e: entries.as_mut_ptr(),
        ..Default::default()
    };
    for slot in 0..table.n {
        unsafe { sift_idix_note(&mut index, table.ht_cap, table.e.cast(), size_of::<SiftScopeMonthEntryC>(), slot) };
    }
    for (i, month) in [9, 1, -7].into_iter().enumerate() {
        let hit = unsafe { sift_smonth_find(&table, month) };
        assert!(core::ptr::eq(hit.unwrap(), &entries[i].cube));
    }
    assert!(unsafe { sift_smonth_find(&table, 17) }.is_none());
}
