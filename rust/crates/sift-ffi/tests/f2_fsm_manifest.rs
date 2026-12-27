//! C-ABI FFI integration tests covering `sift-f2-fsm` and
//! `sift-f2-manifest` live exports (`f2_fsm_manifest_ffi`).
#![allow(clippy::expect_used)]

use core::mem::size_of;
use core::ptr;

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::wire::{
    SIFT_FSM_MAGIC, SIFT_FSM_META_SLAB, SIFT_FSM_NCLASSES, SIFT_FSM_SLAB_FIRST, SiftFsmExtent,
    SiftFsmRootV2, SiftFsmSlab,
};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::journal::{
    SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_SLOTS, SIFT_KJ_VERSION_V2, SiftKeyJrnlHeader,
};
use sift_f2_manifest::partlist::format_partlist_checkpoint_page;
use sift_f2_manifest::wire::{
    SIFT_L0B_HAS_KEYS, SIFT_L0B_HAS_TIME0, SIFT_L0B_NONEMPTY, SIFT_PARTDIR_MAGIC,
    SIFT_PARTLIST_MAGIC, SIFT_SCOPEDIR_MAGIC, SIFT_SCOPEREF_ACTIVE, SiftL0Bounds,
    SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::{PageReader, SiftPageType};
use sift_host::BlockNo;
use sift_pg_f2_storage::manifest::aux::{
    sift_l0_bounds_contains, sift_l0_bounds_widen, sift_rs_scopedir_format_page,
};
use sift_pg_f2_storage::manifest::col_delta_batch::{
    CSiftColDeltaRun, sift_col_delta_batch_check, sift_col_delta_rec_rows, sift_col_delta_run_init,
};
use sift_pg_f2_storage::manifest::common::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftTailCoarse};
use sift_pg_f2_storage::manifest::core::{
    sift_manifest_contains, sift_manifest_overlaps, sift_partdir_build_root,
};
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_build_root;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_class_floor;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_quarantine_note;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_slab_insert;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_slab_used;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_tail_coarse_eligible;
use sift_pg_f2_storage::manifest::fsm::core::sift_fsm_tail_enough;
use sift_pg_f2_storage::manifest::fsm::core::sift_rs_fsm_coalesce_and_cut;
use sift_pg_f2_storage::manifest::fsm::core::sift_rs_fsm_release_guard_check_batch;
use sift_pg_f2_storage::manifest::journal_pack::{
    sift_f2_journal_init_page, sift_rs_pack_assign_bins,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta: i64) {}

