//! Thin C-ABI shims bridging `src/col/f2/tier/filecache.c`
//! to `#![forbid(unsafe_code)]` `sift-f2-tier::fc_shm`.

use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use std::fs::{self, File};
use std::os::unix::io::AsRawFd;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::cache::parse_hex_shard;
use sift_f2_tier::fc_shm::{
    FC_DIR_CAP, FC_DIR_COUNT, FcDirState, FcLoc, FcSlotState, fc_dir_ready_op,
    fc_dir_recover_advance_op, fc_dir_recover_begin_op, fc_dir_recover_end_op, fc_dir_register,
    fc_dir_seg_op, fc_route, fc_shard_insert_loc, fc_shard_pin_loc, fc_shard_remove,
    fc_shard_remove_seg, fc_shard_unpin,
};
use sift_f2_tier::nvmeseg::parse_tmp_pid;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::f2::storage::abi::{ESRCH, LOCK_EX, LOCK_NB, flock};
use crate::f2::storage::common::check_interrupts;
use crate::f2::storage::tier::cache::{CFcEvicted, kill};
use crate::f2::storage::tier::nvmeseg::CFcLoc;

/// C-ABI mirror of `FcSlot` (`src/col/f2/tier/filecache.c`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFcSlot {
    pub dir_hash: u64,
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
    pub pad0: u32,
    pub tick: u64,
    pub refcount: u32,
    pub state: u8,
    pub dir_id: u8,
    pub pad: [u8; 2],
}

const _: () = assert!(size_of::<CFcSlot>() == 64);

/// C-ABI mirror of `FcDirEntry` (`src/col/f2/tier/filecache.c`, 512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFcDirEntry {
    pub dir_hash: u64,
    pub in_use: bool,
    pub ready: bool,
    pub _pad0: [u8; 2],
    pub next_seg_id: u32,
    pub active_seg_id: u32,
    pub recovered_seg_id: u32,
    pub recover_owner_pid: i32,
    pub path: [c_char; FC_DIR_CAP],
    pub _pad1: [u8; 4],
}

const _: () = assert!(size_of::<CFcDirEntry>() == 512);

fn slot_to_state(s: &CFcSlot) -> FcSlotState {
    FcSlotState {
        dir_hash: s.dir_hash,
        hash_hi: s.hash_hi,
        hash_lo: s.hash_lo,
        idx: s.idx,
        bytes: s.bytes,
        seg_id: s.seg_id,
        seg_off: s.seg_off,
        payload_crc: s.payload_crc,
        tick: s.tick,
        refcount: s.refcount,
        state: s.state,
        dir_id: s.dir_id,
    }
}

fn state_to_slot(st: &FcSlotState) -> CFcSlot {
    CFcSlot {
        dir_hash: st.dir_hash,
        hash_hi: st.hash_hi,
        hash_lo: st.hash_lo,
        idx: st.idx,
        bytes: st.bytes,
        seg_id: st.seg_id,
        seg_off: st.seg_off,
        payload_crc: st.payload_crc,
        pad0: 0,
        tick: st.tick,
        refcount: st.refcount,
        state: st.state,
        dir_id: st.dir_id,
        pad: [0; 2],
    }
}

fn fill_evicted(
    dirs: &[CFcDirEntry],
    dir_id: u8,
    hi: u64,
    lo: u64,
    idx: u32,
    bytes: u32,
    seg_id: u32,
) -> CFcEvicted {
    let mut out = CFcEvicted {
        dir: [0; FC_DIR_CAP],
        hash_hi: hi,
        hash_lo: lo,
        idx,
        bytes,
        seg_id,
        _pad: 0,
    };
    let di = usize::from(dir_id);
    if di < dirs.len() && dirs[di].in_use {
        out.dir = dirs[di].path;
    }
    out
}

fn dir_to_state(d: &CFcDirEntry) -> FcDirState {
    let mut path = [0u8; FC_DIR_CAP];
    for (dst, &src) in path.iter_mut().zip(d.path.iter()) {
        *dst = src as u8;
    }
    FcDirState {
        dir_hash: d.dir_hash,
        in_use: d.in_use,
        ready: d.ready,
        next_seg_id: d.next_seg_id,
        active_seg_id: d.active_seg_id,
        recovered_seg_id: d.recovered_seg_id,
        recover_owner_pid: d.recover_owner_pid,
        path,
    }
}

