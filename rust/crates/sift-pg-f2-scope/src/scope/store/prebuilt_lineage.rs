use super::{host_palloc, host_pfree, status_to_err};
use crate::scope::store::lineage::remap::CSiftLineageGranMap;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_base::host_result;
const SIFT_CRC32C_POLY: u32 = 0x82F6_3B78;
const SIFT_LINEAGE_MAGIC: u32 = 1_397_509_703;
const SIFT_LINEAGE_VERSION: u16 = 1;
const SIFT_LINEAGE_MAX_EVENTS: u16 = 64;
const SIFT_LINEAGE_MAX_FOLDED: u32 = 4096;
use crate::f2::consts::SIFT_LINEAGE_ROW_DEL;
const SIFT_LINEAGE_ROW_DELTA: u16 = 2;
use crate::f2::consts::{
    SIFT_LINEAGE_F_FOLDED_DEL, SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_F_OVERFLOW,
};
use crate::f2::scope::common::{SIFT_LINEAGE_F_GRANULE_MAP, SIFT_LINEAGE_F_PURE};
#[cfg(feature = "testing")]
static FAST_FLIP_STATS: [core::sync::atomic::AtomicI64; 3] =
    [const { core::sync::atomic::AtomicI64::new(0) }; 3];
pub use crate::shared::{
    CSiftLineageEventHdr, CSiftLineageFoldedRow, CSiftLineageLogHdr, CSiftLineagePartRef,
};
pub use sift_pg_f2_storage::host::{CSiftLineageEvent, CSiftLineageFoldBuf, CSiftLineageLog};
const _: () = assert!(size_of::<CSiftLineageLogHdr>() == 16);
const _: () = assert!(size_of::<CSiftLineageEventHdr>() == 40);
const _: () = assert!(size_of::<CSiftLineagePartRef>() == 32);
const _: () = assert!(size_of::<CSiftLineageFoldedRow>() == 24);
const _: () = assert!(size_of::<CSiftLineageEvent>() == 96);
const _: () = assert!(size_of::<CSiftLineageLog>() == 40);
const _: () = assert!(size_of::<CSiftLineageFoldBuf>() == 40);
use crate::scope::store::lineage::rt::{
    sift_f2b_hook_fold_buf_grow, sift_f2b_hook_lineage_abort_run,
    sift_f2b_hook_lineage_has_folded_run, sift_f2b_hook_lineage_prune_run,
    sift_f2b_hook_lineage_read_run, sift_f2b_hook_lineage_retired_lossless_run,
};
/* ---- 1. prebuilt.c ---- */
#[inline]
fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let (mut sum, mut i) = (0u32, 0usize);
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}
#[inline]
fn gf2_matrix_square(square: &mut [u32; 32], mat: &[u32; 32]) {
    for (dst, &m) in square.iter_mut().zip(mat.iter()) {
        *dst = gf2_matrix_times(mat, m);
    }
}
pub(crate) fn sift_rs_f2b_crc32c_shift_zeros(mut delta: u32, mut len: u64) -> u32 {
    if delta == 0 || len == 0 {
        return delta;
    }
    let mut even = [0u32; 32];
    let mut odd = [0u32; 32];
    odd[0] = SIFT_CRC32C_POLY;
    let mut row = 1u32;
    for slot in odd.iter_mut().skip(1) {
        *slot = row;
        row <<= 1;
    }
    gf2_matrix_square(&mut even, &odd);
    gf2_matrix_square(&mut odd, &even);
    loop {
        gf2_matrix_square(&mut even, &odd);
        if (len & 1) != 0 {
            delta = gf2_matrix_times(&even, delta);
        }
        len >>= 1;
        if len == 0 {
            break;
        }
        gf2_matrix_square(&mut odd, &even);
        if (len & 1) != 0 {
            delta = gf2_matrix_times(&odd, delta);
        }
        len >>= 1;
        if len == 0 {
            break;
        }
    }
    delta
}
#[cfg(feature = "testing")]
pub(crate) fn sift_rs_f2b_fast_flip_note(spans: i64, bytes: i64) {
    use core::sync::atomic::Ordering::Relaxed;
    FAST_FLIP_STATS[0].fetch_add(1, Relaxed);
    FAST_FLIP_STATS[1].fetch_add(spans, Relaxed);
    FAST_FLIP_STATS[2].fetch_add(bytes, Relaxed);
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_f2b_fast_flip_stats_get(reset: bool, out: *mut i64) {
    use core::sync::atomic::Ordering::Relaxed;
    let vals = if reset {
        [
            FAST_FLIP_STATS[0].swap(0, Relaxed),
            FAST_FLIP_STATS[1].swap(0, Relaxed),
            FAST_FLIP_STATS[2].swap(0, Relaxed),
        ]
    } else {
        [
            FAST_FLIP_STATS[0].load(Relaxed),
            FAST_FLIP_STATS[1].load(Relaxed),
            FAST_FLIP_STATS[2].load(Relaxed),
        ]
    };
    unsafe {
        *out = vals[0];
        *out.add(1) = vals[1];
        *out.add(2) = vals[2];
    }
}
pub(crate) use super::prebuilt_refresh::{
    sift_f2b_hook_prebuildable_run as sift_rs_f2b_prebuildable,
    sift_f2b_hook_validate_one_run as sift_rs_f2b_validate_one,
};
/* ---- 2. lineage.c ---- */
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if buf.is_null() {
            return Ok(());
        }
        let b = &mut *buf;
        if (flags & SIFT_LINEAGE_ROW_DEL) != 0 {
            b.ndel += 1;
        }
        if (flags & SIFT_LINEAGE_ROW_DELTA) != 0 {
            b.nupd += 1;
        }
        if b.overflow {
            return Ok(());
        }
        if b.n >= SIFT_LINEAGE_MAX_FOLDED {
            b.overflow = true;
            return Ok(());
        }
        if b.n == b.cap {
            let cap = SIFT_LINEAGE_MAX_FOLDED.min(32u32.max(b.cap * 2));
            let bytes = (cap as usize) * size_of::<CSiftLineageFoldedRow>();
            let new_rows = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_f2b_hook_fold_buf_grow(b.cx, b.rows, bytes, output, eb)
            })?;
            b.rows = new_rows;
            b.cap = cap;
        }
        *b.rows.add(b.n as usize) = CSiftLineageFoldedRow {
            old_gen,
            tid,
            old_granule,
            old_row,
            flags,
        };
        b.n += 1;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_lineage_parse_bytes(
    raw: *mut u8,
    len: u64,
    log: *mut CSiftLineageLog,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        ptr::write_bytes(log, 0, 1);
        *ok_out = false;
        let hdr_sz = size_of::<CSiftLineageLogHdr>() as u64;
        if len < hdr_sz {
            return Ok(());
        }
        let mut hdr = CSiftLineageLogHdr::default();
        ptr::copy_nonoverlapping(raw, &raw mut hdr as *mut u8, hdr_sz as usize);
        if hdr.magic != SIFT_LINEAGE_MAGIC
            || hdr.version != SIFT_LINEAGE_VERSION
            || hdr.nevents > SIFT_LINEAGE_MAX_EVENTS
        {
            return Ok(());
        }
        if hdr.nevents == 0 {
            if hdr_sz != len {
                return Ok(());
            }
            (*log).hdr = hdr;
            (*log).raw = raw;
            *ok_out = true;
            return Ok(());
        }
        let nev = usize::from(hdr.nevents);
        let events =
            host_palloc(nev * size_of::<CSiftLineageEvent>(), true)? as *mut CSiftLineageEvent;
        let valid_ev_flags = SIFT_LINEAGE_F_PURE
            | SIFT_LINEAGE_F_GRANULE_MAP
            | SIFT_LINEAGE_F_FOLDED_DEL
            | SIFT_LINEAGE_F_FOLDED_DELTA
            | SIFT_LINEAGE_F_OVERFLOW;
        let mut off = hdr_sz;
        let (mut prev_seq, mut valid) = (0u64, true);
        let ev_hdr_sz = size_of::<CSiftLineageEventHdr>() as u64;
        for i in 0..nev {
            if len - off < ev_hdr_sz {
                valid = false;
                break;
            }
            let mut eh = CSiftLineageEventHdr::default();
            ptr::copy_nonoverlapping(
                raw.add(off as usize),
                &raw mut eh as *mut u8,
                ev_hdr_sz as usize,
            );
            off += ev_hdr_sz;
            let nfolded = u32::from(eh.nfolded_del) + u32::from(eh.nfolded_upd);
            if (eh.flags & !valid_ev_flags) != 0
                || eh.pad != 0
                || eh.seq >= hdr.next_seq
                || (i > 0 && eh.seq <= prev_seq)
                || eh.nold == 0
                || nfolded > SIFT_LINEAGE_MAX_FOLDED
                || ((eh.flags & SIFT_LINEAGE_F_PURE) != 0
                    && ((eh.flags
                        & (SIFT_LINEAGE_F_FOLDED_DEL
                            | SIFT_LINEAGE_F_FOLDED_DELTA
                            | SIFT_LINEAGE_F_OVERFLOW))
                        != 0
                        || nfolded != 0))
                || (((eh.flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0) != (eh.nmap != 0))
                || (eh.nfolded_del > 0 && (eh.flags & SIFT_LINEAGE_F_FOLDED_DEL) == 0)
                || (eh.nfolded_upd > 0 && (eh.flags & SIFT_LINEAGE_F_FOLDED_DELTA) == 0)
            {
                valid = false;
                break;
            }
            prev_seq = eh.seq;
            let old_bytes = u64::from(eh.nold) * size_of::<CSiftLineagePartRef>() as u64;
            let new_bytes = u64::from(eh.nnew) * size_of::<CSiftLineagePartRef>() as u64;
            let map_bytes = u64::from(eh.nmap) * size_of::<CSiftLineageGranMap>() as u64;
            let fold_bytes = u64::from(nfolded) * size_of::<CSiftLineageFoldedRow>() as u64;
            let need = old_bytes + new_bytes + map_bytes + fold_bytes;
            if need > len - off {
                valid = false;
                break;
            }
            let old_parts = raw.add(off as usize) as *mut CSiftLineagePartRef;
            off += old_bytes;
            let new_parts = if eh.nnew > 0 {
                raw.add(off as usize) as *mut CSiftLineagePartRef
            } else {
                ptr::null_mut()
            };
            off += new_bytes;
            let gran_map = if eh.nmap > 0 {
                raw.add(off as usize) as *mut CSiftLineageGranMap
            } else {
                ptr::null_mut()
            };
            off += map_bytes;
            let folded = if nfolded > 0 {
                raw.add(off as usize) as *mut CSiftLineageFoldedRow
            } else {
                ptr::null_mut()
            };
            off += fold_bytes;
            let check_refs = |ptr: *const CSiftLineagePartRef, cnt: u16| -> bool {
                (0..usize::from(cnt)).all(|j| ptr::read_unaligned(ptr.add(j)).pad == 0)
            };
            if !check_refs(old_parts, eh.nold) || !check_refs(new_parts, eh.nnew) {
                valid = false;
                break;
            }
            for j in 0..usize::from(eh.nmap) {
                let gm = ptr::read_unaligned(gran_map.add(j));
                if gm.flags != 0 || gm.ngranules == 0 {
                    valid = false;
                    break;
                }
            }
            if !valid {
                break;
            }
            let (mut seen_del, mut seen_upd) = (0u32, 0u32);
            for j in 0..(nfolded as usize) {
                let fr = ptr::read_unaligned(folded.add(j));
                if fr.flags == SIFT_LINEAGE_ROW_DEL {
                    seen_del += 1;
                } else if fr.flags == SIFT_LINEAGE_ROW_DELTA {
                    seen_upd += 1;
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid
                || seen_del != u32::from(eh.nfolded_del)
                || seen_upd != u32::from(eh.nfolded_upd)
            {
                valid = false;
                break;
            }
            let ev = &mut *events.add(i);
            ev.hdr = eh;
            ev.old_parts = old_parts;
            ev.new_parts = new_parts;
            ev.gran_map = gran_map;
            ev.folded = folded;
        }
        if !valid || off != len {
            host_pfree(events as *mut c_void);
            return Ok(());
        }
        (*log).hdr = hdr;
        (*log).nevents = u32::from(hdr.nevents);
        (*log).events = events;
        (*log).raw = raw;
        *ok_out = true;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_f2s_lineage_free(log: *mut CSiftLineageLog) {
    if log.is_null() {
        return;
    }
    unsafe {
        host_pfree((*log).events as *mut c_void);
        host_pfree((*log).raw as *mut c_void);
        ptr::write_bytes(log, 0, 1);
    }
}
pub unsafe fn sift_rs_f2b_lineage_read(
    rel: *mut HostRel,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(sift_f2b_hook_lineage_read_run(rel, log, ok_out)) }
}
pub(crate) use crate::scope::store::lineage::rt::{
    sift_f2b_hook_lineage_attach_run as sift_rs_f2b_lineage_attach_run,
    sift_f2b_hook_lineage_prepare_run as sift_rs_f2b_lineage_prepare,
};
pub(crate) unsafe fn sift_rs_f2b_lineage_abort(
    rel: *mut HostRel,
    prep: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    if prep.is_null() {
        return Ok(());
    }
    unsafe { host_result!(sift_f2b_hook_lineage_abort_run(rel, prep)) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_has_folded(
    rel: *mut HostRel,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
    folded_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if nretired == 0 {
        *folded_out = false;
        return Ok(());
    }
    unsafe {
        host_result!(sift_f2b_hook_lineage_has_folded_run(
            rel,
            retired,
            nretired,
            deltas_only,
            rows,
            folded_out
        ))
    }
}
pub(crate) unsafe fn sift_rs_f2b_lineage_retired_lossless(
    rel: *mut HostRel,
    diff: *const CSiftF2PartDiff,
    parts: *const crate::scope::store::structs::CScopeParts,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if diff.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let d = &*diff;
        if d.nretired == 0 || d.nadded == 0 {
            *ok_out = false;
            return Ok(());
        }
        sift_pg_base::host_result!(sift_f2b_hook_lineage_retired_lossless_run(
            rel, diff, parts, ok_out
        ))
    }
}
pub(crate) use crate::scope::store::lineage::rt::{
    sift_f2b_hook_commit_lineage_cas_run as sift_rs_f2b_commit_lineage_cas,
    sift_f2b_hook_foreach_summary_run as sift_rs_f2b_foreach_summary,
    sift_f2b_hook_scope_dependents_run as sift_rs_f2b_scope_dependents,
};
pub(crate) unsafe fn sift_rs_f2b_lineage_prune(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_f2b_hook_lineage_prune_run(rel, &mut eb) };
    let _ = slice::from_raw_parts::<u8>;
    status_to_err(st, &eb)
}