#[test]
fn fsm_root_slab_coalesce_and_guard_ffi() {
    let mut root_page = [0u8; SIFT_RS_BLCKSZ];
    let mut eb = SiftErrBuf::zeroed();

    // SAFETY: `root_page` is a valid BLCKSZ page buffer.
    unsafe {
        sift_fsm_build_root(root_page.as_mut_ptr(), 2);
    }
    let decoded = FsmRootPage::decode(&root_page).expect("root page decodes");
    assert_eq!(decoded.meta.magic, SIFT_FSM_MAGIC);
    assert_eq!(decoded.meta.meta_free_count, SIFT_FSM_SLAB_FIRST - 1);
    assert_eq!(decoded.slabs.len(), 1);
    assert_eq!(decoded.slabs[0].start, 2);

    assert_eq!(sift_fsm_class_floor(1), 0);
    assert_eq!(sift_fsm_class_floor(4), 2);
    assert_eq!(sift_fsm_class_floor(1024), 10);
    assert_eq!(sift_fsm_class_floor(5000), (SIFT_FSM_NCLASSES - 1) as i32);

    // Slab bitmap + table FFI
    #[repr(C)]
    struct SlabBuf {
        hdr: CSiftFsmSlabTableHdr,
        slabs: [SiftFsmSlab; 4],
    }
    let mut tbl = SlabBuf {
        hdr: CSiftFsmSlabTableHdr {
            nslabs: 1,
            chain: 0,
        },
        slabs: [SiftFsmSlab::default(); 4],
    };
    tbl.slabs[0] = SiftFsmSlab {
        start: 2,
        nblocks: 8,
        free: [0xFF, 0, 0, 0],
    };
    // SAFETY: `tbl` holds 4 slab slots with `nslabs == 1`.
    unsafe {
        assert_eq!(sift_fsm_slab_used(&tbl.slabs[0]), 0);
        tbl.slabs[0].free[0] &= !(1u64 << 0);
        tbl.slabs[0].free[0] &= !(1u64 << 3);
        assert_eq!(sift_fsm_slab_used(&tbl.slabs[0]), 2);

        let inserted = sift_fsm_slab_insert((&raw mut tbl).cast(), 100, 16);
        assert!(!inserted.is_null());
        assert_eq!(tbl.hdr.nslabs, 2);
    }
    const { assert!(SIFT_FSM_META_SLAB == 256) };

    // Quarantine + tail policy FFI
    let mut v2 = SiftFsmRootV2::default();
    // SAFETY: `v2` is a valid writable buffer.
    unsafe {
        sift_fsm_quarantine_note(&mut v2, 50);
        sift_fsm_quarantine_note(&mut v2, 30);
        sift_fsm_quarantine_note(&mut v2, 30);
        sift_fsm_quarantine_note(&mut v2, 40);
        assert_eq!(v2.quarantine_min_safexid, 30);
        assert_eq!(v2.quarantine_min_count, 2);
    }

    assert!(sift_fsm_tail_enough(10, 100, false));
    assert!(!sift_fsm_tail_enough(2, 100, false));
    assert!(sift_fsm_tail_enough(1, 100, true));
    let coarse = CSiftTailCoarse {
        reusable: 0,
        quarantine: 0,
        meta_free: 0,
        struct_pending: 0,
        beyond_hw: 1,
        total: 1,
    };
    // SAFETY: `coarse` is a valid stack struct.
    assert!(unsafe { sift_fsm_tail_coarse_eligible(&coarse, 100, false) });

    // Coalesce & release guard FFI
    let input = [
        SiftFsmExtent {
            start: 20,
            nblocks: 4,
            fence: 0,
        },
        SiftFsmExtent {
            start: 16,
            nblocks: 4,
            fence: 0,
        },
        SiftFsmExtent {
            start: 24,
            nblocks: 8,
            fence: 0,
        },
    ];
    let mut out = [SiftFsmExtent::default(); 8];
    let mut out_n = 0usize;
    // SAFETY: `input` and `out` have matching capacities.
    let st = unsafe {
        sift_rs_fsm_coalesce_and_cut(
            input.as_ptr(),
            input.len(),
            out.as_mut_ptr(),
            out.len(),
            &mut out_n,
            &mut eb,
        )
    };
    assert_eq!(st, SiftStatus::Ok);
    assert_eq!(out_n, 1);
    assert_eq!(out[0].start, 16);
    assert_eq!(out[0].nblocks, 16);

    let bad_rel = [
        CSiftExtent {
            start: 10,
            nblocks: 4,
        },
        CSiftExtent {
            start: 12,
            nblocks: 2,
        },
    ];
    // SAFETY: `bad_rel` has 2 readable entries.
    let st_dup = unsafe { sift_rs_fsm_release_guard_check_batch(bad_rel.as_ptr(), 2) };
    assert_eq!(
        st_dup.expect_err("overlapping extents").status(),
        SiftStatus::ErrCorruptIndex
    );
}

