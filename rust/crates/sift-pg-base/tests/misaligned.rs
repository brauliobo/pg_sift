#![cfg(feature = "testing")]

use sift_pg_base::guard::{copy_opt, drop_raw_box_opt, opt_slice, opt_slice_mut, reclaim_vec, take_raw_box_opt};
use sift_pg_base::guard::{write_opt, write_slice};
use sift_pg_base::view::{opt_mut, opt_ref, slice_i32};
use sift_pg_base::zero::zero_slice;
use std::hint::black_box;
use std::process::Command;

const ACCESS: &str = "SIFT_TEST_REFUSED_ACCESS";
const ACCESSES: [&str; 14] = [
    "opt_slice",
    "opt_slice_mut",
    "copy_from",
    "copy_to",
    "write_slice",
    "write_opt",
    "opt_ref",
    "opt_mut",
    "slice_i32",
    "zero_slice",
    "take_box",
    "drop_box",
    "reclaim_vec",
    "size",
];

fn access(name: &str) {
    let mut words = [0u64; 4];
    let good = words.as_mut_ptr();
    let mut bad = good.wrapping_byte_add(4);
    // SAFETY: every access is refused before memory is read or written.
    unsafe {
        match name {
            "opt_slice" => drop(black_box(opt_slice(bad, 1).to_vec())),
            "opt_slice_mut" => drop(black_box(opt_slice_mut(bad, 1).to_vec())),
            "copy_from" => copy_opt(bad, good, 1),
            "copy_to" => copy_opt(good, bad, 1),
            "write_slice" => write_slice(bad, &[1]),
            "write_opt" => write_opt(bad, 1),
            "opt_ref" => drop(black_box(opt_ref(bad).cloned().map(Box::new))),
            "opt_mut" => drop(black_box(opt_mut(bad).map(|w| Box::new(*w)))),
            "slice_i32" => drop(black_box(slice_i32(bad, 1).to_vec())),
            "zero_slice" => zero_slice(good, usize::MAX),
            "take_box" => drop(take_raw_box_opt(&mut bad)),
            "drop_box" => drop_raw_box_opt(&mut bad),
            "reclaim_vec" => drop(reclaim_vec(bad, 1, 1)),
            _ => drop(black_box(opt_slice(good, usize::MAX / 8).first().map(Box::new))),
        }
    }
}

#[test]
fn a_refused_access_stops_the_process_and_names_the_caller() {
    if let Ok(name) = std::env::var(ACCESS) {
        let _ = std::panic::catch_unwind(|| access(&name));
        return;
    }
    for name in ACCESSES {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_refused_access_stops_the_process_and_names_the_caller", "--nocapture"])
            .env(ACCESS, name)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.code().is_none(), "{name}: the process went on: {log}");
        assert!(log.contains("tests/misaligned.rs:") && log.contains("cannot be accessed"), "{name}: {log}");
    }
}

#[test]
fn null_and_empty_ranges_stay_allowed() {
    let bad = [0u64; 2].as_ptr().wrapping_byte_add(4);
    // SAFETY: null pointers and empty ranges are never read.
    unsafe {
        assert!(opt_slice(core::ptr::null::<u64>(), 3).is_empty());
        assert!(opt_slice(bad, 0).is_empty());
        assert!(opt_ref(core::ptr::null::<u64>()).is_none());
    }
}
