//! Tests for compile-time lock ordering, panic-safe lock guards, multi-threaded Seqlock
//! tear freedom, and ShmRegion validation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use sift_shm::{
    LEVEL_CLAIM_SHARD, LEVEL_DHASH_SHARD, LEVEL_LEASE_SLOT, LEVEL_MAINT_SCHED, LEVEL_NONE,
    LEVEL_QUAR_SHM, LEVEL_RETIRED, LockToken, SIFT_DSM_CODE_ID_BYTES, Seqlock, ShmLock, ShmRegion,
    ShmRegionError,
};

#[test]
fn strict_ascending_lock_hierarchy_and_try_contention() {
    let l10: ShmLock<u64, LEVEL_CLAIM_SHARD> = ShmLock::new(10, 1);
    let l20: ShmLock<u64, LEVEL_LEASE_SLOT> = ShmLock::new(20, 2);
    let l30: ShmLock<u64, LEVEL_RETIRED> = ShmLock::new(30, 3);
    let l40: ShmLock<u64, LEVEL_DHASH_SHARD> = ShmLock::new(40, 4);
    let l50: ShmLock<u64, LEVEL_MAINT_SCHED> = ShmLock::new(50, 5);
    let l60: ShmLock<u64, LEVEL_QUAR_SHM> = ShmLock::new(60, 6);

    let mut tok0 = LockToken::<LEVEL_NONE>::root();
    let (mut g10, mut tok10) = l10.write(&mut tok0);
    let (mut g20, mut tok20) = l20.write(&mut tok10);
    let (mut g30, mut tok30) = l30.write(&mut tok20);
    let (mut g40, mut tok40) = l40.write(&mut tok30);
    let (mut g50, mut tok50) = l50.write(&mut tok40);
    let (mut g60, _tok60) = l60.write(&mut tok50);

    *g10 += 1;
    *g20 += 2;
    *g30 += 3;
    *g40 += 4;
    *g50 += 5;
    *g60 += 6;

    // Non-blocking try_write fails while exclusive guard is held.
    let mut other_tok = LockToken::root();
    assert!(l10.try_write(&mut other_tok).is_none());
    assert!(l60.try_read(&other_tok).is_none());

    drop(g60);
    drop(g50);
    drop(g40);
    drop(g30);
    drop(g20);
    drop(g10);

    let (r10, tok_r) = l10.read(&other_tok);
    let (r60, _) = l60.read(&tok_r);
    assert_eq!(*r10, 11);
    assert_eq!(*r60, 66);
}

#[test]
fn shm_lock_releases_on_panic() {
    let lock = Arc::new(ShmLock::<u32, LEVEL_CLAIM_SHARD>::new(0, 0));
    let lock_clone = Arc::clone(&lock);
    let handle = thread::spawn(move || {
        let mut tok = LockToken::root();
        let (mut guard, _) = lock_clone.write(&mut tok);
        *guard = 42;
        panic!("intentional unwind while holding ShmWriteGuard");
    });
    assert!(handle.join().is_err());

    let mut tok = LockToken::root();
    let Some((guard, _)) = lock.try_write(&mut tok) else {
        panic!("lock leaked after panic unwind");
    };
    assert_eq!(*guard, 42);
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct MultiWordPayload {
    a: u64,
    b: u64,
    c: u64,
    d: u64,
}

#[test]
fn seqlock_multithreaded_no_torn_reads() {
    let seq = Arc::new(Seqlock::new(MultiWordPayload::default()));
    let done = Arc::new(AtomicBool::new(false));
    let reads_checked = Arc::new(AtomicU64::new(0));

    let writer_iters: u64 = if cfg!(miri) { 100 } else { 20_000 };
    let reader_min: u64 = if cfg!(miri) { 50 } else { 5_000 };
    let mut handles = Vec::new();
    for writer_id in 0..2u64 {
        let s = Arc::clone(&seq);
        handles.push(thread::spawn(move || {
            for i in 1..=writer_iters {
                let v = (writer_id << 32) | i;
                s.write(MultiWordPayload {
                    a: v,
                    b: v.wrapping_mul(3),
                    c: v.wrapping_mul(7),
                    d: v ^ 0xdead_beef_cafe_babe,
                });
            }
        }));
    }

    let mut readers = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&seq);
        let d = Arc::clone(&done);
        let cnt = Arc::clone(&reads_checked);
        readers.push(thread::spawn(move || {
            let mut local = 0u64;
            while !d.load(Ordering::Acquire) || local < reader_min {
                let p = s.read_copy();
                assert_eq!(p.b, p.a.wrapping_mul(3));
                assert_eq!(p.c, p.a.wrapping_mul(7));
                if p.a != 0 {
                    assert_eq!(p.d, p.a ^ 0xdead_beef_cafe_babe);
                }
                local += 1;
            }
            cnt.fetch_add(local, Ordering::Relaxed);
        }));
    }

    for h in handles {
        assert!(h.join().is_ok());
    }
    done.store(true, Ordering::Release);
    for r in readers {
        assert!(r.join().is_ok());
    }
    assert!(reads_checked.load(Ordering::Relaxed) >= reader_min * 4);
    assert_eq!(seq.version() & 1, 0);
}