#[test]
fn manifest_partdir_partlist_scopedir_tierdir_tail_ffi() {
    // PartDir root + bounds
    let mut pdir = [0u8; SIFT_RS_BLCKSZ];
    // SAFETY: `pdir` is a valid writable BLCKSZ buffer.
    unsafe { sift_partdir_build_root(pdir.as_mut_ptr(), true) };
    let pr = PageReader::open(&pdir).expect("valid partdir page");
    pr.expect(SiftPageType::PartDir, 1, 0)
        .expect("header matches");
    pr.verify_sum().expect("crc valid");
    assert_eq!(
        u32::from_le_bytes(pr.payload()[0..4].try_into().expect("magic slice")),
        SIFT_PARTDIR_MAGIC
    );

    let mut lo = [0u8; SIFT_BOUND_BYTES];
    let mut hi = [0u8; SIFT_BOUND_BYTES];
    let mut mid = [0u8; SIFT_BOUND_BYTES];
    lo[0] = 10;
    mid[0] = 20;
    hi[0] = 30;
    // SAFETY: all bound buffers are 40 bytes.
    unsafe {
        assert!(sift_manifest_contains(
            lo.as_ptr(),
            hi.as_ptr(),
            mid.as_ptr()
        ));
        assert!(!sift_manifest_contains(
            lo.as_ptr(),
            hi.as_ptr(),
            hi.as_ptr()
        ));
        assert!(sift_manifest_overlaps(
            lo.as_ptr(),
            hi.as_ptr(),
            mid.as_ptr(),
            ptr::null()
        ));
    }

    // PartList checkpoint page format
    let _entry = SiftPartitionEntry::empty(1, lo, hi, true);
    let part = SiftPartDesc {
        part_gen: 7,
        level: 1,
        ext_flags: 0,
        flags: 0,
        header_blk: 42,
        dv_blk: u32::MAX,
        dv_nblocks: 0,
        dv_gen: 0,
        min_xid: 100,
        max_xid: 120,
        dv_max_xid: 0,
        nrows: 500,
        ndead: 10,
        nbytes: 8192,
        key_lo: lo,
        key_hi: mid,
        time_min: [i64::MAX; 2],
        time_max: [i64::MIN; 2],
        tid_min: 0,
        tid_max: 0,
        col_delta_blk: u32::MAX,
        col_delta_nblocks: 0,
        col_delta_gen: 0,
        ngranules: 1,
        section_flags: 0,
        dv_nrows: 0,
        dv_time_min: 0,
        dv_time_max: 0,
        variant_exact_mask: 0,
        member_min: 0,
        member_max: 0,
        member_bloom: [0; 4],
    };

    let mut plist = [0u8; SIFT_RS_BLCKSZ];
    format_partlist_checkpoint_page(&mut plist, 1, 9, &[part], BlockNo::new(u32::MAX), None)
        .expect("format partlist");
    let pr = PageReader::open(&plist).expect("valid partlist page");
    assert_eq!(
        u32::from_le_bytes(pr.payload()[0..4].try_into().expect("magic")),
        SIFT_PARTLIST_MAGIC
    );

    // ScopeDir page format
    let srefs = [SiftManifestScopeRef {
        scope_ord: 3,
        flags: SIFT_SCOPEREF_ACTIVE,
        pad: 0,
        header_blk: 55,
        meta_gen: 12,
    }];
    let mut spage = [0u8; SIFT_RS_BLCKSZ];
    // SAFETY: `spage` is a valid BLCKSZ buffer.
    let st = unsafe {
        sift_rs_scopedir_format_page(spage.as_mut_ptr(), 10, 2, u32::MAX, srefs.as_ptr(), 1)
    };
    st.expect("format scope directory");
    let pr = PageReader::open(&spage).expect("valid scopedir page");
    assert_eq!(
        u32::from_le_bytes(pr.payload()[0..4].try_into().expect("magic")),
        SIFT_SCOPEDIR_MAGIC
    );

    // L0Bounds widen/contains
    let b1 = SiftL0Bounds {
        time_min: [100, 0],
        time_max: [200, 0],
        key_lo: lo,
        key_hi: mid,
        flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
        key_sig: 42,
    };
    let b2 = SiftL0Bounds {
        time_min: [150, 0],
        time_max: [250, 0],
        key_lo: mid,
        key_hi: hi,
        flags: SIFT_L0B_NONEMPTY | SIFT_L0B_HAS_KEYS | SIFT_L0B_HAS_TIME0,
        key_sig: 42,
    };
    // SAFETY: `b1` and `b2` are valid stack structs.
    let widened = unsafe { sift_l0_bounds_widen(true, &b1, &b2) };
    assert_eq!(widened.time_min[0], 100);
    assert_eq!(widened.time_max[0], 250);
    assert_eq!(widened.key_lo, lo);
    assert_eq!(widened.key_hi, hi);
    // SAFETY: `widened`, `b1`, `b2` are valid stack structs.
    unsafe {
        assert!(sift_l0_bounds_contains(&widened, &b1));
        assert!(sift_l0_bounds_contains(&widened, &b2));
        assert!(!sift_l0_bounds_contains(&b1, &b2));
    }
}

