//! C-ABI FFI integration tests covering:
//! - F1 tombstone DVEC (`sift_dv_*`)
//! - F1 dirchain parts (`sift_rs_f1_dirchain_parts`)
//! - F2 `col_delta` safe atomic `ElemGroup` folding (`sift_col_delta_fold_apply_group`,
//!   including the `fold_group.c:143` NULL-leaf regression case)
//! - F2 `vac_order` (`sift_vac_order_chunks`) and VM bitmap mark (`sift_rs_vm_words_mark`)
//! - F1 table `page_rec` and `vers_rowver`

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::c_void;
use core::ptr;
use sift_pg_base::zero::FromZeros;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};
use std::cell::Cell;

use sift_abi::{HostMemCtx, HostMemTracker, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f1_store::dirchain::ChainRef;
use sift_f1_store::tomb::SiftTombKind;
use sift_f1_store::wire::SiftPageType;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_f1::dml::store_ks::{CSiftDirPart, sift_rs_f1_dirchain_parts};
use sift_pg_f1::dml::table::{CSiftTblVerPage, sift_rs_f1_tbl_page_rec, sift_rs_f1_vers_rowver};
use sift_pg_f1::dml::tomb_dv::{
    CSiftDvDesc, CSiftDvRec, CSiftTomb, SiftDvEncodeArgs, sift_dv_count, sift_dv_decode, sift_dv_encode,
    sift_dv_head_rows, sift_dv_or_bits, sift_dv_rekey_slots, sift_dv_rows, sift_dv_slots_of,
};
use sift_pg_table::{col_delta_fold_group::sift_col_delta_fold_apply_group, types::CSiftRowBuf};
use sift_rs::f2::lock_vm_vac::{CSiftPartDesc, sift_rs_vm_words_mark, sift_vac_order_chunks};

thread_local! {
    static MEMORY_IS_FULL: Cell<bool> = const { Cell::new(false) };
}

/// # Safety
/// Test-only C-ABI allocator stub matching `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    if MEMORY_IS_FULL.get() {
        return ptr::null_mut();
    }
    let a = align.max(16);
    let total = bytes.saturating_add(a);
    let layout = Layout::from_size_align(total, a).unwrap();
    // SAFETY: `total >= a >= 16`.
    let raw = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: header fits inside leading `a >= 16` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub matching `sift_host_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_arg: *mut c_void) {
    if ptr_arg.is_null() {
        return;
    }
    // SAFETY: `ptr_arg` came from `sift_host_alloc` above.
    unsafe {
        let user = ptr_arg.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(raw, layout);
    }
}

#[test]
fn damaged_deletion_record_is_an_error() {
    for (bitmap, count, span) in [(true, 1, 1 << 20), (false, 1 << 20, 1)] {
        let rec = CSiftDvRec {
            generation: 1,
            xid: 1001,
            cid: 0,
            desc: CSiftDvDesc { part: 0, row_lo: 0, count, span },
            bitmap,
            data: [0u8; _],
        };
        let mut rows = [7u32];
        // SAFETY: the record is refused before `rows` is written.
        assert!(unsafe { sift_dv_rows(&rec, rows.as_mut_ptr()) }.is_err());
        assert_eq!(rows, [7]);
    }
}

#[test]
fn deletion_records_that_cannot_be_written_are_an_error() {
    for (memory_is_full, rows) in [(true, [3u32, 7, 15]), (false, [7, 3, 15])] {
        let (mut out, mut nout, mut cap) = (ptr::null_mut(), 0u32, 0u32);
        MEMORY_IS_FULL.set(memory_is_full);
        // SAFETY: `out` is empty and grows through the allocator stub.
        let written = unsafe {
            sift_dv_encode(SiftDvEncodeArgs {
                out: &mut out,
                nout: &mut nout,
                cap: &mut cap,
                cxt: ptr::null_mut(),
                generation: 1,
                part: 0,
                xid: 1001,
                cid: 0,
                rows: &rows,
                n: rows.len() as u32,
            })
        };
        MEMORY_IS_FULL.set(false);
        assert!(written.is_err());
        assert!(out.is_null());
        assert_eq!((nout, cap), (0, 0));
    }
}

#[test]
fn f1_tomb_dvec_roundtrip_and_bounds() {
    let rows = [3u32, 7, 15, 64, 200, 1024];
    // SAFETY: `rows` is a valid slice.
    let expected_slots = sift_dv_count(&rows, rows.len() as u32);
    assert!(expected_slots >= 3);

    let mut out: *mut CSiftTomb = ptr::null_mut();
    let mut nout = 0u32;
    let mut cap = 0u32;
    // SAFETY: `sift_dv_encode` uses `sift_host_alloc` (stubbed by `sift-ffi` test harness / std malloc).
    let added = unsafe {
        sift_dv_encode(SiftDvEncodeArgs {
            out: &mut out,
            nout: &mut nout,
            cap: &mut cap,
            cxt: ptr::null_mut::<HostMemCtx>(),
            generation: 42,
            part: 7,
            xid: 1001,
            cid: 3,
            rows: &rows,
            n: rows.len() as u32,
        })
    }
    .unwrap();
    assert_eq!(added, expected_slots);
    assert_eq!(nout, expected_slots);
    assert!(!out.is_null());

    // SAFETY: `out` has `nout` valid `CSiftTomb` slots.
    let sl = unsafe { sift_dv_slots_of(out, nout) };
    assert_eq!(sl, nout);
    // SAFETY: `out` has at least 2 slots.
    assert_eq!(unsafe { sift_dv_head_rows(out) }, rows.len() as u32);

    // SAFETY: rekey to generation 99, part 11.
    unsafe { sift_dv_rekey_slots(out, nout, 99, 11) };

    let mut rec =
        CSiftDvRec { generation: 0, xid: 0, cid: 0, desc: CSiftDvDesc::default(), bitmap: false, data: [0u8; _] };
    // SAFETY: `out` has `nout` valid slots and `rec` is writable.
    unsafe { sift_dv_decode(out, nout, &mut rec) };
    assert_eq!(rec.generation, 99);
    assert_eq!(rec.desc.part, 11);
    assert_eq!(rec.xid, 1001);
    assert_eq!(rec.cid, 3);
    assert_eq!(rec.desc.count, rows.len() as u32);

    let mut expanded = vec![0u32; rows.len()];
    // SAFETY: `expanded` has capacity `rec.desc.count`.
    unsafe { sift_dv_rows(&rec, expanded.as_mut_ptr()) }.unwrap();
    assert_eq!(expanded, rows);

    let mut bits = vec![0u64; 32];
    // SAFETY: `bits` covers up to row 2047.
    unsafe { sift_dv_or_bits(&rec, bits.as_mut_ptr()) }.unwrap();
    for &r in &rows {
        assert_ne!(bits[(r / 64) as usize] & (1u64 << (r % 64)), 0);
    }

    // Corrupt descriptor bounds must return 0 slots.
    let mut bad = [CSiftTomb::default(); 2];
    bad[0].kind = SiftTombKind::Dvec as u16;
    bad[1].kind = SiftTombKind::DvecBody as u16;
    // SAFETY: `bad` has 2 readable entries.
    assert_eq!(unsafe { sift_dv_slots_of(bad.as_ptr(), 2) }, 0);

    // SAFETY: free host-allocated buffer.
    unsafe { sift_host_free(out.cast::<c_void>()) };
}

#[test]
fn f1_store_dirchain_parts() {
    let leaves = [
        ChainRef { blk: 10, n: 4, at: 0, generation: 1, lineage: 0, lo: [0u8; 40] },
        ChainRef { blk: 11, n: 3, at: 0, generation: 2, lineage: 77, lo: [5u8; 40] },
    ];
    let mut parts_ptr: *mut CSiftDirPart = ptr::null_mut();
    // SAFETY: `leaves` has 2 entries and `parts_ptr` is writable.
    let nparts = unsafe { sift_rs_f1_dirchain_parts(leaves.as_ptr(), 2, &mut parts_ptr) };
    assert_eq!(nparts, 1);
    assert!(!parts_ptr.is_null());
    // SAFETY: `parts_ptr` holds 1 valid `CSiftDirPart`.
    let part0 = unsafe { *parts_ptr };
    assert_eq!(part0.lineage, 77);
    assert_eq!(part0.first, 4);
    assert_eq!(part0.n, 3);
    // SAFETY: free host-allocated array.
    unsafe { sift_host_free(parts_ptr.cast::<c_void>()) };
}

#[test]
fn f2_fold_group_atomic_elem_group_eliminates_null_leaf_crash() {
    // 2 rows, 3 leaves: leaf 0 = parent length col (Int), leaf 1 = child Int, leaf 2 = child Str.
    // Deliberately leave `isnull[1] == NULL` and `i[1] == NULL` while row 0 has 1 element
    // and patch replaces row 0 with 1 element (the exact `fold_group.c:143` crash scenario!).
    let mut kinds = [1i32, 1i32, 2i32]; // INT, INT, STR
    let mut parent = [-1i16, 0i16, 0i16];
    let mut estart0 = [0u32, 1, 2];
    let mut estart_ptrs: [*mut u32; 3] = [estart0.as_mut_ptr(), ptr::null_mut(), ptr::null_mut()];
    let mut nelem = [2u32, 2, 2];
    let mut ecap = [2u32, 2, 2];

    let mut isnull_ptrs: [*mut bool; 3] = [ptr::null_mut(); 3];
    let mut tag_ptrs: [*mut u8; 3] = [ptr::null_mut(); 3];
    let mut i_ptrs: [*mut i64; 3] = [ptr::null_mut(); 3];
    let mut f_ptrs: [*mut f64; 3] = [ptr::null_mut(); 3];
    let mut s_ptrs: [*mut *const core::ffi::c_char; 3] = [ptr::null_mut(); 3];
    let mut slen_ptrs: [*mut u32; 3] = [ptr::null_mut(); 3];

    let mut rb = CSiftRowBuf {
        ncols: 3,
        _pad0: 0,
        kinds: kinds.as_mut_ptr(),
        n: 2,
        max: 2,
        tid: ptr::null_mut(),
        xmin: ptr::null_mut(),
        cmin: ptr::null_mut(),
        subxid: ptr::null_mut(),
        keys: ptr::null_mut(),
        i: i_ptrs.as_mut_ptr(),
        f: f_ptrs.as_mut_ptr(),
        s: s_ptrs.as_mut_ptr(),
        slen: slen_ptrs.as_mut_ptr(),
        isnull: isnull_ptrs.as_mut_ptr(),
        tag: tag_ptrs.as_mut_ptr(),
        xpay: ptr::null_mut(),
        xplen: ptr::null_mut(),
        parent: parent.as_mut_ptr(),
        ngroups: 1,
        _pad1: [0; 6],
        groups: ptr::null_mut(),
        child_off: ptr::null_mut(),
        children: ptr::null_mut(),
        estart: estart_ptrs.as_mut_ptr(),
        nelem: nelem.as_mut_ptr(),
        ecap: ecap.as_mut_ptr(),
        dropped_refs: false,
        _pad2: [0; 7],
        mem_bytes: 0,
        row_slot_bytes: 0,
        _pad3: 0,
        cx: ptr::null_mut(),
        strs: [0; 6],
    };

    // Build group wire payload: 1 leaf (leaf_idx=1, kind=INT=1, is_elem=1, count=1, val=777).
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u16.to_le_bytes()); // nleaves
    payload.extend_from_slice(&1u16.to_le_bytes()); // leaf_idx = 1
    payload.push(1u8); // SIFT_CELL_INT
    payload.push(1u8); // is_elem = true
    payload.extend_from_slice(&1u32.to_le_bytes()); // count = 1 (same as old_cnt!)
    payload.push(0u8); // cflags = non-null, no tag, no xpay
    payload.extend_from_slice(&777i64.to_le_bytes());

    let patch = CSiftColDeltaPatch {
        row_ordinal: 0,
        attnum: 1,
        flags: 0,
        tag: 0,
        vlen: payload.len() as u16,
        val_bits: payload.as_ptr() as u64,
    };

    // SAFETY: `rb` and `patch` are valid. Must NOT crash on NULL `isnull[1]`/`i[1]`!
    unsafe { sift_col_delta_fold_apply_group(&mut rb, &patch) };

    assert!(!isnull_ptrs[1].is_null());
    assert!(!i_ptrs[1].is_null());
    // SAFETY: `write_child_leaf` populated `isnull_ptrs[1]` and `i_ptrs[1]` for 2 elements.
    unsafe {
        assert!(!*isnull_ptrs[1].add(0));
        assert_eq!(*i_ptrs[1].add(0), 777);
        assert!(*isnull_ptrs[1].add(1)); // untouched row 1 stayed NULL
    }
    // Also sibling leaf 2 was materialized safely as all-NULL for 2 elements.
    assert!(!isnull_ptrs[2].is_null());
    assert_eq!(estart0, [0, 1, 2]);
    assert_eq!(nelem, [2, 2, 2]);
}

#[test]
fn f2_vac_order_and_vm_words_mark() {
    let mut p0 = CSiftPartDesc {
        part_gen: 1,
        min_xid: 10,
        nbytes: 32_768,
        // SAFETY: CSiftPartDesc contains only integers and integer arrays.
        ..FromZeros::new_zeroed()
    };
    p0.key_lo[0] = 10;
    p0.key_hi[0] = 20;

    let mut p1 = p0;
    p1.part_gen = 2;
    p1.min_xid = 20;
    p1.nbytes = 1_024; // stray overlapping p0
    p1.key_lo[0] = 15;
    p1.key_hi[0] = 25;

    let mut p2 = p0;
    p2.part_gen = 3;
    p2.min_xid = 15;
    p2.nbytes = 32_768;
    p2.key_lo[0] = 50;
    p2.key_hi[0] = 60;

    let mut chosen: [*const CSiftPartDesc; 3] = [&p0, &p2, &p1];
    let mut attached = [false; 3];
    // SAFETY: `chosen` and `attached` have 3 elements.
    unsafe { sift_vac_order_chunks(chosen.as_mut_ptr(), 3, attached.as_mut_ptr()) };
    assert_eq!(chosen[0], &p0 as *const _);
    assert!(!attached[0]);
    assert_eq!(chosen[1], &p1 as *const _);
    assert!(attached[1]);
    assert_eq!(chosen[2], &p2 as *const _);
    assert!(!attached[2]);

    let mut vm_words = [0u64; 1021];
    // SAFETY: `vm_words` has 1021 words.
    unsafe { sift_rs_vm_words_mark(vm_words.as_mut_ptr(), 0, 1, 2) };
    assert_eq!(vm_words[0], (1u64 << 2) | (1u64 << 4));
}

#[test]
fn f1_table_page_rec_and_vers_rowver() {
    // Format 1 table `page_rec` + `vers_rowver`
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    let special = (SIFT_RS_BLCKSZ - 16) as u16;
    page[14..16].copy_from_slice(&special.to_le_bytes()); // pd_upper != 0
    page[16..18].copy_from_slice(&special.to_le_bytes()); // pd_special
    let op = special as usize;
    page[op..op + 2].copy_from_slice(&(SiftPageType::WbufData as u16).to_le_bytes());
    page[op + 8..op + 16].copy_from_slice(&55u64.to_le_bytes()); // gen = 55
    page[24 + 4..24 + 6].copy_from_slice(&2u16.to_le_bytes()); // nrows = 2
    let slot_val = 600u16;
    page[24 + 16..24 + 18].copy_from_slice(&slot_val.to_le_bytes()); // slot[0] = 600
    page[24 + 600 + 14..24 + 600 + 16].copy_from_slice(&16u16.to_le_bytes()); // inline_len = 16

    let mut rec_ptr: *const u8 = ptr::null();
    let mut eb = SiftErrBuf::default();
    // SAFETY: `page` is 8 KiB.
    let st = unsafe { sift_rs_f1_tbl_page_rec(page.as_ptr(), 55, 1, &mut rec_ptr, &mut eb) };
    assert_eq!(st, SiftStatus::Ok);
    assert_eq!(rec_ptr, page.as_ptr().wrapping_add(24 + 600));

    // Misaligned slot must return ErrCorruptOtherData.
    page[24 + 16..24 + 18].copy_from_slice(&601u16.to_le_bytes());
    // SAFETY: `page` is 8 KiB.
    let st_bad = unsafe { sift_rs_f1_tbl_page_rec(page.as_ptr(), 55, 1, &mut rec_ptr, &mut eb) };
    assert_eq!(st_bad, SiftStatus::ErrCorruptOtherData);

    // `sift_rs_f1_vers_rowver`
    let xmins = [100u32, 200, 300];
    let cmins = [1u32, 2, 3];
    let mut offmask = [0u64; 8];
    offmask[0] = (1u64 << 0) | (1u64 << 4) | (1u64 << 10); // offsets 1, 5, 11
    let vp = CSiftTblVerPage { xmin: xmins.as_ptr(), cmin: cmins.as_ptr(), first: 0, _pad: 0, offmask };
    let mut xm = 0u32;
    let mut cm = 0u32;
    // SAFETY: `vp` points to valid `xmins`/`cmins`.
    unsafe { sift_rs_f1_vers_rowver(&vp, 11, &mut xm, &mut cm) };
    assert_eq!((xm, cm), (300, 3));
}