fn write_dir_state(dst: &mut CFcDirEntry, st: &FcDirState) {
    dst.dir_hash = st.dir_hash;
    dst.in_use = st.in_use;
    dst.ready = st.ready;
    dst.next_seg_id = st.next_seg_id;
    dst.active_seg_id = st.active_seg_id;
    dst.recovered_seg_id = st.recovered_seg_id;
    dst.recover_owner_pid = st.recover_owner_pid;
    for (d, &s) in dst.path.iter_mut().zip(st.path.iter()) {
        *d = s as c_char;
    }
}

/// Dispatches locked directory-table operations (`op`: 0=register, 1=ready, 2=recover_begin,
/// 3=recover_advance, 4=recover_end, 5=get_active, 6=set_active, 7=next_seg).
///
/// # Safety
/// Caller holds `dir_lock` appropriately; `dirs` holds `FC_DIR_COUNT` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_dir_op(
    dirs: *mut CFcDirEntry,
    op: c_int,
    dir_hash: u64,
    path: *const c_char,
    flag: bool,
    a: u32,
    b: u32,
    my_pid: i32,
    bool_out: *mut bool,
    u32_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `dirs` holds `FC_DIR_COUNT` entries under `dir_lock`.
        let cdirs = unsafe { opt_slice_mut(dirs, FC_DIR_COUNT) };
        let mut st: Vec<FcDirState> = cdirs.iter().map(dir_to_state).collect();
        let mut bres = false;
        let mut ures = 0u32;
        match op {
            0 => {
                let pb = if path.is_null() {
                    &[][..]
                } else {
                    // SAFETY: `path` is a valid C string.
                    unsafe { CStr::from_ptr(path) }.to_bytes()
                };
                bres = fc_dir_register(&mut st, dir_hash, pb).is_some();
            }
            1 => bres = fc_dir_ready_op(&mut st, dir_hash, flag),
            2 => {
                let (claimed, last) = fc_dir_recover_begin_op(&mut st, dir_hash, my_pid, |pid| {
                    // SAFETY: `kill(pid, 0)` probes process existence.
                    let rc = unsafe { kill(pid, 0) };
                    rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
                });
                bres = claimed;
                ures = last;
            }
            3 => fc_dir_recover_advance_op(&mut st, dir_hash, a, b),
            4 => fc_dir_recover_end_op(&mut st, dir_hash, my_pid, flag),
            5 => ures = fc_dir_seg_op(&mut st, dir_hash, 0, 0, 0),
            6 => ures = fc_dir_seg_op(&mut st, dir_hash, 1, a, b),
            _ => ures = fc_dir_seg_op(&mut st, dir_hash, 2, 0, 0),
        }
        if op != 5 && !(op == 1 && !flag) {
            for (dst, src) in cdirs.iter_mut().zip(st.iter()) {
                write_dir_state(dst, src);
            }
        }
        // SAFETY: optional out pointers are writable.
        unsafe {
            if !bool_out.is_null() {
                bool_out.write(bres);
            }
            if !u32_out.is_null() {
                u32_out.write(ures);
            }
        }
        Ok(())
    })
}

/// Pins a chunk in a locked FileCache SHM shard (`sift_fc_shm_pin_loc`).
///
/// # Safety
/// Caller holds the shard `LWLock` exclusively; `slots` has `nslots` elements.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_shm_pin_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    clock: *mut u64,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    loc_out: *mut CFcLoc,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slots` holds `nslots` writable entries under exclusive shard lock.
        let cslots = unsafe { opt_slice_mut(slots, nslots as usize) };
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        // SAFETY: `clock` is valid writable storage.
        let mut clk = unsafe { *clock };
        let res = fc_shard_pin_loc(&mut st, &mut clk, home, dir_hash, hi, lo, idx);
        // SAFETY: write back updated slot states and clock under exclusive lock.
        unsafe {
            clock.write(clk);
            for (dst, src) in cslots.iter_mut().zip(st.iter()) {
                *dst = state_to_slot(src);
            }
            if let Some(loc) = res {
                if !loc_out.is_null() {
                    loc_out.write(CFcLoc {
                        bytes: loc.bytes,
                        seg_id: loc.seg_id,
                        seg_off: loc.seg_off,
                        payload_crc: loc.payload_crc,
                    });
                }
                found_out.write(true);
            } else {
                found_out.write(false);
            }
        }
        Ok(())
    })
}