#[test]
fn journal_pack_and_col_delta_ffi() {
    // KeyJournal page init (header + slot)
    let hdr = SiftKeyJrnlHeader {
        magic: SIFT_KJ_MAGIC,
        version: SIFT_KJ_VERSION_V2,
        nslots: SIFT_KJ_SLOTS as u16,
        crc32c: 0,
        trim: 100,
        lineage: 0xDEAD_BEEF_CAFE,
        flags: 0,
        witness: [1, 2],
        baseline_xid: 100,
        slot_blk: [10; SIFT_KJ_SLOTS],
    };
    let mut jhdr_page = [0u8; SIFT_RS_BLCKSZ];
    let mut jslot_page = [0u8; SIFT_RS_BLCKSZ];
    // SAFETY: both buffers are valid BLCKSZ pages.
    unsafe {
        sift_f2_journal_init_page(jhdr_page.as_mut_ptr(), &hdr, true);
        sift_f2_journal_init_page(jslot_page.as_mut_ptr(), &hdr, false);
    }
    let pr_h = PageReader::open(&jhdr_page).expect("valid jrnl hdr page");
    pr_h.expect(SiftPageType::KeyJrnl, 1, 0).expect("KJ_GEN=1");
    pr_h.verify_sum().expect("crc ok");
    assert_eq!(pr_h.payload().len(), SIFT_KJ_HEADER_SIZE);

    let pr_s = PageReader::open(&jslot_page).expect("valid jrnl slot page");
    pr_s.expect(SiftPageType::KeyJrnl, 1, 0).expect("KJ_GEN=1");
    pr_s.verify_sum().expect("crc ok");

    // Pack FFD bin assignment (272-byte SiftPackedPageData header, 8152-byte payload, max 16 slots)
    let lens = [4000u16, 4000, 3000, 2000, 1000];
    let mut bins = [-1i32; 5];
    // SAFETY: `lens` and `bins` both have length 5.
    let nbins = unsafe { sift_rs_pack_assign_bins(lens.as_ptr(), 5, bins.as_mut_ptr()) };
    assert_eq!(nbins, 2);
    assert_eq!(bins, [0, 1, 0, 1, 1]);

    // Regression: 16 slots cap and 272-byte SiftPackedPageData header must never overflow a page.
    let tiny = [100u16; 20];
    let mut tiny_bins = [-1i32; 20];
    // SAFETY: `tiny` and `tiny_bins` both have length 20.
    let tiny_nbins = unsafe { sift_rs_pack_assign_bins(tiny.as_ptr(), 20, tiny_bins.as_mut_ptr()) };
    assert_eq!(tiny_nbins, 2);
    assert!(tiny_bins[..16].iter().all(|&b| b == 0));
    assert!(tiny_bins[16..].iter().all(|&b| b == 1));

    // Regression: 16 items of 496 bytes fit with a 24-byte header (7960 <= 8152) but overflow
    // with the real 272-byte SiftPackedPageData header (272 + 16 * 496 = 8208 > 8152).
    let tight = [496u16; 16];
    let mut tight_bins = [-1i32; 16];
    // SAFETY: `tight` and `tight_bins` both have length 16.
    let tight_nbins =
        unsafe { sift_rs_pack_assign_bins(tight.as_ptr(), 16, tight_bins.as_mut_ptr()) };
    assert_eq!(tight_nbins, 2);
    assert!(tight_bins[..15].iter().all(|&b| b == 0));
    assert_eq!(tight_bins[15], 1);

    // ColDelta batch_check & run_init smoke
    let mut run = core::mem::MaybeUninit::<CSiftColDeltaRun>::zeroed();
    // SAFETY: `run` is a valid writable `CSiftColDeltaRun`.
    unsafe {
        sift_col_delta_run_init(run.as_mut_ptr());
        assert_eq!((*run.as_ptr()).nrows, 0);
    }
    let short_buf = [0u8; 8];
    // SAFETY: `short_buf` has 8 readable bytes.
    let why = unsafe { sift_col_delta_batch_check(short_buf.as_ptr(), 8, ptr::null_mut()) };
    assert!(!why.is_null());
    let single_rec = [0u8; 64];
    // SAFETY: `single_rec` has 64 readable bytes with flags=0 (non-batch).
    assert_eq!(unsafe { sift_col_delta_rec_rows(single_rec.as_ptr()) }, 1);
    assert!(size_of::<CSiftColDeltaRun>() > 0);
}