#[test]
fn shm_region_validates_code_id_size_and_alignment() {
    let expected = [0xABu8; SIFT_DSM_CODE_ID_BYTES];
    let wrong = [0xCDu8; SIFT_DSM_CODE_ID_BYTES];

    #[repr(C, align(64))]
    struct AlignedBuf([u8; 128]);
    let mut buf = AlignedBuf([0u8; 128]);
    let ptr = buf.0.as_mut_ptr();

    // SAFETY: Testing error paths and valid aligned memory within `buf`.
    unsafe {
        assert_eq!(
            ShmRegion::<u64>::from_raw(ptr, 128, expected, wrong).err(),
            Some(ShmRegionError::CodeIdMismatch)
        );
        assert_eq!(
            ShmRegion::<u64>::from_raw(core::ptr::null_mut(), 128, expected, expected).err(),
            Some(ShmRegionError::NullPointer)
        );
        assert!(matches!(
            ShmRegion::<u64>::from_raw(ptr.add(1), 64, expected, expected),
            Err(ShmRegionError::Misaligned { required: 8, .. })
        ));
        assert_eq!(
            ShmRegion::<u64>::from_raw(ptr, 4, expected, expected).err(),
            Some(ShmRegionError::TooSmall {
                required: 8,
                actual: 4
            })
        );
        let region = match ShmRegion::<AtomicU64>::from_raw(ptr, 128, expected, expected) {
            Ok(r) => r,
            Err(e) => panic!("expected valid ShmRegion, got {e:?}"),
        };
        assert_eq!(region.code_id(), expected);
        region.store(99, Ordering::Release);
        assert_eq!(region.load(Ordering::Acquire), 99);
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct PaddedPayload {
    tag: u8,
    val: u64,
    flag: bool,
}

#[test]
fn seqlock_padded_struct_concurrent_and_try_update() {
    let seq = Arc::new(Seqlock::new(PaddedPayload {
        tag: 1,
        val: 100,
        flag: false,
    }));
    assert!(!seq.try_update(|p| {
        p.tag = 99;
        false
    }));
    assert_eq!(
        seq.read_copy(),
        PaddedPayload {
            tag: 1,
            val: 100,
            flag: false,
        }
    );
    assert!(seq.try_update(|p| {
        p.tag = 2;
        p.val = 200;
        p.flag = true;
        true
    }));
    assert_eq!(seq.version(), 2);

    let done = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&seq);
    let writer = thread::spawn(move || {
        for i in 1..=64u64 {
            let ok = w.try_update(|p| {
                p.tag = (i & 0x7f) as u8;
                p.val = i.wrapping_mul(100);
                p.flag = (i & 1) == 0;
                true
            });
            assert!(ok);
        }
    });
    let r = Arc::clone(&seq);
    let d = Arc::clone(&done);
    let reader = thread::spawn(move || {
        while !d.load(Ordering::Acquire) {
            let p = r.read_copy();
            assert_eq!(p.tag as u64, (p.val / 100) & 0x7f);
            assert_eq!(p.flag, ((p.val / 100) & 1) == 0);
        }
    });
    assert!(writer.join().is_ok());
    done.store(true, Ordering::Release);
    assert!(reader.join().is_ok());
    assert_eq!(seq.version() & 1, 0);
}