/// Unpins a chunk in a locked FileCache SHM shard (`sift_fc_shm_unpin`).
///
/// # Safety
/// Caller holds the shard `LWLock` exclusively; `slots` and `dirs` are valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_shm_unpin_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    dirs: *const CFcDirEntry,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    unlink_out: *mut CFcEvicted,
    do_unlink_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slots` and `dirs` are valid slices under shard lock.
        let (cslots, cdirs) = unsafe {
            (
                opt_slice_mut(slots, nslots as usize),
                opt_slice(dirs, FC_DIR_COUNT),
            )
        };
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        let ev = fc_shard_unpin(&mut st, home, dir_hash, hi, lo, idx);
        // SAFETY: write back updated slots and outputs.
        unsafe {
            for (dst, src) in cslots.iter_mut().zip(st.iter()) {
                *dst = state_to_slot(src);
            }
            if let Some(v) = ev {
                if !unlink_out.is_null() {
                    unlink_out.write(fill_evicted(
                        cdirs, v.dir_id, v.hash_hi, v.hash_lo, v.idx, v.bytes, v.seg_id,
                    ));
                }
                do_unlink_out.write(true);
            } else {
                do_unlink_out.write(false);
            }
        }
        Ok(())
    })
}

/// Inserts a chunk into a locked FileCache SHM shard with LRU eviction (`sift_fc_shm_insert_loc`).
///
/// # Safety
/// Caller holds the shard `LWLock` exclusively; all pointers are valid per contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_shm_insert_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    dirs: *const CFcDirEntry,
    clock: *mut u64,
    total_entries: *mut u32,
    total_bytes: *mut u64,
    dir_hash: u64,
    dir_id: u8,
    hi: u64,
    lo: u64,
    idx: u32,
    loc: *const CFcLoc,
    budget_bytes: u64,
    evicted_out: *mut CFcEvicted,
    max_evicted: c_int,
    nev_out: *mut c_int,
    gen_delta_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slots`, `dirs`, and `loc` are valid under exclusive shard lock.
        let (cslots, cdirs, l) = unsafe {
            (
                opt_slice_mut(slots, nslots as usize),
                opt_slice(dirs, FC_DIR_COUNT),
                &*loc,
            )
        };
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        // SAFETY: scalar state pointers are valid writable storage.
        let (mut clk, mut te, mut tb) = unsafe { (*clock, *total_entries, *total_bytes) };
        let max_ev = max_evicted.max(0) as usize;
        let (evs, delta) = fc_shard_insert_loc(
            &mut st,
            &mut clk,
            &mut te,
            &mut tb,
            home,
            dir_hash,
            dir_id,
            hi,
            lo,
            idx,
            FcLoc {
                bytes: l.bytes,
                seg_id: l.seg_id,
                seg_off: l.seg_off,
                payload_crc: l.payload_crc,
            },
            budget_bytes,
            max_ev,
        );
        // SAFETY: write back updated shard state and evicted victims.
        unsafe {
            clock.write(clk);
            total_entries.write(te);
            total_bytes.write(tb);
            for (dst, src) in cslots.iter_mut().zip(st.iter()) {
                *dst = state_to_slot(src);
            }
            if !evicted_out.is_null() {
                let dst_ev = opt_slice_mut(evicted_out, max_ev);
                for (d, v) in dst_ev.iter_mut().zip(evs.iter()) {
                    *d = fill_evicted(
                        cdirs, v.dir_id, v.hash_hi, v.hash_lo, v.idx, v.bytes, v.seg_id,
                    );
                }
            }
            nev_out.write(evs.len() as c_int);
            gen_delta_out.write(delta);
        }
        Ok(())
    })
}

