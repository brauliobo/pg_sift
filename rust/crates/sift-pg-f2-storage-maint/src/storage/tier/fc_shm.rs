use crate::f2::storage::abi::{ESRCH, LOCK_EX, LOCK_NB, flock};
use crate::f2::storage::common::check_interrupts;
use crate::f2::storage::tier::cache::{CFcEvicted, kill};
use crate::f2::storage::tier::nvmeseg::CFcLoc;
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use sift_f2_tier::cache::parse_hex_shard;
use sift_f2_tier::fc_shm::{
    FC_DIR_CAP, FC_DIR_COUNT, FcDirState, FcLoc, FcShardInsertLocArgs, FcShardRemoveArgs,
    FcSlotState, fc_dir_ready_op, fc_dir_recover_advance_op, fc_dir_recover_begin_op,
    fc_dir_recover_end_op, fc_dir_register, fc_dir_seg_op, fc_route, fc_shard_insert_loc,
    fc_shard_pin_loc, fc_shard_remove, fc_shard_remove_seg, fc_shard_unpin,
};
use sift_f2_tier::nvmeseg::parse_tmp_pid;
use std::fs::{self, File};
use std::os::unix::io::AsRawFd;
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
pub(crate) struct SiftRsFcDirOpArgs {
    pub(crate) dirs: *mut CFcDirEntry,
    pub(crate) op: c_int,
    pub(crate) dir_hash: u64,
    pub(crate) path: *const c_char,
    pub(crate) flag: bool,
    pub(crate) a: u32,
    pub(crate) b: u32,
    pub(crate) my_pid: i32,
    pub(crate) bool_out: *mut bool,
    pub(crate) u32_out: *mut u32,
}
pub(crate) unsafe fn sift_rs_fc_dir_op(
    SiftRsFcDirOpArgs {
        dirs,
        op,
        dir_hash,
        path,
        flag,
        a,
        b,
        my_pid,
        bool_out,
        u32_out,
    }: SiftRsFcDirOpArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cdirs = opt_slice_mut(dirs, FC_DIR_COUNT);
        let mut st: Vec<FcDirState> = cdirs.iter().map(dir_to_state).collect();
        let (mut bres, mut ures) = (false, 0u32);
        match op {
            0 => {
                let pb = if path.is_null() {
                    &[][..]
                } else {
                    CStr::from_ptr(path).to_bytes()
                };
                bres = fc_dir_register(&mut st, dir_hash, pb).is_some();
            }
            1 => bres = fc_dir_ready_op(&mut st, dir_hash, flag),
            2 => {
                let (claimed, last) = fc_dir_recover_begin_op(&mut st, dir_hash, my_pid, |pid| {
                    let rc = kill(pid, 0);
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
        if !bool_out.is_null() {
            bool_out.write(bres);
        }
        if !u32_out.is_null() {
            u32_out.write(ures);
        }
        Ok(())
    }
}
pub(crate) struct SiftRsFcShmPinLockedArgs {
    pub(crate) slots: *mut CFcSlot,
    pub(crate) nslots: u32,
    pub(crate) clock: *mut u64,
    pub(crate) dir_hash: u64,
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    pub(crate) idx: u32,
    pub(crate) loc_out: *mut CFcLoc,
    pub(crate) found_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_fc_shm_pin_locked(
    SiftRsFcShmPinLockedArgs {
        slots,
        nslots,
        clock,
        dir_hash,
        hi,
        lo,
        idx,
        loc_out,
        found_out,
    }: SiftRsFcShmPinLockedArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cslots = opt_slice_mut(slots, nslots as usize);
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        let mut clk = *clock;
        let res = fc_shard_pin_loc(&mut st, &mut clk, home, dir_hash, hi, lo, idx);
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
        Ok(())
    }
}
pub(crate) struct SiftRsFcShmUnpinLockedArgs {
    pub(crate) slots: *mut CFcSlot,
    pub(crate) nslots: u32,
    pub(crate) dirs: *const CFcDirEntry,
    pub(crate) dir_hash: u64,
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    pub(crate) idx: u32,
    pub(crate) unlink_out: *mut CFcEvicted,
    pub(crate) do_unlink_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_fc_shm_unpin_locked(
    SiftRsFcShmUnpinLockedArgs {
        slots,
        nslots,
        dirs,
        dir_hash,
        hi,
        lo,
        idx,
        unlink_out,
        do_unlink_out,
    }: SiftRsFcShmUnpinLockedArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cslots, cdirs) = (
            opt_slice_mut(slots, nslots as usize),
            opt_slice(dirs, FC_DIR_COUNT),
        );
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        let ev = fc_shard_unpin(&mut st, home, dir_hash, hi, lo, idx);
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
        Ok(())
    }
}
pub(crate) struct SiftRsFcShmInsertLockedArgs<'a0> {
    pub(crate) slots: *mut CFcSlot,
    pub(crate) nslots: u32,
    pub(crate) dirs: *const CFcDirEntry,
    pub(crate) clock: *mut u64,
    pub(crate) total_entries: *mut u32,
    pub(crate) total_bytes: *mut u64,
    pub(crate) dir_hash: u64,
    pub(crate) dir_id: u8,
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    pub(crate) idx: u32,
    pub(crate) loc: &'a0 CFcLoc,
    pub(crate) budget_bytes: u64,
    pub(crate) evicted_out: *mut CFcEvicted,
    pub(crate) max_evicted: c_int,
    pub(crate) nev_out: *mut c_int,
    pub(crate) gen_delta_out: *mut u64,
}
pub(crate) unsafe fn sift_rs_fc_shm_insert_locked(
    SiftRsFcShmInsertLockedArgs {
        slots,
        nslots,
        dirs,
        clock,
        total_entries,
        total_bytes,
        dir_hash,
        dir_id,
        hi,
        lo,
        idx,
        loc,
        budget_bytes,
        evicted_out,
        max_evicted,
        nev_out,
        gen_delta_out,
    }: SiftRsFcShmInsertLockedArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (cslots, cdirs, l) = (
            opt_slice_mut(slots, nslots as usize),
            opt_slice(dirs, FC_DIR_COUNT),
            loc,
        );
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        let (mut clk, mut te, mut tb) = (*clock, *total_entries, *total_bytes);
        let max_ev = max_evicted.max(0) as usize;
        let (evs, delta) = fc_shard_insert_loc(FcShardInsertLocArgs {
            slots: &mut st,
            clock: &mut clk,
            total_entries: &mut te,
            total_bytes: &mut tb,
            home,
            dir_hash,
            dir_id,
            hi,
            lo,
            idx,
            loc: FcLoc {
                bytes: l.bytes,
                seg_id: l.seg_id,
                seg_off: l.seg_off,
                payload_crc: l.payload_crc,
            },
            budget_bytes,
            max_evicted: max_ev,
        });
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
        nev_out.write(evs.len() as i32);
        gen_delta_out.write(delta);
        Ok(())
    }
}
pub(crate) struct SiftRsFcShmRemoveLockedArgs {
    pub(crate) slots: *mut CFcSlot,
    pub(crate) nslots: u32,
    pub(crate) total_entries: *mut u32,
    pub(crate) total_bytes: *mut u64,
    pub(crate) dir_hash: u64,
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    pub(crate) idx: u32,
    pub(crate) unlink_now_out: *mut bool,
    pub(crate) gen_delta_out: *mut u64,
}
pub(crate) unsafe fn sift_rs_fc_shm_remove_locked(
    SiftRsFcShmRemoveLockedArgs {
        slots,
        nslots,
        total_entries,
        total_bytes,
        dir_hash,
        hi,
        lo,
        idx,
        unlink_now_out,
        gen_delta_out,
    }: SiftRsFcShmRemoveLockedArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cslots = opt_slice_mut(slots, nslots as usize);
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (_, home) = fc_route(dir_hash, hi, lo, idx);
        let (mut te, mut tb) = (*total_entries, *total_bytes);
        let (unlink_now, delta) = fc_shard_remove(FcShardRemoveArgs {
            slots: &mut st,
            total_entries: &mut te,
            total_bytes: &mut tb,
            home,
            dir_hash,
            hi,
            lo,
            idx,
        });
        total_entries.write(te);
        total_bytes.write(tb);
        for (dst, src) in cslots.iter_mut().zip(st.iter()) {
            *dst = state_to_slot(src);
        }
        unlink_now_out.write(unlink_now);
        gen_delta_out.write(delta);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_fc_shm_remove_seg_locked(
    slots: *mut CFcSlot,
    nslots: u32,
    total_entries: *mut u32,
    total_bytes: *mut u64,
    dir_hash: u64,
    seg_id: u32,
    gen_delta_out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cslots = opt_slice_mut(slots, nslots as usize);
        let mut st: Vec<FcSlotState> = cslots.iter().map(slot_to_state).collect();
        let (mut te, mut tb) = (*total_entries, *total_bytes);
        let delta = fc_shard_remove_seg(&mut st, &mut te, &mut tb, dir_hash, seg_id);
        total_entries.write(te);
        total_bytes.write(tb);
        for (dst, src) in cslots.iter_mut().zip(st.iter()) {
            *dst = state_to_slot(src);
        }
        gen_delta_out.write(delta);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_fc_sweep_dead_tmp(
    dir: *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if dir.is_null() {
            return Ok(());
        }
        let dir_s = CStr::from_ptr(dir).to_str().unwrap_or("");
        let Ok(root) = File::open(dir_s) else {
            return Ok(());
        };
        if flock(root.as_raw_fd(), LOCK_EX | LOCK_NB) != 0 {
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
                            let rc = kill(pid as i32, 0);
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
    }
}