/// Removes one chunk from a locked FileCache SHM shard (`sift_fc_shm_remove`).
///
/// # Safety
/// Caller holds the shard `LWLock` exclusively.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_shm_remove_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    total_entries: *mut u32,
    total_bytes: *mut u64,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    unlink_now_out: *mut bool,
    gen_delta_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slots` is valid under exclusive shard lock.
        let cslots = unsafe { opt_slice_mut(slots, nslots as usize) };
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        // SAFETY: counters are valid writable pointers.
        let (mut te, mut tb) = unsafe { (*total_entries, *total_bytes) };
        let (unlink_now, delta) =
            fc_shard_remove(&mut st, &mut te, &mut tb, home, dir_hash, hi, lo, idx);
        // SAFETY: write back updated shard state and outputs.
        unsafe {
            total_entries.write(te);
            total_bytes.write(tb);
            for (dst, src) in cslots.iter_mut().zip(st.iter()) {
                *dst = state_to_slot(src);
            }
            unlink_now_out.write(unlink_now);
            gen_delta_out.write(delta);
        }
        Ok(())
    })
}

/// Removes all slots belonging to `(dir_hash, seg_id)` from one locked shard.
///
/// # Safety
/// Caller holds the shard `LWLock` exclusively.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_fc_shm_remove_seg_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    total_entries: *mut u32,
    total_bytes: *mut u64,
    dir_hash: u64,
    seg_id: u32,
    gen_delta_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `slots` is valid under exclusive shard lock.
        let cslots = unsafe { opt_slice_mut(slots, nslots as usize) };
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        // SAFETY: counters are valid writable pointers.
        let (mut te, mut tb) = unsafe { (*total_entries, *total_bytes) };
        let delta = fc_shard_remove_seg(&mut st, &mut te, &mut tb, dir_hash, seg_id);
        // SAFETY: write back updated shard state and outputs.
        unsafe {
            total_entries.write(te);
            total_bytes.write(tb);
            for (dst, src) in cslots.iter_mut().zip(st.iter()) {
                *dst = state_to_slot(src);
            }
            gen_delta_out.write(delta);
        }
        Ok(())
    })
}

/// Sweeps dead `.tmp.<pid>` files across hex shard subdirectories (`sift_fc_sweep_dead_tmp_files`).
///
/// # Safety
/// `dir` is a valid NUL-terminated C string.
pub(crate) unsafe extern "C" fn sift_rs_fc_sweep_dead_tmp(
    dir: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if dir.is_null() {
            return Ok(());
        }
        // SAFETY: `dir` is a valid C string.
        let dir_s = unsafe { CStr::from_ptr(dir) }.to_str().unwrap_or("");
        let Ok(root) = File::open(dir_s) else {
            return Ok(());
        };
        // SAFETY: non-blocking exclusive flock on open directory fd.
        if unsafe { flock(root.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
            return Ok(());
        }
        let Ok(rd) = fs::read_dir(dir_s) else {
            return Ok(());
        };
        for ent in rd.flatten() {
            check_interrupts()?;
            let name = ent.file_name();
            let Some(name_s) = name.to_str() else {
                continue;
            };
            if parse_hex_shard(name_s).is_none() {
                continue;
            }
            let sdir = format!("{dir_s}/{name_s}");
            let Ok(srd) = fs::read_dir(&sdir) else {
                continue;
            };
            for fent in srd.flatten() {
                check_interrupts()?;
                let fname = fent.file_name();
                let Some(fname_s) = fname.to_str() else {
                    continue;
                };
                if fname_s.contains(".tmp.") {
                    let dead = match parse_tmp_pid(fname_s) {
                        Some(pid) if pid > 0 => {
                            // SAFETY: `kill(pid, 0)` probes liveness without sending a signal.
                            let rc = unsafe { kill(pid as c_int, 0) };
                            rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
                        }
                        _ => true,
                    };
                    if dead {
                        let _ = fs::remove_file(format!("{sdir}/{fname_s}"));
                    }
                }
            }
        }
        Ok(())
    })
}
